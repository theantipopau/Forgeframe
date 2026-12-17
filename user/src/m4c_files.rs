//! Forgeframe M4C `/disk/bin/files` test app for the desktop shell gate.
//!
//! The app creates one toolkit window titled `Files`, draws a simple file list
//! and exits with status 0 when the focused `q` key is pressed (or when the
//! compositor disappears), so the gate can prove launch, taskbar activation
//! and child reaping.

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
use ui::theme;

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

const WIDTH: i64 = 400;
const HEIGHT: i64 = 260;
const WINDOW_ID: u64 = 1;
const WIN_X: i64 = 320;
const WIN_Y: i64 = 180;

static mut LOG_BUF: [u8; 256] = [0; 256];
static mut LOG_LEN: usize = 0;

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
            if byte == b'\n' {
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

fn draw_files(client: &mut WindowClient) {
    let font = font::embedded_font();
    let theme = &theme::DARK;
    let mut canvas = client.canvas();
    canvas.clear(theme.color_bg);
    font::draw_text(&mut canvas, &font, 16, 16, b"Files", 2, theme.color_text);
    canvas.fill_rect(16, 56, WIDTH - 32, 1, theme.color_border);
    let rows: [&[u8]; 5] = [b"Documents", b"Pictures", b"Music", b"Downloads", b"Notes.txt"];
    let mut i = 0usize;
    while i < rows.len() {
        let y = 72 + (i as i64) * 32;
        canvas.fill_rounded_rect(16, y, WIDTH - 32, 24, theme.radius_sm, theme.color_list_bg);
        font::draw_text(&mut canvas, &font, 28, y + 4, rows[i], 1, theme.color_text);
        i += 1;
    }
    let mut damage = DamageList::new();
    damage.add(Rect::new(0, 0, WIDTH, HEIGHT));
    let _ = client.flush(&damage);
}

#[no_mangle]
pub extern "C" fn user_main(_args_ptr: u64, _args_argc: u64) -> ! {
    let mut client = match WindowClient::create(
        WINDOW_ID,
        WIN_X,
        WIN_Y,
        WIDTH,
        HEIGHT,
        b"Files",
        false,
    ) {
        Ok(client) => client,
        Err(_) => sys::exit(2),
    };
    put(b"FORGEFRAME: m4c files ready window=1 w=400 h=260 title=Files\r\n");
    draw_files(&mut client);
    put(b"FORGEFRAME: m4c files idle action=channel-recv-block\r\n");
    loop {
        let mut message = sys::Message::EMPTY;
        let result = client.recv(&mut message);
        if result != 0 {
            sys::exit(3);
        }
        if message.kind == sys::MSG_PEER_GONE {
            sys::exit(0);
        }
        if message.kind == sys::MSG_INPUT {
            let kind = (message.arg0 & 0xffff_ffff) as u32;
            let code = (message.arg1 & 0xffff_ffff) as u32;
            if kind == sys::INPUT_KEY_DOWN && code == 0x10 {
                put(b"FORGEFRAME: m4c files exit key=q\r\n");
                sys::exit(0);
            }
        }
    }
}
