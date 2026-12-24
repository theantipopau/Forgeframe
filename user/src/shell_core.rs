//! Shared Forgeframe M3B/3D/3E shell command engine.
//!
//! Used by the console shell (`m3b.rs`) and by the M4H Terminal app
//! (`terminal.rs`). Line editing and input stay with the host; this module
//! parses and runs built-in commands and disk programs. Built-in commands win;
//! any other name is looked up only at `/disk/bin/<name>` and run through
//! SYS_SPAWN, then waited for and its exit status or kill reason printed.
//!
//! The host controls how a spawned program's output is routed. Without kernel
//! stdin/stdout routing (console shell) child output goes to the kernel console.
//! The Terminal host passes `host_args = true` so `args` is evaluated in-process
//! and its output lands in the terminal scrollback; other disk programs still
//! spawn through SYS_SPAWN.

#![allow(dead_code)]

use crate::sys;
use crate::sys::SysInfo;

pub const MAX_LINE: usize = 64;
pub const PROMPT: &[u8] = b"forgeframe> ";
const CHUNK: usize = 64;
const COPY_CHUNK: usize = 256;
const NAME_BUFFER: usize = 257;
const CRASH_STATUS_BASE: u64 = 0x4000_0000_0000_0000;
const CRASH_REASON_MASK: u64 = 0x3f;

static mut INFO: SysInfo = SysInfo::ZERO;

/// M4L-3 host-mode spawn request. The Terminal creates pipes and calls
/// SYS_SPAWN_STDIO itself; this static holds the path and NUL-terminated argv
/// strings so they stay valid (and off the 64 KiB user stack) until the call.
pub struct SpawnRequest {
    command: [u8; 128],
    command_len: usize,
    path: [u8; 128],
    path_len: usize,
    strings: [u8; 80],
    argv: [u64; 8],
    argc: usize,
}

impl SpawnRequest {
    const EMPTY: Self = Self {
        command: [0; 128],
        command_len: 0,
        path: [0; 128],
        path_len: 0,
        strings: [0; 80],
        argv: [0; 8],
        argc: 0,
    };
}

static mut SPAWN_REQ: SpawnRequest = SpawnRequest::EMPTY;

fn spawn_req() -> &'static mut SpawnRequest {
    // SAFETY: single-threaded host; the request is consumed before the next
    // host_execute call.
    unsafe { &mut *core::ptr::addr_of_mut!(SPAWN_REQ) }
}

/// Result of a hosted command line. Built-ins finish in-process; a disk
/// program is left prepared for the host to start with `spawn_stdio`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HostResult {
    Done(Outcome),
    Spawn,
}

/// Output sink supplied by the shell host.
pub trait Out {
    fn write(&mut self, bytes: &[u8]);
}

/// Small formatting helper over a host output sink.
pub struct Writer<'a> {
    out: &'a mut dyn Out,
}

impl<'a> Writer<'a> {
    pub fn new(out: &'a mut dyn Out) -> Self {
        Self { out }
    }

    pub fn put(&mut self, bytes: &[u8]) {
        self.out.write(bytes);
    }

    pub fn put_byte(&mut self, byte: u8) {
        let one = [byte];
        self.out.write(&one);
    }

    pub fn crlf(&mut self) {
        self.put(b"\r\n");
    }

    pub fn put_u64(&mut self, mut value: u64) {
        if value == 0 {
            self.put_byte(b'0');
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
            self.put_byte(digits[count]);
        }
    }

    pub fn put_i64(&mut self, value: i64) {
        if value < 0 {
            self.put_byte(b'-');
            self.put_u64(value.unsigned_abs());
        } else {
            self.put_u64(value as u64);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Exit,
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

fn fill_info() -> &'static SysInfo {
    let pointer = core::ptr::addr_of_mut!(INFO);
    let size = core::mem::size_of::<SysInfo>() as u64;
    // SAFETY: INFO is a live static slot and the kernel validates the range.
    let result = sys::sysinfo_raw(pointer, size);
    if result <= 0 {
        // Store an error marker in the first field; callers check it.
        // SAFETY: single-threaded host.
        unsafe {
            (*pointer).free_frames = u64::MAX;
        }
    }
    // SAFETY: the kernel copied the full structure into INFO or we wrote the
    // error marker; no other thread exists.
    unsafe { &*core::ptr::addr_of!(INFO) }
}

fn print_info_error(w: &mut Writer, result: i64) {
    let _ = result;
    w.put(b"error: sysinfo failed\r\n");
}

fn print_error(w: &mut Writer, label: &[u8], code: i64) {
    w.put(label);
    w.put(b": error (error ");
    w.put_i64(code);
    w.put(b")\r\n");
}

fn print_usage(w: &mut Writer, command: &[u8], suffix: &[u8]) {
    w.put(b"usage: ");
    w.put(command);
    w.put(b" ");
    w.put(suffix);
    w.crlf();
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

fn cmd_help(w: &mut Writer) {
    w.put(b"Built-in commands (max line 64 bytes):\r\n");
    w.put(b"  help                  this list\r\n");
    w.put(b"  ver / uname           version information\r\n");
    w.put(b"  echo <text>           print text\r\n");
    w.put(b"  dir / ls [path]       list a directory (default: current)\r\n");
    w.put(b"  type / cat <file>     print a file\r\n");
    w.put(b"  copy / cp <src> <dst> copy a file\r\n");
    w.put(b"  del / rm <file>       delete a file\r\n");
    w.put(b"  md / mkdir <dir>      create a directory\r\n");
    w.put(b"  rd / rmdir <dir>      remove an empty directory\r\n");
    w.put(b"  ren / mv <old> <new>  rename on the same volume\r\n");
    w.put(b"  write <file> <text>   create/truncate a file and write text\r\n");
    w.put(b"  cd [path]             change current directory\r\n");
    w.put(b"  cls / clear           clear the screen\r\n");
    w.put(b"  mem                   free frames and heap in use\r\n");
    w.put(b"  uptime                ticks, approximate seconds and counters\r\n");
    w.put(b"  exit                  leave the shell (supervisor restarts it)\r\n");
    w.put(b"  ping <host|addr>      send ICMP echoes (-n count, -t until killed)\r\n");
    w.put(b"  ipconfig [/all]       show IPv4 configuration (adapter details)\r\n");
    w.put(b"  nslookup <name>       resolve an IPv4 address through the DNS client\r\n");
    w.put(b"  hostname              print this Forgeframe computer name\r\n");
    w.put(b"  disk programs         <name> [args...] runs /disk/bin/<name> (max 8 tokens)\r\n");
}

fn cmd_dir(w: &mut Writer, arg: &[u8], command: &[u8]) {
    let mut name_buffer = core::mem::MaybeUninit::<[u8; NAME_BUFFER]>::uninit();
    let names = unsafe {
        core::slice::from_raw_parts_mut(name_buffer.as_mut_ptr() as *mut u8, NAME_BUFFER)
    };
    let path: &[u8] = if arg.is_empty() { b"." } else { arg };
    let fd = sys::open_flags(path, sys::O_READ | sys::O_DIRECTORY);
    if fd < 0 {
        print_error(w, command, fd);
        return;
    }
    let mut index = 0u64;
    loop {
        let result = sys::readdir_fd(fd as u64, index, names);
        if result > 0 {
            w.put(&names[..result as usize]);
            w.crlf();
            index += 1;
            continue;
        }
        if result == 0 {
            break;
        }
        print_error(w, command, result);
        break;
    }
    let _ = sys::close(fd as u64);
}

fn cmd_type(w: &mut Writer, arg: &[u8], command: &[u8]) {
    if arg.is_empty() {
        print_usage(w, command, b"<file>");
        return;
    }
    let path = arg;
    let fd = sys::open(path);
    if fd < 0 {
        if fd == sys::E_NOT_FOUND {
            w.put(command);
            w.put(b": ");
            w.put(path);
            w.put(b": not found (error -5)\r\n");
        } else if fd == sys::E_INVALID_ARGUMENT {
            w.put(b"error: invalid path (error -1)\r\n");
        } else {
            w.put(b"error: open failed (error ");
            w.put_i64(fd);
            w.put(b")\r\n");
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
            w.put(&slice[..result as usize]);
            continue;
        }
        if result < 0 {
            w.put(b"error: read failed (error ");
            w.put_i64(result);
            w.put(b")\r\n");
        }
        break;
    }
    let _ = sys::close(fd as u64);
}

fn cmd_copy(w: &mut Writer, argument: &[u8], command: &[u8]) {
    let Some((source, destination)) = split_two(argument) else {
        print_usage(w, command, b"<source> <dest>");
        return;
    };
    let source_fd = sys::open(source);
    if source_fd < 0 {
        print_error(w, command, source_fd);
        return;
    }
    let dest_fd = sys::open_flags(
        destination,
        sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC,
    );
    if dest_fd < 0 {
        let _ = sys::close(source_fd as u64);
        print_error(w, command, dest_fd);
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
            print_error(w, command, count);
            break 'read;
        }
        let mut written = 0usize;
        while written < count as usize {
            let result = sys::write(dest_fd as u64, &slice[written..count as usize]);
            if result <= 0 {
                print_error(w, command, if result < 0 { result } else { sys::E_IO });
                break 'read;
            }
            written += result as usize;
        }
    }
    let _ = sys::close(source_fd as u64);
    let _ = sys::close(dest_fd as u64);
}

fn cmd_simple<F: Fn(&[u8]) -> i64>(w: &mut Writer, argument: &[u8], command: &[u8], operation: F) {
    if argument.is_empty() {
        print_usage(w, command, b"<path>");
        return;
    }
    let result = operation(argument);
    if result < 0 {
        print_error(w, command, result);
    }
}

fn cmd_rename(w: &mut Writer, argument: &[u8], command: &[u8]) {
    let Some((old, new)) = split_two(argument) else {
        print_usage(w, command, b"<old> <new>");
        return;
    };
    let result = sys::rename(old, new);
    if result < 0 {
        print_error(w, command, result);
    }
}

fn cmd_write(w: &mut Writer, argument: &[u8], command: &[u8]) {
    if argument.is_empty() {
        print_usage(w, command, b"<file> <text>");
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
        print_usage(w, command, b"<file> <text>");
        return;
    }
    let fd = sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd < 0 {
        print_error(w, command, fd);
        return;
    }
    if !text.is_empty() {
        let result = sys::write(fd as u64, text);
        if result < 0 {
            print_error(w, command, result);
        } else if result as usize != text.len() {
            print_error(w, command, sys::E_IO);
        }
    }
    let _ = sys::close(fd as u64);
}

fn cmd_cd(w: &mut Writer, argument: &[u8], command: &[u8]) {
    let path: &[u8] = if argument.is_empty() { b"/" } else { argument };
    let result = sys::chdir(path);
    if result < 0 {
        print_error(w, command, result);
    }
}

fn cmd_mem(w: &mut Writer) {
    let info = fill_info();
    if info.free_frames == u64::MAX {
        print_info_error(w, -1);
        return;
    }
    w.put(b"mem free-frames=");
    w.put_u64(info.free_frames);
    w.put(b" total-frames=");
    w.put_u64(info.total_frames);
    w.put(b" allocated-frames=");
    w.put_u64(info.allocated_frames);
    w.put(b" heap-in-use=");
    w.put_u64(info.heap_in_use_bytes);
    w.put(b" heap-mapped=");
    w.put_u64(info.heap_mapped_bytes);
    w.put(b" serial-dropped=");
    w.put_u64(info.serial_dropped);
    w.crlf();
}

fn cmd_uptime(w: &mut Writer) {
    let info = fill_info();
    if info.free_frames == u64::MAX {
        print_info_error(w, -1);
        return;
    }
    let tick_hz = if info.tick_hz == 0 { 100 } else { info.tick_hz };
    let seconds = info.ticks / tick_hz;
    let tenths = ((info.ticks % tick_hz) * 10) / tick_hz;
    w.put(b"uptime ticks=");
    w.put_u64(info.ticks);
    w.put(b" approx-seconds=");
    w.put_u64(seconds);
    w.put_byte(b'.');
    w.put_u64(tenths);
    w.put(b" idle-halts=");
    w.put_u64(info.idle_halts);
    w.put(b" console-blocks=");
    w.put_u64(info.console_blocks);
    w.put(b" console-overflow=");
    w.put_u64(info.console_overflow);
    w.put(b" console-pushed=");
    w.put_u64(info.console_pushed);
    w.put(b" shell-restarts=");
    w.put_u64(info.shell_restarts);
    w.put(b" max-restarts=");
    w.put_u64(info.max_shell_restarts);
    w.crlf();
}

/// Gate-only syscall error-contract hook: bad lengths, bad user pointers,
/// short buffers and directory EOF through the real syscall boundary.
fn cmd_syscheck(w: &mut Writer) {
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
        && sysinfo_valid == core::mem::size_of::<SysInfo>() as i64
        && block9_denied == -1
        && block_test_denied == -1;
    w.put(b"syscheck readdir-eof=");
    w.put_i64(readdir_eof);
    w.put(b" readdir-zero=");
    w.put_i64(readdir_zero);
    w.put(b" readdir-small=");
    w.put_i64(readdir_small);
    w.put(b" readdir-badptr=");
    w.put_i64(readdir_badptr);
    w.put(b" sysinfo-short=");
    w.put_i64(sysinfo_short);
    w.put(b" sysinfo-badptr=");
    w.put_i64(sysinfo_badptr);
    w.put(b" console-badptr=");
    w.put_i64(console_badptr);
    w.put(b" console-long=");
    w.put_i64(console_long);
    w.put(b" valid=");
    w.put_i64(sysinfo_valid);
    w.put(b" block9=");
    w.put_i64(block9_denied);
    w.put(b" block7f00=");
    w.put_i64(block_test_denied);
    w.put(b" pass=");
    w.put(if pass { b"yes" } else { b"no" });
    w.crlf();
}

fn put_kill_reason(w: &mut Writer, code: u64) {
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
        13 => b"killed-by-parent",
        _ => b"unknown",
    };
    w.put(reason);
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

/// Build the `/disk/bin/<command>` path and NUL-terminated argv strings in the
/// static request slot. Returns false after printing the same validation error
/// the serial shell prints.
fn prepare_disk_program(
    w: &mut Writer,
    line: &[u8],
    start: usize,
    end: usize,
    command: &[u8],
) -> bool {
    if command_has_parent_component(command) {
        w.put(b"error: invalid command name: ");
        w.put(command);
        w.put(b" (parent-directory component not allowed)\r\n");
        return false;
    }
    let prefix: &[u8] = b"/disk/bin/";
    if prefix.len() + command.len() > 128 || command.len() > 128 {
        w.put(b"error: command name too long\r\n");
        return false;
    }
    let req = spawn_req();
    *req = SpawnRequest::EMPTY;
    req.command_len = command.len();
    let mut index = 0usize;
    while index < command.len() {
        req.command[index] = command[index];
        index += 1;
    }
    let mut path_len = 0usize;
    index = 0;
    while index < prefix.len() {
        req.path[path_len] = prefix[index];
        path_len += 1;
        index += 1;
    }
    index = 0;
    while index < command.len() {
        req.path[path_len] = command[index];
        path_len += 1;
        index += 1;
    }
    req.path_len = path_len;
    let strings_base = req.strings.as_mut_ptr() as u64;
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
            w.put(b"error: too many arguments (max 8 tokens)\r\n");
            return false;
        }
        let token_start = cursor;
        while cursor < end && line[cursor] != b' ' {
            cursor += 1;
        }
        let token = &line[token_start..cursor];
        if store + token.len() + 1 > req.strings.len() {
            w.put(b"error: arguments too long\r\n");
            return false;
        }
        req.argv[argc] = strings_base + store as u64;
        let mut token_index = 0usize;
        while token_index < token.len() {
            req.strings[store] = token[token_index];
            store += 1;
            token_index += 1;
        }
        req.strings[store] = 0;
        store += 1;
        argc += 1;
    }
    req.argc = argc;
    true
}

/// Path of the prepared spawn request (valid until the next host_execute).
pub fn spawn_path() -> &'static [u8] {
    let req = spawn_req();
    // SAFETY: the path bytes live in the static request slot.
    unsafe { core::slice::from_raw_parts(req.path.as_ptr(), req.path_len) }
}

/// argv of the prepared spawn request (pointers into its static strings).
pub fn spawn_argv() -> &'static [u64] {
    let req = spawn_req();
    // SAFETY: the argv array lives in the static request slot.
    unsafe { core::slice::from_raw_parts(req.argv.as_ptr(), req.argc) }
}

/// Command token of the prepared spawn request.
pub fn spawn_command() -> &'static [u8] {
    let req = spawn_req();
    // SAFETY: the command bytes live in the static request slot.
    unsafe { core::slice::from_raw_parts(req.command.as_ptr(), req.command_len) }
}

/// Print the serial shell's spawn-failure message for `code` after a failed
/// `SYS_SPAWN_STDIO` (or a missing `/disk/bin/<command>`).
pub fn print_spawn_error(out: &mut dyn Out, code: i64) {
    let mut w = Writer::new(out);
    let command = spawn_command();
    if code == sys::E_NOT_FOUND {
        w.put(b"error: unknown command: ");
        w.put(command);
        w.put(b" (error -5)\r\n");
        w.put(b"type 'help' for built-in commands\r\n");
    } else {
        w.put(b"error: spawn ");
        w.put(command);
        w.put(b" (error ");
        w.put_i64(code);
        w.put(b")\r\n");
    }
}

/// Reason name for a killed status (crash bits 5:0), shared with the shell.
pub fn kill_reason(status: u64) -> &'static [u8] {
    match status & CRASH_REASON_MASK {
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
        13 => b"killed-by-parent",
        _ => b"unknown",
    }
}

/// Print a child status exactly like the serial shell: zero prints nothing, a
/// non-zero exit prints `exit status <n>`, and a killed status prints
/// `killed: <reason>`.
pub fn print_status(out: &mut dyn Out, status: u64) {
    let mut w = Writer::new(out);
    if status & CRASH_STATUS_BASE != 0 {
        w.put(b"killed: ");
        put_kill_reason(&mut w, status & CRASH_REASON_MASK);
        w.crlf();
    } else if status != 0 {
        w.put(b"exit status ");
        w.put_u64(status);
        w.crlf();
    }
}

/// Single-line status label for Terminal logs (no trailing CRLF).
pub fn print_status_label(out: &mut dyn Out, status: u64) {
    let mut w = Writer::new(out);
    if status & CRASH_STATUS_BASE != 0 {
        w.put(b"killed: ");
        put_kill_reason(&mut w, status & CRASH_REASON_MASK);
    } else if status != 0 {
        w.put(b"exit status ");
        w.put_u64(status);
    } else {
        w.put(b"exit 0");
    }
}

fn run_disk_program(
    w: &mut Writer,
    line: &[u8],
    start: usize,
    end: usize,
    command: &[u8],
) {
    if !prepare_disk_program(w, line, start, end, command) {
        return;
    }
    let req = spawn_req();
    if req.argc == 0 {
        return;
    }
    let path = spawn_path();
    let argv = spawn_argv();
    let pid = sys::spawn(path, argv);
    if pid < 0 {
        print_spawn_error(&mut *w.out, pid);
        return;
    }
    let mut status = 0u64;
    let waited = sys::wait(pid as u64, &mut status as *mut u64 as u64);
    if waited < 0 {
        print_error(w, b"wait", waited);
        return;
    }
    print_status(&mut *w.out, status);
}

fn parse_decimal(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut value = 0u64;
    for byte in bytes {
        if *byte < b'0' || *byte > b'9' {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((*byte - b'0') as u64)?;
    }
    Some(value)
}

/// M4H Terminal in-process `args` command. Until kernel stdin/stdout routing
/// exists, the hosted shell prints the same argument line as `/disk/bin/args`
/// so `args` output is visible inside the Terminal window.
fn cmd_args(w: &mut Writer, argument: &[u8]) {
    let mut tokens: [&[u8]; 8] = [b""; 8];
    let mut count = 1usize;
    tokens[0] = b"args";
    let mut cursor = 0usize;
    let mut too_many = false;
    while cursor < argument.len() {
        while cursor < argument.len() && argument[cursor] == b' ' {
            cursor += 1;
        }
        if cursor >= argument.len() {
            break;
        }
        let start = cursor;
        while cursor < argument.len() && argument[cursor] != b' ' {
            cursor += 1;
        }
        if count >= 8 {
            too_many = true;
            break;
        }
        tokens[count] = &argument[start..cursor];
        count += 1;
    }
    if too_many {
        w.put(b"error: too many arguments (max 8 tokens)\r\n");
        return;
    }
    w.put(b"FORGEFRAME: m3e user args argc=");
    w.put_u64(count as u64);
    w.put(b" argv=");
    let mut index = 0usize;
    while index < count {
        if index != 0 {
            w.put_byte(b' ');
        }
        w.put(tokens[index]);
        index += 1;
    }
    w.crlf();
    let mut exit_status = 0u64;
    let mut index = 1usize;
    while index < count {
        let token = tokens[index];
        if token.starts_with(b"exit=") {
            match parse_decimal(&token[5..]) {
                Some(value) => exit_status = value,
                None => {
                    w.put(b"FORGEFRAME: m3e user args error=bad-exit\r\n");
                    return;
                }
            }
        }
        index += 1;
    }
    if exit_status != 0 {
        w.put(b"exit status ");
        w.put_u64(exit_status);
        w.crlf();
    }
}

fn dispatch(out: &mut dyn Out, line: &[u8], host_args: bool, host: bool) -> HostResult {
    let mut w = Writer::new(out);
    let mut start = 0usize;
    while start < line.len() && line[start] == b' ' {
        start += 1;
    }
    let mut end = line.len();
    while end > start && line[end - 1] == b' ' {
        end -= 1;
    }
    if start == end {
        return HostResult::Done(Outcome::Continue);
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
        cmd_help(&mut w);
    } else if bytes_equal(command, b"ver") {
        w.put(b"Forgeframe version 0.3 (M3B) x86_64\r\n");
    } else if bytes_equal(command, b"uname") {
        w.put(b"Forgeframe uname: Forgeframe 0.3 M3B x86_64\r\n");
    } else if bytes_equal(command, b"echo") {
        w.put(argument);
        w.crlf();
    } else if bytes_equal(command, b"dir") || bytes_equal(command, b"ls") {
        cmd_dir(&mut w, argument, command);
    } else if bytes_equal(command, b"type") {
        cmd_type(&mut w, argument, b"type");
    } else if bytes_equal(command, b"cat") {
        cmd_type(&mut w, argument, b"cat");
    } else if bytes_equal(command, b"copy") || bytes_equal(command, b"cp") {
        cmd_copy(&mut w, argument, command);
    } else if bytes_equal(command, b"del") || bytes_equal(command, b"rm") {
        cmd_simple(&mut w, argument, command, sys::unlink);
    } else if bytes_equal(command, b"md") || bytes_equal(command, b"mkdir") {
        cmd_simple(&mut w, argument, command, sys::mkdir);
    } else if bytes_equal(command, b"rd") || bytes_equal(command, b"rmdir") {
        cmd_simple(&mut w, argument, command, sys::rmdir);
    } else if bytes_equal(command, b"ren") || bytes_equal(command, b"mv") {
        cmd_rename(&mut w, argument, command);
    } else if bytes_equal(command, b"write") {
        cmd_write(&mut w, argument, command);
    } else if bytes_equal(command, b"cd") {
        cmd_cd(&mut w, argument, command);
    } else if bytes_equal(command, b"cls") || bytes_equal(command, b"clear") {
        w.put(b"\x1b[2J\x1b[H");
    } else if bytes_equal(command, b"mem") {
        cmd_mem(&mut w);
    } else if bytes_equal(command, b"uptime") {
        cmd_uptime(&mut w);
    } else if bytes_equal(command, b"exit") {
        return HostResult::Done(Outcome::Exit);
    } else if bytes_equal(command, b"syscheck") {
        // Gate-only syscall error-contract hook. Not listed in help.
        cmd_syscheck(&mut w);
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
    } else if host_args && bytes_equal(command, b"args") {
        cmd_args(&mut w, argument);
    } else if host {
        if !prepare_disk_program(&mut w, line, start, end, command) {
            return HostResult::Done(Outcome::Continue);
        }
        if spawn_req().argc == 0 {
            return HostResult::Done(Outcome::Continue);
        }
        return HostResult::Spawn;
    } else {
        run_disk_program(&mut w, line, start, end, command);
    }
    HostResult::Done(Outcome::Continue)
}

pub fn execute(out: &mut dyn Out, line: &[u8], host_args: bool) -> Outcome {
    match dispatch(out, line, host_args, false) {
        HostResult::Done(outcome) => outcome,
        HostResult::Spawn => Outcome::Continue,
    }
}

/// M4L-3 host entry point: built-ins run in-process; a disk program returns
/// `HostResult::Spawn` with the request available from `spawn_path`/`spawn_argv`.
pub fn host_execute(out: &mut dyn Out, line: &[u8]) -> HostResult {
    dispatch(out, line, true, true)
}
