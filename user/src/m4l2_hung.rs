//! Forgeframe M4L2 slow-client probe (`/disk/bin/hung`).
//!
//! Test-only client used by the M4L2 gate. It creates one window and then
//! sleeps without ever reading its compositor channel. The compositor must
//! keep serving other clients, report key drops for this window instead of
//! hiding them, and still destroy the window through the close timeout. The
//! probe exits after a bounded sleep so the shell can reap it. Nothing in the
//! normal desktop image embeds this binary.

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
const WIN_X: i64 = 680;
const WIN_Y: i64 = 280;
const WIN_W: i64 = 240;
const WIN_H: i64 = 140;
const TITLE: &[u8] = b"Hung Probe";
const LIFETIME_TICKS: u64 = 1200;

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
    let _client = match WindowClient::create(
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
            put(b"FORGEFRAME: m4l2 hung create-failed\r\n");
            sys::exit(2);
        }
    };
    put(b"FORGEFRAME: m4l2 hung ready window=1\r\n");
    // Do not read the channel: the client is deliberately hung.
    sys::sleep_ticks(LIFETIME_TICKS);
    put(b"FORGEFRAME: m4l2 hung timed-exit\r\n");
    sys::exit(0);
}
