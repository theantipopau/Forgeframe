//! Forgeframe Milestone 3C virtio-blk gate user program.
//!
//! Uses the gate-only `SYS_BLOCK` sector syscall to write known patterns,
//! read them back and compare them, and to prove persistence across a QEMU
//! reboot: the first boot sees an all-zero marker sector and writes the
//! marker; the second boot must find it intact. Bad requests must return the
//! documented negative errors without faulting.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const OP_READ: u64 = 0;
const OP_WRITE: u64 = 1;
const MAGIC: &[u8] = b"FORGEFRAME-M3C-PERSIST1\n";
const MARKER_LBA: u64 = 128;
const PATTERN_A_LBA: u64 = 16;
const PATTERN_B_LBA: u64 = 24;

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

/// Zero-initialised static storage with slack so the program can hand the
/// kernel a guaranteed 512-byte-aligned pointer without relying on linker
/// placement.
static mut RAW: [u8; 4608] = [0; 4608];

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

fn aligned_pointer() -> u64 {
    // SAFETY: RAW is a live static buffer; we take its address without
    // forming a reference, then align up leaving room for 4096 bytes.
    let base = core::ptr::addr_of_mut!(RAW) as u64;
    (base + 511) & !511
}

#[allow(clippy::mut_from_ref)]
fn buffer() -> &'static mut [u8] {
    let pointer = aligned_pointer() as *mut u8;
    // SAFETY: RAW has 4608 bytes, so aligned_pointer() + 4096 is inside it.
    // This single-threaded program uses one slice at a time.
    unsafe { core::slice::from_raw_parts_mut(pointer, 4096) }
}

fn block(operation: u64, lba: u64, count: u64) -> i64 {
    sys::block_raw(operation, lba, count, aligned_pointer())
}

fn pattern_a(index: usize) -> u8 {
    (index as u8).wrapping_mul(3) ^ 0x5a
}

fn pattern_b(index: usize) -> u8 {
    (index as u8) ^ 0xa5
}

fn zero_buf_byte(_index: usize) -> u8 {
    0
}

fn marker_byte(index: usize) -> u8 {
    if index < MAGIC.len() {
        MAGIC[index]
    } else {
        (index as u8) ^ 0x3c
    }
}

fn fill_with(data: &mut [u8], pattern: fn(usize) -> u8) {
    let mut index = 0usize;
    while index < data.len() {
        data[index] = pattern(index);
        index += 1;
    }
}

/// Clear through volatile writes so LLVM does not replace the loop with an
/// external `memset` call (the user programs are freestanding with no libc).
fn clear_with_volatile(data: &mut [u8]) {
    let mut index = 0usize;
    while index < data.len() {
        // SAFETY: `index` is inside the live slice; the write is intentional.
        unsafe {
            core::ptr::write_volatile(&mut data[index], 0);
        }
        index += 1;
    }
}

fn matches(data: &[u8], pattern: fn(usize) -> u8) -> bool {
    let mut index = 0usize;
    while index < data.len() {
        if data[index] != pattern(index) {
            return false;
        }
        index += 1;
    }
    true
}

fn write_and_verify(
    name: &[u8],
    lba: u64,
    sectors: u64,
    pattern: fn(usize) -> u8,
) -> bool {
    let length = (sectors * 512) as usize;
    let data = buffer();
    fill_with(&mut data[..length], pattern);
    let write = block(OP_WRITE, lba, sectors);
    clear_with_volatile(&mut data[..length]);
    let read = if write == 0 {
        block(OP_READ, lba, sectors)
    } else {
        write
    };
    let verified = write == 0 && read == 0 && matches(&data[..length], pattern);
    put(b"FORGEFRAME: m3c user pattern name=");
    put(name);
    put(b" lba=");
    put_u64(lba);
    put(b" sectors=");
    put_u64(sectors);
    put(b" write-ret=");
    put_i64(write);
    put(b" read-ret=");
    put_i64(read);
    put(b" verified=");
    put(if verified { b"yes" } else { b"no" });
    crlf();
    verified
}

fn verify_existing(
    name: &[u8],
    lba: u64,
    sectors: u64,
    pattern: fn(usize) -> u8,
) -> bool {
    let length = (sectors * 512) as usize;
    let data = buffer();
    clear_with_volatile(&mut data[..length]);
    let read = block(OP_READ, lba, sectors);
    let verified = read == 0 && matches(&data[..length], pattern);
    put(b"FORGEFRAME: m3c user pattern name=");
    put(name);
    put(b" lba=");
    put_u64(lba);
    put(b" sectors=");
    put_u64(sectors);
    put(b" read-ret=");
    put_i64(read);
    put(b" verified=");
    put(if verified { b"yes" } else { b"no" });
    crlf();
    verified
}

fn run_errors() -> bool {
    let pointer = aligned_pointer();
    let zero = sys::block_raw(OP_READ, 0, 0, pointer);
    let past_end = sys::block_raw(OP_READ, 0xffff_ffff_ffff_ff00, 1, pointer);
    let misaligned = sys::block_raw(OP_READ, 0, 1, pointer + 1);
    let bad_buffer = sys::block_raw(OP_WRITE, 0, 1, 0x0010_0000);
    let too_large = sys::block_raw(OP_READ, 0, 9, pointer);
    let pass = zero == sys::E_BLK_ZERO_LENGTH
        && past_end == sys::E_BLK_PAST_END
        && misaligned == sys::E_BLK_BAD_ALIGNMENT
        && bad_buffer == sys::E_BAD_POINTER
        && too_large == sys::E_BLK_TOO_LARGE;
    put(b"FORGEFRAME: m3c user errors past-end=");
    put_i64(past_end);
    put(b" zero-length=");
    put_i64(zero);
    put(b" misaligned=");
    put_i64(misaligned);
    put(b" bad-buffer=");
    put_i64(bad_buffer);
    put(b" too-large=");
    put_i64(too_large);
    put(b" pass=");
    put(if pass { b"yes" } else { b"no" });
    crlf();
    pass
}

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    let marker_read = block(OP_READ, MARKER_LBA, 1);
    let marker_zero = marker_read == 0 && matches(&buffer()[..512], zero_buf_byte);
    let mut ok = marker_read == 0;

    if marker_read != 0 {
        put(b"FORGEFRAME: m3c user persistence error=marker-read ret=");
        put_i64(marker_read);
        crlf();
        sys::exit(99);
    }

    if marker_zero {
        let pattern_a_ok = write_and_verify(b"pattern-a", PATTERN_A_LBA, 8, pattern_a);
        let pattern_b_ok = write_and_verify(b"pattern-b", PATTERN_B_LBA, 1, pattern_b);
        let marker_ok = write_and_verify(b"marker", MARKER_LBA, 1, marker_byte);
        ok = ok && pattern_a_ok && pattern_b_ok && marker_ok;
        put(b"FORGEFRAME: m3c user persistence state=cold persisted=");
        put(if ok { b"yes" } else { b"no" });
        put(b" marker=");
        put(if marker_ok { b"written" } else { b"failed" });
        put(b" pattern-a=");
        put(if pattern_a_ok { b"verified" } else { b"failed" });
        put(b" pattern-b=");
        put(if pattern_b_ok { b"verified" } else { b"failed" });
        crlf();
    } else {
        let marker_ok = matches(&buffer()[..512], marker_byte);
        let pattern_a_ok = verify_existing(b"pattern-a", PATTERN_A_LBA, 8, pattern_a);
        let pattern_b_ok = verify_existing(b"pattern-b", PATTERN_B_LBA, 1, pattern_b);
        ok = ok && marker_ok && pattern_a_ok && pattern_b_ok;
        put(b"FORGEFRAME: m3c user persistence state=warm persisted=");
        put(if ok { b"yes" } else { b"no" });
        put(b" marker=");
        put(if marker_ok { b"verified" } else { b"failed" });
        put(b" pattern-a=");
        put(if pattern_a_ok { b"verified" } else { b"failed" });
        put(b" pattern-b=");
        put(if pattern_b_ok { b"verified" } else { b"failed" });
        crlf();
    }

    let errors_ok = run_errors();
    if ok && errors_ok {
        sys::exit(0)
    } else {
        put(b"FORGEFRAME: m3c user result=FAIL\r\n");
        sys::exit(99)
    }
}
