//! App-side loader for the compositor's shared read-only FFICON2 icons.
//!
//! The compositor fills one shared-memory object per display scale with
//! FFICON2 (dark, light, high-contrast), unmaps its writable mapping, seals the
//! object with `shm_seal_ro`, and passes the handle in `MSG_ICONS`. Each app
//! maps the handle read-only, validates the bytes with the untrusted FFICON2
//! parser, and keeps the mapping for the rest of its life. A write to the
//! read-only mapping faults and kills only that app. Missing or malformed
//! blobs leave the embedded FFICON1 masks in use and log the reason.

use super::icons::{self, IconAtlas, IconBlob};
use crate::sys;

pub const PATH_PREFIX: &[u8] = b"/disk/system/icons/forgeframe-icons-";
pub const PATH_SUFFIX: &[u8] = b".fficon";
pub const PAGE_BYTES: u64 = 4096;
/// Maximum accepted icon blob size (the current blobs are 260-610 KiB).
pub const MAX_BLOB_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
pub struct IconLoadInfo {
    pub ok: bool,
    pub reason: &'static str,
    pub scale: i64,
    pub bytes: usize,
    pub icons: usize,
    pub glyphs: usize,
    pub pages: usize,
    pub handle: u64,
    pub source: &'static str,
    pub generation: u64,
}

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

pub fn is_ready() -> bool {
    // SAFETY: single-threaded user process.
    unsafe { (*core::ptr::addr_of!(SHARED)).active }
}

fn reason_for_code(code: u64) -> &'static str {
    match code {
        1 => "ui-icons-missing",
        2 => "ui-icons-bad-size",
        3 => "ui-icons-open-failed",
        4 => "ui-icons-create-failed",
        5 => "ui-icons-map-failed",
        6 => "ui-icons-read-failed",
        7 => "ui-icons-invalid",
        8 => "ui-icons-unmap-failed",
        9 => "ui-icons-seal-failed",
        _ => "icons-handle-missing",
    }
}

/// Handle a compositor `MSG_ICONS` message. Returns `Some(info)` for an icon
/// message (with the outcome for logging), otherwise `None`.
pub fn on_message(message: &sys::Message) -> Option<IconLoadInfo> {
    if message.kind != sys::MSG_ICONS {
        return None;
    }
    let scale = message.arg0 as i64;
    let generation = message.arg1;
    let has_handle = message.flags & sys::MSG_FLAG_PASS_HANDLE != 0;
    if !has_handle {
        let reason = reason_for_code(message.arg2);
        return Some(release_to_fallback(reason, 0, scale, generation));
    }
    let handle = message.handle;
    let blob_bytes = message.arg3 as usize;
    let existing = unsafe { *core::ptr::addr_of!(SHARED) };
    if existing.active && existing.generation == generation && existing.scale == scale {
        if handle != existing.handle {
            let _ = sys::handle_close(handle);
        }
        return Some(IconLoadInfo {
            ok: true,
            reason: "ok",
            scale,
            bytes: blob_bytes,
            icons: active_icons(),
            glyphs: active_glyphs(),
            pages: existing.pages,
            handle: existing.handle,
            source: "shm-ro",
            generation,
        });
    }
    let addr = sys::shm_map_flags(handle, sys::SHM_MAP_FLAG_READ_ONLY);
    if addr <= 0 {
        let _ = sys::handle_close(handle);
        return Some(release_to_fallback(
            "ui-icons-map-failed",
            0,
            scale,
            generation,
        ));
    }
    let mapped = sys::shm_size(handle);
    if mapped <= 0
        || blob_bytes == 0
        || blob_bytes > mapped as usize
        || blob_bytes > MAX_BLOB_BYTES
    {
        let _ = sys::shm_unmap(addr as u64);
        let _ = sys::handle_close(handle);
        let bytes = if blob_bytes != 0 {
            blob_bytes
        } else if mapped > 0 {
            mapped as usize
        } else {
            0
        };
        return Some(release_to_fallback(
            "ui-icons-bad-size",
            bytes,
            scale,
            generation,
        ));
    }
    let mapped = mapped as usize;
    let size = blob_bytes;
    let pages = ((mapped as u64) + PAGE_BYTES - 1) / PAGE_BYTES;
    // SAFETY: the kernel mapped `size` read-only bytes at `addr` for this
    // process; the slice stays valid while the mapping is installed.
    let data: &'static [u8] = unsafe { core::slice::from_raw_parts(addr as *const u8, size) };
    match IconBlob::parse(data) {
        Ok(blob) => {
            let old = existing;
            let icons = blob.icon_count();
            let glyphs = blob.glyph_count();
            icons::install_blob(blob);
            // SAFETY: single-threaded user process; the active icon atlas now
            // points at `addr`, so the old mapping is released after install.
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
            if old.active && old.base != addr as u64 {
                let _ = sys::shm_unmap(old.base);
                let _ = sys::handle_close(old.handle);
            }
            Some(IconLoadInfo {
                ok: true,
                reason: "ok",
                scale,
                bytes: size,
                icons,
                glyphs,
                pages: pages as usize,
                handle,
                source: "shm-ro",
                generation,
            })
        }
        Err(reason) => {
            let _ = sys::shm_unmap(addr as u64);
            let _ = sys::handle_close(handle);
            Some(release_to_fallback(reason, size, scale, generation))
        }
    }
}

fn active_icons() -> usize {
    match icons::active() {
        IconAtlas::Blob(blob) => blob.icon_count(),
        IconAtlas::Mask(set) => set.icon_count(),
    }
}

fn active_glyphs() -> usize {
    match icons::active() {
        IconAtlas::Blob(blob) => blob.glyph_count(),
        IconAtlas::Mask(set) => set.glyph_count(),
    }
}

fn release_to_fallback(
    reason: &'static str,
    bytes: usize,
    scale: i64,
    generation: u64,
) -> IconLoadInfo {
    let old = unsafe { *core::ptr::addr_of!(SHARED) };
    if old.active {
        let _ = sys::shm_unmap(old.base);
        let _ = sys::handle_close(old.handle);
    }
    // SAFETY: single-threaded user process.
    unsafe {
        *core::ptr::addr_of_mut!(SHARED) = NO_MAP;
    }
    icons::reset_embedded();
    IconLoadInfo {
        ok: false,
        reason,
        scale,
        bytes,
        icons: active_icons(),
        glyphs: active_glyphs(),
        pages: 0,
        handle: 0,
        source: "embedded-ff1",
        generation,
    }
}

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

/// Write one `FORGEFRAME: m4v2 ui-icons ...` line through the caller's `put`.
pub fn log(info: IconLoadInfo, mut put: impl FnMut(&[u8])) {
    let mut path_buf = [0u8; 64];
    let path_len = path_for_scale(info.scale, &mut path_buf);
    put(b"FORGEFRAME: m4v2 ui-icons path=");
    put(&path_buf[..path_len]);
    put(b" scale=");
    log_i64(&mut put, info.scale);
    put(b" status=");
    put(if info.ok { b"ok" } else { b"fallback" });
    put(b" reason=");
    put(info.reason.as_bytes());
    put(b" source=");
    put(info.source.as_bytes());
    put(b" bytes=");
    log_u64(&mut put, info.bytes as u64);
    put(b" icons=");
    log_u64(&mut put, info.icons as u64);
    put(b" glyphs=");
    log_u64(&mut put, info.glyphs as u64);
    put(b" pages=");
    log_u64(&mut put, info.pages as u64);
    put(b" handle=");
    log_u64(&mut put, info.handle);
    put(b"\r\n");
}

fn log_u64(put: &mut impl FnMut(&[u8]), mut value: u64) {
    if value == 0 {
        put(b"0");
        return;
    }
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    while value != 0 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    while count != 0 {
        count -= 1;
        put(&digits[count..count + 1]);
    }
}

fn log_i64(put: &mut impl FnMut(&[u8]), value: i64) {
    if value < 0 {
        put(b"-");
        log_u64(put, value.unsigned_abs());
    } else {
        log_u64(put, value as u64);
    }
}
