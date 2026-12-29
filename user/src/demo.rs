//! Forgeframe M4A demo client.
//!
//! Each demo process owns a shared-memory buffer, draws a distinct animated
//! pattern into it, and asks the compositor to show it in a window. Cases:
//!   0 = client A, 8 frames then block
//!   1 = client B, 8 frames then block
//!   2 = client A, continuous animation
//!   3 = client B, continuous animation
//!   4 = client A, crash after showing the window
//!   5 = client B, crash after showing the window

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

const WIDTH: u64 = 256;
const HEIGHT: u64 = 160;
const BUFFER_BYTES: u64 = WIDTH * HEIGHT * 4;
const FRAMES: u64 = 8;
const FRAME_TICKS: u64 = 16;
const WINDOW_ID: u64 = 1;

static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

/// Buffer one log line and write it with a single syscall so lines from the
/// demo and compositor processes never interleave mid-line on COM1.
fn put(bytes: &[u8]) {
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        // SAFETY: single-threaded user process.
        unsafe {
            let len = *core::ptr::addr_of!(LOG_LEN);
            if len < 512 {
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
                let mut written = 0usize;
                while written < len {
                    let result = sys::write(1, &buf[written..len]);
                    if result <= 0 {
                        break;
                    }
                    written += result as usize;
                }
                *core::ptr::addr_of_mut!(LOG_LEN) = 0;
            }
        }
        index += 1;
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

fn rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

fn fill_pattern(buffer: u64, role_b: bool, frame: u64) {
    let odd = frame & 1 != 0;
    let (base_r, base_g, base_b) = if role_b {
        if odd {
            (0xd0u8, 0x50u8, 0xa0u8)
        } else {
            (0x7au8, 0x2fu8, 0x5au8)
        }
    } else if odd {
        (0x3fu8, 0xa0u8, 0xe0u8)
    } else {
        (0x1fu8, 0x5fu8, 0xa8u8)
    };
    let base = rgb(base_r, base_g, base_b);
    let marker = if role_b {
        rgb(0x3d, 0xd6, 0xff)
    } else {
        rgb(0xff, 0xd2, 0x3d)
    };
    let mut y = 0u64;
    while y < HEIGHT {
        let mut x = 0u64;
        while x < WIDTH {
            let value = if x >= 8 && x < 24 && y >= 8 && y < 24 {
                marker
            } else {
                base
            };
            let offset = (y * WIDTH + x) * 4;
            // SAFETY: the shared buffer is mapped for BUFFER_BYTES and the
            // offset is inside it; writes are volatile because the mapping is
            // shared with the compositor.
            unsafe {
                core::ptr::write_volatile((buffer + offset) as *mut u32, value);
            }
            x += 1;
        }
        y += 1;
    }
}

fn crash_now() -> ! {
    // Trigger a real #DE in ring 3 so the kernel records reason=divide-error.
    // SAFETY: the instruction deliberately divides by zero; the kernel catches
    // the user fault and removes only this process.
    unsafe {
        core::arch::asm!(
            "xor rdx, rdx",
            "xor rax, rax",
            "xor rcx, rcx",
            "div rcx",
            options(nostack, nomem)
        );
    }
    sys::exit(98)
}

fn log_input(role: u8, message: &sys::Message) {
    let kind = (message.arg0 & 0xffff_ffff) as u32;
    let mods = (message.arg0 >> 32) as u32;
    let code = (message.arg1 & 0xffff_ffff) as u32;
    let value = ((message.arg1 >> 32) as u32 as i32) as i64;
    let dx = ((message.arg2 & 0xffff_ffff) as u32 as i32) as i64;
    let dy = ((message.arg2 >> 32) as u32 as i32) as i64;
    put(b"FORGEFRAME: m4b client input role=");
    put(&[role]);
    put(b" kind=");
    put_u64(kind as u64);
    put(b" code=");
    put_u64(code as u64);
    put(b" mods=");
    put_u64(mods as u64);
    put(b" value=");
    put_i64(value);
    put(b" dx=");
    put_i64(dx);
    put(b" dy=");
    put_i64(dy);
    put(b"\r\n");
}

fn send_update(role_b: bool, frame: u64) -> bool {
    let message = sys::Message {
        kind: sys::MSG_BUFFER_UPDATE,
        flags: 0,
        sender_pid: 0,
        arg0: WINDOW_ID,
        arg1: 0,
        arg2: 0,
        arg3: WIDTH,
        arg4: HEIGHT,
        handle: 0,
    };
    let sent = sys::channel_send(0, &message);
    if sent != 0 {
        put(b"FORGEFRAME: m4a demo update-send-failed role=");
        put(if role_b { b"B" } else { b"A" });
        put(b" frame=");
        put_u64(frame);
        put(b" ret=");
        put_i64(sent);
        put(b"\r\n");
        return false;
    }
    let role = if role_b { b'B' } else { b'A' };
    loop {
        let mut ack = sys::Message::EMPTY;
        let received = sys::channel_recv(&mut ack);
        if received != 0 {
            put(b"FORGEFRAME: m4a demo update-ack-failed role=");
            put(&[role]);
            put(b" frame=");
            put_u64(frame);
            put(b" ret=");
            put_i64(received);
            put(b" kind=");
            put_u64(ack.kind as u64);
            put(b" code=");
            put_i64(ack.arg1 as i64);
            put(b"\r\n");
            return false;
        }
        if ack.kind == sys::MSG_INPUT {
            log_input(role, &ack);
            continue;
        }
        if ack.kind == sys::MSG_FONT || ack.kind == sys::MSG_ICONS {
            // M4V shared resource offers are asynchronous push messages.
            continue;
        }
        if ack.kind != sys::MSG_ACK || ack.arg1 != 0 {
            put(b"FORGEFRAME: m4a demo update-ack-failed role=");
            put(&[role]);
            put(b" frame=");
            put_u64(frame);
            put(b" ret=");
            put_i64(received);
            put(b" kind=");
            put_u64(ack.kind as u64);
            put(b" code=");
            put_i64(ack.arg1 as i64);
            put(b"\r\n");
            return false;
        }
        return true;
    }
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    let role_b = case == 1 || case == 3 || case == 5 || case == 7;
    let pointer_events = case == 7;
    let continuous = case == 2 || case == 3;
    let crash_after = case == 4 || case == 5;
    let role = if role_b { b"B" } else { b"A" };
    put(b"FORGEFRAME: m4a demo start role=");
    put(role);
    put(b" case=");
    put_u64(case);
    put(b"\r\n");

    let handle = sys::shm_create(BUFFER_BYTES);
    if handle < 0 {
        put(b"FORGEFRAME: m4a demo shm-create-failed role=");
        put(role);
        put(b" ret=");
        put_i64(handle);
        put(b"\r\n");
        sys::exit(2);
    }
    let buffer = sys::shm_map(handle as u64);
    if buffer < 0 {
        put(b"FORGEFRAME: m4a demo shm-map-failed role=");
        put(role);
        put(b" ret=");
        put_i64(buffer);
        put(b"\r\n");
        sys::exit(3);
    }
    let buffer = buffer as u64;
    fill_pattern(buffer, role_b, 0);

    let opened = sys::channel_open();
    if opened != 0 {
        put(b"FORGEFRAME: m4a demo channel-open-failed role=");
        put(role);
        put(b" ret=");
        put_i64(opened);
        put(b"\r\n");
        sys::exit(4);
    }

    let (x, y) = if role_b { (560u64, 300u64) } else { (120u64, 100u64) };
    let create = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: sys::MSG_FLAG_PASS_HANDLE
            | if pointer_events {
                sys::MSG_FLAG_POINTER_EVENTS
            } else {
                0
            },
        sender_pid: 0,
        arg0: WINDOW_ID,
        arg1: x,
        arg2: y,
        arg3: WIDTH,
        arg4: HEIGHT,
        handle: handle as u64,
    };
    let sent = sys::channel_send(0, &create);
    if sent != 0 {
        put(b"FORGEFRAME: m4a demo create-send-failed role=");
        put(role);
        put(b" ret=");
        put_i64(sent);
        put(b"\r\n");
        sys::exit(5);
    }
    let mut ack = sys::Message::EMPTY;
    let received = loop {
        let result = sys::channel_recv(&mut ack);
        if result != 0
            || ack.kind == sys::MSG_ACK
            || (ack.kind != sys::MSG_FONT && ack.kind != sys::MSG_ICONS)
        {
            break result;
        }
    };
    if received != 0 || ack.kind != sys::MSG_ACK || ack.arg1 != 0 {
        put(b"FORGEFRAME: m4a demo create-ack-failed role=");
        put(role);
        put(b" ret=");
        put_i64(received);
        put(b" kind=");
        put_u64(ack.kind as u64);
        put(b" code=");
        put_i64(ack.arg1 as i64);
        put(b"\r\n");
        sys::exit(6);
    }
    put(b"FORGEFRAME: m4a demo window-created role=");
    put(role);
    put(b" x=");
    put_u64(x);
    put(b" y=");
    put_u64(y);
    put(b" w=");
    put_u64(WIDTH);
    put(b" h=");
    put_u64(HEIGHT);
    put(b"\r\n");

    let mut frame = 1u64;
    loop {
        sys::sleep_ticks(FRAME_TICKS);
        fill_pattern(buffer, role_b, frame);
        if !send_update(role_b, frame) {
            sys::exit(7);
        }
        put(b"FORGEFRAME: m4a demo frame role=");
        put(role);
        put(b" frame=");
        put_u64(frame);
        put(b"\r\n");
        if !continuous && frame + 1 >= FRAMES {
            break;
        }
        frame += 1;
    }

    if crash_after {
        sys::sleep_ticks(FRAME_TICKS);
        put(b"FORGEFRAME: m4a demo crash-now role=");
        put(role);
        put(b"\r\n");
        crash_now();
    }

    put(b"FORGEFRAME: m4a demo done role=");
    put(role);
    put(b" frames=");
    put_u64(FRAMES);
    put(b" action=block\r\n");
    loop {
        let mut message = sys::Message::EMPTY;
        let result = sys::channel_recv(&mut message);
        if result != 0 {
            put(b"FORGEFRAME: m4a demo recv-error role=");
            put(role);
            put(b" ret=");
            put_i64(result);
            put(b"\r\n");
            sys::exit(8);
        }
        if message.kind == sys::MSG_INPUT {
            log_input(role[0], &message);
        }
    }
}
