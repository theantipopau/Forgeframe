//! Forgeframe Milestone 3B built-in user-space shell.
//!
//! The kernel passes raw bytes through `read(0)`; this shell does all line
//! editing (echo, backspace, Enter, Ctrl+C, 64-byte maximum line). Commands are
//! built in only: no `exec`, no program loading from the filesystem, no pipes
//! or redirection.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;
use sys::SysInfo;

const MAX_LINE: usize = 64;
const CHUNK: usize = 64;
const PROMPT: &[u8] = b"forgeframe> ";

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

fn cmd_help() {
    put(b"Built-in commands (max line 64 bytes):\r\n");
    put(b"  help                  this list\r\n");
    put(b"  ver / uname           version information\r\n");
    put(b"  echo <text>           print text\r\n");
    put(b"  dir / ls              list RAM files\r\n");
    put(b"  type / cat <file>     print a RAM file\r\n");
    put(b"  cls / clear           clear the screen\r\n");
    put(b"  mem                   free frames and heap in use\r\n");
    put(b"  uptime                ticks, approximate seconds and counters\r\n");
    put(b"  exit                  leave the shell (supervisor restarts it)\r\n");
}

fn cmd_dir() {
    let mut buffer = core::mem::MaybeUninit::<[u8; CHUNK]>::uninit();
    let slice = unsafe {
        core::slice::from_raw_parts_mut(buffer.as_mut_ptr() as *mut u8, CHUNK)
    };
    let mut index = 0u64;
    loop {
        let result = sys::readdir(index, slice);
        if result > 0 {
            put(&slice[..result as usize]);
            crlf();
            index += 1;
            continue;
        }
        if result == 0 {
            break;
        }
        put(b"dir: error (error ");
        if result < 0 {
            put_byte(b'-');
            put_u64(result.unsigned_abs());
        } else {
            put_u64(result as u64);
        }
        put(b")\r\n");
        break;
    }
}

fn build_path(buffer: &mut [u8], arg: &[u8], command: &[u8]) -> Option<usize> {
    let mut length = 0usize;
    if arg.is_empty() {
        put(b"usage: ");
        put(command);
        put(b" <file>\r\n");
        return None;
    }
    if arg[0] != b'/' {
        buffer[0] = b'/';
        length = 1;
    }
    let mut index = 0usize;
    while index < arg.len() {
        if length >= buffer.len() {
            put(b"error: invalid path (error -1)\r\n");
            return None;
        }
        buffer[length] = arg[index];
        length += 1;
        index += 1;
    }
    if length == 0 || length > buffer.len() {
        put(b"error: invalid path (error -1)\r\n");
        return None;
    }
    Some(length)
}

fn cmd_type(arg: &[u8], command: &[u8]) {
    let mut path_storage = core::mem::MaybeUninit::<[u8; 64]>::uninit();
    let path_slice = unsafe {
        core::slice::from_raw_parts_mut(path_storage.as_mut_ptr() as *mut u8, 64)
    };
    let Some(length) = build_path(path_slice, arg, command) else {
        return;
    };
    let path = &path_slice[..length];
    let fd = sys::open(path);
    if fd < 0 {
        if fd == -5 {
            put(command);
            put(b": ");
            put(path);
            put(b": not found (error -5)\r\n");
        } else if fd == -1 {
            put(b"error: invalid path (error -1)\r\n");
        } else {
            put(b"error: open failed (error ");
            put_byte(b'-');
            put_u64(fd.unsigned_abs());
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
            put_byte(b'-');
            put_u64(result.unsigned_abs());
            put(b")\r\n");
        }
        break;
    }
    let _ = sys::close(fd as u64);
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
    let sysinfo_badptr = sys::sysinfo_raw(0x10 as *mut SysInfo, 104);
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
        cmd_dir();
    } else if bytes_equal(command, b"type") {
        cmd_type(argument, b"type");
    } else if bytes_equal(command, b"cat") {
        cmd_type(argument, b"cat");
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
        put(b"error: unknown command: ");
        put(command);
        crlf();
        put(b"type 'help' for built-in commands\r\n");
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
