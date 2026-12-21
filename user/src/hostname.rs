//! Forgeframe M5B-2 `/disk/bin/hostname`.
#![no_std]
#![no_main]

#[path = "args.rs"]
mod args;
#[path = "sys.rs"]
mod sys;
#[path = "net_tools.rs"]
mod net_tools;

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

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    // SAFETY: SYS_SPAWN supplies the fixed read-only argument page.
    let parsed = match unsafe { args::Args::new(args_ptr, argc_hint) } {
        Ok(parsed) => parsed,
        Err(_) => sys::exit(90),
    };
    if parsed.len() > 2 {
        net_tools::puts(b"Usage: hostname\r\n");
        sys::exit(1);
    }
    net_tools::puts(net_tools::HOSTNAME);
    net_tools::crlf();
    sys::exit(0);
}
