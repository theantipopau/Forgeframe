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
    if result > 0 {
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

/// M4K sysinfo compatibility gate: buffers from the first released 104-byte
/// size up to 512 bytes return the bytes copied (min(len, struct size)) and
/// leave bytes past the copied range untouched; buffers below 104 bytes
/// return -1 and write nothing.
struct Compat {
    ret: i64,
    content_ok: bool,
    tail_ok: bool,
}

fn read_u64(bytes: &[u8; 512], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

fn check_compat(len: u64) -> Compat {
    let mut bytes = [0xA5u8; 512];
    let ret = sys::sysinfo_raw(bytes.as_mut_ptr() as *mut sys::SysInfo, len);
    if ret > 0 {
        let copied = ret as usize;
        let free = read_u64(&bytes, 0);
        let total = read_u64(&bytes, 8);
        let tick_hz = read_u64(&bytes, 48);
        let content_ok = copied <= bytes.len() && total > 0 && free <= total && tick_hz == 100;
        let tail_ok = copied <= bytes.len() && bytes[copied..].iter().all(|&b| b == 0xA5);
        Compat {
            ret,
            content_ok,
            tail_ok,
        }
    } else {
        let tail_ok = bytes.iter().all(|&b| b == 0xA5);
        Compat {
            ret,
            content_ok: true,
            tail_ok,
        }
    }
}

fn log_compat_checks() {
    let current = core::mem::size_of::<sys::SysInfo>() as i64;
    let c104 = check_compat(104);
    let c152 = check_compat(152);
    let c240 = check_compat(240);
    let ccur = check_compat(current as u64);
    let c512 = check_compat(512);
    let s8 = check_compat(8);
    let s103 = check_compat(103);
    let returns_ok = c104.ret == 104
        && c152.ret == 152
        && c240.ret == 240
        && ccur.ret == current
        && c512.ret == current
        && s8.ret == -1
        && s103.ret == -1;
    let content_ok = c104.content_ok
        && c152.content_ok
        && c240.content_ok
        && ccur.content_ok
        && c512.content_ok;
    let tail_ok = c104.tail_ok
        && c152.tail_ok
        && c240.tail_ok
        && ccur.tail_ok
        && c512.tail_ok
        && s8.tail_ok
        && s103.tail_ok;
    let pass = returns_ok && content_ok && tail_ok;
    put(b"FORGEFRAME: m4k sysinfo-compat len104=");
    put_i64(c104.ret);
    put(b" len152=");
    put_i64(c152.ret);
    put(b" len240=");
    put_i64(c240.ret);
    put(b" len_current=");
    put_i64(ccur.ret);
    put(b" len512=");
    put_i64(c512.ret);
    put(b" short8=");
    put_i64(s8.ret);
    put(b" short103=");
    put_i64(s103.ret);
    put(b" content=");
    put(if content_ok { b"yes" } else { b"no" });
    put(b" tail=");
    put(if tail_ok { b"yes" } else { b"no" });
    put(b" pass=");
    put(if pass { b"yes" } else { b"no" });
    put(b"\r\n");
}

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    log_compat_checks();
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
