//! Forgeframe M4V-1 shared-font probe (`/disk/bin/m4v1-probe`).
//!
//! Test-only client used by the M4V1 gate. It creates one small window, gets
//! the shared UI font handle in MSG_FONT, maps it read-only through the
//! loader, draws "bin docs system" with `ui::text` (the same text the Files
//! window draws from that object), then waits for a click in its window and
//! tries to write one byte into the mapping. The kernel must kill only this
//! process with reason=user-write-denied while the compositor and every other
//! app keep working.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use ui::app::{DamageList, WindowClient};
use ui::draw::Rect;
use ui::font;
use ui::scale;
use ui::text;
use ui::ui_font_loader;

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
const WIN_H: i64 = 120;
const TITLE: &[u8] = b"Font Probe";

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

fn put_hex(value: u64) {
    put(b"0x");
    let digits = b"0123456789abcdef";
    let mut shift = 60i32;
    while shift >= 0 {
        let nibble = ((value >> (shift as u32)) & 0xf) as usize;
        put(&digits[nibble..nibble + 1]);
        shift -= 4;
    }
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
        false,
    ) {
        Ok(client) => client,
        Err(code) => {
            put(b"FORGEFRAME: m4v1 probe create-failed ret=");
            put_i64(code);
            put(b"\r\n");
            sys::exit(2);
        }
    };
    let pid = sys::getpid();
    {
        let mut canvas = client.canvas();
        canvas.clear(0x001b2430);
    }
    let mut damage = DamageList::new();
    damage.add(Rect::new(0, 0, scale::px(WIN_W), scale::px(WIN_H)));
    let _ = client.flush_merged(&damage);
    put(b"FORGEFRAME: m4v1 probe ready pid=");
    put_i64(pid);
    put(b" window=1\r\n");
    loop {
        let mut message = sys::Message::EMPTY;
        let result = client.recv(&mut message);
        if result != 0 {
            put(b"FORGEFRAME: m4v1 probe recv-error\r\n");
            sys::exit(4);
        }
        if message.kind == sys::MSG_WINDOW_CLOSE {
            let _ = client.destroy_and_release();
            sys::exit(0);
        }
        if message.kind != sys::MSG_FONT {
            continue;
        }
        let Some(info) = ui_font_loader::on_message(&message) else {
            continue;
        };
        put(b"FORGEFRAME: m4v1 probe font status=");
        put(info.status.as_bytes());
        put(b" reason=");
        put(info.reason.as_bytes());
        put(b" source=");
        put(info.source.as_bytes());
        put(b" bytes=");
        put_u64(info.bytes as u64);
        put(b" pages=");
        put_u64(info.pages as u64);
        put(b" scale=");
        put_i64(info.scale);
        put(b"\r\n");
        if info.status != "ok" {
            put(b"FORGEFRAME: m4v1 probe fallback\r\n");
            sys::exit(6);
        }
        let console = font::embedded_font();
        {
            let mut canvas = client.canvas();
            canvas.clear(0x001b2430);
            text::draw_text(
                &mut canvas,
                &console,
                scale::px(12),
                scale::px(24),
                b"bin docs system",
                1,
                0x00e6edf3,
            );
        }
        let mut damage = DamageList::new();
        damage.add(Rect::new(0, 0, scale::px(WIN_W), scale::px(WIN_H)));
        let _ = client.flush_merged(&damage);
        put(b"FORGEFRAME: m4v1 probe rendered text=\"bin docs system\" status=ok source=");
        put(info.source.as_bytes());
        put(b" scale=");
        put_i64(info.scale);
        put(b"\r\n");
        // The compositor seals the shared font before passing its handle. A
        // writable map of that sealed object must be refused with -3.
        let handle = ui_font_loader::mapping_handle();
        let writable = sys::shm_map(handle);
        put(b"FORGEFRAME: m4v1 probe writable-map handle=");
        put_u64(handle);
        put(b" ret=");
        put_i64(writable);
        put(b"\r\n");
        if writable > 0 {
            let _ = sys::shm_unmap(writable as u64);
            sys::exit(8);
        }
        // Wait for a click inside the probe window, then write to the mapping.
        loop {
            let mut message = sys::Message::EMPTY;
            let result = client.recv(&mut message);
            if result != 0 {
                put(b"FORGEFRAME: m4v1 probe recv-error\r\n");
                sys::exit(4);
            }
            if message.kind == sys::MSG_WINDOW_CLOSE {
                let _ = client.destroy_and_release();
                sys::exit(0);
            }
            if message.kind != sys::MSG_INPUT {
                continue;
            }
            let base = ui_font_loader::mapping_base();
            put(b"FORGEFRAME: m4v1 probe write-attempt pid=");
            put_i64(pid);
            put(b" addr=");
            put_hex(base);
            put(b" perm=ro\r\n");
            // SAFETY: the mapping is read-only on purpose; this store must fault
            // and kill only this process with reason=user-write-denied.
            unsafe {
                core::ptr::write_volatile(base as *mut u8, 0x5a);
            }
            put(b"FORGEFRAME: m4v1 probe write-survived pid=");
            put_i64(pid);
            put(b"\r\n");
            sys::exit(7);
        }
    }
}
