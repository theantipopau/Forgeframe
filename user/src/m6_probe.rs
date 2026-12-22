//! Forgeframe M6 USB input gate probe (compositor role).
//!
//! Reads the shared input ring: collects exactly 2,000 lowercase letter
//! key-down events while counting interleaved mouse moves (logged in
//! acknowledged pairs for host flow control), then counts 'z' key-down events
//! (typematic repeat) until the host releases the key.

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

const TEXT_TARGET: usize = 2_000;
const TEXT_BATCH: usize = 2;
const CODE_Z: u32 = 0x2C;

static mut LOG_BUF: [u8; 256] = [0; 256];
static mut LOG_LEN: usize = 0;
static mut TEXT: [u8; TEXT_TARGET] = [0; TEXT_TARGET];
static mut TEXT_LEN: usize = 0;
static mut OUT_LINE: [u8; 2304] = [0; 2304];

fn put(bytes: &[u8]) {
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        // SAFETY: single-threaded user process.
        unsafe {
            let len = *core::ptr::addr_of!(LOG_LEN);
            if len < 256 {
                let buf = &mut *core::ptr::addr_of_mut!(LOG_BUF);
                buf[len] = byte;
                *core::ptr::addr_of_mut!(LOG_LEN) = len + 1;
            }
        }
        if byte == b'\n' {
            // SAFETY: single-threaded user process.
            unsafe {
                let len = *core::ptr::addr_of!(LOG_LEN);
                let buf = &*core::ptr::addr_of!(LOG_BUF);
                write_all(&buf[..len]);
                *core::ptr::addr_of_mut!(LOG_LEN) = 0;
            }
        }
        index += 1;
    }
}

fn write_all(bytes: &[u8]) {
    let mut written = 0usize;
    while written < bytes.len() {
        let count = (bytes.len() - written).min(256);
        let result = sys::write(1, &bytes[written..written + count]);
        if result <= 0 {
            break;
        }
        written += result as usize;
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

fn scancode_letter(code: u32) -> u8 {
    match code & 0x7f {
        0x1E => b'a',
        0x30 => b'b',
        0x2E => b'c',
        0x20 => b'd',
        0x12 => b'e',
        0x21 => b'f',
        0x22 => b'g',
        0x23 => b'h',
        0x17 => b'i',
        0x24 => b'j',
        0x25 => b'k',
        0x26 => b'l',
        0x32 => b'm',
        0x31 => b'n',
        0x18 => b'o',
        0x19 => b'p',
        0x10 => b'q',
        0x13 => b'r',
        0x1F => b's',
        0x14 => b't',
        0x16 => b'u',
        0x2F => b'v',
        0x11 => b'w',
        0x2D => b'x',
        0x15 => b'y',
        0x2C => b'z',
        _ => 0,
    }
}

fn read_event(event: &mut sys::InputEvent) {
    loop {
        let result = sys::input_read(event);
        if result == 0 {
            return;
        }
        if result < 0 {
            sys::exit(10)
        }
    }
}

fn run_repeat() -> ! {
    let mut event = sys::InputEvent::EMPTY;
    let mut downs = 0u64;
    loop {
        read_event(&mut event);
        if event.kind == sys::INPUT_KEY_DOWN && event.code == CODE_Z {
            downs += 1;
        } else if event.kind == sys::INPUT_KEY_UP && event.code == CODE_Z {
            break;
        }
    }
    let pass = downs >= 4;
    put(b"FORGEFRAME: m6 repeat key=z downs=");
    put_u64(downs);
    put(b" pass=");
    if pass {
        put(b"yes\n");
    } else {
        put(b"no\n");
    }
    sys::exit(if pass { 0 } else { 3 })
}

#[no_mangle]
pub extern "C" fn user_main(_argument: u64) -> ! {
    // First collect the exact 2,000-character text, then count repeat events
    // until the host releases 'z'.
    let mut event = sys::InputEvent::EMPTY;
    let mut extra_mouse = 0u64;
    while unsafe { *core::ptr::addr_of!(TEXT_LEN) } < TEXT_TARGET {
        read_event(&mut event);
        if event.kind == sys::INPUT_MOUSE_MOVE {
            if event.dx == 0 && event.dy == 0 {
                sys::exit(13);
            }
            extra_mouse += 1;
            continue;
        }
        if event.kind != sys::INPUT_KEY_DOWN {
            continue;
        }
        let letter = scancode_letter(event.code);
        if letter == 0 {
            continue;
        }
        // SAFETY: single-threaded user process.
        unsafe {
            let len = *core::ptr::addr_of!(TEXT_LEN);
            if len < TEXT_TARGET {
                let text = &mut *core::ptr::addr_of_mut!(TEXT);
                text[len] = letter;
                let next = len + 1;
                *core::ptr::addr_of_mut!(TEXT_LEN) = next;
                if next % TEXT_BATCH == 0 {
                    put(b"FORGEFRAME: m6 text progress=");
                    put_u64(next as u64);
                    put(b" status=next\n");
                }
            }
        }
    }
    emit_text_line(extra_mouse);
    run_repeat()
}

fn emit_text_line(extra_mouse: u64) {
    let len = unsafe { *core::ptr::addr_of!(TEXT_LEN) };
    let prefix = b"FORGEFRAME: m6 text-done keys=2000 extra-mouse=";
    let suffix_marker = b" text=";
    let mut out_len = 0usize;
    // SAFETY: single-threaded user process.
    unsafe {
        let out = &mut *core::ptr::addr_of_mut!(OUT_LINE);
        for &byte in prefix {
            out[out_len] = byte;
            out_len += 1;
        }
        let mut digits = [0u8; 20];
        let mut count = 0usize;
        let mut value = extra_mouse;
        if value == 0 {
            digits[0] = b'0';
            count = 1;
        } else {
            while value != 0 && count < 20 {
                digits[count] = b'0' + (value % 10) as u8;
                value /= 10;
                count += 1;
            }
        }
        while count != 0 {
            count -= 1;
            out[out_len] = digits[count];
            out_len += 1;
        }
        for &byte in suffix_marker {
            out[out_len] = byte;
            out_len += 1;
        }
        let text = &*core::ptr::addr_of!(TEXT);
        let mut index = 0usize;
        while index < len && out_len < 2300 {
            out[out_len] = text[index];
            out_len += 1;
            index += 1;
        }
        out[out_len] = b'\r';
        out_len += 1;
        out[out_len] = b'\n';
        out_len += 1;
        write_all(&out[..out_len]);
    }
}
