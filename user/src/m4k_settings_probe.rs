//! Forgeframe M4K settings-authorisation probe (`/disk/docs/settings-probe`).
//!
//! Test-only client used by the M4K gate. It creates one window and sends
//! repeated timed `MSG_SETTINGS_CHANGE` requests while it runs. The
//! compositor must log and refuse each request until the window is focused,
//! visible and has a fresh user input event; a click on the body grants one
//! request, a later request is refused for lack of input, and a minimise makes
//! requests fail as minimized. The probe ignores input and exits cleanly on a
//! close request or after a bounded run.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use ui::app::WindowClient;
use ui::scale;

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

const WINDOW_ID: u64 = 1;
const WIN_X: i64 = 700;
const WIN_Y: i64 = 300;
const WIN_W: i64 = 260;
const WIN_H: i64 = 160;
const TITLE: &[u8] = b"Settings Probe";
const RUN_TICKS: u64 = 900;
const GET_INTERVAL: u64 = 32;

fn put(bytes: &[u8]) {
    let mut written = 0usize;
    while written < bytes.len() {
        let result = sys::write(1, &bytes[written..]);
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

fn put_i64(value: i64) {
    if value < 0 {
        put(b"-");
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
    }
}

fn tick_now() -> u64 {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(
        &mut info,
        core::mem::size_of::<sys::SysInfo>() as u64,
    );
    if result == 0 {
        info.ticks
    } else {
        0
    }
}

fn send_request() -> i64 {
    let message = sys::Message {
        kind: sys::MSG_SETTINGS_CHANGE,
        flags: 0,
        sender_pid: 0,
        arg0: 1, // light theme
        arg1: 1, // teal accent
        arg2: sys::WALLPAPER_MODE_DEFAULT,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    sys::channel_send(0, &message)
}

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    scale::set_percent(scale::from_sysinfo());
    let mut client = match WindowClient::create(
        WINDOW_ID,
        scale::px(WIN_X),
        scale::px(WIN_Y),
        scale::px(WIN_W),
        scale::px(WIN_H),
        TITLE,
        true,
    ) {
        Ok(client) => client,
        Err(_) => {
            put(b"FORGEFRAME: m4k settings-probe create-failed\r\n");
            sys::exit(2);
        }
    };
    put(b"FORGEFRAME: m4k settings-probe ready pid=");
    put_i64(sys::getpid());
    put(b"\r\n");
    let start = tick_now();
    let mut next_get = start;
    let mut requests = 0u64;
    let mut accepted = 0u64;
    loop {
        let now = tick_now();
        if now >= start.saturating_add(RUN_TICKS) {
            break;
        }
        if now >= next_get {
            if send_request() != 0 {
                put(b"FORGEFRAME: m4k settings-probe request-failed\r\n");
            }
            requests += 1;
            next_get = now.saturating_add(GET_INTERVAL);
        }
        let woke = sys::sleep_wakeable(2);
        if woke == 1 {
            let mut message = sys::Message::EMPTY;
            if client.recv(&mut message) != 0 {
                put(b"FORGEFRAME: m4k settings-probe recv-error\r\n");
                sys::exit(4);
            }
            if message.kind == sys::MSG_WINDOW_CLOSE {
                let _ = client.destroy_and_release();
                put(b"FORGEFRAME: m4k settings-probe closed\r\n");
                sys::exit(0);
            }
            if message.kind == sys::MSG_THEME {
                accepted += 1;
                put(b"FORGEFRAME: m4k settings-probe theme count=");
                put_u64(accepted);
                put(b"\r\n");
            }
        } else if woke < 0 {
            put(b"FORGEFRAME: m4k settings-probe sleep-error\r\n");
            sys::exit(4);
        }
    }
    let ret = client.destroy_and_release();
    put(b"FORGEFRAME: m4k settings-probe done requests=");
    put_u64(requests);
    put(b" accepted=");
    put_u64(accepted);
    put(b" destroy=");
    put_i64(ret);
    put(b"\r\n");
    sys::exit(0)
}
