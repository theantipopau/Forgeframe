//! Forgeframe M5A disk probe: `/disk/bin/bigout`.
//!
//! Writes 12288 bytes of a deterministic pattern (byte i = (i * 31 + 17) &
//! 0xff) to stdout (fd 1) in 1024-byte requests, handling partial writes.
//! Exit 0 when all bytes were written, 77 when a write returns -13
//! (broken pipe: every read end closed), 78 for any other write failure.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const TOTAL: usize = 12288;
const CHUNK: usize = 1024;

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

fn pattern(index: usize) -> u8 {
    ((index * 31 + 17) & 0xff) as u8
}

#[no_mangle]
pub extern "C" fn user_main(_args: u64, _argc: u64) -> ! {
    let mut buffer = [0u8; CHUNK];
    let mut sent = 0usize;
    while sent < TOTAL {
        let want = CHUNK.min(TOTAL - sent);
        let mut index = 0usize;
        while index < want {
            buffer[index] = pattern(sent + index);
            index += 1;
        }
        let mut offset = 0usize;
        while offset < want {
            let result = sys::write(1, &buffer[offset..want]);
            if result == sys::E_BROKEN_PIPE {
                sys::exit(77);
            }
            if result <= 0 {
                sys::exit(78);
            }
            if result as usize > want - offset {
                sys::exit(78);
            }
            offset += result as usize;
        }
        sent += want;
    }
    sys::exit(0);
}
