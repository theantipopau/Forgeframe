//! Forgeframe M5C helper: non-shell process. Proves shutdown and killing the
//! compositor are refused with -3 for ordinary processes.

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

fn put(bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let end = (offset + 200).min(bytes.len());
        let n = sys::write(1, &bytes[offset..end]);
        if n <= 0 {
            return;
        }
        offset += n as usize;
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put(b"-");
        let mut v = value.unsigned_abs();
        let mut digits = [0u8; 20];
        let mut count = 0usize;
        if v == 0 {
            put(b"0");
            return;
        }
        while v != 0 {
            digits[count] = b'0' + (v % 10) as u8;
            v /= 10;
            count += 1;
        }
        while count != 0 {
            count -= 1;
            put(&[digits[count]]);
        }
    } else {
        let mut v = value as u64;
        let mut digits = [0u8; 20];
        let mut count = 0usize;
        if v == 0 {
            put(b"0");
            return;
        }
        while v != 0 {
            digits[count] = b'0' + (v % 10) as u8;
            v /= 10;
            count += 1;
        }
        while count != 0 {
            count -= 1;
            put(&[digits[count]]);
        }
    }
}

fn put_yes_no(value: bool) {
    put(if value { b"yes" } else { b"no" });
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    let mut entries = [sys::ProcessEntry::ZERO; 8];
    let count = sys::process_list(&mut entries);
    let mut compositor = 0u64;
    let mut self_found = false;
    if count > 0 {
        for i in 0..count as usize {
            if entries[i].name_str() == "compositor" {
                compositor = entries[i].pid;
            }
            if entries[i].pid == sys::getpid() as u64 && entries[i].name_str() == "disk-program" {
                self_found = entries[i].parent > 0;
            }
        }
    }
    let shutdown_ret = sys::shutdown(1);
    let kill_ret = if compositor != 0 {
        sys::kill(compositor)
    } else {
        0
    };
    let ok = self_found
        && shutdown_ret == sys::E_NOT_PERMITTED
        && compositor != 0
        && kill_ret == sys::E_NOT_PERMITTED;
    put(b"FORGEFRAME: m5c user child self-found=");
    put_yes_no(self_found);
    put(b" shutdown-ret=");
    put_i64(shutdown_ret);
    put(b" compositor=");
    put_i64(compositor as i64);
    put(b" kill-compositor-ret=");
    put_i64(kill_ret);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    sys::exit(if ok { 0 } else { 1 });
}
