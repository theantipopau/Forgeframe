//! Forgeframe M4V anonymous-memory probe.
//!
//! Case 0: full contract check (zeroed pages, window placement, per-process
//! cap refusal, unmap, first-fit reuse, and exit with mappings live).
//! Case 1: system-cap holder; maps the per-process cap (1024 pages) and sleeps
//! until the gate kills it.
//! Case 2: system-cap refusal probe; expects map_anon(1) to return -11.
//! Case 3: maps 8 pages, then writes to an unmapped address and faults so the
//! gate can verify teardown frees the live mapping.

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

fn put_hex(value: u64) {
    put(b"0x");
    let mut started = false;
    let mut shift = 60i32;
    while shift >= 0 {
        let digit = ((value >> shift) & 0xf) as u8;
        if digit != 0 || started || shift == 0 {
            started = true;
            put(&[if digit < 10 { b'0' + digit } else { b'a' + digit - 10 }]);
        }
        shift -= 4;
    }
}

const WINDOW_BASE: u64 = 0x5000_0000;
const WINDOW_END: u64 = 0x5200_0000;

fn read_u64(address: u64) -> u64 {
    // SAFETY: caller only reads pages mapped by map_anon.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

fn write_u8(address: u64, value: u8) {
    // SAFETY: caller only writes pages mapped by map_anon.
    unsafe { core::ptr::write_volatile(address as *mut u8, value) }
}

fn in_window(base: i64) -> bool {
    base > 0 && (base as u64) & 0xfff == 0 && (base as u64) >= WINDOW_BASE && (base as u64) < WINDOW_END
}

fn full_check() -> ! {
    let mut info = sys::SysInfo::ZERO;
    let info_len = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    let mut ok = true;

    let zero_pages = sys::map_anon(0);
    ok &= zero_pages == -1;
    let over_cap = sys::map_anon(1025);
    ok &= over_cap == -12;

    let one = sys::map_anon(1);
    let one_ok = in_window(one);
    ok &= one_ok;
    let mut zero_ok = false;
    if one_ok {
        let base = one as u64;
        zero_ok = read_u64(base) == 0 && read_u64(base + 4088) == 0;
        write_u8(base, 0x5a);
        write_u8(base + 4095, 0xa5);
        if read_u64(base) & 0xff != 0x5a || read_u64(base + 4088) >> 56 != 0xa5 {
            zero_ok = false;
        }
    }
    ok &= zero_ok;
    let unmap_ok = one_ok && sys::unmap_anon(one as u64) == 0;
    ok &= unmap_ok;
    let double_unmap = if one_ok { sys::unmap_anon(one as u64) } else { 0 };
    ok &= double_unmap == -1;
    let unaligned = if one_ok { sys::unmap_anon(one as u64 + 1) } else { 0 };
    ok &= unaligned == -1;

    let big = sys::map_anon(1024);
    let big_ok = in_window(big);
    ok &= big_ok;
    let mut big_zero_ok = false;
    if big_ok {
        let base = big as u64;
        big_zero_ok = read_u64(base) == 0
            && read_u64(base + 4096) == 0
            && read_u64(base + 511 * 4096) == 0
            && read_u64(base + 1023 * 4096) == 0
            && read_u64(base + 1023 * 4096 + 4088) == 0;
        write_u8(base, 0x11);
        write_u8(base + 1023 * 4096, 0x22);
        if read_u64(base) & 0xff != 0x11 || read_u64(base + 1023 * 4096) & 0xff != 0x22 {
            big_zero_ok = false;
        }
    }
    ok &= big_zero_ok;
    let cap_refusal = sys::map_anon(1);
    ok &= cap_refusal == -12;
    let big_unmap = if big_ok { sys::unmap_anon(big as u64) } else { 0 };
    ok &= big_unmap == 0;

    let after = sys::map_anon(1);
    ok &= in_window(after);
    let after_unmap = if in_window(after) { sys::unmap_anon(after as u64) } else { 0 };
    ok &= after_unmap == 0;

    let first = sys::map_anon(3);
    let second = sys::map_anon(5);
    let adjacent = in_window(first) && in_window(second) && second == first + 3 * 4096;
    ok &= adjacent;
    let first_unmap = if in_window(first) { sys::unmap_anon(first as u64) } else { 0 };
    let reused = sys::map_anon(2);
    let reuse_ok = adjacent && first_unmap == 0 && reused == first;
    ok &= reuse_ok;
    let second_unmap = if in_window(second) { sys::unmap_anon(second as u64) } else { 0 };
    let reused_unmap = if in_window(reused) { sys::unmap_anon(reused as u64) } else { 0 };
    ok &= second_unmap == 0 && reused_unmap == 0;

    // Leave two mappings live and exit: the kernel gate verifies the release
    // log (48 pages) and that every frame returns to the baseline.
    let live_a = sys::map_anon(16);
    let live_b = sys::map_anon(32);
    let live_ok = in_window(live_a) && in_window(live_b) && live_a != live_b;
    if live_ok {
        write_u8(live_a as u64, 0x33);
        write_u8(live_b as u64 + 31 * 4096, 0x44);
    }
    ok &= live_ok;
    put(b"FORGEFRAME: m4v anon probe sysinfo-bytes=");
    put_i64(info_len);
    put(b" clock-source=");
    put_u64(info.clock_source);
    put(b" clock-hz=");
    put_u64(info.clock_hz);
    put(b" zero-pages=");
    put_i64(zero_pages);
    put(b" over-cap=");
    put_i64(over_cap);
    put(b" one-base=");
    put_hex(if one > 0 { one as u64 } else { 0 });
    put(b" zeroed=");
    put(if zero_ok { b"yes" } else { b"no" });
    put(b" unmap=");
    put(if unmap_ok { b"yes" } else { b"no" });
    put(b" double-unmap=");
    put_i64(double_unmap);
    put(b" unaligned-unmap=");
    put_i64(unaligned);
    put(b" big-base=");
    put_hex(if big > 0 { big as u64 } else { 0 });
    put(b" big-pages=1024 big-zeroed=");
    put(if big_zero_ok { b"yes" } else { b"no" });
    put(b" cap-refusal=");
    put_i64(cap_refusal);
    put(b" reuse=");
    put(if reuse_ok { b"yes" } else { b"no" });
    put(b" live-pages=48 live-bases=");
    put_u64(if live_ok { 2 } else { 0 });
    put(b" pass=");
    put(if ok && live_ok { b"yes\n" } else { b"no\n" });
    sys::exit(if ok && live_ok { 0 } else { 1 })
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    match case {
        1 => {
            let result = sys::map_anon(1024);
            put(b"FORGEFRAME: m4v anon holder base=");
            put_hex(if result > 0 { result as u64 } else { 0 });
            put(b" result=");
            put_i64(result);
            put(b" pages=1024\n");
            if result <= 0 {
                sys::exit(2)
            }
            loop {
                sys::sleep_ticks(50);
            }
        }
        2 => {
            let result = sys::map_anon(1);
            put(b"FORGEFRAME: m4v anon syscap result=");
            put_i64(result);
            put(b" pass=");
            put(if result == -11 { b"yes\n" } else { b"no\n" });
            sys::exit(if result == -11 { 0 } else { 1 })
        }
        3 => {
            let result = sys::map_anon(8);
            if result <= 0 {
                put(b"FORGEFRAME: m4v anon fault-arm failed\n");
                sys::exit(2)
            }
            write_u8(result as u64, 0x77);
            put(b"FORGEFRAME: m4v anon fault-arm base=");
            put_hex(result as u64);
            put(b" pages=8 state=live\n");
            // SAFETY: deliberate user write to an unmapped address; the kernel
            // kills this process and frees its 8 live pages at teardown.
            unsafe { core::ptr::write_volatile(0u64 as *mut u64, 1) };
            sys::exit(0)
        }
        _ => full_check(),
    }
}
