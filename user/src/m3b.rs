//! Forgeframe Milestone 3B/3D/3E console shell.
//!
//! The kernel passes raw bytes through `read(0)`; this binary does all line
//! editing (echo, backspace, Enter, Ctrl+C, 64-byte maximum line) and hands
//! complete lines to the shared `shell_core` command engine. Built-in commands
//! win; any other name is looked up only at `/disk/bin/<name>` and run through
//! SYS_SPAWN, then waited for and its exit status or kill reason printed. No
//! PATH search, cwd search, pipes or redirection.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "shell_core.rs"]
mod shell_core;

use core::arch::global_asm;
use shell_core::{Outcome, MAX_LINE, PROMPT};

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
    // The supervisor records an abnormal exit and restarts the shell.
    sys::exit(99)
}

struct Editor {
    buffer: core::mem::MaybeUninit<[u8; MAX_LINE]>,
    length: usize,
    too_long: bool,
    reported: bool,
}

impl Editor {
    fn new() -> Self {
        Self {
            buffer: core::mem::MaybeUninit::uninit(),
            length: 0,
            too_long: false,
            reported: false,
        }
    }

    fn reset(&mut self) {
        self.length = 0;
        self.too_long = false;
        self.reported = false;
    }

    fn write(&mut self, index: usize, byte: u8) {
        // SAFETY: `index` is below MAX_LINE and the inline buffer is live.
        unsafe {
            core::ptr::write_volatile(
                (self.buffer.as_mut_ptr() as *mut u8).add(index),
                byte,
            );
        }
    }
}

struct ConsoleOut;

impl shell_core::Out for ConsoleOut {
    fn write(&mut self, bytes: &[u8]) {
        let mut offset = 0usize;
        while offset < bytes.len() {
            let result = sys::write(1, &bytes[offset..]);
            if result <= 0 {
                return;
            }
            offset += result as usize;
        }
    }
}

static mut CONSOLE_OUT: ConsoleOut = ConsoleOut;

fn put(bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let result = sys::write(1, &bytes[offset..]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
    }
}

fn put_byte(byte: u8) {
    let one = [byte];
    put(&one);
}

fn crlf() {
    put(b"\r\n");
}

fn line_slice(editor: &Editor, length: usize) -> &[u8] {
    // SAFETY: the editor buffer is live and `length` bytes were stored in it.
    unsafe { core::slice::from_raw_parts(editor.buffer.as_ptr() as *const u8, length) }
}

fn read_raw_byte() -> Option<u8> {
    let mut one = [0u8; 1];
    loop {
        let result = sys::read(0, &mut one);
        if result > 0 {
            return Some(one[0]);
        }
        if result == 0 {
            return None;
        }
    }
}

/// Line editing happens only here. Enter returns the completed length, Ctrl+C
/// cancels, and an overlong line prints a clear error once and is refused.
fn edit_line(editor: &mut Editor) -> Option<usize> {
    loop {
        let Some(byte) = read_raw_byte() else {
            return None;
        };
        if byte == b'\r' || byte == b'\n' {
            crlf();
            if editor.too_long {
                editor.reset();
                return None;
            }
            return Some(editor.length);
        }
        if byte == 0x03 {
            put(b"^C");
            crlf();
            editor.reset();
            return None;
        }
        if byte == 0x08 || byte == 0x7F {
            if editor.length != 0 {
                editor.length -= 1;
                put(b"\x08 \x08");
            }
            continue;
        }
        if byte == b'\t' {
            continue;
        }
        if byte >= 0x20 && byte <= 0x7E {
            if !editor.too_long && editor.length < MAX_LINE {
                editor.write(editor.length, byte);
                editor.length += 1;
                put_byte(byte);
            } else {
                editor.too_long = true;
                if !editor.reported {
                    editor.reported = true;
                    put(b"\r\nerror: line too long (max 64) - line refused\r\n");
                }
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    let mut editor = Editor::new();
    // SAFETY: single-threaded shell owns the static output sink.
    let out: &'static mut ConsoleOut = unsafe { &mut *core::ptr::addr_of_mut!(CONSOLE_OUT) };
    loop {
        put(PROMPT);
        if let Some(length) = edit_line(&mut editor) {
            if length != 0 {
                let line = line_slice(&editor, length);
                if shell_core::execute(out, line, false) == Outcome::Exit {
                    sys::exit(0);
                }
            }
        }
        editor.reset();
    }
}
