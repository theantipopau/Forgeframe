//! Forgeframe AHCI gate user program.
//!
//! Uses only the normal VFS syscalls on `/disk` (no test-only block syscall):
//! the cold path creates `ahci-gate.txt`, writes 3000 deterministic bytes,
//! fsyncs, closes and reads the file back; the warm path (after a QEMU reboot
//! on the same SATA disk) opens the existing file and verifies the same bytes.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    jmp user_main
    "#
);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    sys::exit(99)
}

const PATH: &[u8] = b"/disk/ahci-gate.txt";
const HEADER: &[u8] = b"FORGEFRAME-AHCI-PERSIST1\n";
const CONTENT_BYTES: usize = 3000;

static mut EXPECTED: [u8; CONTENT_BYTES] = [0; CONTENT_BYTES];
static mut ACTUAL: [u8; CONTENT_BYTES] = [0; CONTENT_BYTES];

fn put(bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let result = sys::write(1, &bytes[offset..]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
    }
}

fn put_byte(byte: u8) {
    let one = [byte];
    put(&one);
}

fn crlf() {
    put(b"\r\n");
}

fn put_i64(mut value: i64) {
    if value < 0 {
        put_byte(b'-');
        value = -value;
    }
    if value == 0 {
        put_byte(b'0');
        return;
    }
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    while value > 0 && count < 20 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    while count != 0 {
        count -= 1;
        put_byte(digits[count]);
    }
}

fn expected_byte(index: usize) -> u8 {
    if index < HEADER.len() {
        HEADER[index]
    } else {
        (index as u8).wrapping_mul(37).wrapping_add(11) ^ 0x5a
    }
}

fn fill_expected() {
    let base = core::ptr::addr_of_mut!(EXPECTED) as *mut u8;
    let mut index = 0usize;
    while index < CONTENT_BYTES {
        // SAFETY: index is inside the live static array; volatile keeps the
        // loop from becoming an external memset call.
        unsafe {
            core::ptr::write_volatile(base.add(index), expected_byte(index));
        }
        index += 1;
    }
}

fn actual_slice() -> &'static mut [u8] {
    let base = core::ptr::addr_of_mut!(ACTUAL) as *mut u8;
    // SAFETY: single-threaded program; the static array lives for the program.
    unsafe { core::slice::from_raw_parts_mut(base, CONTENT_BYTES) }
}

fn expected_matches() -> bool {
    let base = core::ptr::addr_of!(EXPECTED) as *const u8;
    let actual = actual_slice();
    let mut index = 0usize;
    while index < CONTENT_BYTES {
        // SAFETY: index is inside both live arrays.
        let want = unsafe { core::ptr::read_volatile(base.add(index)) };
        if actual[index] != want {
            return false;
        }
        index += 1;
    }
    true
}

fn write_all(fd: u64, data: &[u8]) -> i64 {
    let mut offset = 0usize;
    while offset < data.len() {
        let take = (data.len() - offset).min(256);
        let result = sys::write(fd, &data[offset..offset + take]);
        if result <= 0 {
            return result;
        }
        offset += result as usize;
    }
    data.len() as i64
}

/// Read until EOF (or error) into ACTUAL. Returns bytes read or a negative
/// error.
fn read_all(fd: u64) -> i64 {
    let data = actual_slice();
    let mut total = 0usize;
    loop {
        if total == CONTENT_BYTES {
            // Probe for an unexpected extra byte.
            let mut extra = [0u8; 1];
            let result = sys::read(fd, &mut extra);
            if result == 0 {
                return total as i64;
            }
            return if result < 0 { result } else { -1 };
        }
        let take = (CONTENT_BYTES - total).min(256);
        let result = sys::read(fd, &mut data[total..total + take]);
        if result < 0 {
            return result;
        }
        if result == 0 {
            return total as i64;
        }
        total += result as usize;
    }
}

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    fill_expected();
    let fd = sys::open(PATH);
    if fd >= 0 {
        // Warm path: the file already exists from the previous boot.
        let read = read_all(fd as u64);
        let closed = sys::close(fd as u64);
        let ok = read == CONTENT_BYTES as i64 && closed == 0 && expected_matches();
        put(b"FORGEFRAME: ahci user state=warm persisted=");
        put(if ok { b"yes" } else { b"no" });
        put(b" read-ret=");
        put_i64(read);
        put(b" bytes=");
        put_i64(CONTENT_BYTES as i64);
        put(b" pass=");
        put(if ok { b"yes" } else { b"no" });
        crlf();
        if ok {
            sys::exit(0)
        } else {
            sys::exit(99)
        }
    }

    // Cold path: create, write, fsync, read back.
    let write_fd = sys::open_flags(PATH, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if write_fd < 0 {
        put(b"FORGEFRAME: ahci user state=cold created=no open-ret=");
        put_i64(write_fd);
        put(b" pass=no");
        crlf();
        sys::exit(99);
    }
    let expected = {
        let base = core::ptr::addr_of!(EXPECTED) as *const u8;
        // SAFETY: the static array is initialised by fill_expected and lives
        // for the program.
        unsafe { core::slice::from_raw_parts(base, CONTENT_BYTES) }
    };
    let written = write_all(write_fd as u64, expected);
    let synced = sys::fsync(write_fd as u64);
    let close_write = sys::close(write_fd as u64);
    let read_fd = sys::open(PATH);
    let read = if read_fd >= 0 {
        let count = read_all(read_fd as u64);
        let _ = sys::close(read_fd as u64);
        count
    } else {
        read_fd
    };
    let created = written == CONTENT_BYTES as i64 && synced == 0 && close_write == 0;
    let ok = created && read == CONTENT_BYTES as i64 && expected_matches();
    put(b"FORGEFRAME: ahci user state=cold created=");
    put(if created { b"yes" } else { b"no" });
    put(b" write-ret=");
    put_i64(written);
    put(b" fsync-ret=");
    put_i64(synced);
    put(b" read-ret=");
    put_i64(read);
    put(b" readback=");
    put(if ok { b"yes" } else { b"no" });
    put(b" bytes=");
    put_i64(CONTENT_BYTES as i64);
    put(b" pass=");
    put(if ok { b"yes" } else { b"no" });
    crlf();
    if ok {
        sys::exit(0)
    } else {
        sys::exit(99)
    }
}
