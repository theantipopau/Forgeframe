//! Forgeframe M4C notification test client.
//!
//! Connects to the compositor channel and posts one notification for the M4C
//! shell (`MSG_TEST_NOTIFY`). Retries while the shell is not ready, logs one
//! result line and exits with status 0.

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

const TITLE: &[u8] = b"Test Client";
const BODY: &[u8] = b"From test client";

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

fn pack_title() -> [u64; 2] {
    let mut bytes = [0u8; 16];
    let mut i = 0usize;
    while i < TITLE.len() && i < 16 {
        bytes[i] = TITLE[i];
        i += 1;
    }
    pack_words(&bytes)
}

fn pack_body() -> [u64; 2] {
    let mut bytes = [0u8; 16];
    let mut i = 0usize;
    while i < BODY.len() && i < 16 {
        bytes[i] = BODY[i];
        i += 1;
    }
    pack_words(&bytes)
}

fn pack_words(bytes: &[u8; 16]) -> [u64; 2] {
    let mut words = [0u64; 2];
    let mut w = 0usize;
    while w < 2 {
        let base = w * 8;
        words[w] = (bytes[base] as u64)
            | ((bytes[base + 1] as u64) << 8)
            | ((bytes[base + 2] as u64) << 16)
            | ((bytes[base + 3] as u64) << 24)
            | ((bytes[base + 4] as u64) << 32)
            | ((bytes[base + 5] as u64) << 40)
            | ((bytes[base + 6] as u64) << 48)
            | ((bytes[base + 7] as u64) << 56);
        w += 1;
    }
    words
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    if sys::channel_open() != 0 {
        put(b"FORGEFRAME: m4c test-client error=channel-open\r\n");
        sys::exit(2);
    }
    let title = pack_title();
    let body = pack_body();
    let lengths = (TITLE.len() as u64) | ((BODY.len() as u64) << 8);
    loop {
        let message = sys::Message {
            kind: sys::MSG_TEST_NOTIFY,
            flags: 0,
            sender_pid: 0,
            arg0: lengths,
            arg1: title[0],
            arg2: title[1],
            arg3: body[0],
            arg4: body[1],
            handle: 0,
        };
        if sys::channel_send(0, &message) != 0 {
            sys::sleep_ticks(10);
            continue;
        }
        let mut reply = sys::Message::EMPTY;
        let result = sys::channel_recv(&mut reply);
        if result != 0 {
            sys::sleep_ticks(10);
            continue;
        }
        if reply.kind == sys::MSG_PEER_GONE {
            sys::exit(4);
        }
        if reply.kind == sys::MSG_ACK {
            let code = reply.arg1 as i64;
            if code == 0 {
                put(b"FORGEFRAME: m4c test-client posted title=Test Client body=From test client result=ok\r\n");
                sys::exit(0);
            }
        }
        sys::sleep_ticks(10);
    }
}
