//! Forgeframe M5A disk probe: `/disk/bin/crashout`.
//!
//! Writes exactly 100 pattern bytes to stdout (fd 1), then faults with a
//! divide error so the kernel kills it mid-output with reason `divide-error`.
//! The parent must see the 100 bytes followed by EOF and crash status
//! 0x4000000000000007.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const TOTAL: usize = 100;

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
pub extern "C" fn user_main(_args: u64, _argc: u64) -> ! {
    let mut buffer = [0u8; TOTAL];
    let mut index = 0usize;
    while index < TOTAL {
        buffer[index] = ((index * 7 + 3) & 0xff) as u8;
        index += 1;
    }
    let mut offset = 0usize;
    while offset < TOTAL {
        let result = sys::write(1, &buffer[offset..TOTAL]);
        if result <= 0 {
            sys::exit(78);
        }
        offset += result as usize;
    }
    // SAFETY: divide by zero raises #DE, which the kernel turns into the
    // documented divide-error kill status. The instruction never returns.
    unsafe {
        core::arch::asm!(
            "xor rdx, rdx",
            "mov rax, 1",
            "xor rcx, rcx",
            "div rcx",
            options(noreturn)
        );
    }
}
