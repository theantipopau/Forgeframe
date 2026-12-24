//! Forgeframe Milestone 2B hello program.
//!
//! A small static ELF64 ET_EXEC linked at 0x400000. The kernel loads it from
//! the image on every boot, enters `_start` with RSP at the top of the 64 KiB
//! mapped user stack and the case argument in RDI.

#![no_std]
#![no_main]

use core::arch::global_asm;

#[path = "sys.rs"]
mod sys;

const MSG_HELLO: &[u8] = b"FORGEFRAME: m2a user hello\n";

#[used]
static mut HELLO_DATA: u64 = 0x4845_4c4c_4f21_2121;

global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    jmp hello_main
    "#
);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    sys::exit(99)
}

#[no_mangle]
pub extern "C" fn hello_main(_case: u64) -> ! {
    // Keep a real initialized data segment in this small executable.
    let data = unsafe {
        core::ptr::read_volatile(core::ptr::addr_of!(HELLO_DATA))
    };
    core::hint::black_box(data);
    let _ = sys::write(1, MSG_HELLO);
    sys::exit(0)
}
