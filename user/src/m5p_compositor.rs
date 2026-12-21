//! Forgeframe M5P gate helper: minimal compositor-role responder.
//!
//! The gate driver opens a compositor channel and sends a command message
//! (kind 100, arg0 = count, arg1 = interval ticks, arg2 = first delay ticks,
//! arg3 = base tag). This helper replies count messages of kind 0x9001 with
//! arg0 = base tag + index, sleeping between replies. It exits when its
//! client disappears (MSG_PEER_GONE) or a channel error occurs.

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

const CMD_SEND: u32 = 100;
const REPLY_KIND: u32 = 0x9001;

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    let mut message = sys::Message::EMPTY;
    loop {
        let result = sys::channel_recv(&mut message);
        if result < 0 {
            sys::exit(0);
        }
        if message.kind == sys::MSG_PEER_GONE {
            sys::exit(0);
        }
        if message.kind != CMD_SEND {
            continue;
        }
        let count = message.arg0;
        let interval = message.arg1;
        let first_delay = message.arg2;
        let base = message.arg3;
        let peer = message.sender_pid;
        if first_delay != 0 {
            sys::sleep_ticks(first_delay);
        }
        let mut index = 0u64;
        while index < count {
            if index != 0 && interval != 0 {
                sys::sleep_ticks(interval);
            }
            let mut reply = sys::Message::EMPTY;
            reply.kind = REPLY_KIND;
            reply.arg0 = base.wrapping_add(index);
            let mut sent = sys::channel_send(peer, &reply);
            let mut tries = 0u64;
            while sent == -4 && tries < 2000 {
                sys::sleep_ticks(1);
                sent = sys::channel_send(peer, &reply);
                tries += 1;
            }
            if sent < 0 {
                sys::exit(0);
            }
            index += 1;
        }
    }
}
