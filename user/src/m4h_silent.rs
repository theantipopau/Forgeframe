//! Forgeframe M4H silent close probe (`/disk/bin/silent`).
//!
//! Test-only client used by the M4H gate. It creates one window and then
//! deliberately ignores `MSG_WINDOW_CLOSE`, sleeping for 900 ticks before it
//! exits cleanly. The compositor must not block on it: after the documented
//! 500-tick close timeout it destroys the window itself and logs
//! `close-request=timeout`, while the probe process exits later with status 0.
//! Nothing in the desktop image embeds this binary; it is staged only in the
//! desktop gate disk.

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
const WIN_X: i64 = 300;
const WIN_Y: i64 = 140;
const WIN_W: i64 = 240;
const WIN_H: i64 = 140;
const TITLE: &[u8] = b"Silent Probe";
const IGNORE_TICKS: u64 = 900;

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

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    scale::set_percent(scale::from_sysinfo());
    let client = match WindowClient::create(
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
            put(b"FORGEFRAME: m4h silent create-failed\r\n");
            sys::exit(2);
        }
    };
    put(b"FORGEFRAME: m4h silent ready window=1\r\n");
    loop {
        let mut message = sys::Message::EMPTY;
        let result = client.recv(&mut message);
        if result != 0 {
            put(b"FORGEFRAME: m4h silent recv-error\r\n");
            sys::exit(4);
        }
        if message.kind == sys::MSG_WINDOW_CLOSE {
            put(b"FORGEFRAME: m4h silent ignore-close window=1\r\n");
            sys::sleep_ticks(IGNORE_TICKS);
            put(b"FORGEFRAME: m4h silent timed-exit\r\n");
            sys::exit(0);
        }
    }
}
