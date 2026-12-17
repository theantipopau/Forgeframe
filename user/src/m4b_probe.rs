//! Forgeframe M4B buffer-limit, mapping-window and input-isolation probe.
//!
//! Runs as an ordinary client next to the compositor and demo windows. Checks
//! that a 1920x1080 32-bit buffer fits in one shared-memory object, that two
//! such mappings use the reworked 8,294,400-byte stride without overlap, that
//! over-limit requests are refused cleanly, and that a non-compositor process
//! cannot read input events.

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

/// Buffer one log line and write it with a single syscall so lines from the
/// probe and compositor processes never interleave mid-line on COM1.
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

fn put_byte(byte: u8) {
    put(&[byte]);
}

fn put_u64(mut value: u64) {
    if value == 0 {
        put_byte(b'0');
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
        put_byte(digits[count]);
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put_byte(b'-');
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
    }
}

static mut FAILURES: u64 = 0;

fn failures() -> &'static mut u64 {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(FAILURES) }
}

fn check(name: &[u8], ok: bool, value: i64) {
    put(b"FORGEFRAME: m4b probe check=");
    put(name);
    put(b" result=");
    if ok {
        put(b"PASS");
    } else {
        put(b"FAIL");
        *failures() += 1;
    }
    put(b" value=");
    put_i64(value);
    put(b"\r\n");
}

fn expect(name: &[u8], actual: i64, expected: i64) {
    check(name, actual == expected, actual);
}

unsafe fn write_u32(address: u64, value: u32) {
    // SAFETY: caller checked the mapped page range.
    unsafe {
        core::ptr::write_volatile(address as *mut u32, value);
    }
}

unsafe fn read_u32(address: u64) -> u32 {
    // SAFETY: caller checked the mapped page range.
    unsafe { core::ptr::read_volatile(address as *const u32) }
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    put(b"FORGEFRAME: m4b probe start\r\n");

    // Isolation: only the compositor may read input events.
    let mut event = sys::InputEvent::EMPTY;
    expect(b"input-read-denied", sys::input_read(&mut event), -3);

    // A 1920x1080 32-bit buffer is 8,294,400 bytes = 2025 pages.
    expect(
        b"shm-create-unaligned-1080p",
        sys::shm_create(sys::SHM_MAX_OBJECT_BYTES + 1),
        -1,
    );
    expect(
        b"shm-create-over-limit",
        sys::shm_create(sys::SHM_MAX_OBJECT_BYTES + 4096),
        -12,
    );

    let first = sys::shm_create(sys::SHM_MAX_OBJECT_BYTES);
    check(b"shm-create-1080p", first >= 0, first);
    expect(b"shm-size-1080p", sys::shm_size(first as u64), sys::SHM_MAX_OBJECT_BYTES as i64);
    let first_map = sys::shm_map(first as u64);
    check(b"shm-map-1080p", first_map > 0, first_map);

    let second = sys::shm_create(sys::SHM_MAX_OBJECT_BYTES);
    check(b"shm-create-1080p-second", second >= 0, second);
    let second_map = sys::shm_map(second as u64);
    check(b"shm-map-1080p-second", second_map > 0, second_map);

    if first_map > 0 && second_map > 0 {
        let base1 = first_map as u64;
        let base2 = second_map as u64;
        check(
            b"shm-map-stride",
            base2 == base1 + sys::SHM_MAX_OBJECT_BYTES,
            (base2 as i64) - (base1 as i64),
        );
        let last = sys::SHM_MAX_OBJECT_BYTES - 4;
        // SAFETY: both mappings cover 8,294,400 bytes at their returned bases.
        unsafe {
            write_u32(base1, 0xAAAA_0001);
            write_u32(base1 + last, 0xAAAA_0FFE);
            write_u32(base2, 0xBBBB_0002);
            write_u32(base2 + last, 0xBBBB_0FFD);
        }
        let ok = unsafe {
            read_u32(base1) == 0xAAAA_0001
                && read_u32(base1 + last) == 0xAAAA_0FFE
                && read_u32(base2) == 0xBBBB_0002
                && read_u32(base2 + last) == 0xBBBB_0FFD
                && read_u32(base1 + last) != read_u32(base2)
        };
        check(b"shm-map-edges-distinct", ok, if ok { 0 } else { -1 });
    }

    // Per-process quota: two 1080p objects use 4050 of 4096 pages. A third
    // 1080p request must return -11 with no state change; 46 more pages fill
    // the quota exactly and the next page is refused.
    let over_quota = sys::shm_create(sys::SHM_MAX_OBJECT_BYTES);
    expect(b"process-quota-denied", over_quota, -11);
    expect(
        b"process-quota-first-unchanged",
        sys::shm_size(first as u64),
        sys::SHM_MAX_OBJECT_BYTES as i64,
    );
    let fill = sys::shm_create(46 * 4096);
    check(b"process-quota-fill-to-limit", fill >= 0, fill);
    expect(b"process-quota-exact-denied", sys::shm_create(4096), -11);
    if fill >= 0 {
        expect(b"process-quota-fill-close", sys::handle_close(fill as u64), 0);
    }

    if first_map > 0 {
        expect(b"shm-unmap-1080p", sys::shm_unmap(first_map as u64), 0);
    }
    if second_map > 0 {
        expect(b"shm-unmap-1080p-second", sys::shm_unmap(second_map as u64), 0);
    }
    if first >= 0 {
        expect(b"handle-close-1080p", sys::handle_close(first as u64), 0);
    }
    if second >= 0 {
        expect(b"handle-close-1080p-second", sys::handle_close(second as u64), 0);
    }

    // System-wide limit from available RAM: keep creating maximum-size
    // objects until the kernel refuses cleanly with -11, then release them.
    let mut big_handles = [0i64; 8];
    let mut big_count = 0usize;
    while big_count < 8 {
        let handle = sys::shm_create(sys::SHM_MAX_OBJECT_BYTES);
        if handle < 0 {
            break;
        }
        big_handles[big_count] = handle;
        big_count += 1;
    }
    check(b"system-limit-created-some", big_count >= 1, big_count as i64);
    let denied = sys::shm_create(sys::SHM_MAX_OBJECT_BYTES);
    expect(b"system-limit-denied", denied, -11);
    let mut index = 0usize;
    while index < big_count {
        let _ = sys::handle_close(big_handles[index] as u64);
        index += 1;
    }

    // The freed system pages can be reused immediately.
    let again = sys::shm_create(sys::SHM_MAX_OBJECT_BYTES);
    check(b"system-limit-reuse", again >= 0, again);
    if again >= 0 {
        let _ = sys::handle_close(again as u64);
    }

    let failed = *failures();
    put(b"FORGEFRAME: m4b probe ");
    if failed == 0 {
        put(b"PASS");
    } else {
        put(b"FAIL");
    }
    put(b" failures=");
    put_u64(failed);
    put(b"\r\n");
    sys::exit(if failed == 0 { 0 } else { 1 })
}
