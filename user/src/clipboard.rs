//! M4J shared clipboard client for toolkit apps.
//!
//! The desktop clipboard lives in the compositor. An app that wants the
//! clipboard creates one 4 KiB shared buffer and passes that buffer's handle
//! with `MSG_CLIPBOARD_SET` (copy) or `MSG_CLIPBOARD_GET` (paste). The
//! compositor copies bytes through the shared buffer only, so no process reads
//! another process's private memory. The buffer handle and mapping are created
//! once per app and stay owned by that app until it exits.

#![allow(dead_code)]

use crate::sys;

/// Maximum clipboard size in bytes, matching the compositor bound.
pub const MAX: usize = sys::CLIPBOARD_MAX;

static mut HANDLE: u64 = 0;
static mut ADDR: u64 = 0;
static mut READY: bool = false;

fn ready() -> bool {
    // SAFETY: single-threaded user process; written once by `init`.
    unsafe { *core::ptr::addr_of!(READY) }
}

/// Create and map the app's clipboard shared buffer. Safe to call twice.
pub fn init() -> bool {
    if ready() {
        return true;
    }
    let handle = sys::shm_create(MAX as u64);
    if handle < 0 {
        return false;
    }
    let addr = sys::shm_map(handle as u64);
    if addr < 0 {
        let _ = sys::handle_close(handle as u64);
        return false;
    }
    // SAFETY: single-threaded user process; these values are written once.
    unsafe {
        *core::ptr::addr_of_mut!(HANDLE) = handle as u64;
        *core::ptr::addr_of_mut!(ADDR) = addr as u64;
        *core::ptr::addr_of_mut!(READY) = true;
    }
    true
}

/// Borrow the shared buffer. The caller writes at most `MAX` bytes.
pub fn buffer_mut() -> &'static mut [u8] {
    if !ready() {
        return &mut [];
    }
    // SAFETY: the kernel mapped one 4 KiB page read/write for this process and
    // the borrow is short-lived on the single-threaded user process.
    unsafe { core::slice::from_raw_parts_mut(*core::ptr::addr_of!(ADDR) as *mut u8, MAX) }
}

/// Borrow the shared buffer for reading after a clipboard reply arrived.
pub fn buffer() -> &'static [u8] {
    if !ready() {
        return &[];
    }
    // SAFETY: as `buffer_mut`; only read.
    unsafe { core::slice::from_raw_parts(*core::ptr::addr_of!(ADDR) as *const u8, MAX) }
}

/// Publish `len` bytes from the shared buffer as the desktop clipboard text.
/// Returns true when the request reached the compositor.
pub fn publish(len: usize) -> bool {
    if !ready() {
        return false;
    }
    let len = len.min(MAX);
    // SAFETY: single-threaded user process; the handle is live.
    let handle = unsafe { *core::ptr::addr_of!(HANDLE) };
    let message = sys::Message {
        kind: sys::MSG_CLIPBOARD_SET,
        flags: sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: len as u64,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle,
    };
    sys::channel_send(0, &message) == 0
}

/// Ask the compositor to copy its clipboard into the shared buffer. The reply
/// arrives as `MSG_CLIPBOARD_DATA` with arg0 = bytes and arg1 = owner pid.
pub fn request(max: usize) -> bool {
    if !ready() {
        return false;
    }
    let max = max.min(MAX);
    // SAFETY: single-threaded user process; the handle is live.
    let handle = unsafe { *core::ptr::addr_of!(HANDLE) };
    let message = sys::Message {
        kind: sys::MSG_CLIPBOARD_GET,
        flags: sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: max as u64,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle,
    };
    sys::channel_send(0, &message) == 0
}
