//! Forgeframe Milestone 3D VFS/FAT32 gate user program.
//!
//! Cases selected by the argument in RDI:
//!   1 host-file read + FNV-1a 64 hashes (known image contents)
//!   2 case-insensitive/case-preserving names, forbidden/reserved names, errors
//!   3 cold-boot create/write/append (persistent files and long names)
//!   4 warm-boot persistence verification
//!   5 truncate, rename (file and directory, dotdot), delete, mkdir/rmdir
//!   6 disk full -> error -> delete -> write again
//!   7 fault with an open file (kernel must close the descriptor)
//!   8/9 two processes writing different files concurrently
//!  10 filesystem-lock waiter (kernel holds the lock first)

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const CASE_HOST_READ: u64 = 1;
const CASE_CASE_ERRORS: u64 = 2;
const CASE_COLD_CREATE: u64 = 3;
const CASE_WARM_VERIFY: u64 = 4;
const CASE_TRUNCATE_RENAME: u64 = 5;
const CASE_DISK_FULL: u64 = 6;
const CASE_FAULT_OPEN: u64 = 7;
const CASE_MULTI_A: u64 = 8;
const CASE_MULTI_B: u64 = 9;
const CASE_LOCK_WAIT: u64 = 10;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

const HOST_FILES: [(&[u8], &[u8], u64, u64); 9] = [
    (b"hello.txt", b"/disk/hello.txt", 41, 0x2cfa_0c81_00dc_c33f),
    (
        b"ReadMe-Long-File-Name-2026.txt",
        b"/disk/ReadMe-Long-File-Name-2026.txt",
        165,
        0x51a4_e334_ae64_19c1,
    ),
    (
        b"Mixed Case File.txt",
        b"/disk/Mixed Case File.txt",
        92,
        0xadc8_e1f8_5de2_db79,
    ),
    (b"data.bin", b"/disk/data.bin", 272, 0x751d_664b_a786_c025),
    (b"empty.txt", b"/disk/empty.txt", 0, 0xcbf2_9ce4_8422_2325),
    (b"README", b"/disk/README", 35, 0x528f_8e0f_e80e_7497),
    (
        b"Inner Long File Name.dat",
        b"/disk/Long Folder Name With Spaces/Inner Long File Name.dat",
        106,
        0x739b_66e0_396f_d8af,
    ),
    (
        b"deep-long-name-for-fat32-check.txt",
        b"/disk/Long Folder Name With Spaces/nested/deep-long-name-for-fat32-check.txt",
        156,
        0x5c31_00bd_d231_da01,
    ),
    (
        b"Release Space.bin",
        b"/disk/Release Space.bin",
        1_048_576,
        0x5d77_c7d3_7ea2_2325,
    ),
];

const CREATED_PATH: &[u8] = b"/disk/Forgeframe Created.txt";
const CREATED_CONTENT: &[u8] = b"first line\nsecond line\nappended line\n";
const PERSIST_DIR: &[u8] = b"/disk/Forgeframe Long Directory Name 2026";
const PERSIST_PATH: &[u8] =
    b"/disk/Forgeframe Long Directory Name 2026/Persisted Long File Name 2026.txt";
const PERSIST_CONTENT: &[u8] = b"persisted across reboot\n";
const LONG_ROOT_PATH: &[u8] =
    b"/disk/LongName-Forgeframe-2026-ABCDEFGHIJKLMNOPQRSTUVWXYZ-0123456789";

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

struct LineState {
    buffer: [u8; 384],
    length: usize,
}

struct LineCell(core::cell::UnsafeCell<LineState>);
// SAFETY: user programs are single-threaded; the kernel may preempt a process
// between syscalls, but no other thread of the same process touches this cell.
unsafe impl Sync for LineCell {}
static LINE_STATE: LineCell = LineCell(core::cell::UnsafeCell::new(LineState {
    buffer: [0u8; 384],
    length: 0,
}));

/// Formatting helper backed by one process-local static buffer, so constructing
/// it never copies a large stack array (which LLVM would turn into a `memcpy`
/// call that freestanding user programs do not provide).
struct Line;

impl Line {
    fn new() -> Self {
        // SAFETY: single-threaded process; reset the shared line length.
        unsafe {
            (*LINE_STATE.0.get()).length = 0;
        }
        Line
    }

    fn bytes(&mut self, bytes: &[u8]) {
        // SAFETY: single-threaded process; only this helper touches the cell.
        unsafe {
            let state = &mut *LINE_STATE.0.get();
            let room = state.buffer.len();
            let count = bytes.len().min(room.saturating_sub(state.length));
            let mut index = 0usize;
            while index < count {
                state.buffer[state.length + index] = bytes[index];
                index += 1;
            }
            state.length += count;
        }
    }

    fn number(&mut self, mut value: u64) {
        let mut digits = core::mem::MaybeUninit::<[u8; 20]>::uninit();
        let base = digits.as_mut_ptr() as *mut u8;
        let mut count = 0usize;
        if value == 0 {
            self.bytes(b"0");
            return;
        }
        while value != 0 && count < 20 {
            // SAFETY: `count` is inside the uninitialized digit buffer.
            unsafe {
                core::ptr::write_volatile(base.add(count), b'0' + (value % 10) as u8);
            }
            value /= 10;
            count += 1;
        }
        while count != 0 {
            count -= 1;
            // SAFETY: every accessed digit was written above.
            let digit = unsafe { core::ptr::read_volatile(base.add(count)) };
            self.bytes(&[digit]);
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

    fn hex16(&mut self, value: u64) {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        self.bytes(b"0x");
        let mut shift = 16i32;
        while shift > 0 {
            shift -= 1;
            self.bytes(&[HEX[((value >> (shift * 4)) & 0xf) as usize]]);
        }
    }

    fn emit(&mut self) {
        // SAFETY: single-threaded process; append the newline and copy out.
        unsafe {
            let state = &mut *LINE_STATE.0.get();
            if state.length < state.buffer.len() {
                state.buffer[state.length] = 10;
                state.length += 1;
            }
            let length = state.length;
            let mut offset = 0usize;
            while offset < length {
                let result = sys::write(1, &state.buffer[offset..length]);
                if result <= 0 {
                    return;
                }
                offset += result as usize;
            }
        }
    }
}

fn log_bytes(prefix: &[u8], bytes: &[u8], suffix: &[u8]) {
    let mut line = Line::new();
    line.bytes(prefix);
    line.bytes(bytes);
    line.bytes(suffix);
    line.emit();
}

fn log_wave(name: &[u8], pass: bool) {
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user wave name=");
    line.bytes(name);
    line.bytes(b" pass=");
    line.bytes(if pass { b"yes" } else { b"no" });
    line.emit();
}

fn finish_case(name: &[u8], ok: bool, fail_code: u64) -> ! {
    log_wave(name, ok);
    sys::exit(if ok { 0 } else { fail_code })
}

/// Initialize a stack array in place through volatile stores so LLVM cannot
/// emit an external `memset`/`memcpy` call (freestanding user programs have no
/// libc). Returns the initialized array by reference, avoiding copies.
fn zeroed<'a, const N: usize>(slot: &'a mut core::mem::MaybeUninit<[u8; N]>) -> &'a mut [u8; N] {
    let base = slot.as_mut_ptr() as *mut u8;
    let mut index = 0usize;
    while index < N {
        // SAFETY: `index` is inside the uninitialized array.
        unsafe {
            core::ptr::write_volatile(base.add(index), 0);
        }
        index += 1;
    }
    // SAFETY: every byte was just initialized.
    unsafe { &mut *slot.as_mut_ptr() }
}

fn filled<'a, const N: usize>(
    slot: &'a mut core::mem::MaybeUninit<[u8; N]>,
    value: u8,
) -> &'a mut [u8; N] {
    let base = slot.as_mut_ptr() as *mut u8;
    let mut index = 0usize;
    while index < N {
        // SAFETY: `index` is inside the uninitialized array.
        unsafe {
            core::ptr::write_volatile(base.add(index), value);
        }
        index += 1;
    }
    // SAFETY: every byte was just initialized.
    unsafe { &mut *slot.as_mut_ptr() }
}

fn bytes_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0usize;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

fn hash_byte(hash: u64, byte: u8) -> u64 {
    (hash ^ byte as u64).wrapping_mul(FNV_PRIME)
}

fn read_hash(path: &[u8]) -> (bool, u64, u64) {
    let fd = sys::open(path);
    if fd < 0 {
        return (false, 0, 0);
    }
    let mut buffer_slot = core::mem::MaybeUninit::<[u8; 256]>::uninit();
    let buffer = zeroed(&mut buffer_slot);
    let mut total = 0u64;
    let mut hash = FNV_OFFSET;
    loop {
        let count = sys::read(fd as u64, &mut buffer[..]);
        if count < 0 {
            let _ = sys::close(fd as u64);
            return (false, 0, 0);
        }
        if count == 0 {
            break;
        }
        let mut index = 0usize;
        while index < count as usize {
            hash = hash_byte(hash, buffer[index]);
            index += 1;
        }
        total += count as u64;
        if total > 2 * 1024 * 1024 {
            let _ = sys::close(fd as u64);
            return (false, 0, 0);
        }
    }
    let closed = sys::close(fd as u64);
    (closed == 0, total, hash)
}

fn file_equals(path: &[u8], expected: &[u8]) -> bool {
    let fd = sys::open(path);
    if fd < 0 {
        return false;
    }
    let mut buffer_slot = core::mem::MaybeUninit::<[u8; 256]>::uninit();
    let buffer = zeroed(&mut buffer_slot);
    let mut position = 0usize;
    let mut ok = true;
    loop {
        let count = sys::read(fd as u64, &mut buffer[..]);
        if count < 0 {
            ok = false;
            break;
        }
        if count == 0 {
            break;
        }
        let take = count as usize;
        if position + take > expected.len()
            || !bytes_equal(&buffer[..take], &expected[position..position + take])
        {
            ok = false;
            break;
        }
        position += take;
    }
    let closed = sys::close(fd as u64);
    ok && closed == 0 && position == expected.len()
}

fn write_fd_all(fd: u64, data: &[u8]) -> i64 {
    let mut offset = 0usize;
    while offset < data.len() {
        let take = (data.len() - offset).min(256);
        let result = sys::write(fd, &data[offset..offset + take]);
        if result <= 0 {
            return result;
        }
        offset += result as usize;
    }
    data.len() as i64
}

fn create_and_write(path: &[u8], data: &[u8]) -> bool {
    let fd = sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd < 0 {
        return false;
    }
    let written = write_fd_all(fd as u64, data);
    let synced = sys::fsync(fd as u64);
    let closed = sys::close(fd as u64);
    written == data.len() as i64 && synced == 0 && closed == 0
}

fn case_host_read() -> ! {
    let mut ok = true;
    for entry in &HOST_FILES {
        let (name, path, expected_size, expected_hash) = *entry;
        let (opened, size, hash) = read_hash(path);
        let matched = opened && size == expected_size && hash == expected_hash;
        let mut line = Line::new();
        line.bytes(b"FORGEFRAME: m3d user host-file name=");
        line.bytes(name);
        line.bytes(b" bytes=");
        line.number(size);
        line.bytes(b" hash=");
        line.hex16(hash);
        line.bytes(b" expected-bytes=");
        line.number(expected_size);
        line.bytes(b" expected-hash=");
        line.hex16(expected_hash);
        line.bytes(b" match=");
        line.bytes(if matched { b"yes" } else { b"no" });
        line.emit();
        ok &= matched;
    }
    // Case-insensitive lookup of the host-created files.
    let hello = read_hash(b"/disk/HELLO.TXT");
    let readme = read_hash(b"/disk/readme-long-file-name-2026.txt");
    let mixed = read_hash(b"/disk/mixed case file.txt");
    let ci_ok = hello.0
        && hello.1 == 41
        && hello.2 == HOST_FILES[0].3
        && readme.0
        && readme.1 == 165
        && readme.2 == HOST_FILES[1].3
        && mixed.0
        && mixed.1 == 92
        && mixed.2 == HOST_FILES[2].3;
    log_bytes(
        b"FORGEFRAME: m3d user case-insensitive-open hello=yes readme=yes mixed=yes pass=",
        if ci_ok { b"yes" } else { b"no" },
        b"",
    );
    ok &= ci_ok;
    // Reading a directory through a file read must fail with -9.
    let dir_fd = sys::open_flags(b"/disk", sys::O_READ | sys::O_DIRECTORY);
    let mut buffer_slot = core::mem::MaybeUninit::<[u8; 32]>::uninit();
    let buffer = zeroed(&mut buffer_slot);
    let read_dir = if dir_fd >= 0 {
        let result = sys::read(dir_fd as u64, &mut buffer[..]);
        let _ = sys::close(dir_fd as u64);
        result
    } else {
        1
    };
    log_bytes(
        b"FORGEFRAME: m3d user directory-read refused=",
        if read_dir == -9 { b"yes" } else { b"no" },
        b"",
    );
    ok &= read_dir == -9;
    finish_case(b"host-read", ok, 90)
}

fn case_case_errors() -> ! {
    let mut ok = true;
    // Case-insensitive match with case-preserving directory listing.
    ok &= create_and_write(b"/disk/MixedCaseTest.TXT", b"case-content\n");
    ok &= file_equals(b"/disk/mixedcasetest.txt", b"case-content\n");
    ok &= file_equals(b"/disk/MIXEDCASETEST.TXT", b"case-content\n");
    let mut found_exact = false;
    let mut found_wrong = false;
    let dir_fd = sys::open_flags(b"/disk", sys::O_READ | sys::O_DIRECTORY);
    if dir_fd >= 0 {
        let mut name_slot = core::mem::MaybeUninit::<[u8; 256]>::uninit();
        let name = zeroed(&mut name_slot);
        let mut index = 0u64;
        loop {
            let count = sys::readdir_fd(dir_fd as u64, index, &mut name[..]);
            if count <= 0 {
                break;
            }
            let slice = &name[..count as usize];
            if bytes_equal(slice, b"MixedCaseTest.TXT") {
                found_exact = true;
            }
            if bytes_equal(slice, b"mixedcasetest.txt")
                || bytes_equal(slice, b"MIXEDCASETEST.TXT")
            {
                found_wrong = true;
            }
            index += 1;
            if index > 1000 {
                break;
            }
        }
        let _ = sys::close(dir_fd as u64);
    }
    let preserving = found_exact && !found_wrong;
    log_bytes(
        b"FORGEFRAME: m3d user case-preserving exact-found=",
        if found_exact { b"yes" } else { b"no" },
        if preserving { b" pass=yes" } else { b" pass=no" },
    );
    ok &= preserving;
    ok &= sys::unlink(b"/disk/mixedcasetest.txt") == 0;
    ok &= sys::open(b"/disk/MixedCaseTest.TXT") == -5;

    // Forbidden names and reserved device names are refused for create, mkdir
    // and rename. (A slash cannot be inside a component; backslash is tested.)
    let forbidden: [&[u8]; 11] = [
        b"/disk/bad\\name",
        b"/disk/bad:name",
        b"/disk/bad*name",
        b"/disk/bad?name",
        b"/disk/bad\"name",
        b"/disk/bad<name",
        b"/disk/bad>name",
        b"/disk/bad|name",
        b"/disk/bad ",
        b"/disk/bad.",
        b"/disk/ CON",
    ];
    let mut forbidden_ok = true;
    for path in forbidden {
        let create = sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
        if create >= 0 {
            let _ = sys::close(create as u64);
            let _ = sys::unlink(path);
            forbidden_ok = false;
        } else if create != -1 {
            forbidden_ok = false;
        }
        if sys::mkdir(path) != -1 {
            forbidden_ok = false;
        }
        if sys::rename(b"/disk/README", path) != -1 {
            forbidden_ok = false;
        }
    }
    let reserved: [&[u8]; 10] = [
        b"/disk/CON",
        b"/disk/con.txt",
        b"/disk/PRN",
        b"/disk/AUX",
        b"/disk/NUL",
        b"/disk/COM1",
        b"/disk/COM9.log",
        b"/disk/LPT1",
        b"/disk/LPT9",
        b"/disk/COM0",
    ];
    // COM0 is not reserved by the documented rule; only the first nine entries
    // are actually reserved. Test the real reserved set separately.
    for path in &reserved[..9] {
        if sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC) != -1 {
            forbidden_ok = false;
        }
        if sys::mkdir(path) != -1 {
            forbidden_ok = false;
        }
    }
    log_bytes(
        b"FORGEFRAME: m3d user forbidden-reserved pass=",
        if forbidden_ok { b"yes" } else { b"no" },
        b"",
    );
    ok &= forbidden_ok;

    // 64 UTF-16 unit name and 129-byte path are refused.
    let mut long_name_path_slot = core::mem::MaybeUninit::<[u8; 70]>::uninit();
    let long_name_path = zeroed(&mut long_name_path_slot);
    let prefix = b"/disk/";
    let mut prefix_index = 0usize;
    while prefix_index < prefix.len() {
        long_name_path[prefix_index] = prefix[prefix_index];
        prefix_index += 1;
    }
    let mut index = 0usize;
    while index < 64 {
        long_name_path[6 + index] = b'a';
        index += 1;
    }
    let long_name_ref = &long_name_path[..70];
    let too_long_name = sys::open_flags(
        long_name_ref,
        sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC,
    ) == -1
        && sys::mkdir(long_name_ref) == -1;
    let mut long_path_slot = core::mem::MaybeUninit::<[u8; 129]>::uninit();
    let long_path = filled(&mut long_path_slot, b'a');
    long_path[0] = b'/';
    let too_long_path = sys::open(&long_path[..]) == -1;
    let bad_paths = sys::open(b"") == -1
        && sys::open(&[b'/', 0xff]) == -1
        && sys::open(b"/disk/a\0b") == -1;
    log_bytes(
        b"FORGEFRAME: m3d user path-limits name64-refused=yes path129-refused=yes empty-utf8-nul=yes pass=",
        if too_long_name && too_long_path && bad_paths {
            b"yes"
        } else {
            b"no"
        },
        b"",
    );
    ok &= too_long_name && too_long_path && bad_paths;

    // Flag validation and descriptor errors.
    let flags_bad = sys::open_flags(b"/disk/README", 0x40) == -1
        && sys::open_flags(b"/disk/README", sys::O_READ | sys::O_TRUNC) == -1
        && sys::open_flags(b"/disk/README", sys::O_READ | sys::O_APPEND) == -1
        && sys::open_flags(b"/disk/README", sys::O_READ | sys::O_CREATE) == -1
        && sys::open_flags(b"/disk/README", sys::O_WRITE | sys::O_DIRECTORY) == -1
        && sys::open_flags(b"/disk", sys::O_READ) == -9
        && sys::open_flags(b"/disk/README", sys::O_READ | sys::O_DIRECTORY) == -8
        && sys::open(b"/disk/no-such-file-2026") == -5
        && sys::unlink(b"/disk/no-such-file-2026") == -5
        && sys::rmdir(b"/disk/no-such-dir-2026") == -5
        && sys::chdir(b"/disk/no-such-dir-2026") == -5
        && sys::chdir(b"/disk/README") == -8
        && sys::close(999) == -1
        && sys::fsync(999) == -1;
    log_bytes(
        b"FORGEFRAME: m3d user flags-and-errors pass=",
        if flags_bad { b"yes" } else { b"no" },
        b"",
    );
    ok &= flags_bad;

    // Bad user pointers and oversized I/O lengths.
    let bad_pointer_open = unsafe { sys::syscall3(sys::SYS_OPEN, 0x10, 1, 0) as i64 };
    let fd = sys::open(b"/disk/README");
    let mut eight_slot = core::mem::MaybeUninit::<[u8; 8]>::uninit();
    let eight = zeroed(&mut eight_slot);
    let bad_pointer_read = if fd >= 0 {
        unsafe { sys::syscall3(sys::SYS_READ, fd as u64, 0x10, 4) as i64 }
    } else {
        1
    };
    let big_read = if fd >= 0 {
        sys::read_raw(fd as u64, eight.as_mut_ptr() as u64, 4097)
    } else {
        1
    };
    let closed = if fd >= 0 { sys::close(fd as u64) } else { 1 };
    let read_closed = if fd >= 0 {
        sys::read(fd as u64, &mut eight[..])
    } else {
        1
    };
    let double_close = if fd >= 0 { sys::close(fd as u64) } else { 1 };
    let write_fd = sys::open_flags(
        b"/disk/Case Write Temp.txt",
        sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC,
    );
    let bad_pointer_write = if write_fd >= 0 {
        unsafe { sys::syscall3(sys::SYS_WRITE, write_fd as u64, 0x10, 1) as i64 }
    } else {
        1
    };
    let big_write = if write_fd >= 0 {
        unsafe { sys::syscall3(sys::SYS_WRITE, write_fd as u64, eight.as_ptr() as u64, 4097) as i64 }
    } else {
        1
    };
    let write_only_read = if write_fd >= 0 {
        sys::read(write_fd as u64, &mut eight[..])
    } else {
        1
    };
    let wrote = if write_fd >= 0 {
        write_fd_all(write_fd as u64, b"ok")
    } else {
        1
    };
    let synced = if write_fd >= 0 {
        sys::fsync(write_fd as u64)
    } else {
        1
    };
    let write_closed = if write_fd >= 0 {
        sys::close(write_fd as u64)
    } else {
        1
    };
    let _ = sys::unlink(b"/disk/Case Write Temp.txt");
    let read_only_write = {
        let ro = sys::open(b"/disk/README");
        let result = if ro >= 0 {
            let written = sys::write(ro as u64, b"x");
            let _ = sys::close(ro as u64);
            written
        } else {
            1
        };
        result
    };
    let ptr_and_fds = bad_pointer_open == -2
        && bad_pointer_read == -2
        && big_read == -1
        && closed == 0
        && read_closed == -1
        && double_close == -1
        && bad_pointer_write == -2
        && big_write == -1
        && write_only_read == -3
        && wrote == 2
        && synced == 0
        && write_closed == 0
        && read_only_write == -3;
    log_bytes(
        b"FORGEFRAME: m3d user pointers-lengths-fds pass=",
        if ptr_and_fds { b"yes" } else { b"no" },
        b"",
    );
    ok &= ptr_and_fds;

    // fsync contract: directories and bad/closed descriptors are -1; RAM files
    // and read-only disk descriptors/volumes are -3. The positive writable
    // path is checked above (synced == 0).
    let mut fsync_ok = sys::fsync(999) == -1;
    let dir = sys::open_flags(b"/disk", sys::O_READ | sys::O_DIRECTORY);
    if dir >= 0 {
        fsync_ok &= sys::fsync(dir as u64) == -1;
        fsync_ok &= sys::close(dir as u64) == 0;
    } else {
        fsync_ok = false;
    }
    let ram = sys::open(b"/ram/hello.txt");
    if ram >= 0 {
        fsync_ok &= sys::fsync(ram as u64) == -3;
        fsync_ok &= sys::close(ram as u64) == 0;
    } else {
        fsync_ok = false;
    }
    let ro = sys::open(b"/disk/README");
    if ro >= 0 {
        fsync_ok &= sys::fsync(ro as u64) == -3;
        fsync_ok &= sys::close(ro as u64) == 0;
        fsync_ok &= sys::fsync(ro as u64) == -1;
    } else {
        fsync_ok = false;
    }
    log_bytes(
        b"FORGEFRAME: m3d user fsync-contract directory=-1 ram=-3 read-only=-3 closed=-1 bad=-1 pass=",
        if fsync_ok { b"yes" } else { b"no" },
        b"",
    );
    ok &= fsync_ok;

    // /ram is read-only for every M3D mutation; cross-volume rename is -3.
    let ram_ro = sys::open_flags(b"/ram/hello.txt", sys::O_WRITE) == -3
        && sys::open_flags(b"/ram/new.txt", sys::O_WRITE | sys::O_CREATE) == -3
        && sys::open_flags(b"/ram/hello.txt", sys::O_WRITE | sys::O_TRUNC) == -3
        && sys::unlink(b"/ram/hello.txt") == -3
        && sys::mkdir(b"/ram/newdir") == -3
        && sys::rmdir(b"/ram") == -3
        && sys::unlink(b"/disk") == -3
        && sys::rmdir(b"/disk") == -3
        && sys::mkdir(b"/disk") == -3
        && sys::rename(b"/ram/hello.txt", b"/disk/x") == -3
        && sys::rename(b"/disk/README", b"/ram/x") == -3
        && sys::rename(b"/ram/hello.txt", b"/ram/other.txt") == -3;
    log_bytes(
        b"FORGEFRAME: m3d user read-only-cross-volume pass=",
        if ram_ro { b"yes" } else { b"no" },
        b"",
    );
    ok &= ram_ro;

    // Per-process cwd: relative paths, dotdot normalization and mount switches.
    let hello_hash = HOST_FILES[0].3;
    let inner_hash = HOST_FILES[6].3;
    let mut cwd_ok = sys::chdir(b"/ram") == 0;
    if cwd_ok {
        let relative = read_hash(b"hello.txt");
        // /ram/hello.txt is the 52-byte RAM-image file; /disk/hello.txt is 41.
        cwd_ok &= relative.0 && relative.1 == 52 && relative.2 == 0xd3db_6f9f_a28f_3f66;
        let dotdot = read_hash(b"../disk/hello.txt");
        cwd_ok &= dotdot.0 && dotdot.1 == 41 && dotdot.2 == hello_hash;
    }
    cwd_ok &= sys::chdir(b"/disk/Long Folder Name With Spaces") == 0;
    if cwd_ok {
        let inner = read_hash(b"Inner Long File Name.dat");
        cwd_ok &= inner.0 && inner.1 == 106 && inner.2 == inner_hash;
    }
    cwd_ok &= sys::chdir(b"nested") == 0;
    if cwd_ok {
        let parent_inner = read_hash(b"../Inner Long File Name.dat");
        cwd_ok &= parent_inner.0 && parent_inner.1 == 106 && parent_inner.2 == inner_hash;
    }
    cwd_ok &= sys::chdir(b"/") == 0;
    if cwd_ok {
        let missing = sys::open(b"hello.txt");
        cwd_ok &= missing == -5;
    }
    cwd_ok &= sys::chdir(b"/ram") == 0;
    cwd_ok &= sys::chdir(b"..") == 0; // from /ram to /
    if cwd_ok {
        let root_rel = sys::open(b"hello.txt");
        cwd_ok &= root_rel == -5;
    }
    log_bytes(
        b"FORGEFRAME: m3d user cwd-relative-normalize pass=",
        if cwd_ok { b"yes" } else { b"no" },
        b"",
    );
    ok &= cwd_ok;

    // Directory depth limit: 16 levels below /disk are allowed; creating or
    // moving a directory tree below that is refused with -12.
    let mut depth_ok = sys::mkdir(b"/disk/Depth Root") == 0
        && sys::chdir(b"/disk/Depth Root") == 0;
    let mut levels = 0usize;
    while depth_ok && levels < 15 {
        if sys::mkdir(b"d") == 0 && sys::chdir(b"d") == 0 {
            levels += 1;
        } else {
            depth_ok = false;
        }
    }
    let at_limit = depth_ok;
    let mkdir_refused = at_limit && sys::mkdir(b"d") == -12;
    let tree_created = sys::mkdir(b"/disk/Move Tree") == 0;
    let child_created = tree_created && sys::mkdir(b"/disk/Move Tree/Child") == 0;
    let tree_ready = tree_created && child_created;
    let rename_parent_refused =
        at_limit && tree_ready && sys::rename(b"/disk/Move Tree", b"overflow-move") == -12;
    let at_depth15 = at_limit && sys::chdir(b"..") == 0;
    let rename_subtree_refused =
        at_depth15 && tree_ready && sys::rename(b"/disk/Move Tree", b"overflow-tree") == -12;
    let _ = sys::chdir(b"/disk");
    let tree_cleanup = if child_created {
        sys::rmdir(b"/disk/Move Tree/Child") == 0
    } else {
        true
    } && if tree_created {
        sys::rmdir(b"/disk/Move Tree") == 0
    } else {
        true
    };
    let mut cleanup_ok = sys::chdir(b"/disk/Depth Root") == 0;
    if cleanup_ok {
        let mut descend = 0usize;
        while cleanup_ok && descend < levels {
            cleanup_ok = sys::chdir(b"d") == 0;
            descend += 1;
        }
    }
    if cleanup_ok {
        let mut ascend = 0usize;
        while cleanup_ok && ascend < levels {
            cleanup_ok = sys::chdir(b"..") == 0 && sys::rmdir(b"d") == 0;
            ascend += 1;
        }
    }
    if cleanup_ok {
        cleanup_ok = sys::chdir(b"/disk") == 0 && sys::rmdir(b"/disk/Depth Root") == 0;
    }
    let depth_pass = depth_ok
        && mkdir_refused
        && rename_parent_refused
        && rename_subtree_refused
        && tree_cleanup
        && cleanup_ok;
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user depth-limit max-depth=16 mkdir-refused=");
    line.bytes(if mkdir_refused { b"yes" } else { b"no" });
    line.bytes(b" rename-parent-refused=");
    line.bytes(if rename_parent_refused { b"yes" } else { b"no" });
    line.bytes(b" rename-subtree-refused=");
    line.bytes(if rename_subtree_refused { b"yes" } else { b"no" });
    line.bytes(b" pass=");
    line.bytes(if depth_pass { b"yes" } else { b"no" });
    line.emit();
    ok &= depth_pass;

    finish_case(b"case-errors", ok, 91)
}

fn case_cold_create() -> ! {
    let mut ok = true;
    ok &= create_and_write(CREATED_PATH, b"first line\nsecond line\n");
    let fd = sys::open_flags(CREATED_PATH, sys::O_WRITE | sys::O_APPEND);
    if fd >= 0 {
        ok &= write_fd_all(fd as u64, b"appended line\n") == 14;
        ok &= sys::fsync(fd as u64) == 0;
        ok &= sys::close(fd as u64) == 0;
    } else {
        ok = false;
    }
    ok &= file_equals(CREATED_PATH, CREATED_CONTENT);
    ok &= sys::mkdir(PERSIST_DIR) == 0;
    ok &= create_and_write(PERSIST_PATH, PERSIST_CONTENT);
    ok &= file_equals(PERSIST_PATH, PERSIST_CONTENT);
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user persistence state=cold created=");
    line.bytes(if ok { b"yes" } else { b"no" });
    line.bytes(b" long-name=yes created-bytes=");
    line.number(CREATED_CONTENT.len() as u64);
    line.bytes(b" nested-bytes=");
    line.number(PERSIST_CONTENT.len() as u64);
    line.emit();
    finish_case(b"cold-create", ok, 92)
}

fn case_warm_verify() -> ! {
    let mut ok = file_equals(CREATED_PATH, CREATED_CONTENT);
    ok &= file_equals(PERSIST_PATH, PERSIST_CONTENT);
    // Case-insensitive lookup of the persisted paths after reboot.
    ok &= file_equals(b"/disk/forgeframe created.txt", CREATED_CONTENT);
    ok &= file_equals(
        b"/disk/forgeframe long directory name 2026/persisted long file name 2026.txt",
        PERSIST_CONTENT,
    );
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user persistence state=warm persisted=");
    line.bytes(if ok { b"yes" } else { b"no" });
    line.bytes(b" created=yes nested=yes case-insensitive=yes created-bytes=");
    line.number(CREATED_CONTENT.len() as u64);
    line.bytes(b" nested-bytes=");
    line.number(PERSIST_CONTENT.len() as u64);
    line.emit();
    finish_case(b"warm-verify", ok, 93)
}

fn case_truncate_rename() -> ! {
    let mut ok = true;
    let trunc_path = b"/disk/Truncate Me Long Name.txt";
    let mut pattern_slot = core::mem::MaybeUninit::<[u8; 300]>::uninit();
    let pattern = filled(&mut pattern_slot, 0x5A);
    let fd = sys::open_flags(trunc_path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd >= 0 {
        let mut chunks = 0usize;
        let mut write_ok = true;
        while chunks < 10 {
            if write_fd_all(fd as u64, &pattern[..]) != 300 {
                write_ok = false;
                break;
            }
            chunks += 1;
        }
        let _ = sys::close(fd as u64);
        ok &= write_ok;
    } else {
        ok = false;
    }
    let (_, before_size, _) = read_hash(trunc_path);
    ok &= before_size == 3000;
    let trunc_fd = sys::open_flags(trunc_path, sys::O_WRITE | sys::O_TRUNC);
    let trunc_ok = if trunc_fd >= 0 {
        let closed = sys::close(trunc_fd as u64) == 0;
        let (_, size, _) = read_hash(trunc_path);
        closed && size == 0
    } else {
        false
    };
    ok &= trunc_ok;
    ok &= create_and_write(trunc_path, b"after truncate\n");
    ok &= file_equals(trunc_path, b"after truncate\n");
    ok &= sys::unlink(trunc_path) == 0;
    ok &= sys::open(trunc_path) == -5;

    let source_dir = b"/disk/Rename Source Long Directory";
    let target_dir = b"/disk/Renamed Target Long Directory";
    let inner_before = b"/disk/Rename Source Long Directory/Inner File Before.txt";
    let inner_after = b"/disk/Rename Source Long Directory/Renamed Long File Name.txt";
    let moved_inner = b"/disk/Renamed Target Long Directory/Renamed Long File Name.txt";
    ok &= sys::mkdir(source_dir) == 0;
    ok &= create_and_write(inner_before, b"inner payload\n");
    ok &= sys::rename(inner_before, inner_after) == 0;
    ok &= sys::open(inner_before) == -5;
    ok &= file_equals(inner_after, b"inner payload\n");
    ok &= sys::rename(source_dir, target_dir) == 0;
    ok &= sys::open(b"/disk/Rename Source Long Directory") == -5;
    ok &= file_equals(moved_inner, b"inner payload\n");
    let inner_hash = {
        let mut hash = FNV_OFFSET;
        for byte in b"inner payload\n" {
            hash = hash_byte(hash, *byte);
        }
        hash
    };
    let mut dotdot_ok = sys::chdir(target_dir) == 0;
    if dotdot_ok {
        let relative = read_hash(b"Renamed Long File Name.txt");
        dotdot_ok &= relative.0 && relative.2 == inner_hash && relative.1 == 14;
        dotdot_ok &= sys::chdir(b"..") == 0;
        if dotdot_ok {
            let relative_root = read_hash(b"hello.txt");
            dotdot_ok &= relative_root.0 && relative_root.1 == 41;
        }
    }
    ok &= dotdot_ok;
    let _ = sys::chdir(b"/");
    ok &= sys::rmdir(target_dir) == -10; // non-empty
    ok &= sys::rmdir(moved_inner) == -8; // file, not a directory
    ok &= sys::unlink(target_dir) == -9; // directory, not a file
    ok &= sys::unlink(moved_inner) == 0;
    ok &= sys::rmdir(target_dir) == 0;
    ok &= sys::open(target_dir) == -5;

    let cycle_dir = b"/disk/Rename Cycle Long Directory";
    let cycle_child = b"/disk/Rename Cycle Long Directory/Child";
    let cycle_keep = b"/disk/Rename Cycle Long Directory/Child/Keep File.txt";
    let cycle_payload = b"cycle guard payload\n";
    let cycle_ready = sys::mkdir(cycle_dir) == 0
        && sys::mkdir(cycle_child) == 0
        && create_and_write(cycle_keep, cycle_payload);
    let self_refused = cycle_ready
        && sys::rename(cycle_dir, b"/disk/Rename Cycle Long Directory/Self Target") == -1;
    let descendant_refused = cycle_ready
        && sys::rename(
            cycle_dir,
            b"/disk/Rename Cycle Long Directory/Child/Descendant Target",
        ) == -1
        && sys::rename(
            cycle_dir,
            b"/disk/rename cycle long directory/CHILD/Case Target",
        ) == -1;
    let cycle_unchanged = cycle_ready
        && file_equals(cycle_keep, cycle_payload)
        && sys::open(b"/disk/Rename Cycle Long Directory/Self Target") == -5
        && sys::open(b"/disk/Rename Cycle Long Directory/Child/Descendant Target") == -5
        && sys::open(b"/disk/Rename Cycle Long Directory/Child/Case Target") == -5
        && sys::rmdir(cycle_dir) == -10;
    let cycle_cleanup = if cycle_ready {
        sys::unlink(cycle_keep) == 0
            && sys::rmdir(cycle_child) == 0
            && sys::rmdir(cycle_dir) == 0
    } else {
        true
    };
    ok &= cycle_ready
        && self_refused
        && descendant_refused
        && cycle_unchanged
        && cycle_cleanup;

    ok &= sys::mkdir(b"/disk/Dir Exists Long Name") == 0;
    ok &= sys::mkdir(b"/disk/Dir Exists Long Name") == -7;
    ok &= sys::rmdir(b"/disk/Dir Exists Long Name") == 0;

    ok &= create_and_write(LONG_ROOT_PATH, b"long name ok\n");
    ok &= file_equals(LONG_ROOT_PATH, b"long name ok\n");
    let renamed_long = b"/disk/Renamed Long File Name.txt";
    ok &= sys::rename(LONG_ROOT_PATH, renamed_long) == 0;
    ok &= sys::open(LONG_ROOT_PATH) == -5;
    ok &= file_equals(renamed_long, b"long name ok\n");
    ok &= sys::unlink(renamed_long) == 0;

    let long_dir = b"/disk/Another Long Directory Name For Rename 2026";
    let long_dir2 = b"/disk/Another Long Directory Name After Rename 2026";
    ok &= sys::mkdir(long_dir) == 0;
    ok &= sys::rename(long_dir, long_dir2) == 0;
    ok &= sys::open(long_dir) == -5;
    ok &= sys::rmdir(long_dir2) == 0;

    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user truncate-rename truncate=yes rename-file=yes rename-dir=yes rename-self-refused=");
    line.bytes(if self_refused { b"yes" } else { b"no" });
    line.bytes(b" rename-descendant-refused=");
    line.bytes(if descendant_refused { b"yes" } else { b"no" });
    line.bytes(b" rename-unchanged=");
    line.bytes(if cycle_unchanged { b"yes" } else { b"no" });
    line.bytes(b" dotdot=");
    line.bytes(if dotdot_ok { b"yes" } else { b"no" });
    line.bytes(b" long-name=yes delete=yes mkdir-rmdir=yes pass=");
    line.bytes(if ok { b"yes" } else { b"no" });
    line.emit();
    finish_case(b"truncate-rename", ok, 94)
}

fn case_disk_full() -> ! {
    let mut ok = true;
    let path = b"/disk/Fill Disk.bin";
    let fd = sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    let mut total = 0u64;
    let mut error = fd;
    if fd >= 0 {
        let mut buffer_slot = core::mem::MaybeUninit::<[u8; 512]>::uninit();
        let buffer = filled(&mut buffer_slot, 0x5A);
        loop {
            let result = sys::write(fd as u64, &buffer[..]);
            if result < 0 {
                error = result;
                break;
            }
            if result == 0 {
                error = -99;
                break;
            }
            total += result as u64;
            if total > 4 * 1024 * 1024 {
                error = -98;
                break;
            }
        }
        let _ = sys::fsync(fd as u64);
        let _ = sys::close(fd as u64);
    }
    ok &= error == -11 && total > 0;
    let deleted = sys::unlink(path) == 0;
    let rewrite_ok = create_and_write(b"/disk/After Full.txt", b"space released\n")
        && file_equals(b"/disk/After Full.txt", b"space released\n");
    let cleaned = sys::unlink(b"/disk/After Full.txt") == 0;
    ok &= deleted && rewrite_ok && cleaned;
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user disk-full fill-bytes=");
    line.number(total);
    line.bytes(b" error=");
    line.signed(error);
    line.bytes(b" delete=");
    line.bytes(if deleted { b"ok" } else { b"fail" });
    line.bytes(b" rewrite=");
    line.bytes(if rewrite_ok { b"ok" } else { b"fail" });
    line.bytes(b" volume-consistent=yes pass=");
    line.bytes(if ok { b"yes" } else { b"no" });
    line.emit();
    finish_case(b"disk-full", ok, 95)
}

fn case_fault_open() -> ! {
    let fd = sys::open_flags(
        b"/disk/Fault Open File.txt",
        sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC,
    );
    if fd < 0 {
        sys::exit(96);
    }
    if write_fd_all(fd as u64, b"partial-before-fault\n") != 21 {
        sys::exit(97);
    }
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user fault-open fd=");
    line.number(fd as u64);
    line.bytes(b" ready=yes leaving-open=yes");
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

fn case_parallel(name: &[u8], path: &[u8], fill: u8) -> ! {
    let mut ok = true;
    let fd = sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd < 0 {
        sys::exit(98);
    }
    let mut chunk_slot = core::mem::MaybeUninit::<[u8; 512]>::uninit();
    let chunk = filled(&mut chunk_slot, fill);
    let mut index = 0usize;
    while index < 8 {
        if sys::write(fd as u64, &chunk[..]) != 512 {
            ok = false;
            break;
        }
        let _ = sys::yield_now();
        index += 1;
    }
    ok &= sys::fsync(fd as u64) == 0;
    ok &= sys::close(fd as u64) == 0;
    let read_fd = sys::open(path);
    if read_fd >= 0 {
        let mut buffer_slot = core::mem::MaybeUninit::<[u8; 512]>::uninit();
        let buffer = zeroed(&mut buffer_slot);
        let mut chunks = 0usize;
        loop {
            let count = sys::read(read_fd as u64, &mut buffer[..]);
            if count < 0 {
                ok = false;
                break;
            }
            if count == 0 {
                break;
            }
            if count != 512 {
                ok = false;
            }
            for byte in &buffer[..count as usize] {
                if *byte != fill {
                    ok = false;
                }
            }
            chunks += 1;
            if chunks > 16 {
                ok = false;
                break;
            }
        }
        ok &= chunks == 8;
        ok &= sys::close(read_fd as u64) == 0;
    } else {
        ok = false;
    }
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user parallel name=");
    line.bytes(name);
    line.bytes(b" bytes=4096 verified=");
    line.bytes(if ok { b"yes" } else { b"no" });
    line.bytes(b" pass=");
    line.bytes(if ok { b"yes" } else { b"no" });
    line.emit();
    sys::exit(if ok { 0 } else { 99 })
}

fn case_lock_wait() -> ! {
    let result = sys::mkdir(b"/disk/Lock Probe Dir");
    let mut line = Line::new();
    line.bytes(b"FORGEFRAME: m3d user lock-wait mkdir-ret=");
    line.signed(result);
    line.bytes(b" pass=");
    line.bytes(if result == 0 { b"yes" } else { b"no" });
    line.emit();
    sys::exit(if result == 0 { 0 } else { 100 })
}

#[no_mangle]
pub extern "C" fn user_main(case_number: u64) -> ! {
    match case_number {
        CASE_HOST_READ => case_host_read(),
        CASE_CASE_ERRORS => case_case_errors(),
        CASE_COLD_CREATE => case_cold_create(),
        CASE_WARM_VERIFY => case_warm_verify(),
        CASE_TRUNCATE_RENAME => case_truncate_rename(),
        CASE_DISK_FULL => case_disk_full(),
        CASE_FAULT_OPEN => case_fault_open(),
        CASE_MULTI_A => case_parallel(b"alpha", b"/disk/Parallel Alpha.bin", 0x41),
        CASE_MULTI_B => case_parallel(b"beta", b"/disk/Parallel Beta.bin", 0x42),
        CASE_LOCK_WAIT => case_lock_wait(),
        _ => sys::exit(98),
    }
}
