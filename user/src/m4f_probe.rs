//! Forgeframe M4F sleep-wake probe.
//!
//! Runs next to the desktop in the M4F gate, verifies the display scale
//! published through SYSINFO, then sleeps for 100 timer ticks (1 second) and
//! logs how many ticks elapsed. The kernel gate compares the wake against the
//! deadline and the host checks that the elapsed count is on time.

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
        }
        if byte == b'\n' {
            // SAFETY: single-threaded user process.
            unsafe {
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
    if result == 0 {
        info.ticks
    } else {
        0
    }
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    let mut info = sys::SysInfo::ZERO;
    let _ = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    let scale = info.display_scale_percent as i64;
    let start = tick_now();
    let result = sys::sleep_wakeable(100);
    let end = tick_now();
    let elapsed = end.saturating_sub(start);
    // Tolerance: +2 ticks (20 ms) for completion at the next 100 Hz tick.
    let on_time = result == 0 && elapsed >= 100 && elapsed <= 102;
    put(b"FORGEFRAME: m4f probe display-scale=");
    put_u64(scale.max(0) as u64);
    put(b" sleep-requested=100 sleep-elapsed=");
    put_u64(elapsed);
    put(b" sleep-tolerance=2 sleep-result=");
    put_i64(result);
    put(b" pass=");
    put(if on_time { b"yes" } else { b"no" });
    put(b"\r\n");
    sys::exit(if on_time { 0 } else { 1 })
}
