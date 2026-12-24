//! Forgeframe M4A read-only shared-memory receiver fault probe.
//!
//! Maps a shared-memory object read-only, reads it, then writes to it. The
//! kernel must kill only this process with the `user-write-denied` page fault.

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

fn put(bytes: &[u8]) {
    let mut written = 0usize;
    while written < bytes.len() {
        let result = sys::write(1, &bytes[written..]);
        if result <= 0 {
            break;
        }
        written += result as usize;
    }
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    put(b"FORGEFRAME: m4a ro-receiver start\r\n");
    let handle = sys::shm_create(4096);
    if handle != 0 {
        put(b"FORGEFRAME: m4a ro-receiver fail=create\r\n");
        sys::exit(2);
    }
    let base = sys::shm_map_read_only(handle as u64);
    if base != 0x4000_0000 {
        put(b"FORGEFRAME: m4a ro-receiver fail=map\r\n");
        sys::exit(3);
    }
    let value = unsafe { core::ptr::read_volatile(base as *const u32) };
    if value != 0 {
        put(b"FORGEFRAME: m4a ro-receiver fail=read\r\n");
        sys::exit(4);
    }
    put(b"FORGEFRAME: m4a ro-receiver mapped base=0x40000000 perm=ro\r\n");
    // This write must raise #PF with present=1 and write=1.
    unsafe {
        core::ptr::write_volatile(base as *mut u32, 0xdead_beef);
    }
    put(b"FORGEFRAME: m4a ro-receiver fail=write-returned\r\n");
    sys::exit(5)
}
