//! Forgeframe Milestone 3B/3D/3E user-space shell.
//!
//! The kernel passes raw bytes through `read(0)`; this shell does all line
//! editing (echo, backspace, Enter, Ctrl+C, 64-byte maximum line). Built-in
//! commands win; any other name is looked up only at `/disk/bin/<name>` and run
//! through SYS_SPAWN, then waited for and its exit status or kill reason
//! printed. No PATH search, cwd search, pipes or redirection. M3D adds VFS
//! commands over `/ram` and `/disk`: copy/cp, del/rm, md/mkdir, rd/rmdir,
//! ren/mv, write, cd and path-aware dir/ls/type/cat.
//!
//! Two-path commands (`copy`/`cp`, `ren`/`mv`) split their argument at the first
//! space, so those paths cannot contain spaces. `write` treats everything after
//! the first separator as text.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;
use sys::SysInfo;

const MAX_LINE: usize = 64;
const CHUNK: usize = 64;
const COPY_CHUNK: usize = 256;
const NAME_BUFFER: usize = 257;
const PROMPT: &[u8] = b"forgeframe> ";
const CRASH_STATUS_BASE: u64 = 0x4000_0000_0000_0000;
const CRASH_REASON_MASK: u64 = 0x3f;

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
    // The supervisor records an abnormal exit and restarts the shell.
    sys::exit(99)
}

static mut INFO: SysInfo = SysInfo::ZERO;

struct Editor {
    buffer: core::mem::MaybeUninit<[u8; MAX_LINE]>,
    length: usize,
    too_long: bool,
    reported: bool,
}

impl Editor {
    fn new() -> Self {
        Self {
            buffer: core::mem::MaybeUninit::uninit(),
            length: 0,
            too_long: false,
            reported: false,
        }
    }

    fn reset(&mut self) {
        self.length = 0;
        self.too_long = false;
        self.reported = false;
    }

    fn write(&mut self, index: usize, byte: u8) {
        // SAFETY: `index` is below MAX_LINE and the inline buffer is live.
        unsafe {
            core::ptr::write_volatile(
                (self.buffer.as_mut_ptr() as *mut u8).add(index),
                byte,
            );
        }
    }
}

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

fn line_slice(editor: &Editor, length: usize) -> &[u8] {
    // SAFETY: the editor buffer is live and `length` bytes were stored in it.
    unsafe { core::slice::from_raw_parts(editor.buffer.as_ptr() as *const u8, length) }
}

fn read_raw_byte() -> Option<u8> {
    let mut one = [0u8; 1];
    loop {
        let result = sys::read(0, &mut one);
        if result > 0 {
            return Some(one[0]);
        }
        if result == 0 {
            return None;
        }
    }
}

/// Line editing happens only here. Enter returns the completed length, Ctrl+C
/// cancels, and an overlong line prints a clear error once and is refused.
fn edit_line(editor: &mut Editor) -> Option<usize> {
    loop {
        let Some(byte) = read_raw_byte() else {
            return None;
        };
        if byte == b'\r' || byte == b'\n' {
            crlf();
            if editor.too_long {
                editor.reset();
                return None;
            }
            return Some(editor.length);
        }
        if byte == 0x03 {
            put(b"^C");
            crlf();
            editor.reset();
            return None;
        }
        if byte == 0x08 || byte == 0x7F {
            if editor.length != 0 {
                editor.length -= 1;
                put(b"\x08 \x08");
            }
            continue;
        }
        if byte == b'\t' {
            continue;
        }
        if byte >= 0x20 && byte <= 0x7E {
            if !editor.too_long && editor.length < MAX_LINE {
                editor.write(editor.length, byte);
                editor.length += 1;
                put_byte(byte);
            } else {
                editor.too_long = true;
                if !editor.reported {
                    editor.reported = true;
                    put(b"\r\nerror: line too long (max 64) - line refused\r\n");
                }
            }
        }
    }
}

fn fill_info() -> &'static SysInfo {
    let pointer = core::ptr::addr_of_mut!(INFO);
    let size = core::mem::size_of::<SysInfo>() as u64;
    // SAFETY: INFO is a live static slot and the kernel validates the range.
    let result = sys::sysinfo_raw(pointer, size);
    if result != 0 {
        // Store an error marker in the first field; callers check it.
        // SAFETY: single-threaded shell.
        unsafe {
            (*pointer).free_frames = u64::MAX;
        }
    }
    // SAFETY: the kernel copied the full structure into INFO or we wrote the
    // error marker; no other thread exists.
    unsafe { &*core::ptr::addr_of!(INFO) }
}

fn print_info_error(result: i64) {
    let _ = result;
    put(b"error: sysinfo failed\r\n");
}

fn print_error(label: &[u8], code: i64) {
    put(label);
    put(b": error (error ");
    put_i64(code);
    put(b")\r\n");
}

fn print_usage(command: &[u8], suffix: &[u8]) {
    put(b"usage: ");
    put(command);
    put(b" ");
    put(suffix);
    crlf();
}

/// Split a two-path argument at the first space. Both paths must be non-empty.
fn split_two(argument: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut position = 0usize;
    while position < argument.len() && argument[position] != b' ' {
        position += 1;
    }
    if position == 0 || position >= argument.len() {
        return None;
    }
    let first = &argument[..position];
    let mut second_start = position + 1;
    while second_start < argument.len() && argument[second_start] == b' ' {
        second_start += 1;
    }
    if second_start >= argument.len() {
        return None;
    }
    Some((first, &argument[second_start..]))
}

fn cmd_help() {
    put(b"Built-in commands (max line 64 bytes):\r\n");
    put(b"  help                  this list\r\n");
    put(b"  ver / uname           version information\r\n");
    put(b"  echo <text>           print text\r\n");
    put(b"  dir / ls [path]       list a directory (default: current)\r\n");
    put(b"  type / cat <file>     print a file\r\n");
    put(b"  copy / cp <src> <dst> copy a file\r\n");
    put(b"  del / rm <file>       delete a file\r\n");
    put(b"  md / mkdir <dir>      create a directory\r\n");
    put(b"  rd / rmdir <dir>      remove an empty directory\r\n");
    put(b"  ren / mv <old> <new>  rename on the same volume\r\n");
    put(b"  write <file> <text>   create/truncate a file and write text\r\n");
    put(b"  cd [path]             change current directory\r\n");
    put(b"  cls / clear           clear the screen\r\n");
    put(b"  mem                   free frames and heap in use\r\n");
    put(b"  uptime                ticks, approximate seconds and counters\r\n");
    put(b"  exit                  leave the shell (supervisor restarts it)\r\n");
    put(b"  disk programs         <name> [args...] runs /disk/bin/<name> (max 8 tokens)\r\n");
}

fn cmd_dir(arg: &[u8], command: &[u8]) {
    let mut name_buffer = core::mem::MaybeUninit::<[u8; NAME_BUFFER]>::uninit();
    let names = unsafe {
        core::slice::from_raw_parts_mut(name_buffer.as_mut_ptr() as *mut u8, NAME_BUFFER)
    };
    let path: &[u8] = if arg.is_empty() { b"." } else { arg };
    let fd = sys::open_flags(path, sys::O_READ | sys::O_DIRECTORY);
    if fd < 0 {
        print_error(command, fd);
        return;
    }
    let mut index = 0u64;
    loop {
        let result = sys::readdir_fd(fd as u64, index, names);
        if result > 0 {
            put(&names[..result as usize]);
            crlf();
            index += 1;
            continue;
        }
        if result == 0 {
            break;
        }
        print_error(command, result);
        break;
    }
    let _ = sys::close(fd as u64);
}

fn cmd_type(arg: &[u8], command: &[u8]) {
    if arg.is_empty() {
        print_usage(command, b"<file>");
        return;
    }
    let path = arg;
    let fd = sys::open(path);
    if fd < 0 {
        if fd == sys::E_NOT_FOUND {
            put(command);
            put(b": ");
            put(path);
            put(b": not found (error -5)\r\n");
        } else if fd == sys::E_INVALID_ARGUMENT {
            put(b"error: invalid path (error -1)\r\n");
        } else {
            put(b"error: open failed (error ");
            put_i64(fd);
            put(b")\r\n");
        }
        return;
    }
    let mut buffer = core::mem::MaybeUninit::<[u8; CHUNK]>::uninit();
    let slice = unsafe {
        core::slice::from_raw_parts_mut(buffer.as_mut_ptr() as *mut u8, CHUNK)
    };
    loop {
        let result = sys::read(fd as u64, slice);
        if result > 0 {
            put(&slice[..result as usize]);
            continue;
        }
        if result < 0 {
            put(b"error: read failed (error ");
            put_i64(result);
            put(b")\r\n");
        }
        break;
    }
    let _ = sys::close(fd as u64);
}

fn cmd_copy(argument: &[u8], command: &[u8]) {
    let Some((source, destination)) = split_two(argument) else {
        print_usage(command, b"<source> <dest>");
        return;
    };
    let source_fd = sys::open(source);
    if source_fd < 0 {
        print_error(command, source_fd);
        return;
    }
    let dest_fd = sys::open_flags(
        destination,
        sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC,
    );
    if dest_fd < 0 {
        let _ = sys::close(source_fd as u64);
        print_error(command, dest_fd);
        return;
    }
    let mut buffer = core::mem::MaybeUninit::<[u8; COPY_CHUNK]>::uninit();
    let slice = unsafe {
        core::slice::from_raw_parts_mut(buffer.as_mut_ptr() as *mut u8, COPY_CHUNK)
    };
    'read: loop {
        let count = sys::read(source_fd as u64, slice);
        if count == 0 {
            break;
        }
        if count < 0 {
            print_error(command, count);
            break 'read;
        }
        let mut written = 0usize;
        while written < count as usize {
            let result = sys::write(dest_fd as u64, &slice[written..count as usize]);
            if result <= 0 {
                print_error(command, if result < 0 { result } else { sys::E_IO });
                break 'read;
            }
            written += result as usize;
        }
    }
    let _ = sys::close(source_fd as u64);
    let _ = sys::close(dest_fd as u64);
}

fn cmd_simple<F: Fn(&[u8]) -> i64>(argument: &[u8], command: &[u8], operation: F) {
    if argument.is_empty() {
        print_usage(command, b"<path>");
        return;
    }
    let result = operation(argument);
    if result < 0 {
        print_error(command, result);
    }
}

fn cmd_rename(argument: &[u8], command: &[u8]) {
    let Some((old, new)) = split_two(argument) else {
        print_usage(command, b"<old> <new>");
        return;
    };
    let result = sys::rename(old, new);
    if result < 0 {
        print_error(command, result);
    }
}

fn cmd_write(argument: &[u8], command: &[u8]) {
    if argument.is_empty() {
        print_usage(command, b"<file> <text>");
        return;
    }
    let mut separator = 0usize;
    while separator < argument.len() && argument[separator] != b' ' {
        separator += 1;
    }
    let path = &argument[..separator];
    let text: &[u8] = if separator < argument.len() {
        &argument[separator + 1..]
    } else {
        b""
    };
    if path.is_empty() {
        print_usage(command, b"<file> <text>");
        return;
    }
    let fd = sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd < 0 {
        print_error(command, fd);
        return;
    }
    if !text.is_empty() {
        let result = sys::write(fd as u64, text);
        if result < 0 {
            print_error(command, result);
        } else if result as usize != text.len() {
            print_error(command, sys::E_IO);
        }
    }
    let _ = sys::close(fd as u64);
}

fn cmd_cd(argument: &[u8], command: &[u8]) {
    let path: &[u8] = if argument.is_empty() { b"/" } else { argument };
    let result = sys::chdir(path);
    if result < 0 {
        print_error(command, result);
    }
}

fn cmd_mem() {
    let info = fill_info();
    if info.free_frames == u64::MAX {
        print_info_error(-1);
        return;
    }
    put(b"mem free-frames=");
    put_u64(info.free_frames);
    put(b" total-frames=");
    put_u64(info.total_frames);
    put(b" allocated-frames=");
    put_u64(info.allocated_frames);
    put(b" heap-in-use=");
    put_u64(info.heap_in_use_bytes);
    put(b" heap-mapped=");
    put_u64(info.heap_mapped_bytes);
    put(b" serial-dropped=");
    put_u64(info.serial_dropped);
    crlf();
}

fn cmd_uptime() {
    let info = fill_info();
    if info.free_frames == u64::MAX {
        print_info_error(-1);
        return;
    }
    let tick_hz = if info.tick_hz == 0 { 100 } else { info.tick_hz };
    let seconds = info.ticks / tick_hz;
    let tenths = ((info.ticks % tick_hz) * 10) / tick_hz;
    put(b"uptime ticks=");
    put_u64(info.ticks);
    put(b" approx-seconds=");
    put_u64(seconds);
    put_byte(b'.');
    put_u64(tenths);
    put(b" idle-halts=");
    put_u64(info.idle_halts);
    put(b" console-blocks=");
    put_u64(info.console_blocks);
    put(b" console-overflow=");
    put_u64(info.console_overflow);
    put(b" console-pushed=");
    put_u64(info.console_pushed);
    put(b" shell-restarts=");
    put_u64(info.shell_restarts);
    put(b" max-restarts=");
    put_u64(info.max_shell_restarts);
    crlf();
}

/// Gate-only syscall error-contract hook: bad lengths, bad user pointers,
/// short buffers and directory EOF through the real syscall boundary.
fn cmd_syscheck() {
    let mut buffer = [0u8; 64];
    let readdir_eof = sys::readdir(100, &mut buffer);
    let readdir_zero = sys::readdir_raw(0, buffer.as_ptr() as u64, 0);
    let readdir_small = sys::readdir(0, &mut buffer[..1]);
    let readdir_badptr = sys::readdir_raw(0, 0x10, 64);
    let info_ptr = core::ptr::addr_of_mut!(INFO);
    let sysinfo_short = sys::sysinfo_raw(info_ptr, 8);
    let sysinfo_badptr = sys::sysinfo_raw(0x10 as *mut SysInfo, core::mem::size_of::<SysInfo>() as u64);
    let console_badptr = sys::read_raw(0, 0x10, 1);
    let console_long = sys::read_raw(0, buffer.as_ptr() as u64, 4097);
    let sysinfo_valid = sys::sysinfo_raw(info_ptr, core::mem::size_of::<SysInfo>() as u64);
    // Both the old number 9 and the reserved test-range number 0x7F00 must
    // return -1 invalid argument in a normal build, with no side effect.
    // SAFETY: the kernel validates unknown syscall numbers before any action.
    let block9_denied = unsafe { sys::syscall3(9, 0, 0, 0) as i64 };
    let block_test_denied = unsafe { sys::syscall3(0x7F00, 0, 0, 0) as i64 };
    let pass = readdir_eof == 0
        && readdir_zero == -1
        && readdir_small == -1
        && readdir_badptr == -2
        && sysinfo_short == -1
        && sysinfo_badptr == -2
        && console_badptr == -2
        && console_long == -1
        && sysinfo_valid == 0
        && block9_denied == -1
        && block_test_denied == -1;
    put(b"syscheck readdir-eof=");
    put_i64(readdir_eof);
    put(b" readdir-zero=");
    put_i64(readdir_zero);
    put(b" readdir-small=");
    put_i64(readdir_small);
    put(b" readdir-badptr=");
    put_i64(readdir_badptr);
    put(b" sysinfo-short=");
    put_i64(sysinfo_short);
    put(b" sysinfo-badptr=");
    put_i64(sysinfo_badptr);
    put(b" console-badptr=");
    put_i64(console_badptr);
    put(b" console-long=");
    put_i64(console_long);
    put(b" valid=");
    put_i64(sysinfo_valid);
    put(b" block9=");
    put_i64(block9_denied);
    put(b" block7f00=");
    put_i64(block_test_denied);
    put(b" pass=");
    put(if pass { b"yes" } else { b"no" });
    crlf();
}

fn put_kill_reason(code: u64) {
    let reason: &[u8] = match code {
        1 => b"user-stack-guard",
        2 => b"kernel-address",
        3 => b"unmapped-write",
        4 => b"unmapped-access",
        5 => b"user-fetch-denied",
        6 => b"user-write-denied",
        7 => b"divide-error",
        8 => b"noncanonical-return",
        9 => b"kernel-return",
        10 => b"page-fault",
        11 => b"invalid-opcode",
        12 => b"general-protection",
        _ => b"unknown",
    };
    put(reason);
}

/// Search rule: built-ins win; every other command token is executed only as
/// `/disk/bin/<command>` (always absolute, independent of cwd and regardless of
/// slashes in the typed name). A token with a `..` path component is refused
/// before spawn so it cannot escape `/disk/bin`. Arguments split on spaces, at
/// most 8 tokens including argv[0]; strings are copied NUL-terminated for
/// SYS_SPAWN.
fn command_has_parent_component(command: &[u8]) -> bool {
    let mut start = 0usize;
    while start <= command.len() {
        let mut end = start;
        while end < command.len() && command[end] != b'/' {
            end += 1;
        }
        if end - start == 2 && command[start] == b'.' && command[start + 1] == b'.' {
            return true;
        }
        if end == command.len() {
            break;
        }
        start = end + 1;
    }
    false
}

fn run_disk_program(line: &[u8], start: usize, end: usize, command: &[u8]) {
    if command_has_parent_component(command) {
        put(b"error: invalid command name: ");
        put(command);
        put(b" (parent-directory component not allowed)\r\n");
        return;
    }
    let mut path_buf = [0u8; 128];
    let prefix: &[u8] = b"/disk/bin/";
    if prefix.len() + command.len() > path_buf.len() {
        put(b"error: command name too long\r\n");
        return;
    }
    let mut path_len = 0usize;
    let mut index = 0usize;
    while index < prefix.len() {
        path_buf[path_len] = prefix[index];
        path_len += 1;
        index += 1;
    }
    index = 0;
    while index < command.len() {
        path_buf[path_len] = command[index];
        path_len += 1;
        index += 1;
    }
    let mut strings = [0u8; 80];
    let mut argv = [0u64; 8];
    let strings_base = strings.as_mut_ptr() as u64;
    let mut argc = 0usize;
    let mut store = 0usize;
    let mut cursor = start;
    while cursor < end {
        while cursor < end && line[cursor] == b' ' {
            cursor += 1;
        }
        if cursor >= end {
            break;
        }
        if argc >= 8 {
            put(b"error: too many arguments (max 8 tokens)\r\n");
            return;
        }
        let token_start = cursor;
        while cursor < end && line[cursor] != b' ' {
            cursor += 1;
        }
        let token = &line[token_start..cursor];
        if store + token.len() + 1 > strings.len() {
            put(b"error: arguments too long\r\n");
            return;
        }
        argv[argc] = strings_base + store as u64;
        let mut token_index = 0usize;
        while token_index < token.len() {
            strings[store] = token[token_index];
            store += 1;
            token_index += 1;
        }
        strings[store] = 0;
        store += 1;
        argc += 1;
    }
    if argc == 0 {
        return;
    }
    let pid = sys::spawn(&path_buf[..path_len], &argv[..argc]);
    if pid < 0 {
        if pid == sys::E_NOT_FOUND {
            put(b"error: unknown command: ");
            put(command);
            put(b" (error -5)\r\n");
            put(b"type 'help' for built-in commands\r\n");
        } else {
            put(b"error: spawn ");
            put(command);
            put(b" (error ");
            put_i64(pid);
            put(b")\r\n");
        }
        return;
    }
    let mut status = 0u64;
    let waited = sys::wait(pid as u64, &mut status as *mut u64 as u64);
    if waited < 0 {
        print_error(b"wait", waited);
        return;
    }
    if status & CRASH_STATUS_BASE != 0 {
        put(b"killed: ");
        put_kill_reason(status & CRASH_REASON_MASK);
        crlf();
    } else if status != 0 {
        put(b"exit status ");
        put_u64(status);
        crlf();
    }
}

fn execute(line: &[u8]) {
    let mut start = 0usize;
    while start < line.len() && line[start] == b' ' {
        start += 1;
    }
    let mut end = line.len();
    while end > start && line[end - 1] == b' ' {
        end -= 1;
    }
    if start == end {
        return;
    }
    let mut command_end = start;
    while command_end < end && line[command_end] != b' ' {
        command_end += 1;
    }
    let command = &line[start..command_end];
    let mut argument_start = command_end;
    while argument_start < end && line[argument_start] == b' ' {
        argument_start += 1;
    }
    let argument = &line[argument_start..end];

    if bytes_equal(command, b"help") {
        cmd_help();
    } else if bytes_equal(command, b"ver") {
        put(b"Forgeframe version 0.3 (M3B) x86_64\r\n");
    } else if bytes_equal(command, b"uname") {
        put(b"Forgeframe uname: Forgeframe 0.3 M3B x86_64\r\n");
    } else if bytes_equal(command, b"echo") {
        put(argument);
        crlf();
    } else if bytes_equal(command, b"dir") || bytes_equal(command, b"ls") {
        cmd_dir(argument, command);
    } else if bytes_equal(command, b"type") {
        cmd_type(argument, b"type");
    } else if bytes_equal(command, b"cat") {
        cmd_type(argument, b"cat");
    } else if bytes_equal(command, b"copy") || bytes_equal(command, b"cp") {
        cmd_copy(argument, command);
    } else if bytes_equal(command, b"del") || bytes_equal(command, b"rm") {
        cmd_simple(argument, command, sys::unlink);
    } else if bytes_equal(command, b"md") || bytes_equal(command, b"mkdir") {
        cmd_simple(argument, command, sys::mkdir);
    } else if bytes_equal(command, b"rd") || bytes_equal(command, b"rmdir") {
        cmd_simple(argument, command, sys::rmdir);
    } else if bytes_equal(command, b"ren") || bytes_equal(command, b"mv") {
        cmd_rename(argument, command);
    } else if bytes_equal(command, b"write") {
        cmd_write(argument, command);
    } else if bytes_equal(command, b"cd") {
        cmd_cd(argument, command);
    } else if bytes_equal(command, b"cls") || bytes_equal(command, b"clear") {
        put(b"\x1b[2J\x1b[H");
    } else if bytes_equal(command, b"mem") {
        cmd_mem();
    } else if bytes_equal(command, b"uptime") {
        cmd_uptime();
    } else if bytes_equal(command, b"exit") {
        sys::exit(0);
    } else if bytes_equal(command, b"syscheck") {
        // Gate-only syscall error-contract hook. Not listed in help.
        cmd_syscheck();
    } else if bytes_equal(command, b"crash") {
        // Gate-only fault injection hook: a real ring-3 divide error so the
        // supervisor restart path can be exercised. Not listed in help.
        // SAFETY: executing this deliberately faults only this process.
        unsafe {
            core::arch::asm!(
                "xor ecx, ecx",
                "xor eax, eax",
                "div ecx",
                options(nomem, nostack)
            );
        }
        loop {
            core::hint::spin_loop();
        }
    } else {
        run_disk_program(line, start, end, command);
    }
}

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    let mut editor = Editor::new();
    loop {
        put(PROMPT);
        if let Some(length) = edit_line(&mut editor) {
            if length != 0 {
                let line = line_slice(&editor, length);
                execute(line);
            }
        }
        editor.reset();
    }
}
