//! Startup loader for the FFFONT2 UI font.
//!
//! Tries `/disk/system/fonts/forgeframe-sans.fffont`. The file is size checked
//! before reading, then read into anonymous pages from `map_anon` (the kernel
//! image limit is 512 KiB per process, so a static 2.5 MiB buffer is not
//! possible). The blob is parsed as untrusted input. If the file is missing,
//! the mapping is unavailable, or parsing fails, text falls back to the
//! console font and a stable reason is logged.

use super::text::{self, LoadInfo};
use super::ui_font::UiFont;
use crate::sys;

pub const PATH: &[u8] = b"/disk/system/fonts/forgeframe-sans.fffont";
/// Maximum accepted font file size (the current FFFONT2 blob is 2.49 MiB).
pub const MAX_BLOB_BYTES: usize = 3 * 1024 * 1024;
pub const PAGE_BYTES: u64 = 4096;
/// Kernel VFS read limit per syscall (`MAX_IO_BYTES` in vfs.rs).
pub const READ_CHUNK: usize = 4096;

/// Load the UI font once for this process. Returns the outcome for logging.
#[inline(never)]
pub fn init() -> LoadInfo {
    if text::load_info().status != "unloaded" {
        return text::load_info();
    }

    let mut stat = sys::VfsStat::ZERO;
    if sys::stat(PATH, &mut stat) != 0 {
        return text::record_fallback("ui-font-missing", "console-font", 0);
    }
    if stat.size == 0 || stat.size > MAX_BLOB_BYTES as u64 {
        return text::record_fallback("ui-font-bad-size", "console-font", stat.size as usize);
    }
    let size = stat.size as usize;
    let fd = sys::open_flags(PATH, sys::O_READ);
    if fd < 0 {
        return text::record_fallback("ui-font-open-failed", "console-font", size);
    }

    let pages = (stat.size + PAGE_BYTES - 1) / PAGE_BYTES;
    let mapped_addr = sys::map_anon(pages);
    if mapped_addr <= 0 {
        let _ = sys::close(fd as u64);
        return text::record_fallback("ui-font-map-failed", "console-font", size);
    }
    let ptr = mapped_addr as *mut u8;

    let mut total = 0usize;
    let mut failure: Option<&'static str> = None;
    while total < size {
        // Each read is capped at the kernel 4 KiB I/O limit.
        let want = (size - total).min(READ_CHUNK);
        // SAFETY: `ptr` points to `size` writable mapped bytes; the slice is
        // bounded to the remaining file size and the 4 KiB chunk limit.
        let slice = unsafe { core::slice::from_raw_parts_mut(ptr.add(total), want) };
        let n = sys::read(fd as u64, slice);
        if n < 0 {
            failure = Some("ui-font-read-failed");
            break;
        }
        if n == 0 {
            break;
        }
        total += n as usize;
    }
    let _ = sys::close(fd as u64);
    if failure.is_none() && total != size {
        failure = Some("ui-font-read-failed");
    }
    if let Some(reason) = failure {
        let _ = sys::unmap_anon(ptr as u64);
        return text::record_fallback(reason, "console-font", size);
    }

    // SAFETY: the mapped/static region is live for the process lifetime when
    // the parse succeeds. If parsing fails the mapping is released below.
    let data: &'static [u8] = unsafe { core::slice::from_raw_parts(ptr, size) };
    match UiFont::parse(data) {
        Ok(font) => text::install(font, "map-anon", true),
        Err(reason) => {
            let _ = sys::unmap_anon(ptr as u64);
            text::record_fallback(reason, "console-font", size)
        }
    }
}
