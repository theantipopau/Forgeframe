//! Forgeframe M3E disk program: read a file named in argv[1].
//!
//! Syntax: readfile <path>
//! Exit status: 0 read ok, 2 missing argument, 3 open error, 4 read error,
//! 90 invalid argument page.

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

static mut BUFFER: [u8; 4096] = [0u8; 4096];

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

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    // SAFETY: the kernel supplies the fixed read-only argument page and its
    // argc in RDI/RSI when this ELF is spawned through SYS_SPAWN.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(reason) => {
            put(b"FORGEFRAME: m3e user readfile invalid-reason=");
            put(reason.as_bytes());
            put(b"\r\n");
            sys::exit(90);
        }
    };
    if parsed.len() < 2 {
        put(b"FORGEFRAME: m3e user readfile error=missing-arg\r\n");
        sys::exit(2);
    }
    let path = match parsed.get(1) {
        Some(path) => path,
        None => sys::exit(2),
    };
    let fd = sys::open(path);
    if fd < 0 {
        put(b"FORGEFRAME: m3e user readfile path=");
        put(path);
        put(b" open-code=");
        put_i64(fd);
        put(b" exit=3\r\n");
        sys::exit(3);
    }
    let buffer = unsafe { &mut *core::ptr::addr_of_mut!(BUFFER) };
    let mut total = 0usize;
    loop {
        if total >= buffer.len() {
            break;
        }
        let result = sys::read(fd as u64, &mut buffer[total..]);
        if result < 0 {
            put(b"FORGEFRAME: m3e user readfile path=");
            put(path);
            put(b" read-code=");
            put_i64(result);
            put(b" exit=4\r\n");
            let _ = sys::close(fd as u64);
            sys::exit(4);
        }
        if result == 0 {
            break;
        }
        total += result as usize;
    }
    let _ = sys::close(fd as u64);
    put(b"FORGEFRAME: m3e user readfile path=");
    put(path);
    put(b" bytes=");
    put_u64(total as u64);
    put(b" data=");
    put(&buffer[..total]);
    put(b"\r\n");
    sys::exit(0);
}
