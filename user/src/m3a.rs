//! Forgeframe Milestone 3A read-only RAM filesystem test program.
//!
//! One static ELF64 image with cases selected by the argument in RDI. It reads
//! files whole and in small chunks, checks independent descriptors across two
//! processes, opens files before a fault and before a normal exit, and checks
//! the documented error returns for bad paths, descriptors and pointers.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;
use sys::{close, exit, open, read, syscall3, write, yield_now};

const CASE_READ_FILES: u64 = 1;
const CASE_INDEPENDENT_A: u64 = 2;
const CASE_INDEPENDENT_B: u64 = 3;
const CASE_FAULT_OPEN: u64 = 4;
const CASE_ERRORS: u64 = 5;
const CASE_FULL_TABLE: u64 = 6;
const CASE_EXIT_OPEN: u64 = 7;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

const FILES: [(&[u8], &str); 4] = [
    (b"/ram/hello.txt", "hello.txt"),
    (b"/ram/notes.txt", "notes.txt"),
    (b"/ram/data.bin", "data.bin"),
    (b"/ram/empty.txt", "empty.txt"),
];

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
    exit(99)
}


struct Line {
    buffer: core::mem::MaybeUninit<[u8; 256]>,
    length: usize,
}

impl Line {
    fn new() -> Self {
        Self {
            buffer: core::mem::MaybeUninit::uninit(),
            length: 0,
        }
    }

    fn bytes(&mut self, bytes: &[u8]) {
        let room = 256usize - self.length;
        let count = bytes.len().min(room);
        if count != 0 {
            let destination = self.buffer.as_mut_ptr() as *mut u8;
            let mut index = 0usize;
            while index < count {
                // SAFETY: `destination` points to the 256-byte inline buffer and
                // `self.length + index` is inside it.
                unsafe {
                    core::ptr::write_volatile(destination.add(self.length + index), bytes[index]);
                }
                index += 1;
            }
            self.length += count;
        }
    }

    fn number(&mut self, mut value: u64) {
        let mut digits = [0u8; 20];
        let mut count = 0usize;
        if value == 0 {
            self.bytes(b"0");
            return;
        }
        while value != 0 {
            digits[count] = b'0' + (value % 10) as u8;
            value /= 10;
            count += 1;
        }
        while count != 0 {
            count -= 1;
            self.bytes(&[digits[count]]);
        }
    }

    fn signed(&mut self, value: i64) {
        if value < 0 {
            self.bytes(b"-");
            self.number(value.unsigned_abs());
        } else {
            self.number(value as u64);
        }
    }

    fn hex(&mut self, value: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.bytes(b"0x");
        for shift in (0..16).rev() {
            self.bytes(&[HEX[((value >> (shift * 4)) & 0xf) as usize]]);
        }
    }

    fn emit(&mut self) {
        self.bytes(b"\n");
        let pointer = self.buffer.as_ptr() as *const u8 as u64;
        let _ = unsafe { syscall3(sys::SYS_WRITE, 1, pointer, self.length as u64) };
    }
}

fn hash_byte(hash: u64, byte: u8) -> u64 {
    (hash ^ byte as u64).wrapping_mul(FNV_PRIME)
}

fn read_file(path: &[u8], chunk_size: usize, total_out: &mut u64, hash_out: &mut u64) -> bool {
    if chunk_size == 0 || chunk_size > 64 {
        return false;
    }
    let fd = open(path);
    if fd < 0 {
        return false;
    }
    let mut buffer = [0u8; 64];
    let mut total = 0u64;
    let mut hash = FNV_OFFSET;
    loop {
        let count = read(fd as u64, &mut buffer[..chunk_size]);
        if count < 0 {
            let _ = close(fd as u64);
            return false;
        }
        if count == 0 {
            break;
        }
        for index in 0..count as usize {
            hash = hash_byte(hash, buffer[index]);
        }
        total += count as u64;
        if total > 4096 {
            let _ = close(fd as u64);
            return false;
        }
    }
    if close(fd as u64) != 0 {
        return false;
    }
    *total_out = total;
    *hash_out = hash;
    true
}

fn case_read_files() -> ! {
    for (path, name) in FILES {
        let mut whole_total = 0u64;
        let mut whole_hash = 0u64;
        let mut chunk_total = 0u64;
        let mut chunk_hash = 0u64;
        if !read_file(path, 64, &mut whole_total, &mut whole_hash) {
            let mut line = Line::new();
            line.bytes(b"FORGEFRAME: m3a user read failed name=");
            line.bytes(name.as_bytes());
            line.emit();
            exit(90)
        }
        if !read_file(path, 7, &mut chunk_total, &mut chunk_hash) {
            exit(91)
        }
        let mut line = Line::new();
        line.bytes(b"FORGEFRAME: m3a file name=");
        line.bytes(name.as_bytes());
        line.bytes(b" whole-bytes=");
        line.number(whole_total);
        line.bytes(b" whole-hash=");
        line.hex(whole_hash);
        line.bytes(b" chunk-bytes=");
        line.number(chunk_total);
        line.bytes(b" chunk-hash=");
        line.hex(chunk_hash);
        line.bytes(b" chunk-size=7");
        line.emit();
    }
    exit(0)
}

fn case_independent(tag: &[u8]) -> ! {
    let fd = open(b"/ram/data.bin");
    if fd < 0 {
        exit(80)
    }
    let mut first = [0u8; 8];
    let mut second = [0u8; 8];
    let first_count = read(fd as u64, &mut first);
    if first_count != 8 {
        exit(81)
    }
    let _ = yield_now();
    let second_count = read(fd as u64, &mut second);
    if second_count != 8 {
        exit(82)
    }
    if close(fd as u64) != 0 {
        exit(83)
    }
    let mut first_hash = FNV_OFFSET;
    let mut second_hash = FNV_OFFSET;
    for index in 0..8usize {
        first_hash = hash_byte(first_hash, first[index]);
        second_hash = hash_byte(second_hash, second[index]);
    }
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3a independent tag=");
    line.bytes(tag);
    line.bytes(b" first-bytes=");
    line.number(first_count as u64);
    line.bytes(b" first-hash=");
    line.hex(first_hash);
    line.bytes(b" second-bytes=");
    line.number(second_count as u64);
    line.bytes(b" second-hash=");
    line.hex(second_hash);
    line.emit();
    exit(0)
}

fn case_fault_open() -> ! {
    let fd = open(b"/ram/notes.txt");
    if fd < 0 {
        exit(84)
    }
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3a fault-open fd=");
    line.number(fd as u64);
    line.bytes(b" ready=yes");
    line.emit();
    unsafe {
        core::arch::asm!(
            "xor eax, eax",
            "xor edx, edx",
            "xor ecx, ecx",
            "div ecx",
            options(noreturn)
        );
    }
}

fn case_errors() -> ! {
    let empty = open(b"");
    // The unified M3D VFS allows 128-byte paths; 129 bytes is too long.
    let mut long = [b'/'; 129];
    long[128] = b'a';
    let too_long = open(&long);
    let invalid_utf8 = open(&[b'/', 0xff]);
    // With the M3D VFS, .. normalizes and relative paths resolve against cwd "/".
    let dotdot_fd = open(b"/../ram/hello.txt");
    let dotdot = if dotdot_fd >= 0 && close(dotdot_fd as u64) == 0 {
        0
    } else {
        -1
    };
    let missing = open(b"/missing.txt");
    let not_absolute = open(b"hello.txt");
    let nul = open(b"/hello\x00.txt");
    let bad_pointer_open = unsafe { syscall3(sys::SYS_OPEN, 0x10, 1, 0) as i64 };
    let fd = open(b"/ram/hello.txt");
    let mut buffer = [0u8; 8];
    let bad_pointer_read = if fd >= 0 {
        unsafe { syscall3(sys::SYS_READ, fd as u64, 0x10, 4) as i64 }
    } else {
        1
    };
    let bad_fd = read(999, &mut buffer);
    let bad_close_fd = close(999);
    let closed = if fd >= 0 { close(fd as u64) } else { 1 };
    let read_closed = read(fd.max(0) as u64, &mut buffer);
    let double_close = close(fd.max(0) as u64);
    let notes_fd = open(b"/ram/notes.txt");
    let write_file = if notes_fd >= 0 {
        write(notes_fd as u64, b"x")
    } else {
        1
    };
    if notes_fd >= 0 {
        let _ = close(notes_fd as u64);
    }
    let pass = empty == -1
        && too_long == -1
        && invalid_utf8 == -1
        && dotdot == 0
        && missing == -5
        && not_absolute == -5
        && nul == -1
        && bad_pointer_open == -2
        && bad_pointer_read == -2
        && bad_fd == -1
        && bad_close_fd == -1
        && closed == 0
        && read_closed == -1
        && double_close == -1
        && write_file == -3;
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3a errors empty=");
    line.signed(empty);
    line.bytes(b" long=");
    line.signed(too_long);
    line.bytes(b" utf8=");
    line.signed(invalid_utf8);
    line.bytes(b" dotdot=");
    line.signed(dotdot);
    line.bytes(b" missing=");
    line.signed(missing);
    line.bytes(b" not-absolute=");
    line.signed(not_absolute);
    line.bytes(b" nul=");
    line.signed(nul);
    line.bytes(b" badptr-open=");
    line.signed(bad_pointer_open);
    line.bytes(b" badptr-read=");
    line.signed(bad_pointer_read);
    line.bytes(b" badfd=");
    line.signed(bad_fd);
    line.bytes(b" close-badfd=");
    line.signed(bad_close_fd);
    line.bytes(b" close=");
    line.signed(closed);
    line.bytes(b" read-closed=");
    line.signed(read_closed);
    line.bytes(b" double-close=");
    line.signed(double_close);
    line.bytes(b" write-file=");
    line.signed(write_file);
    line.bytes(b" pass=");
    line.bytes(if pass { b"yes" } else { b"no" });
    line.emit();
    exit(if pass { 0 } else { 92 })
}

fn case_full_table() -> ! {
    let mut fds = [0i64; 8];
    let mut opened = 0usize;
    for slot in fds.iter_mut() {
        let fd = open(b"/ram/hello.txt");
        if fd >= 0 {
            *slot = fd;
            opened += 1;
        } else {
            *slot = -1;
        }
    }
    let ninth = open(b"/ram/hello.txt");
    let mut closed = 0usize;
    for fd in fds {
        if fd >= 0 && close(fd as u64) == 0 {
            closed += 1;
        }
    }
    let pass = opened == 8 && ninth == -6 && closed == 8;
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3a full-table opened=");
    line.number(opened as u64);
    line.bytes(b" ninth=");
    line.signed(ninth);
    line.bytes(b" closed=");
    line.number(closed as u64);
    line.bytes(b" pass=");
    line.bytes(if pass { b"yes" } else { b"no" });
    line.emit();
    exit(if pass { 0 } else { 93 })
}

fn case_exit_open() -> ! {
    let fd = open(b"/ram/notes.txt");
    if fd < 0 {
        exit(85)
    }
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3a exit-open fd=");
    line.number(fd as u64);
    line.bytes(b" leaving-open=yes");
    line.emit();
    exit(0)
}

#[no_mangle]
extern "C" fn user_main(case_number: u64) -> ! {
    match case_number {
        CASE_READ_FILES => case_read_files(),
        CASE_INDEPENDENT_A => case_independent(b"a"),
        CASE_INDEPENDENT_B => case_independent(b"b"),
        CASE_FAULT_OPEN => case_fault_open(),
        CASE_ERRORS => case_errors(),
        CASE_FULL_TABLE => case_full_table(),
        CASE_EXIT_OPEN => case_exit_open(),
        _ => exit(98),
    }
}
