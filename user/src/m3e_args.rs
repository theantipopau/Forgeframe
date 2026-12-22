//! Forgeframe M3E disk program: print arguments and exit with a chosen status.
//!
//! Syntax: args [exit=<decimal>] [yield=<decimal>] [crash]
//! Prints one `FORGEFRAME: m3e user args ...` line with every argument. The
//! argument page is read-only below the user stack; see user/src/args.rs.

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

const OUT_CAP: usize = 512;
static mut OUT_BUF: [u8; OUT_CAP] = [0; OUT_CAP];
static mut OUT_LEN: usize = 0;

fn raw_write(bytes: &[u8]) {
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

fn flush_line() {
    let len = unsafe { OUT_LEN };
    if len == 0 {
        return;
    }
    let buf = unsafe { &*core::ptr::addr_of!(OUT_BUF) };
    raw_write(&buf[..len]);
    unsafe {
        OUT_LEN = 0;
    }
}

/// Line-buffered output: a complete line is sent in one console write so
/// concurrent programs and kernel logs cannot split it between put calls.
fn put(bytes: &[u8]) {
    for &byte in bytes {
        if unsafe { OUT_LEN } >= OUT_CAP {
            flush_line();
        }
        unsafe {
            let buf = &mut *core::ptr::addr_of_mut!(OUT_BUF);
            let len = OUT_LEN;
            buf[len] = byte;
            OUT_LEN = len + 1;
        }
        if byte == b'\n' {
            flush_line();
        }
    }
}

fn put_byte(byte: u8) {
    put(&[byte]);
}

fn put_u64(mut value: u64) {
    if value == 0 {
        put_byte(b'0');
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
        put_byte(digits[count]);
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put_byte(b'-');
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
    // argc in RDI/RSI when this ELF is spawned through SYS_SPAWN.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(reason) => {
            put(b"FORGEFRAME: m3e user args invalid-reason=");
            put(reason.as_bytes());
            put(b"\r\n");
            sys::exit(90);
        }
    };
    put(b"FORGEFRAME: m3e user args argc=");
    put_u64(parsed.len() as u64);
    put(b" argv=");
    let mut index = 0usize;
    while index < parsed.len() {
        if index != 0 {
            put_byte(b' ');
        }
        if let Some(argument) = parsed.get(index) {
            put(argument);
        }
        index += 1;
    }
    put(b"\r\n");

    let mut exit_status = 0u64;
    let mut yield_count = 0u64;
    let mut crash = false;
    let mut index = 1usize;
    while index < parsed.len() {
        let Some(argument) = parsed.get(index) else {
            break;
        };
        if argument.starts_with(b"exit=") {
            match parse_decimal(&argument[5..]) {
                Some(value) => exit_status = value,
                None => {
                    put(b"FORGEFRAME: m3e user args error=bad-exit\r\n");
                    sys::exit(91);
                }
            }
        } else if argument.starts_with(b"yield=") {
            match parse_decimal(&argument[6..]) {
                Some(value) => yield_count = value,
                None => {
                    put(b"FORGEFRAME: m3e user args error=bad-yield\r\n");
                    sys::exit(92);
                }
            }
        } else if argument == b"crash" {
            crash = true;
        }
        index += 1;
    }
    if crash {
        // Gate fault injection: a real ring-3 divide error. Only this child
        // is killed; the parent shell or driver survives and reaps it.
        // SAFETY: deliberately faults this process only.
        unsafe {
            core::arch::asm!(
                "xor ecx, ecx",
                "xor eax, eax",
                "div ecx",
                options(nomem, nostack)
            );
        }
        loop {
            core::hint::spin_loop();
        }
    }
    let mut yielded = 0u64;
    while yielded < yield_count {
        let result = sys::yield_now();
        if result < 0 {
            put(b"FORGEFRAME: m3e user args yield-error=");
            put_i64(result);
            put(b"\r\n");
            sys::exit(93);
        }
        yielded += 1;
    }
    sys::exit(exit_status);
}
