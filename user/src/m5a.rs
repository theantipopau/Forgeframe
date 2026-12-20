//! Forgeframe M5A gate driver: FAT32 unlink benchmark plus pipe, stdio and kill
//! waves. Cases are selected in RDI by the embedded spawn in the kernel gate:
//!   1 FAT32 unlink benchmark: delete 200 small files under /disk/bench
//!   2 pipes/stdio/kill driver wave: >10 KiB output, echo to EOF, EOF, reader
//!     block, broken pipe (fast and blocked writer), crash mid-output, kill
//!     child, kill non-child, per-process pipe cap, fd-table full
//!   3 helper: hold four pipes open and block reading on the first
//!   4 helper: exit with pipes still open while an orphan /disk/bin/cat holds
//!     inherited ends (kernel proves EOF and zero pipe leaks)
//!   5 helper: system pipe table full -> pipe() returns -11

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const CASE_FAT_BENCH: u64 = 1;
const CASE_DRIVER: u64 = 2;
const CASE_HOLD: u64 = 3;
const CASE_EXIT_OPEN: u64 = 4;
const CASE_PIPE_FULL: u64 = 5;

const PATH_CAT: &[u8] = b"/disk/bin/cat";
const PATH_BIGOUT: &[u8] = b"/disk/bin/bigout";
const PATH_CRASHOUT: &[u8] = b"/disk/bin/crashout";
const PATH_KILLPROBE: &[u8] = b"/disk/bin/killprobe";
const ARG_CAT: &[u8] = b"/disk/bin/cat\0";
const ARG_BIGOUT: &[u8] = b"/disk/bin/bigout\0";
const ARG_KILLPROBE: &[u8] = b"/disk/bin/killprobe\0";
const CRASH_STATUS_BASE: u64 = 0x4000_0000_0000_0000;
const KILLED_BY_PARENT_STATUS: u64 = CRASH_STATUS_BASE | 13;
const DIVIDE_ERROR_STATUS: u64 = CRASH_STATUS_BASE | 7;

const BIGOUT_BYTES: usize = 12288;
const ECHO_BYTES: usize = 5000;
const CRASHOUT_BYTES: usize = 100;
const IO_BUF_BYTES: usize = 16384;

static mut IO_BUF: [u8; IO_BUF_BYTES] = [0; IO_BUF_BYTES];
static mut PAYLOAD: [u8; 8192] = [0; 8192];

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
        let result = sys::write(1, &bytes[offset..end]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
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

fn put_hex16(value: u64) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    put(b"0x");
    let mut nibble = 16i32;
    while nibble > 0 {
        nibble -= 1;
        put_byte(HEX[((value >> (nibble * 4)) & 0xf) as usize]);
    }
}

fn put_status(result: Result<u64, i64>) {
    match result {
        Ok(value) => {
            if value >= CRASH_STATUS_BASE {
                put_hex16(value);
            } else {
                put_u64(value);
            }
        }
        Err(error) => put_i64(error),
    }
}

fn put_yes_no(value: bool) {
    put(if value { b"yes" } else { b"no" });
}

fn sysinfo() -> sys::SysInfo {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    if result != 0 {
        put(b"FORGEFRAME: m5a user sysinfo-failed ret=");
        put_i64(result);
        put(b"\r\n");
    }
    info
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn wait_status(pid: u64) -> Result<u64, i64> {
    let mut status = 0u64;
    let result = sys::wait(pid, &mut status as *mut u64 as u64);
    if result < 0 {
        Err(result)
    } else {
        Ok(status)
    }
}

fn write_all(fd: u64, data: &[u8]) -> i64 {
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + 1024).min(data.len());
        let result = sys::write(fd, &data[offset..end]);
        if result <= 0 {
            return result;
        }
        if result as usize > end - offset {
            return sys::E_INVALID_ARGUMENT;
        }
        offset += result as usize;
    }
    offset as i64
}

fn read_to_eof(fd: u64, buffer: &mut [u8]) -> Result<usize, i64> {
    let mut total = 0usize;
    loop {
        if total >= buffer.len() {
            return Ok(total);
        }
        let want = (buffer.len() - total).min(4096);
        let result = sys::read(fd, &mut buffer[total..total + want]);
        if result < 0 {
            return Err(result);
        }
        if result == 0 {
            return Ok(total);
        }
        total += result as usize;
    }
}

fn format_decimal(mut value: u64, out: &mut [u8; 24]) -> usize {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if value == 0 {
        digits[0] = b'0';
        count = 1;
    } else {
        while value != 0 && count < 20 {
            digits[count] = b'0' + (value % 10) as u8;
            value /= 10;
            count += 1;
        }
    }
    let mut index = 0usize;
    while index < count {
        out[index] = digits[count - 1 - index];
        index += 1;
    }
    out[count] = 0;
    count
}

fn case_fat_bench() -> bool {
    let before = sysinfo();
    let started = before.ticks;
    let mut deleted = 0u64;
    let mut failed = 0u64;
    let mut index = 0u64;
    while index < 200 {
        let mut path = *b"/disk/bench/f000.bin";
        path[13] = b'0' + ((index / 100) % 10) as u8;
        path[14] = b'0' + ((index / 10) % 10) as u8;
        path[15] = b'0' + (index % 10) as u8;
        let result = sys::unlink(&path);
        if result == 0 {
            deleted += 1;
        } else {
            failed += 1;
            if failed <= 3 {
                put(b"FORGEFRAME: m5a user fat-bench unlink-error index=");
                put_u64(index);
                put(b" ret=");
                put_i64(result);
                put(b" path=");
                put(&path);
                put(b"\r\n");
            }
        }
        index += 1;
    }
    let after = sysinfo();
    let ended = after.ticks;
    let ticks = ended.saturating_sub(started);
    let pass = deleted == 200 && failed == 0;
    put(b"FORGEFRAME: m5a user fat-bench files=200 deleted=");
    put_u64(deleted);
    put(b" failed=");
    put_u64(failed);
    put(b" ticks=");
    put_u64(ticks);
    put(b" tick-hz=");
    put_u64(before.tick_hz);
    put(b" started=");
    put_u64(started);
    put(b" ended=");
    put_u64(ended);
    put(b" pass=");
    put_yes_no(pass);
    put(b"\r\n");
    pass
}

/// Child writes 12288 bytes: the parent reads every byte to EOF and verifies
/// the deterministic pattern while the writer blocks on the full 4 KiB pipe.
fn sub_bigout() -> bool {
    let mut fds = [0u64; 2];
    if sys::pipe(&mut fds) != 0 {
        put(b"FORGEFRAME: m5a user bigout pipe-failed pass=no\r\n");
        return false;
    }
    let argv = [ARG_BIGOUT.as_ptr() as u64];
    let stdio = [-1i64, fds[1] as i64, -1i64];
    let child = sys::spawn_stdio(PATH_BIGOUT, &argv, &stdio);
    if child < 0 {
        let _ = sys::close(fds[0]);
        let _ = sys::close(fds[1]);
        put(b"FORGEFRAME: m5a user bigout spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[1]);
    let io = unsafe { &mut *core::ptr::addr_of_mut!(IO_BUF) };
    let total = match read_to_eof(fds[0], io) {
        Ok(count) => count,
        Err(error) => {
            let _ = sys::close(fds[0]);
            let status = wait_status(child as u64);
            put(b"FORGEFRAME: m5a user bigout read-error=");
            put_i64(error);
            put(b" status=");
            put_status(status);
            put(b" pass=no\r\n");
            return false;
        }
    };
    let _ = sys::close(fds[0]);
    let status = wait_status(child as u64);
    let mut ok = status == Ok(0) && total == BIGOUT_BYTES;
    if ok {
        let mut index = 0usize;
        while index < total {
            let expected = ((index * 31 + 17) & 0xff) as u8;
            if io[index] != expected {
                ok = false;
                break;
            }
            index += 1;
        }
    }
    let hash = fnv1a(&io[..total]);
    put(b"FORGEFRAME: m5a user bigout bytes=");
    put_u64(total as u64);
    put(b" fnv=");
    put_hex16(hash);
    put(b" status=");
    put_status(status);
    put(b" match=");
    put_yes_no(ok);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// Child `/disk/bin/cat` reads stdin to EOF and echoes it; the parent closes
/// its write end and compares the full echo byte for byte.
fn sub_echo() -> bool {
    let mut in_fds = [0u64; 2];
    let mut out_fds = [0u64; 2];
    if sys::pipe(&mut in_fds) != 0 {
        put(b"FORGEFRAME: m5a user echo pipe-failed pass=no\r\n");
        return false;
    }
    if sys::pipe(&mut out_fds) != 0 {
        let _ = sys::close(in_fds[0]);
        let _ = sys::close(in_fds[1]);
        put(b"FORGEFRAME: m5a user echo pipe-failed pass=no\r\n");
        return false;
    }
    let payload = unsafe { &mut *core::ptr::addr_of_mut!(PAYLOAD) };
    let mut index = 0usize;
    while index < ECHO_BYTES {
        payload[index] = ((index * 7 + 13) & 0xff) as u8;
        index += 1;
    }
    let argv = [ARG_CAT.as_ptr() as u64];
    let stdio = [in_fds[0] as i64, out_fds[1] as i64, -1i64];
    let child = sys::spawn_stdio(PATH_CAT, &argv, &stdio);
    if child < 0 {
        let _ = sys::close(in_fds[0]);
        let _ = sys::close(in_fds[1]);
        let _ = sys::close(out_fds[0]);
        let _ = sys::close(out_fds[1]);
        put(b"FORGEFRAME: m5a user echo spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let _ = sys::close(in_fds[0]);
    let _ = sys::close(out_fds[1]);
    let written = write_all(in_fds[1], &payload[..ECHO_BYTES]);
    let _ = sys::close(in_fds[1]);
    let io = unsafe { &mut *core::ptr::addr_of_mut!(IO_BUF) };
    let total = match read_to_eof(out_fds[0], io) {
        Ok(count) => count,
        Err(error) => {
            let _ = sys::close(out_fds[0]);
            let status = wait_status(child as u64);
            put(b"FORGEFRAME: m5a user echo read-error=");
            put_i64(error);
            put(b" status=");
            put_status(status);
            put(b" pass=no\r\n");
            return false;
        }
    };
    let _ = sys::close(out_fds[0]);
    let status = wait_status(child as u64);
    let mut ok = written == ECHO_BYTES as i64 && status == Ok(0) && total == ECHO_BYTES;
    if ok {
        let mut check = 0usize;
        while check < ECHO_BYTES {
            if io[check] != payload[check] {
                ok = false;
                break;
            }
            check += 1;
        }
    }
    put(b"FORGEFRAME: m5a user echo bytes=");
    put_u64(total as u64);
    put(b" written=");
    put_i64(written);
    put(b" match=");
    put_yes_no(ok);
    put(b" status=");
    put_status(status);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// Closing the last write end before any read: the reader sees EOF (0).
fn sub_eof() -> bool {
    let mut fds = [0u64; 2];
    if sys::pipe(&mut fds) != 0 {
        put(b"FORGEFRAME: m5a user eof pipe-failed pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[1]);
    let mut buffer = [0u8; 8];
    let result = sys::read(fds[0], &mut buffer);
    let _ = sys::close(fds[0]);
    let ok = result == 0;
    put(b"FORGEFRAME: m5a user eof ret=");
    put_i64(result);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// Child `/disk/bin/cat` blocks reading an empty pipe; the parent wakes it by
/// writing to the write end, closes it, and reaps a clean exit.
fn sub_reader_block() -> bool {
    let mut fds = [0u64; 2];
    if sys::pipe(&mut fds) != 0 {
        put(b"FORGEFRAME: m5a user reader-block pipe-failed pass=no\r\n");
        return false;
    }
    let argv = [ARG_CAT.as_ptr() as u64];
    let stdio = [fds[0] as i64, -1i64, -1i64];
    let child = sys::spawn_stdio(PATH_CAT, &argv, &stdio);
    if child < 0 {
        let _ = sys::close(fds[0]);
        let _ = sys::close(fds[1]);
        put(b"FORGEFRAME: m5a user reader-block spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[0]);
    sys::sleep_ticks(5);
    let message = b"reader-wake\n";
    let written = write_all(fds[1], message);
    let _ = sys::close(fds[1]);
    let status = wait_status(child as u64);
    let ok = written == message.len() as i64 && status == Ok(0);
    put(b"FORGEFRAME: m5a user reader-block written=");
    put_i64(written);
    put(b" status=");
    put_status(status);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// Every read end is already closed: the child writer fails with -13 at once.
fn sub_broken_pipe_fast() -> bool {
    let mut fds = [0u64; 2];
    if sys::pipe(&mut fds) != 0 {
        put(b"FORGEFRAME: m5a user broken-pipe-fast pipe-failed pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[0]);
    let argv = [ARG_BIGOUT.as_ptr() as u64];
    let stdio = [-1i64, fds[1] as i64, -1i64];
    let child = sys::spawn_stdio(PATH_BIGOUT, &argv, &stdio);
    if child < 0 {
        let _ = sys::close(fds[1]);
        put(b"FORGEFRAME: m5a user broken-pipe-fast spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[1]);
    let status = wait_status(child as u64);
    let ok = status == Ok(77);
    put(b"FORGEFRAME: m5a user broken-pipe-fast child-status=");
    put_status(status);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// The writer fills the pipe and blocks; the reader then closes and the
/// blocked writer wakes with -13 (child exits 77).
fn sub_broken_pipe_blocked() -> bool {
    let mut fds = [0u64; 2];
    if sys::pipe(&mut fds) != 0 {
        put(b"FORGEFRAME: m5a user broken-pipe-blocked pipe-failed pass=no\r\n");
        return false;
    }
    let argv = [ARG_BIGOUT.as_ptr() as u64];
    let stdio = [-1i64, fds[1] as i64, -1i64];
    let child = sys::spawn_stdio(PATH_BIGOUT, &argv, &stdio);
    if child < 0 {
        let _ = sys::close(fds[0]);
        let _ = sys::close(fds[1]);
        put(b"FORGEFRAME: m5a user broken-pipe-blocked spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[1]);
    sys::sleep_ticks(10);
    let _ = sys::close(fds[0]);
    let status = wait_status(child as u64);
    let ok = status == Ok(77);
    put(b"FORGEFRAME: m5a user broken-pipe-blocked child-status=");
    put_status(status);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// The child writes 100 bytes, then faults; the parent sees the partial data,
/// then EOF, then the divide-error crash status.
fn sub_crashout() -> bool {
    let mut fds = [0u64; 2];
    if sys::pipe(&mut fds) != 0 {
        put(b"FORGEFRAME: m5a user crashout pipe-failed pass=no\r\n");
        return false;
    }
    let argv = [b"/disk/bin/crashout\0".as_ptr() as u64];
    let stdio = [-1i64, fds[1] as i64, -1i64];
    let child = sys::spawn_stdio(PATH_CRASHOUT, &argv, &stdio);
    if child < 0 {
        let _ = sys::close(fds[0]);
        let _ = sys::close(fds[1]);
        put(b"FORGEFRAME: m5a user crashout spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[1]);
    let io = unsafe { &mut *core::ptr::addr_of_mut!(IO_BUF) };
    let total = match read_to_eof(fds[0], io) {
        Ok(count) => count,
        Err(error) => {
            let _ = sys::close(fds[0]);
            let status = wait_status(child as u64);
            put(b"FORGEFRAME: m5a user crashout read-error=");
            put_i64(error);
            put(b" status=");
            put_status(status);
            put(b" pass=no\r\n");
            return false;
        }
    };
    let _ = sys::close(fds[0]);
    let status = wait_status(child as u64);
    let mut ok = total == CRASHOUT_BYTES && status == Ok(DIVIDE_ERROR_STATUS);
    if ok {
        let mut index = 0usize;
        while index < CRASHOUT_BYTES {
            if io[index] != ((index * 7 + 3) & 0xff) as u8 {
                ok = false;
                break;
            }
            index += 1;
        }
    }
    put(b"FORGEFRAME: m5a user crashout bytes=");
    put_u64(total as u64);
    put(b" status=");
    put_status(status);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// A parent kills its own blocked child: kill returns 0 and wait reports the
/// documented killed-by-parent status 0x400000000000000d.
fn sub_kill_child() -> bool {
    let mut fds = [0u64; 2];
    if sys::pipe(&mut fds) != 0 {
        put(b"FORGEFRAME: m5a user kill-child pipe-failed pass=no\r\n");
        return false;
    }
    let argv = [ARG_CAT.as_ptr() as u64];
    let stdio = [fds[0] as i64, -1i64, -1i64];
    let child = sys::spawn_stdio(PATH_CAT, &argv, &stdio);
    if child < 0 {
        let _ = sys::close(fds[0]);
        let _ = sys::close(fds[1]);
        put(b"FORGEFRAME: m5a user kill-child spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let _ = sys::close(fds[0]);
    sys::sleep_ticks(5);
    let kill_result = sys::kill(child as u64);
    let _ = sys::close(fds[1]);
    let status = wait_status(child as u64);
    let ok = kill_result == 0 && status == Ok(KILLED_BY_PARENT_STATUS);
    put(b"FORGEFRAME: m5a user kill-child ret=");
    put_i64(kill_result);
    put(b" status=");
    put_status(status);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// Killing self, a missing pid, or asking a child to kill its parent all
/// return -3 (not a direct child).
fn sub_kill_nonchild() -> bool {
    let me = sys::getpid();
    let self_result = sys::kill(me as u64);
    let far_result = sys::kill(999_999u64);
    let mut pid_text = [0u8; 24];
    format_decimal(me as u64, &mut pid_text);
    let argv = [ARG_KILLPROBE.as_ptr() as u64, pid_text.as_ptr() as u64];
    let stdio = [-1i64, -1i64, -1i64];
    let child = sys::spawn_stdio(PATH_KILLPROBE, &argv, &stdio);
    if child < 0 {
        put(b"FORGEFRAME: m5a user kill-nonchild spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    let status = wait_status(child as u64);
    let ok = self_result == sys::E_NOT_PERMITTED
        && far_result == sys::E_NOT_PERMITTED
        && status == Ok(33);
    put(b"FORGEFRAME: m5a user kill-nonchild self-ret=");
    put_i64(self_result);
    put(b" far-ret=");
    put_i64(far_result);
    put(b" probe-status=");
    put_status(status);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// A process may hold at most 4 pipes (8 ends); the fifth pipe() returns -11.
fn sub_per_process_cap() -> bool {
    let mut pairs = [[0u64; 2]; 4];
    let mut opened = 0usize;
    while opened < 4 {
        if sys::pipe(&mut pairs[opened]) != 0 {
            break;
        }
        opened += 1;
    }
    let mut extra = [0u64; 2];
    let result = if opened == 4 { sys::pipe(&mut extra) } else { 0 };
    let mut index = 0usize;
    while index < opened {
        let _ = sys::close(pairs[index][0]);
        let _ = sys::close(pairs[index][1]);
        index += 1;
    }
    let ok = opened == 4 && result == sys::E_NO_SPACE;
    put(b"FORGEFRAME: m5a user per-process-cap opened=");
    put_u64(opened as u64);
    put(b" extra-ret=");
    put_i64(result);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// With all eight descriptor slots occupied, pipe() returns -6 (no free fds).
fn sub_fd_table_full() -> bool {
    let mut open_fds = [0u64; 8];
    let mut opened = 0usize;
    while opened < 8 {
        let result = sys::open(PATH_CAT);
        if result < 3 {
            break;
        }
        open_fds[opened] = result as u64;
        opened += 1;
    }
    let mut pair = [0u64; 2];
    let result = if opened == 8 { sys::pipe(&mut pair) } else { 0 };
    let mut index = 0usize;
    while index < opened {
        let _ = sys::close(open_fds[index]);
        index += 1;
    }
    let ok = opened == 8 && result == sys::E_NO_FDS;
    put(b"FORGEFRAME: m5a user fd-table-full opened=");
    put_u64(opened as u64);
    put(b" ret=");
    put_i64(result);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

fn case_driver() -> bool {
    let mut checks = 0u64;
    let mut passed = 0u64;
    checks += 1;
    if sub_bigout() {
        passed += 1;
    }
    checks += 1;
    if sub_echo() {
        passed += 1;
    }
    checks += 1;
    if sub_eof() {
        passed += 1;
    }
    checks += 1;
    if sub_reader_block() {
        passed += 1;
    }
    checks += 1;
    if sub_broken_pipe_fast() {
        passed += 1;
    }
    checks += 1;
    if sub_broken_pipe_blocked() {
        passed += 1;
    }
    checks += 1;
    if sub_crashout() {
        passed += 1;
    }
    checks += 1;
    if sub_kill_child() {
        passed += 1;
    }
    checks += 1;
    if sub_kill_nonchild() {
        passed += 1;
    }
    checks += 1;
    if sub_per_process_cap() {
        passed += 1;
    }
    checks += 1;
    if sub_fd_table_full() {
        passed += 1;
    }
    let ok = passed == checks;
    put(b"FORGEFRAME: m5a user driver checks=");
    put_u64(checks);
    put(b" passed=");
    put_u64(passed);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

/// Helper: create four pipes (8 ends, the per-process cap) and block reading
/// the first. The kernel spawns four of these to fill the 16-pipe table.
fn case_hold() -> bool {
    let mut pairs = [[0u64; 2]; 4];
    let mut made = 0usize;
    while made < 4 {
        if sys::pipe(&mut pairs[made]) != 0 {
            put(b"FORGEFRAME: m5a user hold pipe-failed made=");
            put_u64(made as u64);
            put(b" pass=no\r\n");
            return false;
        }
        made += 1;
    }
    put(b"FORGEFRAME: m5a user hold pid=");
    put_u64(sys::getpid() as u64);
    put(b" pipes=4 ends=8 blocking-read=yes\r\n");
    let mut buffer = [0u8; 16];
    let result = sys::read(pairs[0][0], &mut buffer);
    put(b"FORGEFRAME: m5a user hold unexpected-read-ret=");
    put_i64(result);
    put(b" pass=no\r\n");
    false
}

/// Helper: exit while pipes are still open. One orphan `/disk/bin/cat` holds
/// the inherited read end of one pipe and write end of the other; the parent's
/// exit closes all writers so cat sees EOF and everything is released.
fn case_exit_open() -> bool {
    let mut in_fds = [0u64; 2];
    let mut out_fds = [0u64; 2];
    if sys::pipe(&mut in_fds) != 0 || sys::pipe(&mut out_fds) != 0 {
        put(b"FORGEFRAME: m5a user exit-open pipe-failed pass=no\r\n");
        return false;
    }
    let argv = [ARG_CAT.as_ptr() as u64];
    let stdio = [in_fds[0] as i64, out_fds[1] as i64, -1i64];
    let child = sys::spawn_stdio(PATH_CAT, &argv, &stdio);
    if child < 0 {
        put(b"FORGEFRAME: m5a user exit-open spawn-failed ret=");
        put_i64(child);
        put(b" pass=no\r\n");
        return false;
    }
    put(b"FORGEFRAME: m5a user exit-open pid=");
    put_u64(sys::getpid() as u64);
    put(b" child=");
    put_u64(child as u64);
    put(b" open-pipe-fds=4 exit-with-open=yes pass=yes\r\n");
    true
}

/// Helper run while the 16-pipe table is full: pipe() must be refused with
/// -11 (system pipe limit) and allocate nothing.
fn case_pipe_full() -> bool {
    let mut fds = [0u64; 2];
    let result = sys::pipe(&mut fds);
    let ok = result == sys::E_NO_SPACE;
    put(b"FORGEFRAME: m5a user pipe-full ret=");
    put_i64(result);
    put(b" expected=-11 pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    let ok = match case {
        CASE_FAT_BENCH => case_fat_bench(),
        CASE_DRIVER => case_driver(),
        CASE_HOLD => case_hold(),
        CASE_EXIT_OPEN => case_exit_open(),
        CASE_PIPE_FULL => case_pipe_full(),
        _ => false,
    };
    sys::exit(if ok { 0 } else { 1 });
}
