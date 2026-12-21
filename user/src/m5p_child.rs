//! Forgeframe M5P gate helper: /disk/bin/child with small test modes.
//!
//! argv: child writer <delay_ticks> <total_bytes>  -> sleep, write pattern to fd 1
//!       child waiter                               -> block in wait_event on fd 0 forever
//!       child pong <count>                         -> echo count bytes fd 0 to fd 1
//!       child nochannel                            -> prove wait_event(msg) returns -3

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

fn put_i64(value: i64) {
    if value < 0 {
        put(b"-");
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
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

fn parse_decimal(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for byte in bytes {
        if *byte < b'0' || *byte > b'9' {
            return None;
        }
        value = value
            .checked_mul(10)?
            .checked_add((*byte - b'0') as u64)?;
    }
    Some(value)
}

fn pattern(index: usize) -> u8 {
    ((index * 31 + 17) & 0xff) as u8
}

fn writer(delay: u64, total: u64) -> ! {
    sys::sleep_ticks(delay);
    let mut buffer = [0u8; 1024];
    let mut sent = 0usize;
    let total = total as usize;
    while sent < total {
        let want = 1024.min(total - sent);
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
            if result <= 0 || result as usize > want - offset {
                sys::exit(78);
            }
            offset += result as usize;
        }
        sent += want;
    }
    sys::exit(0);
}

fn waiter() -> ! {
    let fds = [0i64];
    let result = sys::wait_event(None, &fds, u64::MAX);
    // A waiter is killed while blocked; any return is unexpected.
    put(b"FORGEFRAME: m5p child waiter-returned ret=");
    put_i64(result);
    put(b"\r\n");
    sys::exit(2);
}

fn pong(count: u64) -> ! {
    let mut index = 0u64;
    while index < count {
        let mut byte = [0u8; 1];
        let mut got = 0usize;
        while got == 0 {
            let read = sys::read(0, &mut byte[..1]);
            if read == 0 {
                sys::exit(4);
            }
            if read < 0 {
                sys::exit(5);
            }
            got = read as usize;
        }
        let mut written = 0usize;
        while written == 0 {
            let result = sys::write(1, &byte[..1]);
            if result <= 0 {
                sys::exit(6);
            }
            written = result as usize;
        }
        index += 1;
    }
    sys::exit(0);
}

fn nochannel() -> ! {
    let mut message = sys::Message::EMPTY;
    let result = sys::wait_event(Some(&mut message), &[], 0);
    let ok = result == sys::E_NOT_PERMITTED;
    put(b"FORGEFRAME: m5p child nochannel ret=");
    put_i64(result);
    put(b" expected=-3 pass=");
    put(if ok { b"yes" } else { b"no" });
    put(b"\r\n");
    sys::exit(if ok { 0 } else { 1 });
}

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    // SAFETY: SYS_SPAWN_STDIO supplies the fixed read-only argument page.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(_) => sys::exit(90),
    };
    let Some(mode) = parsed.get(1) else {
        sys::exit(90);
    };
    if mode == b"writer" {
        let Some(delay) = parsed.get(2).and_then(parse_decimal) else {
            sys::exit(90);
        };
        let Some(total) = parsed.get(3).and_then(parse_decimal) else {
            sys::exit(90);
        };
        writer(delay, total);
    } else if mode == b"waiter" {
        waiter();
    } else if mode == b"pong" {
        let Some(count) = parsed.get(2).and_then(parse_decimal) else {
            sys::exit(90);
        };
        pong(count);
    } else if mode == b"nochannel" {
        nochannel();
    }
    sys::exit(90);
}
