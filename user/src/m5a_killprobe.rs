//! Forgeframe M5A disk probe: `/disk/bin/killprobe <pid>`.
//!
//! Calls kill(pid) and exits 33 when the kernel refuses with -3 (the target is
//! not one of this process's direct children), 1 for any other result, and 90
//! for a bad argument page or missing decimal pid. The parent uses it to prove
//! that a child cannot kill its parent.

#![no_std]
#![no_main]

#[path = "args.rs"]
mod args;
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
    let mut offset = 0usize;
    while offset < bytes.len() {
        let end = (offset + 200).min(bytes.len());
        let result = sys::write(1, &bytes[offset..end]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
    }
}

fn put_u64(mut value: u64) {
    if value == 0 {
        put(b"0");
        return;
    }
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    while value != 0 && count < 20 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    while count != 0 {
        count -= 1;
        put(&digits[count..count + 1]);
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put(b"-");
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
    }
}

fn parse_decimal(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for byte in bytes {
        if *byte < b'0' || *byte > b'9' {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((*byte - b'0') as u64)?;
    }
    Some(value)
}

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    // SAFETY: the kernel supplies the fixed read-only argument page and its
    // argc in RDI/RSI when this ELF is spawned through SYS_SPAWN_STDIO.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(_) => sys::exit(90),
    };
    let Some(argument) = parsed.get(1) else {
        sys::exit(90);
    };
    let Some(target) = parse_decimal(argument) else {
        sys::exit(90);
    };
    let result = sys::kill(target);
    put(b"FORGEFRAME: m5a user killprobe target=");
    put_u64(target);
    put(b" ret=");
    put_i64(result);
    put(b" exit=");
    if result == sys::E_NOT_PERMITTED {
        put(b"33\r\n");
        sys::exit(33);
    }
    put(b"1\r\n");
    sys::exit(1);
}
