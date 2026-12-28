//! Forgeframe M4H Terminal app (`/disk/bin/terminal`).
//!
//! A toolkit window that hosts the shared `shell_core` command engine. Output
//! goes into an in-window scrollback buffer drawn with the embedded Forgeframe
//! Console font at the current display scale. Input comes from focused-window
//! `MSG_INPUT` key events. Features: scrollback with the mouse wheel,
//! drag-selection over scrollback, Ctrl+Shift+C copy to an in-window clipboard
//! and Ctrl+Shift+V paste into the prompt. The compositor close request
//! (`MSG_WINDOW_CLOSE`) destroys the window and exits the app.
//!
//! M4L-3: disk programs run as direct children over two pipes. Terminal uses
//! `wait_event` (message queue + stdout pipe + pending stdin pipe) so the
//! window stays responsive while a child is quiet. Ctrl+C copies a selection
//! or kills the direct child; closing the window kills a running child.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "shell_core.rs"]
mod shell_core;
#[path = "clipboard.rs"]
mod clipboard;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use ui::app::{DamageList, WindowClient};
use ui::draw::{Canvas, Rect};
use ui::font::{self, Font};
use ui::scale;
use ui::theme::{self, Theme};
use ui::widgets::{ContextMenu, MENU_KEY_ACTIVATE, MENU_KEY_CONSUMED};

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

const WINDOW_ID: u64 = 1;
const TITLE: &[u8] = b"Terminal";
const MAX_COLS: usize = 64;
const MAX_LINES: usize = 512;
const MAX_LINE: usize = 256;
const CTX_W: i64 = 120;
const HINT: &[u8] = b"Ctrl+Shift+C copy  Ctrl+Shift+V paste  wheel: scrollback";
const PENDING_CAP: usize = 288;
const JOB_LOG_LINES_MAX: u32 = 64;

/// One running direct child and its two pipe ends. `in_fd` is Terminal's write
/// end for child stdin; `out_fd` is Terminal's read end for child output.
struct Job {
    active: bool,
    pid: u64,
    in_fd: i64,
    out_fd: i64,
    total: u64,
    eof_logged: bool,
    log_lines: u32,
    line: [u8; 160],
    line_len: usize,
    line_ok: bool,
    line_has: bool,
}

impl Job {
    const EMPTY: Self = Self {
        active: false,
        pid: 0,
        in_fd: -1,
        out_fd: -1,
        total: 0,
        eof_logged: false,
        log_lines: 0,
        line: [0; 160],
        line_len: 0,
        line_ok: true,
        line_has: false,
    };
}

static mut JOB: Job = Job::EMPTY;
static mut IO_BUF: [u8; 4096] = [0; 4096];
static mut PENDING_IN: [u8; PENDING_CAP] = [0; PENDING_CAP];
static mut PENDING_LEN: usize = 0;

#[derive(Clone, Copy)]
struct Line {
    len: usize,
    bytes: [u8; MAX_COLS],
}

impl Line {
    const EMPTY: Self = Self {
        len: 0,
        bytes: [0; MAX_COLS],
    };
}

struct Term {
    lines: [Line; MAX_LINES],
    total_lines: u64,
    col: usize,
    input: [u8; MAX_LINE],
    input_len: usize,
    too_long: bool,
    reported: bool,
    scroll_back: usize,
    sel_active: bool,
    selecting: bool,
    sel_anchor_line: u64,
    sel_anchor_col: usize,
    sel_focus_line: u64,
    sel_focus_col: usize,
    status: [u8; 64],
    status_len: usize,
}

impl Term {
    const fn empty() -> Self {
        Self {
            lines: [Line::EMPTY; MAX_LINES],
            total_lines: 1,
            col: 0,
            input: [0; MAX_LINE],
            input_len: 0,
            too_long: false,
            reported: false,
            scroll_back: 0,
            sel_active: false,
            selecting: false,
            sel_anchor_line: 0,
            sel_anchor_col: 0,
            sel_focus_line: 0,
            sel_focus_col: 0,
            status: [0; 64],
            status_len: 0,
        }
    }

    fn current_slot(&self) -> usize {
        ((self.total_lines - 1) % MAX_LINES as u64) as usize
    }

    fn append_line(&mut self) {
        self.total_lines = self.total_lines.saturating_add(1);
        let slot = self.current_slot();
        self.lines[slot] = Line::EMPTY;
        self.col = 0;
    }

    fn clear_screen(&mut self) {
        let mut index = 0usize;
        while index < MAX_LINES {
            self.lines[index] = Line::EMPTY;
            index += 1;
        }
        self.total_lines = 1;
        self.col = 0;
        self.scroll_back = 0;
        self.sel_active = false;
        self.selecting = false;
    }

    fn out_byte(&mut self, byte: u8) {
        match byte {
            b'\r' => self.col = 0,
            b'\n' => self.append_line(),
            0x08 => self.col = self.col.saturating_sub(1),
            0x07 => {}
            0x09 => {}
            byte if byte >= 0x20 => {
                if self.col >= MAX_COLS {
                    self.append_line();
                }
                let slot = self.current_slot();
                let line = &mut self.lines[slot];
                if self.col >= line.len {
                    line.len = self.col + 1;
                }
                line.bytes[self.col] = byte;
                self.col += 1;
            }
            _ => {}
        }
    }

    fn out_bytes(&mut self, bytes: &[u8]) {
        let mut index = 0usize;
        while index < bytes.len() {
            let byte = bytes[index];
            if byte == 0x1b {
                // Minimal ANSI handling for `cls`: ESC [ 2 J and ESC [ H.
                if index + 2 < bytes.len() && bytes[index + 1] == b'[' {
                    let mut end = index + 2;
                    while end < bytes.len() && !(0x40..=0x7e).contains(&bytes[end]) {
                        end += 1;
                    }
                    if end < bytes.len() {
                        if bytes[end] == b'J' {
                            self.clear_screen();
                        } else if bytes[end] == b'H' {
                            self.col = 0;
                        }
                        index = end + 1;
                        continue;
                    }
                }
                index += 1;
                continue;
            }
            self.out_byte(byte);
            index += 1;
        }
    }
}

static mut TERM: Term = Term::empty();
static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;
static mut EXIT_REQUESTED: bool = false;
static mut MENU: ContextMenu = ContextMenu::new();
static mut PASTE_PENDING: bool = false;

fn term() -> &'static mut Term {
    // SAFETY: single-threaded user process; borrows stay short.
    unsafe { &mut *core::ptr::addr_of_mut!(TERM) }
}

fn menu() -> &'static mut ContextMenu {
    // SAFETY: single-threaded user process; borrows stay short.
    unsafe { &mut *core::ptr::addr_of_mut!(MENU) }
}

fn paste_pending() -> &'static mut bool {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(PASTE_PENDING) }
}

fn job() -> &'static mut Job {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(JOB) }
}

fn pending_len() -> usize {
    // SAFETY: single-threaded user process.
    unsafe { *core::ptr::addr_of!(PENDING_LEN) }
}

fn pending_bytes() -> &'static mut [u8; PENDING_CAP] {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(PENDING_IN) }
}

fn io_buffer() -> &'static mut [u8; 4096] {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(IO_BUF) }
}

fn pending_clear() {
    // SAFETY: single-threaded user process.
    unsafe {
        *core::ptr::addr_of_mut!(PENDING_LEN) = 0;
    }
}

fn exit_pending() -> bool {
    // SAFETY: single-threaded user process.
    unsafe { *core::ptr::addr_of!(EXIT_REQUESTED) }
}

fn request_exit() {
    // SAFETY: single-threaded user process.
    unsafe {
        *core::ptr::addr_of_mut!(EXIT_REQUESTED) = true;
    }
}

struct TermOut;

impl shell_core::Out for TermOut {
    fn write(&mut self, bytes: &[u8]) {
        term().out_bytes(bytes);
    }
}

static mut TERM_OUT: TermOut = TermOut;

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

fn put_hex_u64(value: u64) {
    put(b"0x");
    let mut digits = [0u8; 16];
    let mut count = 0usize;
    let mut v = value;
    loop {
        let digit = (v & 0xF) as u8;
        digits[count] = if digit < 10 { b'0' + digit } else { b'a' + digit - 10 };
        count += 1;
        v >>= 4;
        if v == 0 || count >= 16 {
            break;
        }
    }
    while count != 0 {
        count -= 1;
        put_byte(digits[count]);
    }
}

struct LogOut;

impl shell_core::Out for LogOut {
    fn write(&mut self, bytes: &[u8]) {
        put(bytes);
    }
}

fn term_out() -> &'static mut TermOut {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(TERM_OUT) }
}

fn log_status_label(status: u64) {
    put(b"FORGEFRAME: m4k terminal job-status ");
    let mut out = LogOut;
    shell_core::print_status_label(&mut out, status);
    put(b"\r\n");
}

fn log_job_line_flush() {
    let j = job();
    if j.line_ok && j.line_has && j.log_lines < JOB_LOG_LINES_MAX {
        let mut len = j.line_len;
        if len > 0 && j.line[len - 1] == b'\r' {
            len -= 1;
        }
        put(b"FORGEFRAME: m4k terminal job-line ");
        put(&j.line[..len]);
        put(b"\r\n");
        j.log_lines += 1;
    }
    j.line_len = 0;
    j.line_ok = true;
    j.line_has = false;
}

fn job_log_byte(byte: u8) {
    let j = job();
    if byte == b'\n' {
        log_job_line_flush();
        return;
    }
    if byte != b'\r' && (byte < 0x20 || byte > 0x7e) {
        j.line_ok = false;
    }
    if j.line_len < j.line.len() {
        j.line[j.line_len] = byte;
        j.line_len += 1;
    } else {
        j.line_ok = false;
    }
    if byte != b'\r' {
        j.line_has = true;
    }
}

fn close_out_fd() {
    let j = job();
    if j.out_fd >= 0 {
        let _ = sys::close(j.out_fd as u64);
        j.out_fd = -1;
    }
    if !j.eof_logged {
        j.eof_logged = true;
        log_job_line_flush();
        put(b"FORGEFRAME: m4k terminal job-eof total=");
        put_u64(j.total);
        put(b" scrollback=");
        put_u64(term().total_lines);
        put(b" cap=");
        put_u64(MAX_LINES as u64);
        put(b"\r\n");
    }
}

fn drain_output_ready() {
    let mut rounds = 0usize;
    while rounds < 4 {
        let fd = job().out_fd;
        if fd < 0 || !job().active {
            break;
        }
        let ready = sys::wait_event(None, &[fd], 0);
        if ready < 0 || (ready & 2) == 0 {
            break;
        }
        let count = sys::read(fd as u64, io_buffer());
        if count > 0 {
            let bytes = io_buffer();
            let n = count as usize;
            term().out_bytes(&bytes[..n]);
            let mut index = 0usize;
            while index < n {
                job_log_byte(bytes[index]);
                index += 1;
            }
            let j = job();
            j.total = j.total.saturating_add(count as u64);
            let total = j.total;
            put(b"FORGEFRAME: m4k terminal job-read bytes=");
            put_u64(count as u64);
            put(b" total=");
            put_u64(total);
            put(b"\r\n");
        } else if count == 0 {
            close_out_fd();
            break;
        } else {
            close_out_fd();
            break;
        }
        rounds += 1;
    }
}

fn flush_pending_input() {
    let mut rounds = 0usize;
    while rounds < 4 {
        let fd = job().in_fd;
        let plen = pending_len();
        if fd < 0 || plen == 0 {
            break;
        }
        let ready = sys::wait_event(None, &[fd], 0);
        if ready < 0 || (ready & 2) == 0 {
            break;
        }
        let result = sys::write(fd as u64, &pending_bytes()[..plen]);
        if result > 0 {
            let written = result as usize;
            put(b"FORGEFRAME: m4k terminal job-write bytes=");
            put_u64(result as u64);
            put(b"\r\n");
            let buf = pending_bytes();
            let left = plen - written;
            let mut index = 0usize;
            while index < left {
                buf[index] = buf[index + written];
                index += 1;
            }
            // SAFETY: single-threaded user process.
            unsafe {
                *core::ptr::addr_of_mut!(PENDING_LEN) = left;
            }
            rounds += 1;
        } else {
            // Broken pipe (child closed stdin) or error: discard input.
            let _ = sys::close(fd as u64);
            job().in_fd = -1;
            pending_clear();
            break;
        }
    }
}

fn finish_job(status: u64, print: bool) {
    let pid = job().pid;
    drain_output_ready();
    close_out_fd();
    let in_fd = job().in_fd;
    if in_fd >= 0 {
        let _ = sys::close(in_fd as u64);
        job().in_fd = -1;
    }
    pending_clear();
    put(b"FORGEFRAME: m4k terminal job-reap pid=");
    put_u64(pid);
    put(b" status=");
    put_hex_u64(status);
    put(b"\r\n");
    log_status_label(status);
    if print {
        let t = term();
        if t.col != 0 {
            t.out_bytes(b"\r\n");
        }
        shell_core::print_status(term_out(), status);
        t.out_bytes(shell_core::PROMPT);
    }
    put(b"FORGEFRAME: m4h terminal command-done\r\n");
    *job() = Job::EMPTY;
}

fn try_reap() {
    if !job().active {
        return;
    }
    let pid = job().pid;
    let mut status = 0u64;
    let result = sys::wait_nohang(pid, &mut status as *mut u64 as u64);
    if result == 0 {
        finish_job(status, true);
    }
}

fn p(value: i64) -> i64 {
    scale::px(value)
}

fn font_scale() -> i64 {
    scale::font_scale_at(1, scale::percent())
}

static mut WIN_W_PX: i64 = 0;
static mut WIN_H_PX: i64 = 0;

fn win_w() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_W_PX) };
    if runtime > 0 { runtime } else { p(560) }
}

fn win_h() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_H_PX) };
    if runtime > 0 { runtime } else { if scale::percent() >= 200 { p(280) } else { p(360) } }
}

fn pad() -> i64 {
    p(8)
}

fn footer_h() -> i64 {
    p(18)
}

fn cell_w() -> i64 {
    font::CELL_WIDTH * font_scale()
}

fn cell_h() -> i64 {
    font::CELL_HEIGHT * font_scale()
}

fn rows_now() -> usize {
    let inner = win_h() - 2 * pad() - footer_h();
    let rows = inner / cell_h().max(1);
    if rows < 1 {
        1
    } else {
        rows as usize
    }
}

fn max_scroll(t: &Term) -> usize {
    let rows = rows_now() as u64;
    t.total_lines.saturating_sub(rows) as usize
}

fn view_top(t: &Term) -> u64 {
    let rows = rows_now() as u64;
    if t.total_lines > rows {
        t.total_lines - rows - (t.scroll_back as u64).min(t.total_lines - rows)
    } else {
        0
    }
}

fn set_status(text: &[u8]) {
    let t = term();
    let count = text.len().min(t.status.len());
    t.status[..count].copy_from_slice(&text[..count]);
    t.status_len = count;
}

fn format_u64(mut value: u64, out: &mut [u8; 20]) -> usize {
    if value == 0 {
        out[0] = b'0';
        return 1;
    }
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    while value != 0 && count < 20 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    let mut index = 0usize;
    while count != 0 {
        count -= 1;
        out[index] = digits[count];
        index += 1;
    }
    index
}

// ---------------------------------------------------------------------------
// Line editing and commands
// ---------------------------------------------------------------------------

fn type_char(character: u8) {
    let t = term();
    t.status_len = 0;
    if !t.too_long && t.input_len < MAX_LINE {
        t.input[t.input_len] = character;
        t.input_len += 1;
        t.scroll_back = 0;
        t.out_byte(character);
    } else {
        t.too_long = true;
        if !t.reported {
            t.reported = true;
            t.out_bytes(b"\r\nerror: line too long (max 256) - line refused\r\n");
        }
    }
}

fn backspace_echo() {
    let t = term();
    if t.input_len != 0 {
        t.input_len -= 1;
        t.scroll_back = 0;
        t.out_bytes(b"\x08 \x08");
    }
}

fn submit_to_child(line: &[u8]) {
    // While a child runs, a submitted line becomes child stdin. The line is
    // queued with a trailing newline and written on a ready wakeup.
    let mut add = 0usize;
    let cap_ok = pending_len() + line.len() + 1 <= PENDING_CAP;
    if !cap_ok {
        return;
    }
    {
        let buf = pending_bytes();
        let mut start = pending_len();
        while add < line.len() {
            buf[start] = line[add];
            start += 1;
            add += 1;
        }
        buf[start] = b'\n';
        start += 1;
        // SAFETY: single-threaded user process.
        unsafe {
            *core::ptr::addr_of_mut!(PENDING_LEN) = start;
        }
    }
    put(b"FORGEFRAME: m4k terminal job-stdin bytes=");
    put_u64(add as u64 + 1);
    put(b"\r\n");
}

fn log_spawn_fail(ret: i64) {
    put(b"FORGEFRAME: m4k terminal job-spawn-fail path=");
    put(shell_core::spawn_path());
    put(b" ret=");
    put_i64(ret);
    put(b"\r\n");
}

fn log_spawn_error_line(ret: i64) {
    // Mirror the scrollback error to the serial gate log like job-line.
    put(b"FORGEFRAME: m4k terminal job-line error: spawn ");
    put(shell_core::spawn_command());
    put(b" (error ");
    put_i64(ret);
    put(b")\r\n");
}

fn start_program() {
    let path = shell_core::spawn_path();
    // Unknown commands report the existing error without creating pipes.
    let probe = sys::open(path);
    if probe < 0 {
        shell_core::print_spawn_error(term_out(), probe);
        log_spawn_fail(probe);
        put(b"FORGEFRAME: m4h terminal command-done\r\n");
        term().out_bytes(shell_core::PROMPT);
        return;
    }
    let _ = sys::close(probe as u64);
    let mut in_fds = [0u64; 2];
    let mut out_fds = [0u64; 2];
    if sys::pipe(&mut in_fds) != 0 {
        shell_core::print_spawn_error(term_out(), sys::E_IO);
        log_spawn_fail(sys::E_IO);
        put(b"FORGEFRAME: m4h terminal command-done\r\n");
        term().out_bytes(shell_core::PROMPT);
        return;
    }
    if sys::pipe(&mut out_fds) != 0 {
        let _ = sys::close(in_fds[0]);
        let _ = sys::close(in_fds[1]);
        shell_core::print_spawn_error(term_out(), sys::E_IO);
        log_spawn_fail(sys::E_IO);
        put(b"FORGEFRAME: m4h terminal command-done\r\n");
        term().out_bytes(shell_core::PROMPT);
        return;
    }
    let stdio = [in_fds[0] as i64, out_fds[1] as i64, out_fds[1] as i64];
    let pid = sys::spawn_stdio(shell_core::spawn_path(), shell_core::spawn_argv(), &stdio);
    if pid <= 0 {
        let _ = sys::close(in_fds[0]);
        let _ = sys::close(in_fds[1]);
        let _ = sys::close(out_fds[0]);
        let _ = sys::close(out_fds[1]);
        shell_core::print_spawn_error(term_out(), pid);
        log_spawn_fail(pid);
        log_spawn_error_line(pid);
        put(b"FORGEFRAME: m4h terminal command-done\r\n");
        term().out_bytes(shell_core::PROMPT);
        return;
    }
    // Close Terminal's copies of the child's ends right after spawn so EOF
    // and broken-pipe are observable.
    let _ = sys::close(in_fds[0]);
    let _ = sys::close(out_fds[1]);
    {
        let j = job();
        *j = Job::EMPTY;
        j.active = true;
        j.pid = pid as u64;
        j.in_fd = in_fds[1] as i64;
        j.out_fd = out_fds[0] as i64;
    }
    pending_clear();
    put(b"FORGEFRAME: m4k terminal job-start pid=");
    put_u64(pid as u64);
    put(b" path=");
    put(shell_core::spawn_path());
    put(b"\r\n");
}

fn submit_line() {
    let mut line = [0u8; MAX_LINE];
    let len: usize;
    let too_long: bool;
    {
        let t = term();
        len = t.input_len;
        too_long = t.too_long;
        if len != 0 {
            line[..len].copy_from_slice(&t.input[..len]);
        }
        t.out_bytes(b"\r\n");
        t.input_len = 0;
        t.too_long = false;
        t.reported = false;
        t.scroll_back = 0;
        t.status_len = 0;
    }
    if too_long {
        term().out_bytes(shell_core::PROMPT);
        return;
    }
    if job().active {
        if len != 0 {
            submit_to_child(&line[..len]);
        }
        return;
    }
    if len != 0 {
        put(b"FORGEFRAME: m4h terminal command=");
        put(&line[..len]);
        put(b"\r\n");
        match shell_core::host_execute(term_out(), &line[..len]) {
            shell_core::HostResult::Done(shell_core::Outcome::Exit) => {
                request_exit();
                return;
            }
            shell_core::HostResult::Done(shell_core::Outcome::Continue) => {
                put(b"FORGEFRAME: m4h terminal command-done\r\n");
                term().out_bytes(shell_core::PROMPT);
                return;
            }
            shell_core::HostResult::Spawn => {
                start_program();
                return;
            }
        }
    }
    term().out_bytes(shell_core::PROMPT);
}

fn cancel_line() {
    put(b"FORGEFRAME: m4j terminal shortcut name=ctrl-c action=cancel-line\r\n");
    {
        let t = term();
        t.out_bytes(b"^C\r\n");
        t.input_len = 0;
        t.too_long = false;
        t.reported = false;
        t.scroll_back = 0;
        t.status_len = 0;
    }
    term().out_bytes(shell_core::PROMPT);
}

fn kill_job_from_ctrl_c() {
    let pid = job().pid;
    let ret = sys::kill(pid);
    put(b"FORGEFRAME: m4k terminal job-kill pid=");
    put_u64(pid);
    put(b" ret=");
    put_i64(ret);
    put(b"\r\n");
    put(b"FORGEFRAME: m4j terminal shortcut name=ctrl-c action=kill pid=");
    put_u64(pid);
    put(b"\r\n");
    {
        let t = term();
        t.out_bytes(b"^C\r\n");
        t.input_len = 0;
        t.too_long = false;
        t.reported = false;
        t.scroll_back = 0;
        t.status_len = 0;
    }
    pending_clear();
    let in_fd = job().in_fd;
    if in_fd >= 0 {
        let _ = sys::close(in_fd as u64);
        job().in_fd = -1;
    }
}

fn feed_paste_byte(byte: u8) {
    if exit_pending() {
        return;
    }
    match byte {
        b'\r' => submit_line(),
        b'\n' => submit_line(),
        0x09 => {}
        byte if byte >= 0x20 && byte <= 0x7e => type_char(byte),
        _ => {}
    }
}

fn paste_clipboard() {
    term().scroll_back = 0;
    if !clipboard::init() || !clipboard::request(clipboard::MAX) {
        set_status(b"Clipboard is empty");
        return;
    }
    *paste_pending() = true;
}

/// Apply a clipboard reply from the compositor: feed the shared buffer into
/// the prompt exactly like a manual paste.
fn apply_clipboard_data(message: &sys::Message) -> bool {
    if !*paste_pending() {
        return false;
    }
    *paste_pending() = false;
    let len = (message.arg0 as usize)
        .min(clipboard::MAX)
        .min(clipboard::buffer().len());
    term().scroll_back = 0;
    put(b"FORGEFRAME: m4h terminal paste bytes=");
    put_u64(len as u64);
    put(b"\r\n");
    if len == 0 {
        set_status(b"Clipboard is empty");
        return true;
    }
    // Read the shared buffer byte by byte; the shared mapping stays live
    // until this app exits.
    let mut index = 0usize;
    while index < len && !exit_pending() {
        let byte = clipboard::buffer()[index];
        let next = if index + 1 < len {
            clipboard::buffer()[index + 1]
        } else {
            0
        };
        if byte == b'\r' && next == b'\n' {
            index += 1;
        }
        feed_paste_byte(byte);
        index += 1;
    }
    true
}

// ---------------------------------------------------------------------------
// Context menu
// ---------------------------------------------------------------------------

fn open_context(x: i64, y: i64) -> bool {
    menu().set_items(&[(b"Copy", true), (b"Paste", true), (b"Clear", true)]);
    let bounds = Rect::new(0, 0, win_w(), win_h());
    menu().open_at(x, y, p(CTX_W), p(24), p(10), bounds);
    put(b"FORGEFRAME: m4j terminal menu open kind=context x=");
    put_i64(x);
    put(b" y=");
    put_i64(y);
    put(b" items=3\r\n");
    true
}

fn close_context(reason: &[u8]) -> bool {
    if !menu().open {
        return false;
    }
    menu().close();
    put(b"FORGEFRAME: m4j terminal menu close reason=");
    put(reason);
    put(b"\r\n");
    true
}

fn clear_terminal() {
    let t = term();
    t.clear_screen();
    t.out_bytes(shell_core::PROMPT);
    put(b"FORGEFRAME: m4j terminal cleared\r\n");
}

fn trigger_context_item(index: usize) -> bool {
    menu().close();
    match index {
        0 => {
            put(b"FORGEFRAME: m4j terminal menu action=copy\r\n");
            copy_selection();
        }
        1 => {
            put(b"FORGEFRAME: m4j terminal menu action=paste\r\n");
            paste_clipboard();
        }
        2 => {
            put(b"FORGEFRAME: m4j terminal menu action=clear\r\n");
            clear_terminal();
        }
        _ => {}
    }
    true
}

// ---------------------------------------------------------------------------
// Selection, copy and scrollback
// ---------------------------------------------------------------------------

fn locate_cell(x: i64, y: i64) -> Option<(u64, usize)> {
    let pad_v = pad();
    let cw = cell_w().max(1);
    let ch = cell_h().max(1);
    let rows = rows_now();
    let t = term();
    let top = view_top(t);
    if x < pad_v || y < pad_v {
        return None;
    }
    let col = ((x - pad_v) / cw) as usize;
    let row = ((y - pad_v) / ch) as usize;
    if col >= MAX_COLS || row >= rows {
        return None;
    }
    let abs = top + row as u64;
    if abs >= t.total_lines {
        return None;
    }
    Some((abs, col))
}

fn start_selection(x: i64, y: i64) -> bool {
    let Some((abs, col)) = locate_cell(x, y) else {
        return false;
    };
    let t = term();
    t.sel_active = true;
    t.selecting = true;
    t.sel_anchor_line = abs;
    t.sel_anchor_col = col;
    t.sel_focus_line = abs;
    t.sel_focus_col = col;
    true
}

fn update_selection(x: i64, y: i64) -> bool {
    let pad_v = pad();
    let cw = cell_w().max(1);
    let ch = cell_h().max(1);
    let rows = rows_now();
    let t = term();
    if !t.selecting {
        return false;
    }
    let top = view_top(t);
    let col = ((x - pad_v).max(0) / cw).min((MAX_COLS - 1) as i64) as usize;
    let row = ((y - pad_v).max(0) / ch).min((rows - 1) as i64) as usize;
    let mut abs = top + row as u64;
    if abs >= t.total_lines {
        abs = t.total_lines - 1;
    }
    t.sel_focus_line = abs;
    t.sel_focus_col = col;
    true
}

fn selection_bounds() -> Option<(u64, usize, u64, usize)> {
    let t = term();
    if !t.sel_active {
        return None;
    }
    let anchor = (t.sel_anchor_line, t.sel_anchor_col);
    let focus = (t.sel_focus_line, t.sel_focus_col);
    if anchor <= focus {
        Some((anchor.0, anchor.1, focus.0, focus.1))
    } else {
        Some((focus.0, focus.1, anchor.0, anchor.1))
    }
}

fn cell_selected(abs: u64, col: usize) -> bool {
    let Some((sl, sc, el, ec)) = selection_bounds() else {
        return false;
    };
    let after_start = abs > sl || (abs == sl && col >= sc);
    let before_end = abs < el || (abs == el && col <= ec);
    after_start && before_end
}

fn copy_selection() {
    let Some((sl, sc, el, ec)) = selection_bounds() else {
        set_status(b"No selection");
        put(b"FORGEFRAME: m4h terminal copy bytes=0 lines=0\r\n");
        return;
    };
    let mut length = 0usize;
    let mut lines = 0usize;
    {
        let t = term();
        let buffer = clipboard::buffer_mut();
        let buffer_cap = buffer.len();
        let oldest = t.total_lines.saturating_sub(MAX_LINES as u64);
        let mut abs = sl;
        while abs <= el {
            if abs >= oldest && abs < t.total_lines {
                let line = t.lines[(abs % MAX_LINES as u64) as usize];
                let line_end = line.len.min(MAX_COLS);
                let start_col = if abs == sl { sc } else { 0 };
                let end_col = if abs == el {
                    ec.min(MAX_COLS - 1)
                } else {
                    MAX_COLS - 1
                };
                let from = start_col.min(line_end);
                let to = (end_col + 1).min(line_end);
                let mut col = from;
                while col < to {
                    if length < buffer_cap {
                        buffer[length] = line.bytes[col];
                        length += 1;
                    }
                    col += 1;
                }
                lines += 1;
            }
            if abs < el && length + 1 < buffer_cap {
                buffer[length] = b'\r';
                length += 1;
                buffer[length] = b'\n';
                length += 1;
            }
            abs += 1;
        }
    }
    let _ = clipboard::publish(length);
    put(b"FORGEFRAME: m4h terminal copy bytes=");
    put_u64(length as u64);
    put(b" lines=");
    put_u64(lines as u64);
    put(b"\r\n");
    let mut status = [0u8; 32];
    let prefix = b"Copied ";
    let mut count = 0usize;
    while count < prefix.len() {
        status[count] = prefix[count];
        count += 1;
    }
    let mut digits = [0u8; 20];
    let digits_len = format_u64(length as u64, &mut digits);
    let mut index = 0usize;
    while index < digits_len && count < status.len() - 6 {
        status[count] = digits[index];
        count += 1;
        index += 1;
    }
    for &byte in b" bytes" {
        if count < status.len() {
            status[count] = byte;
            count += 1;
        }
    }
    set_status(&status[..count]);
}

fn scroll_by(lines: i64) -> bool {
    let t = term();
    let limit = max_scroll(t) as i64;
    let next = (t.scroll_back as i64 + lines).clamp(0, limit) as usize;
    if next == t.scroll_back {
        return false;
    }
    t.scroll_back = next;
    put(b"FORGEFRAME: m4h terminal scroll offset=");
    put_u64(next as u64);
    put(b"\r\n");
    true
}

// ---------------------------------------------------------------------------
// Input decoding
// ---------------------------------------------------------------------------

fn decode_input(message: &sys::Message) -> sys::InputEvent {
    let kind = (message.arg0 & 0xffff_ffff) as u32;
    let mods = (message.arg0 >> 32) as u32;
    let code = (message.arg1 & 0xffff_ffff) as u32;
    let value = ((message.arg1 >> 32) as u32) as i32;
    let dx = ((message.arg2 & 0xffff_ffff) as u32) as i32;
    let dy = ((message.arg2 >> 32) as u32) as i32;
    sys::InputEvent {
        kind,
        mods,
        code,
        value,
        dx,
        dy,
        reserved: 0,
    }
}

fn scancode_char(code: u32, mods: u32) -> Option<u8> {
    let shift = mods & sys::MOD_SHIFT != 0;
    let lower = match code {
        0x1E => b'a',
        0x30 => b'b',
        0x2E => b'c',
        0x20 => b'd',
        0x12 => b'e',
        0x21 => b'f',
        0x22 => b'g',
        0x23 => b'h',
        0x17 => b'i',
        0x24 => b'j',
        0x25 => b'k',
        0x26 => b'l',
        0x32 => b'm',
        0x31 => b'n',
        0x18 => b'o',
        0x19 => b'p',
        0x10 => b'q',
        0x13 => b'r',
        0x1F => b's',
        0x14 => b't',
        0x16 => b'u',
        0x2F => b'v',
        0x11 => b'w',
        0x2D => b'x',
        0x15 => b'y',
        0x2C => b'z',
        0x39 => b' ',
        0x02 => b'1',
        0x03 => b'2',
        0x04 => b'3',
        0x05 => b'4',
        0x06 => b'5',
        0x07 => b'6',
        0x08 => b'7',
        0x09 => b'8',
        0x0A => b'9',
        0x0B => b'0',
        0x0C => b'-',
        0x0D => b'=',
        0x33 => b',',
        0x34 => b'.',
        0x35 => b'/',
        0x27 => b';',
        0x28 => b'\'',
        0x1A => b'[',
        0x1B => b']',
        0x2B => b'\\',
        0x29 => b'`',
        _ => return None,
    };
    if shift {
        match lower {
            b'a'..=b'z' => Some(lower - 32),
            b'1' => Some(b'!'),
            b'2' => Some(b'@'),
            b'3' => Some(b'#'),
            b'4' => Some(b'$'),
            b'5' => Some(b'%'),
            b'6' => Some(b'^'),
            b'7' => Some(b'&'),
            b'8' => Some(b'*'),
            b'9' => Some(b'('),
            b'0' => Some(b')'),
            b'-' => Some(b'_'),
            b'=' => Some(b'+'),
            b',' => Some(b'<'),
            b'.' => Some(b'>'),
            b'/' => Some(b'?'),
            b';' => Some(b':'),
            b'\'' => Some(b'"'),
            b'[' => Some(b'{'),
            b']' => Some(b'}'),
            b'\\' => Some(b'|'),
            b'`' => Some(b'~'),
            _ => Some(lower),
        }
    } else {
        Some(lower)
    }
}

fn handle_key(event: &sys::InputEvent) -> bool {
    if menu().open {
        let was_open = menu().open;
        let result = menu().handle_key(event.code);
        if result == MENU_KEY_ACTIVATE {
            if let Some(index) = menu().activation_index() {
                return trigger_context_item(index);
            }
            return true;
        }
        if result == MENU_KEY_CONSUMED {
            if was_open && !menu().open {
                put(b"FORGEFRAME: m4j terminal menu close reason=escape\r\n");
            }
            return true;
        }
        if menu().open {
            let _ = close_context(b"key");
        }
    }
    let mods = event.mods;
    if mods & sys::MOD_CTRL != 0 {
        if mods & sys::MOD_SHIFT != 0 {
            if event.code == 0x2E {
                put(b"FORGEFRAME: m4j terminal shortcut name=ctrl-shift-c action=copy\r\n");
                copy_selection();
                return true;
            }
            if event.code == 0x2F {
                put(b"FORGEFRAME: m4j terminal shortcut name=ctrl-shift-v action=paste\r\n");
                paste_clipboard();
                return true;
            }
        }
        if event.code == 0x2E {
            if term().sel_active {
                put(b"FORGEFRAME: m4j terminal shortcut name=ctrl-c action=copy\r\n");
                copy_selection();
                return true;
            }
            if job().active {
                kill_job_from_ctrl_c();
                return true;
            }
            cancel_line();
            return true;
        }
        if event.code == 0x2F {
            put(b"FORGEFRAME: m4j terminal shortcut name=ctrl-v action=paste\r\n");
            paste_clipboard();
            return true;
        }
        // Ctrl+A, Ctrl+X, Ctrl+S, Ctrl+Z and Ctrl+Y are not terminal
        // shortcuts: the prompt keeps its command semantics.
        return false;
    }
    if mods & sys::MOD_ALT != 0 {
        return false;
    }
    match event.code {
        0x1C => {
            submit_line();
            true
        }
        0x0E => {
            backspace_echo();
            true
        }
        0x0F => false,
        0x01 => {
            let t = term();
            if t.sel_active || t.selecting {
                t.sel_active = false;
                t.selecting = false;
                true
            } else {
                false
            }
        }
        0x149 => {
            let rows = rows_now() as i64;
            scroll_by((rows - 1).max(1))
        }
        0x151 => {
            let rows = rows_now() as i64;
            scroll_by(-(rows - 1).max(1))
        }
        code => {
            if let Some(character) = scancode_char(code, mods) {
                type_char(character);
                true
            } else {
                false
            }
        }
    }
}

fn handle_message(message: &sys::Message) -> bool {
    let event = decode_input(message);
    match event.kind {
        sys::INPUT_MOUSE_DOWN => {
            if event.code == sys::MOUSE_RIGHT {
                return open_context(event.dx as i64, event.dy as i64);
            }
            if event.code != 0 {
                return false;
            }
            if menu().open {
                if let Some(index) = menu().row_at(event.dx as i64, event.dy as i64) {
                    return trigger_context_item(index);
                }
                return close_context(b"outside-click");
            }
            start_selection(event.dx as i64, event.dy as i64)
        }
        sys::INPUT_MOUSE_MOVE => {
            if menu().open {
                return menu().hover_at(event.dx as i64, event.dy as i64);
            }
            let t = term();
            if !t.selecting {
                return false;
            }
            update_selection(event.dx as i64, event.dy as i64)
        }
        sys::INPUT_MOUSE_UP => {
            if menu().open {
                return false;
            }
            let t = term();
            if !t.selecting {
                return false;
            }
            update_selection(event.dx as i64, event.dy as i64);
            term().selecting = false;
            true
        }
        sys::INPUT_MOUSE_WHEEL => {
            let delta = -(event.value as i64) * 3;
            scroll_by(delta)
        }
        sys::INPUT_KEY_DOWN => handle_key(&event),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

fn draw_all(canvas: &mut Canvas, font: &Font, theme: &Theme) {
    canvas.clear(theme.color_field_bg);
    let rows = rows_now();
    let pad_v = pad();
    let cw = cell_w();
    let ch = cell_h();
    let fs = font_scale();
    let (top, total_lines, scroll_back, status_len) = {
        let t = term();
        let top = view_top(t);
        (top, t.total_lines, t.scroll_back, t.status_len)
    };
    let mut row = 0usize;
    while row < rows {
        let abs = top + row as u64;
        if abs >= total_lines {
            break;
        }
        let slot = (abs % MAX_LINES as u64) as usize;
        let line = {
            let t = term();
            t.lines[slot]
        };
        let y = pad_v + row as i64 * ch;
        let len = line.len.min(MAX_COLS);
        let mut any_selected = false;
        let mut col = 0usize;
        while col < len {
            if cell_selected(abs, col) {
                any_selected = true;
                break;
            }
            col += 1;
        }
        if any_selected {
            col = 0;
            while col < len {
                let selected = cell_selected(abs, col);
                let x = pad_v + col as i64 * cw;
                if selected {
                    canvas.fill_rect(x, y, cw, ch, theme.color_selection);
                }
                let color = if selected {
                    theme.color_selection_text
                } else {
                    theme.color_text
                };
                font::draw_text(
                    canvas,
                    font,
                    x,
                    y,
                    &line.bytes[col..col + 1],
                    fs,
                    color,
                );
                col += 1;
            }
        } else if len != 0 {
            font::draw_text(canvas, font, pad_v, y, &line.bytes[..len], fs, theme.color_text);
        }
        row += 1;
    }
    // Block cursor at the end of the input line while the view is at bottom.
    if scroll_back == 0 {
        let t = term();
        let abs = t.total_lines - 1;
        if abs >= top && abs < top + rows as u64 {
            let row = (abs - top) as usize;
            let x = pad_v + (t.col.min(MAX_COLS - 1)) as i64 * cw;
            let y = pad_v + row as i64 * ch;
            canvas.fill_rect(x, y, cw, ch, theme.color_cursor);
            let slot = (abs % MAX_LINES as u64) as usize;
            let line = t.lines[slot];
            if t.col < line.len.min(MAX_COLS) {
                font::draw_text(
                    canvas,
                    font,
                    x,
                    y,
                    &line.bytes[t.col..t.col + 1],
                    fs,
                    theme.color_field_bg,
                );
            }
        }
    }
    // Footer hint or status.
    let footer = footer_h();
    let fy = win_h() - footer;
    canvas.fill_rect(0, fy, win_w(), footer, theme.color_surface_alt);
    canvas.fill_rect(0, fy, win_w(), 1, theme.color_border);
    let text: &[u8] = {
        let t = term();
        if status_len != 0 {
            &t.status[..t.status_len]
        } else {
            HINT
        }
    };
    let color = if status_len != 0 {
        theme.color_text
    } else {
        theme.color_text_muted
    };
    let ty = fy + 1 + (footer - 1 - font::CELL_HEIGHT * fs).max(0) / 2;
    font::draw_text_clipped(
        canvas,
        font,
        pad_v,
        ty,
        text,
        fs,
        color,
        Rect::new(pad_v, fy + 1, (win_w() - 2 * pad_v).max(1), (footer - 1).max(1)),
    );
    if menu().open {
        menu().draw(canvas, font, theme);
    }
}

fn redraw(client: &mut WindowClient, font: &Font, theme: &Theme) {
    {
        let mut canvas = client.canvas();
        draw_all(&mut canvas, font, theme);
    }
    let mut damage = DamageList::new();
    damage.add(Rect::new(0, 0, win_w(), win_h()));
    let _ = client.flush_merged(&damage);
}

fn log_ready(font: &Font) {
    let rows = rows_now();
    put(b"FORGEFRAME: m4h terminal ready window=1 w=");
    put_u64(win_w() as u64);
    put(b" h=");
    put_u64(win_h() as u64);
    put(b" cols=");
    put_u64(MAX_COLS as u64);
    put(b" rows=");
    put_u64(rows as u64);
    put(b" scale=");
    put_u64(scale::percent() as u64);
    put(b" font=");
    put(if font.is_valid() { b"yes" } else { b"no" });
    put(b"\r\n");
}

fn run_terminal() -> ! {
    scale::set_percent(scale::from_sysinfo());
    let mut client = match WindowClient::create_default(WINDOW_ID, TITLE, true) {
        Ok(client) => client,
        Err(code) => {
            put(b"FORGEFRAME: m4h terminal create-failed ret=");
            put_i64(code);
            put(b"\r\n");
            sys::exit(2);
        }
    };
    unsafe {
        *core::ptr::addr_of_mut!(WIN_W_PX) = client.width;
        *core::ptr::addr_of_mut!(WIN_H_PX) = client.height;
    }
    let font = font::embedded_font();
    let mut theme = theme::DARK.scaled(scale::percent());
    let _ = clipboard::init();
    term().out_bytes(shell_core::PROMPT);
    redraw(&mut client, &font, &theme);
    log_ready(&font);

    loop {
        let mut dirty = false;
        let mut close_requested = false;
        let mut exit_now = false;
        let mut first = sys::Message::EMPTY;
        let mut fds = [0i64; 2];
        let mut nfds = 0usize;
        {
            let j = job();
            if j.active && j.out_fd >= 0 {
                fds[nfds] = j.out_fd;
                nfds += 1;
            }
            if j.active && j.in_fd >= 0 && pending_len() > 0 {
                fds[nfds] = j.in_fd;
                nfds += 1;
            }
        }
        let fade_active = menu().fade_active(&theme, sys::clock_ns());
        let fade_timeout = fade_active;
        let result = if fade_active {
            let deadline = sys::clock_ns().saturating_add(ui::motion::FRAME_NS);
            sys::wait_event_ns(Some(&mut first), &fds[..nfds], deadline)
        } else {
            let timeout = if job().active { 5 } else { u64::MAX };
            sys::wait_event(Some(&mut first), &fds[..nfds], timeout)
        };
        if fade_timeout && result == 0 {
            dirty = true;
        }
        if result < 0 {
            put(b"FORGEFRAME: m4h terminal recv-error ret=");
            put_i64(result);
            put(b"\r\n");
            sys::exit(4);
        }
        // Drain every pending message first, then redraw once for the whole
        // burst and send a single merged damage rectangle.
        let has_message = (result & 1) != 0;
        client.drain_pending(if has_message { Some(&first) } else { None }, &mut |message| {
            if message.kind == sys::MSG_PEER_GONE {
                put(b"FORGEFRAME: m4h terminal peer-gone\r\n");
                sys::exit(5);
            }
            if message.kind == sys::MSG_ACK {
                return false;
            }
            if message.kind == sys::MSG_WINDOW_CLOSE {
                close_requested = true;
                return true;
            }
            if message.kind == sys::MSG_POPUP_DISMISS {
                if close_context(b"focus-lost") {
                    dirty = true;
                }
                return false;
            }
            if message.kind == sys::MSG_CLIPBOARD_DATA {
                if apply_clipboard_data(message) {
                    dirty = true;
                }
                return false;
            }
            if message.kind == sys::MSG_THEME {
                theme = theme::resolved(message.arg0, message.arg1 as usize).scaled(scale::percent());
                let token = theme::accent_token(message.arg1 as usize);
                put(b"FORGEFRAME: m4j terminal theme name=");
                put(theme.name.as_bytes());
                put(b" accent=");
                put(token.name.as_bytes());
                put(b"\r\n");
                dirty = true;
                return false;
            }
            if message.kind == sys::MSG_INPUT {
                if handle_message(message) {
                    dirty = true;
                }
                if exit_pending() {
                    exit_now = true;
                    return true;
                }
            }
            false
        });
        if close_requested {
            let _ = close_context(b"close");
            put(b"FORGEFRAME: m4h terminal close-request window=1\r\n");
            if job().active {
                let pid = job().pid;
                let kill_ret = sys::kill(pid);
                put(b"FORGEFRAME: m4k terminal job-close pid=");
                put_u64(pid);
                put(b" kill=");
                put_i64(kill_ret);
                put(b"\r\n");
                pending_clear();
                let in_fd = job().in_fd;
                if in_fd >= 0 {
                    let _ = sys::close(in_fd as u64);
                    job().in_fd = -1;
                }
                close_out_fd();
                let mut status = 0u64;
                let mut reaped = false;
                let mut spins = 0usize;
                while spins < 60 {
                    let r = sys::wait_nohang(pid, &mut status as *mut u64 as u64);
                    if r == 0 {
                        reaped = true;
                        break;
                    }
                    if r < 0 {
                        break;
                    }
                    sys::sleep_ticks(1);
                    spins += 1;
                }
                if reaped {
                    put(b"FORGEFRAME: m4k terminal job-reap pid=");
                    put_u64(pid);
                    put(b" status=");
                    put_hex_u64(status);
                    put(b"\r\n");
                    log_status_label(status);
                    put(b"FORGEFRAME: m4h terminal command-done\r\n");
                }
                *job() = Job::EMPTY;
            }
            let ret = client.destroy_and_release();
            put(b"FORGEFRAME: m4h terminal window-destroy ret=");
            put_i64(ret);
            put(b"\r\n");
            sys::exit(0);
        }
        if exit_now {
            put(b"FORGEFRAME: m4h terminal exit\r\n");
            let ret = client.destroy_and_release();
            put(b"FORGEFRAME: m4h terminal window-destroy ret=");
            put_i64(ret);
            put(b"\r\n");
            sys::exit(0);
        }
        if job().active {
            let was_active = true;
            if nfds > 0 && (result & 2) != 0 {
                drain_output_ready();
                dirty = true;
            }
            flush_pending_input();
            try_reap();
            if was_active && !job().active {
                dirty = true;
            }
        }
        if dirty {
            redraw(&mut client, &font, &theme);
        }
    }
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    run_terminal()
}
