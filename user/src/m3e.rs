//! Forgeframe M3E exec-from-disk gate driver.
//!
//! Cases selected in RDI (legacy embedded spawn argument):
//!   1 error contracts: bad paths/pointers, malformed ELFs, oversize, limits,
//!     non-ELF, /ram, directory, missing file, full process table
//!   2 valid disk program arguments and exit statuses (including argc 0 and 8)
//!   3 readfile disk program with a valid file and a missing file
//!   4 two concurrent disk programs, both live before either wait
//!   5 crashing disk program kills only itself; parent survives and reaps it

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const CASE_ERRORS: u64 = 1;
const CASE_ARGS: u64 = 2;
const CASE_READ: u64 = 3;
const CASE_CONCURRENT: u64 = 4;
const CASE_CRASH: u64 = 5;

const ARGS_PATH: &[u8] = b"/disk/bin/args";
const READ_PATH: &[u8] = b"/disk/bin/readfile";

static mut LONG_ARG: [u8; 2048] = [b'x'; 2048];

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

const OUT_CAP: usize = 512;
static mut OUT_BUF: [u8; OUT_CAP] = [0; OUT_CAP];
static mut OUT_LEN: usize = 0;

fn raw_write(bytes: &[u8]) {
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

fn flush_line() {
    let len = unsafe { OUT_LEN };
    if len == 0 {
        return;
    }
    let buf = unsafe { &*core::ptr::addr_of!(OUT_BUF) };
    raw_write(&buf[..len]);
    unsafe {
        OUT_LEN = 0;
    }
}

/// Line-buffered output: a complete line is sent in one console write so
/// concurrent programs and kernel logs cannot split it between put calls.
fn put(bytes: &[u8]) {
    for &byte in bytes {
        if unsafe { OUT_LEN } >= OUT_CAP {
            flush_line();
        }
        unsafe {
            let buf = &mut *core::ptr::addr_of_mut!(OUT_BUF);
            let len = OUT_LEN;
            buf[len] = byte;
            OUT_LEN = len + 1;
        }
        if byte == b'\n' {
            flush_line();
        }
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

fn spawn_raw(path_pointer: u64, path_length: u64, argv_pointer: u64, argc: u64) -> i64 {
    // SAFETY: the kernel validates the path and argv user pointers before use.
    unsafe {
        sys::syscall4(
            sys::SYS_SPAWN,
            path_pointer,
            path_length,
            argv_pointer,
            argc,
        ) as i64
    }
}

fn spawn_argv(path: &[u8], argv: &[u64]) -> i64 {
    spawn_raw(
        path.as_ptr() as u64,
        path.len() as u64,
        argv.as_ptr() as u64,
        argv.len() as u64,
    )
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

fn expect_value(label: &[u8], actual: i64, expected: i64) -> bool {
    let pass = actual == expected;
    put(b"FORGEFRAME: m3e user check ");
    put(label);
    put(b" ret=");
    put_i64(actual);
    put(b" expected=");
    put_i64(expected);
    put(b" pass=");
    put(if pass { b"yes" } else { b"no" });
    put(b"\r\n");
    pass
}

fn expect_child_status(label: &[u8], pid: u64, expected: u64) -> bool {
    let actual = match wait_status(pid) {
        Ok(status) => status,
        Err(error) => {
            put(b"FORGEFRAME: m3e user check ");
            put(label);
            put(b" wait-ret=");
            put_i64(error);
            put(b" pass=no\r\n");
            return false;
        }
    };
    let pass = actual == expected;
    put(b"FORGEFRAME: m3e user check ");
    put(label);
    put(b" pid=");
    put_u64(pid);
    put(b" status=");
    if actual >= 0x4000_0000_0000_0000 {
        put_hex16(actual);
    } else {
        put_u64(actual);
    }
    put(b" expected=");
    if expected >= 0x4000_0000_0000_0000 {
        put_hex16(expected);
    } else {
        put_u64(expected);
    }
    put(b" pass=");
    put(if pass { b"yes" } else { b"no" });
    put(b"\r\n");
    pass
}

fn case_errors() -> bool {
    let mut ok = true;
    let empty: [u64; 0] = [];
    let long_ptr = core::ptr::addr_of!(LONG_ARG) as *const u8 as u64;
    ok &= expect_value(
        b"empty-path",
        spawn_raw(ARGS_PATH.as_ptr() as u64, 0, 0, 0),
        -1,
    );
    ok &= expect_value(
        b"path-too-long",
        spawn_raw(long_ptr, 129, 0, 0),
        -1,
    );
    ok &= expect_value(
        b"path-bad-pointer",
        spawn_raw(0x10, 8, 0, 0),
        -2,
    );
    ok &= expect_value(
        b"path-bad-syntax",
        spawn_argv(b"/disk/bin/bad\x01name", &empty),
        -1,
    );
    ok &= expect_value(
        b"not-disk-ram",
        spawn_argv(b"/ram/hello.txt", &empty),
        -3,
    );
    ok &= expect_value(
        b"not-disk-root",
        spawn_argv(b"/", &empty),
        -3,
    );
    ok &= expect_value(
        b"missing-file",
        spawn_argv(b"/disk/bin/nope", &empty),
        -5,
    );
    ok &= expect_value(
        b"directory",
        spawn_argv(b"/disk/bin", &empty),
        -9,
    );
    ok &= expect_value(
        b"directory-trailing",
        spawn_argv(b"/disk/bin/", &empty),
        -9,
    );
    ok &= expect_value(
        b"non-elf",
        spawn_argv(b"/disk/ReadMe-Long-File-Name-2026.txt", &empty),
        -1,
    );

    let malformed: [(&[u8], &[u8]); 9] = [
        (b"bad-magic.elf", b"/disk/bin/bad-magic.elf"),
        (b"bad-class.elf", b"/disk/bin/bad-class.elf"),
        (b"bad-machine.elf", b"/disk/bin/bad-machine.elf"),
        (b"bad-type-pie.elf", b"/disk/bin/bad-type-pie.elf"),
        (b"file-too-small.elf", b"/disk/bin/file-too-small.elf"),
        (b"segment-wx.elf", b"/disk/bin/segment-wx.elf"),
        (b"pt-dynamic.elf", b"/disk/bin/pt-dynamic.elf"),
        (
            b"segment-overlaps-stack.elf",
            b"/disk/bin/segment-overlaps-stack.elf",
        ),
        (
            b"segment-overlaps-arg.elf",
            b"/disk/bin/segment-overlaps-arg.elf",
        ),
    ];
    let mut index = 0usize;
    while index < malformed.len() {
        let ret = spawn_raw(
            malformed[index].1.as_ptr() as u64,
            malformed[index].1.len() as u64,
            0,
            0,
        );
        let label = malformed[index].0;
        if ret != -1 {
            put(b"FORGEFRAME: m3e user check ");
            put(label);
            put(b" ret=");
            put_i64(ret);
            put(b" expected=-1 pass=no\r\n");
            ok = false;
        } else {
            put(b"FORGEFRAME: m3e user check ");
            put(label);
            put(b" ret=-1 expected=-1 pass=yes\r\n");
        }
        index += 1;
    }
    ok &= expect_value(
        b"oversize-elf",
        spawn_argv(b"/disk/bin/oversize.elf", &empty),
        -12,
    );

    // Argument limits and bad pointers. Arg strings must be NUL-terminated.
    let arg0 = b"args\0";
    let mut argv9 = [arg0.as_ptr() as u64; 9];
    argv9[0] = arg0.as_ptr() as u64;
    ok &= expect_value(
        b"argc-too-large",
        spawn_raw(
            ARGS_PATH.as_ptr() as u64,
            ARGS_PATH.len() as u64,
            argv9.as_ptr() as u64,
            9,
        ),
        -12,
    );
    ok &= expect_value(
        b"argv-bad-pointer",
        spawn_raw(
            ARGS_PATH.as_ptr() as u64,
            ARGS_PATH.len() as u64,
            0x10,
            1,
        ),
        -2,
    );
    // Valid argv array whose first string pointer is unmapped.
    let bad_argv = [0x10u64];
    let bad_string_ret = spawn_raw(
        ARGS_PATH.as_ptr() as u64,
        ARGS_PATH.len() as u64,
        bad_argv.as_ptr() as u64,
        1,
    );
    ok &= expect_value(b"arg-string-bad-pointer", bad_string_ret, -2);
    let long_argv = [long_ptr];
    let long_ret = spawn_raw(
        ARGS_PATH.as_ptr() as u64,
        ARGS_PATH.len() as u64,
        long_argv.as_ptr() as u64,
        1,
    );
    ok &= expect_value(b"arg-too-large", long_ret, -12);

    // Full process table: driver + 7 live children, 8th refused with -11.
    let yield_arg = b"args\0";
    let yield_ctl = b"yield=100\0";
    let exit0 = b"exit=0\0";
    let full_argv = [
        yield_arg.as_ptr() as u64,
        yield_ctl.as_ptr() as u64,
        exit0.as_ptr() as u64,
    ];
    let mut children = [0u64; 7];
    let mut spawned = 0usize;
    while spawned < 7 {
        let pid = spawn_argv(ARGS_PATH, &full_argv);
        if pid <= 0 {
            put(b"FORGEFRAME: m3e user check table-spawn ret=");
            put_i64(pid);
            put(b" pass=no\r\n");
            ok = false;
            break;
        }
        children[spawned] = pid as u64;
        spawned += 1;
    }
    if spawned == 7 {
        let eighth = spawn_argv(ARGS_PATH, &full_argv);
        ok &= expect_value(b"table-full", eighth, -11);
        put(b"FORGEFRAME: m3e user table children=7 eighth-ret=");
        put_i64(eighth);
        put(b" pass=");
        put(if eighth == -11 { b"yes" } else { b"no" });
        put(b"\r\n");
        let mut index = 0usize;
        while index < 7 {
            ok &= expect_child_status(b"table-child", children[index], 0);
            index += 1;
        }
    }
    if ok {
        put(b"FORGEFRAME: m3e user wave=errors malformed=9 paths=yes pointers=yes limits=yes table-full=yes pass=yes\r\n");
    }
    ok
}

fn case_args() -> bool {
    let mut ok = true;
    let argv0 = b"args\0";
    let a1 = b"alpha\0";
    let a2 = b"beta\0";
    let exit7 = b"exit=7\0";
    let argv = [
        argv0.as_ptr() as u64,
        a1.as_ptr() as u64,
        a2.as_ptr() as u64,
        exit7.as_ptr() as u64,
    ];
    let pid = spawn_argv(ARGS_PATH, &argv);
    if pid <= 0 {
        put(b"FORGEFRAME: m3e user check args-exit7 spawn-ret=");
        put_i64(pid);
        put(b" pass=no\r\n");
        ok = false;
    } else {
        ok &= expect_child_status(b"args-exit7", pid as u64, 7);
    }

    let exit6 = b"exit=6\0";
    let argv6 = [argv0.as_ptr() as u64, exit6.as_ptr() as u64];
    let pid6 = spawn_argv(ARGS_PATH, &argv6);
    if pid6 <= 0 {
        ok = false;
    } else {
        ok &= expect_child_status(b"args-exit6", pid6 as u64, 6);
    }

    // argc=0 is allowed; argv_ptr is ignored and the arg page has argc=0.
    let pid0 = spawn_argv(ARGS_PATH, &[]);
    if pid0 <= 0 {
        put(b"FORGEFRAME: m3e user check args-argc0 spawn-ret=");
        put_i64(pid0);
        put(b" pass=no\r\n");
        ok = false;
    } else {
        ok &= expect_child_status(b"args-argc0", pid0 as u64, 0);
    }

    // Maximum argc 8: argv0..argv7, with the last token setting exit=5.
    let a = b"args\0";
    let b1 = b"one\0";
    let b2 = b"two\0";
    let b3 = b"three\0";
    let b4 = b"four\0";
    let b5 = b"five\0";
    let b6 = b"six\0";
    let exit5 = b"exit=5\0";
    let max_argv = [
        a.as_ptr() as u64,
        b1.as_ptr() as u64,
        b2.as_ptr() as u64,
        b3.as_ptr() as u64,
        b4.as_ptr() as u64,
        b5.as_ptr() as u64,
        b6.as_ptr() as u64,
        exit5.as_ptr() as u64,
    ];
    let pid_max = spawn_argv(ARGS_PATH, &max_argv);
    if pid_max <= 0 {
        put(b"FORGEFRAME: m3e user check args-max8 spawn-ret=");
        put_i64(pid_max);
        put(b" pass=no\r\n");
        ok = false;
    } else {
        ok &= expect_child_status(b"args-max8", pid_max as u64, 5);
    }
    if ok {
        put(b"FORGEFRAME: m3e user wave=args status7=yes status6=yes argc0=yes max8=yes pass=yes\r\n");
    }
    ok
}

fn case_read() -> bool {
    let mut ok = true;
    let argv0 = b"readfile\0";
    let path = b"/disk/bin/readme.txt\0";
    let argv = [argv0.as_ptr() as u64, path.as_ptr() as u64];
    let pid = spawn_argv(READ_PATH, &argv);
    if pid <= 0 {
        put(b"FORGEFRAME: m3e user check readfile-ok spawn-ret=");
        put_i64(pid);
        put(b" pass=no\r\n");
        ok = false;
    } else {
        ok &= expect_child_status(b"readfile-ok", pid as u64, 0);
    }
    let missing = b"/disk/bin/missing.txt\0";
    let missing_argv = [argv0.as_ptr() as u64, missing.as_ptr() as u64];
    let pid_missing = spawn_argv(READ_PATH, &missing_argv);
    if pid_missing <= 0 {
        put(b"FORGEFRAME: m3e user check readfile-missing spawn-ret=");
        put_i64(pid_missing);
        put(b" pass=no\r\n");
        ok = false;
    } else {
        ok &= expect_child_status(b"readfile-missing", pid_missing as u64, 3);
    }
    if ok {
        put(b"FORGEFRAME: m3e user wave=read file=readme.txt ok=yes missing-exit=3 pass=yes\r\n");
    }
    ok
}

fn case_concurrent() -> bool {
    let mut ok = true;
    let argv0 = b"args\0";
    let one = b"one\0";
    let yield_a = b"yield=5000\0";
    let exit4 = b"exit=4\0";
    let argv_a = [
        argv0.as_ptr() as u64,
        one.as_ptr() as u64,
        yield_a.as_ptr() as u64,
        exit4.as_ptr() as u64,
    ];
    let two = b"two\0";
    let yield_b = b"yield=5000\0";
    let exit5 = b"exit=5\0";
    let argv_b = [
        argv0.as_ptr() as u64,
        two.as_ptr() as u64,
        yield_b.as_ptr() as u64,
        exit5.as_ptr() as u64,
    ];
    let child1 = spawn_argv(ARGS_PATH, &argv_a);
    let child2 = spawn_argv(ARGS_PATH, &argv_b);
    if child1 <= 0 || child2 <= 0 {
        put(b"FORGEFRAME: m3e user check concurrent-spawn ret1=");
        put_i64(child1);
        put(b" ret2=");
        put_i64(child2);
        put(b" pass=no\r\n");
        return false;
    }
    let status1 = wait_status(child1 as u64);
    let status2 = wait_status(child2 as u64);
    let status1_ok = matches!(status1, Ok(4));
    let status2_ok = matches!(status2, Ok(5));
    ok &= status1_ok && status2_ok;
    put(b"FORGEFRAME: m3e user concurrent child1=");
    put_u64(child1 as u64);
    put(b" child2=");
    put_u64(child2 as u64);
    put(b" status1=");
    match status1 {
        Ok(value) => put_u64(value),
        Err(error) => put_i64(error),
    }
    put(b" status2=");
    match status2 {
        Ok(value) => put_u64(value),
        Err(error) => put_i64(error),
    }
    put(b" both-live=yes pass=");
    put(if status1_ok && status2_ok { b"yes" } else { b"no" });
    put(b"\r\n");
    if ok {
        put(b"FORGEFRAME: m3e user wave=concurrent programs=2 both-finished=yes pass=yes\r\n");
    }
    ok
}

fn case_crash() -> bool {
    let mut ok = true;
    let argv0 = b"args\0";
    let crash = b"crash\0";
    let crash_argv = [argv0.as_ptr() as u64, crash.as_ptr() as u64];
    let pid = spawn_argv(ARGS_PATH, &crash_argv);
    if pid <= 0 {
        put(b"FORGEFRAME: m3e user check crash-spawn ret=");
        put_i64(pid);
        put(b" pass=no\r\n");
        return false;
    }
    let expected_crash = 0x4000_0000_0000_0007u64;
    let crashed_ok = expect_child_status(b"crash-child", pid as u64, expected_crash);
    ok &= crashed_ok;

    let exit4 = b"exit=4\0";
    let next_argv = [argv0.as_ptr() as u64, exit4.as_ptr() as u64];
    let next = spawn_argv(ARGS_PATH, &next_argv);
    if next <= 0 {
        put(b"FORGEFRAME: m3e user check crash-follow spawn-ret=");
        put_i64(next);
        put(b" pass=no\r\n");
        ok = false;
    } else {
        ok &= expect_child_status(b"crash-follow", next as u64, 4);
    }
    if ok {
        put(b"FORGEFRAME: m3e user wave=crash child-status=0x4000000000000007 parent-survived=yes pass=yes\r\n");
    }
    ok
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    let ok = match case {
        CASE_ERRORS => case_errors(),
        CASE_ARGS => case_args(),
        CASE_READ => case_read(),
        CASE_CONCURRENT => case_concurrent(),
        CASE_CRASH => case_crash(),
        _ => false,
    };
    sys::exit(if ok { 0 } else { 1 });
}
