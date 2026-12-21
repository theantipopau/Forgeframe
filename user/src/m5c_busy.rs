//! Forgeframe M5C helper: busy process for the CPU-ticks-rise process list test.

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

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    loop {
        for _ in 0..50_000 {
            core::hint::spin_loop();
        }
        let _ = sys::yield_now();
    }
}
