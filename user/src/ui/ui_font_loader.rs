//! App-side loader for the compositor's shared read-only UI font.
//!
//! The compositor fills one shared-memory object with the current display
//! scale's FFFONT2 atlases (its writable mapping is unmapped before any
//! window exists), then passes the handle in `MSG_FONT` when a window is
//! created. The app maps the handle with `shm_map_flags(handle,
//! SHM_MAP_FLAG_READ_ONLY)` and parses the bytes with the untrusted FFFONT2
//! parser. A write to the read-only mapping faults and kills only that app.
//! When the handle is missing or invalid, or parsing fails, text falls back
//! to the console font and the reason is logged.

use super::text::{self, LoadInfo};
use super::ui_font::UiFont;
use crate::sys;

pub const PATH_PREFIX: &[u8] = b"/disk/system/fonts/forgeframe-sans-";
pub const PATH_SUFFIX: &[u8] = b".fffont";
pub const PAGE_BYTES: u64 = 4096;
/// Maximum accepted font file size (the current FFFONT2 blob is about 2.0 MiB).
pub const MAX_BLOB_BYTES: usize = 3 * 1024 * 1024;
pub const SOURCE: &str = "shm-ro";

#[derive(Clone, Copy)]
struct SharedMap {
    active: bool,
    base: u64,
    handle: u64,
    pages: usize,
    scale: i64,
    generation: u64,
}

const NO_MAP: SharedMap = SharedMap {
    active: false,
    base: 0,
    handle: 0,
    pages: 0,
    scale: 0,
    generation: 0,
};

static mut SHARED: SharedMap = NO_MAP;

/// Write `/disk/system/fonts/forgeframe-sans-<scale>.fffont` into `buf`.
pub fn path_for_scale(scale: i64, buf: &mut [u8; 64]) -> usize {
    let mut len = 0usize;
    let mut i = 0usize;
    while i < PATH_PREFIX.len() {
        buf[len] = PATH_PREFIX[i];
        len += 1;
        i += 1;
    }
    let value = if scale > 0 { scale as u64 } else { 0 };
    let mut digits = [0u8; 8];
    let mut count = 0usize;
    let mut v = value;
    loop {
        digits[count] = b'0' + (v % 10) as u8;
        count += 1;
        v /= 10;
        if v == 0 || count >= digits.len() {
            break;
        }
    }
    while count != 0 {
        count -= 1;
        buf[len] = digits[count];
        len += 1;
    }
    i = 0;
    while i < PATH_SUFFIX.len() {
        buf[len] = PATH_SUFFIX[i];
        len += 1;
        i += 1;
    }
    len
}

pub fn mapping_base() -> u64 {
    // SAFETY: single-threaded user process.
    unsafe { (*core::ptr::addr_of!(SHARED)).base }
}

pub fn mapping_handle() -> u64 {
    // SAFETY: single-threaded user process.
    unsafe { (*core::ptr::addr_of!(SHARED)).handle }
}

pub fn is_ready() -> bool {
    // SAFETY: single-threaded user process.
    unsafe { (*core::ptr::addr_of!(SHARED)).active }
}

fn reason_for_code(code: u64) -> &'static str {
    match code {
        1 => "ui-font-missing",
        2 => "ui-font-bad-size",
        3 => "ui-font-open-failed",
        4 => "ui-font-create-failed",
        5 => "ui-font-map-failed",
        6 => "ui-font-read-failed",
        7 => "ui-font-invalid",
        8 => "ui-font-unmap-failed",
        9 => "ui-font-seal-failed",
        _ => "font-handle-missing",
    }
}

/// Handle a compositor `MSG_FONT` message. Returns `Some(info)` when `message`
/// is a font message (with the outcome for logging), otherwise `None`.
pub fn on_message(message: &sys::Message) -> Option<LoadInfo> {
    if message.kind != sys::MSG_FONT {
        return None;
    }
    let start_ns = sys::clock_ns();
    let scale = message.arg0 as i64;
    let generation = message.arg1;
    let has_handle = message.flags & sys::MSG_FLAG_PASS_HANDLE != 0;
    if !has_handle {
        let reason = reason_for_code(message.arg2);
        return Some(release_to_fallback(reason, 0, scale, generation, start_ns));
    }
    let handle = message.handle;
    let blob_bytes = message.arg3 as usize;
    let existing = unsafe { *core::ptr::addr_of!(SHARED) };
    if existing.active && existing.generation == generation {
        // Same font generation passed again (for example a second window):
        // keep the first mapping and close the extra handle.
        if handle != existing.handle {
            let _ = sys::handle_close(handle);
        }
        let info = text::record_metrics(text::load_info(), existing.pages, elapsed_us(start_ns));
        return Some(info);
    }
    let addr = sys::shm_map_flags(handle, sys::SHM_MAP_FLAG_READ_ONLY);
    if addr <= 0 {
        let _ = sys::handle_close(handle);
        return Some(release_to_fallback(
            "ui-font-map-failed",
            0,
            scale,
            generation,
            start_ns,
        ));
    }
    let mapped = sys::shm_size(handle);
    if mapped <= 0 || blob_bytes == 0 || blob_bytes > mapped as usize || blob_bytes > MAX_BLOB_BYTES {
        let _ = sys::shm_unmap(addr as u64);
        let _ = sys::handle_close(handle);
        let bytes = if blob_bytes != 0 { blob_bytes } else if mapped > 0 { mapped as usize } else { 0 };
        return Some(release_to_fallback(
            "ui-font-bad-size",
            bytes,
            scale,
            generation,
            start_ns,
        ));
    }
    let mapped = mapped as usize;
    let size = blob_bytes;
    let pages = ((mapped as u64) + PAGE_BYTES - 1) / PAGE_BYTES;
    // SAFETY: the kernel mapped `size` read-only bytes at `addr` for this
    // process; the slice stays valid while the mapping is installed.
    let data: &'static [u8] = unsafe { core::slice::from_raw_parts(addr as *const u8, size) };
    match UiFont::parse(data) {
        Ok(font) => {
            let old = existing;
            let info = text::install(font, SOURCE, true, scale);
            // SAFETY: single-threaded user process; install has replaced the
            // static font before the old mapping is released.
            unsafe {
                *core::ptr::addr_of_mut!(SHARED) = SharedMap {
                    active: true,
                    base: addr as u64,
                    handle,
                    pages: pages as usize,
                    scale,
                    generation,
                };
            }
            if old.active {
                let _ = sys::shm_unmap(old.base);
                let _ = sys::handle_close(old.handle);
            }
            Some(finish(info, pages as usize, start_ns))
        }
        Err(reason) => {
            let _ = sys::shm_unmap(addr as u64);
            let _ = sys::handle_close(handle);
            Some(release_to_fallback(
                reason,
                size,
                scale,
                generation,
                start_ns,
            ))
        }
    }
}

fn release_to_fallback(
    reason: &'static str,
    bytes: usize,
    scale: i64,
    _generation: u64,
    start_ns: u64,
) -> LoadInfo {
    let old = unsafe { *core::ptr::addr_of!(SHARED) };
    if old.active {
        let _ = sys::shm_unmap(old.base);
        let _ = sys::handle_close(old.handle);
    }
    // SAFETY: single-threaded user process.
    unsafe {
        *core::ptr::addr_of_mut!(SHARED) = NO_MAP;
    }
    let info = text::record_fallback(reason, "console-font", bytes, scale);
    finish(info, 0, start_ns)
}

fn elapsed_us(start_ns: u64) -> u64 {
    sys::clock_ns().saturating_sub(start_ns) / 1000
}

fn finish(info: LoadInfo, pages: usize, start_ns: u64) -> LoadInfo {
    text::record_metrics(info, pages, elapsed_us(start_ns))
}
