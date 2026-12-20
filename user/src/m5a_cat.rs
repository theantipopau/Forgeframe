//! Forgeframe M5A disk probe: `/disk/bin/cat`.
//!
//! Reads stdin (fd 0) until EOF and echoes every byte to stdout (fd 1) in
//! bounded chunks. Prints nothing on stdout itself so the echo can be compared
//! byte for byte. Exit 0 on EOF, 2 on a read error, 3 on a write error.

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
pub extern "C" fn user_main(_args: u64, _argc: u64) -> ! {
    let mut buffer = [0u8; 512];
    loop {
        let count = sys::read(0, &mut buffer);
        if count < 0 {
            sys::exit(2);
        }
        if count == 0 {
            sys::exit(0);
        }
        let mut offset = 0usize;
        let total = count as usize;
        while offset < total {
            let end = (offset + 200).min(total);
            let written = sys::write(1, &buffer[offset..end]);
            if written <= 0 {
                sys::exit(3);
            }
            offset += written as usize;
        }
    }
}
