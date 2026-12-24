//! Forgeframe M4V frame-pacing probe.
//!
//! Runs 120 frames at 16.667 ms intervals using SYS_CLOCK_NS and the
//! nanosecond sleep deadline (SYS_SLEEP bit 62), then reports the mean and
//! maximum frame-interval error and the clock source seen through SYSINFO.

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

static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

fn put(bytes: &[u8]) {
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        // SAFETY: single-threaded user process.
        unsafe {
            let len = *core::ptr::addr_of!(LOG_LEN);
            if len < 512 {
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
                    let end = (written + 256).min(len);
                    let result = sys::write(1, &buf[written..end]);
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

const FRAMES: u64 = 120;
const INTERVAL_NS: u64 = 16_666_667;

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    let mut info = sys::SysInfo::ZERO;
    let info_len = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    let start = sys::clock_ns();
    let mut previous_wake = start;
    let mut sum_error: i128 = 0;
    let mut max_abs_error: u64 = 0;
    let mut frames_done: u64 = 0;
    let mut i = 1u64;
    while i <= FRAMES {
        let deadline = start.saturating_add(i * INTERVAL_NS);
        sys::sleep_until_ns(deadline);
        let now = sys::clock_ns();
        let interval = now.saturating_sub(previous_wake);
        let error = interval as i128 - INTERVAL_NS as i128;
        sum_error += error;
        let abs = error.unsigned_abs() as u64;
        if abs > max_abs_error {
            max_abs_error = abs;
        }
        previous_wake = now;
        frames_done += 1;
        i += 1;
    }
    let final_drift = previous_wake as i128 - (start + FRAMES * INTERVAL_NS) as i128;
    let mean_error = sum_error / FRAMES as i128;
    // wait_event ABI check: syscall 37 ignores r9, and new syscall 46 takes an
    // absolute nanosecond deadline in r8 without reading r9.
    let wait_poll = sys::wait_event_raw(0, 0, 0, 0, 0);
    let wait_r9 = unsafe { sys::syscall6(sys::SYS_WAIT_EVENT, 0, 0, 0, 0, 0, 0xdead_beef) } as i64;
    let wait_ns_deadline = sys::clock_ns().saturating_add(20_000_000);
    let wait_ns_start = sys::clock_ns();
    let wait_ns_ret = sys::wait_event_ns_raw(0, 0, 0, 0, wait_ns_deadline);
    let wait_ns_end = sys::clock_ns();
    let wait_ns_elapsed = wait_ns_end.saturating_sub(wait_ns_start);
    let wait_ok = wait_poll == 0
        && wait_r9 == 0
        && wait_ns_ret == 0
        && wait_ns_elapsed >= 10_000_000
        && wait_ns_elapsed <= 80_000_000;
    let pass = frames_done == FRAMES
        && info_len > 0
        && (info.clock_source == sys::CLOCK_SOURCE_TSC || info.clock_source == sys::CLOCK_SOURCE_TICKS)
        && max_abs_error <= 10_000_000
        && wait_ok;
    put(b"FORGEFRAME: m4v pace frames=");
    put_u64(frames_done);
    put(b" interval-ns=");
    put_u64(INTERVAL_NS);
    put(b" mean-err-ns=");
    put_i64(mean_error as i64);
    put(b" max-err-ns=");
    put_u64(max_abs_error);
    put(b" final-drift-ns=");
    put_i64(final_drift as i64);
    put(b" clock-source=");
    put_u64(info.clock_source);
    put(b" clock-hz=");
    put_u64(info.clock_hz);
    put(b" sysinfo-bytes=");
    put_u64(info_len.max(0) as u64);
    put(b" wait-poll=");
    put_i64(wait_poll);
    put(b" wait-r9=");
    put_i64(wait_r9);
    put(b" wait-ns-ret=");
    put_i64(wait_ns_ret);
    put(b" wait-ns-elapsed=");
    put_u64(wait_ns_elapsed);
    put(b" pass=");
    put(if pass { b"yes\n" } else { b"no\n" });
    sys::exit(if pass { 0 } else { 1 })
}
