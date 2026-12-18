//! Forgeframe M4A user-space compositor.
//!
//! Started by the supervisor before the shell when the boot profile asks for
//! the desktop. It owns the framebuffer mapping, a bounded window list with a
//! z-order, and damage-tracked redraw. Each window is backed by a client-owned
//! shared buffer passed through the compositor channel. No text is drawn yet;
//! text arrives with the shared toolkit in M4D.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use ui::draw::{Canvas, Rect as UiRect};
use ui::font::{self, Font};
use ui::theme;
use ui::widgets::TitleBar;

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

const DESKTOP_COLOR: u32 = 0x001b_2430;
const BORDER_COLOR: u32 = 0x00ff_8a3d;
const FOCUS_BORDER_COLOR: u32 = 0x00ff_ffff;
const TITLE_COLOR: u32 = 0x002b_3a4d;
const CURSOR_W: i64 = 12;
const CURSOR_H: i64 = 18;

const BORDER: i64 = 2;
const TITLE_H: i64 = 24;
const RADIUS: i64 = 8;
const MIN_W: i64 = 32;
const MIN_H: i64 = 24;
const MAX_W: i64 = 1024;
const MAX_H: i64 = 768;
const MAX_SHELL_W: i64 = 1920;
const MAX_SHELL_H: i64 = 1080;
const FLYOUT_RADIUS: i64 = 12;
const MAX_META: usize = 8;

const MAX_WINDOWS: usize = 64;
const MAX_DAMAGE: usize = 32;
const MAX_WORK: usize = 16;
const TITLE_MASK_ROW_WORDS: usize = 8;
const TITLE_MASK_ROWS: usize = 24;
const TITLE_MASK_WORDS: usize = TITLE_MASK_ROW_WORDS * TITLE_MASK_ROWS;
const TITLE_SCRATCH_W: usize = TITLE_MASK_ROW_WORDS * 64;
const TITLE_SCRATCH_H: usize = TITLE_H as usize;

static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

/// Buffer one log line and write it with a single syscall so lines from the
/// compositor and client processes never interleave mid-line on COM1.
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

#[derive(Clone, Copy)]
struct Display {
    base: u64,
    width: i64,
    height: i64,
    pitch: u64,
    bpp: u64,
    r_size: u64,
    r_shift: u64,
    g_size: u64,
    g_shift: u64,
    b_size: u64,
    b_shift: u64,
}

impl Display {
    const EMPTY: Self = Self {
        base: 0,
        width: 0,
        height: 0,
        pitch: 0,
        bpp: 0,
        r_size: 0,
        r_shift: 0,
        g_size: 0,
        g_shift: 0,
        b_size: 0,
        b_shift: 0,
    };

    fn pack(&self, r: u8, g: u8, b: u8) -> u32 {
        let channel = |value: u8, size: u64, shift: u64| -> u32 {
            if size == 0 {
                return 0;
            }
            let clamped = size.min(8);
            (((value as u32) >> (8 - clamped)) << shift) as u32
        };
        channel(r, self.r_size, self.r_shift)
            | channel(g, self.g_size, self.g_shift)
            | channel(b, self.b_size, self.b_shift)
    }

    fn write_pixel(&self, x: i64, y: i64, color: u32) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let bytes_per_pixel = self.bpp / 8;
        let offset = (y as u64) * self.pitch + (x as u64) * bytes_per_pixel;
        let address = (self.base + offset) as *mut u8;
        // SAFETY: the framebuffer mapping covers pitch*height bytes and x/y
        // were bounds-checked above; writes are volatile because the mapping
        // is uncached device memory.
        unsafe {
            match self.bpp {
                32 => core::ptr::write_volatile(address as *mut u32, color),
                24 => {
                    core::ptr::write_volatile(address, color as u8);
                    core::ptr::write_volatile(address.add(1), (color >> 8) as u8);
                    core::ptr::write_volatile(address.add(2), (color >> 16) as u8);
                }
                16 => core::ptr::write_volatile(address as *mut u16, color as u16),
                _ => {}
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Window {
    used: bool,
    owner: u64,
    id: u64,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    visible: bool,
    buffer_handle: u64,
    buffer_ptr: u64,
    buffer_size: u64,
    pointer_events: bool,
    shell: bool,
    flyout: bool,
    minimized: bool,
}

impl Window {
    const EMPTY: Self = Self {
        used: false,
        owner: 0,
        id: 0,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        visible: false,
        buffer_handle: 0,
        buffer_ptr: 0,
        buffer_size: 0,
        pointer_events: false,
        shell: false,
        flyout: false,
        minimized: false,
    };

    fn outer_w(&self) -> i64 {
        if self.shell {
            self.w
        } else {
            self.w + 2 * BORDER
        }
    }

    fn outer_h(&self) -> i64 {
        if self.shell {
            self.h
        } else {
            self.h + TITLE_H + 2 * BORDER
        }
    }
}

#[derive(Clone, Copy)]
struct Rect {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

impl Rect {
    const EMPTY: Self = Self { x: 0, y: 0, w: 0, h: 0 };
}

static mut DISPLAY: Display = Display::EMPTY;
static mut WINDOWS: [Window; MAX_WINDOWS] = [Window::EMPTY; MAX_WINDOWS];
static mut WINDOW_COUNT: usize = 0;
static mut DAMAGE: [Rect; MAX_DAMAGE] = [Rect::EMPTY; MAX_DAMAGE];
static mut DAMAGE_COUNT: usize = 0;
static mut FRAME_COUNT: u64 = 0;
static mut TOTAL_PIXELS: u64 = 0;
static mut IDLE_LOGGED: bool = false;
static mut FONT: Font<'static> = Font::fallback("uninit");
static mut TITLE_SCRATCH: [u32; TITLE_SCRATCH_W * TITLE_SCRATCH_H] =
    [0; TITLE_SCRATCH_W * TITLE_SCRATCH_H];
static mut TITLES: [[u8; 32]; MAX_WINDOWS] = [[0; 32]; MAX_WINDOWS];
static mut TITLE_LENS: [usize; MAX_WINDOWS] = [0; MAX_WINDOWS];
static mut TITLE_MASKS: [[u64; TITLE_MASK_WORDS]; MAX_WINDOWS] =
    [[0; TITLE_MASK_WORDS]; MAX_WINDOWS];
static mut TITLE_TEMP_MASK: [u64; TITLE_MASK_WORDS] = [0; TITLE_MASK_WORDS];
/// X offset of the 512 px title mask inside a wider window title bar (0 at
/// 100 percent). The mask always covers the right-aligned title text.
static mut TITLE_MASK_OFFSET: [i64; MAX_WINDOWS] = [0; MAX_WINDOWS];

struct UiState {
    focused_valid: bool,
    focused_owner: u64,
    focused_id: u64,
    cursor_x: i64,
    cursor_y: i64,
    drag_active: bool,
    drag_owner: u64,
    drag_id: u64,
    drag_dx: i64,
    drag_dy: i64,
    desktop_shown: bool,
    shortcut_key: u32,
    alt_down: bool,
    alt_pending: bool,
    alt_delivered: bool,
    alt_consumed: bool,
    alt_shortcut: bool,
    alt_code: u32,
    alt_down_mods: u32,
    win_down: bool,
    win_pending: bool,
    win_delivered: bool,
    win_consumed: bool,
    win_shortcut: bool,
    win_code: u32,
    win_down_mods: u32,
    pointer_valid: bool,
    pointer_owner: u64,
    pointer_id: u64,
    pointer_capture_valid: bool,
    pointer_capture_owner: u64,
    pointer_capture_id: u64,
}

impl UiState {
    const EMPTY: Self = Self {
        focused_valid: false,
        focused_owner: 0,
        focused_id: 0,
        cursor_x: 0,
        cursor_y: 0,
        drag_active: false,
        drag_owner: 0,
        drag_id: 0,
        drag_dx: 0,
        drag_dy: 0,
        desktop_shown: false,
        shortcut_key: 0,
        alt_down: false,
        alt_pending: false,
        alt_delivered: false,
        alt_consumed: false,
        alt_shortcut: false,
        alt_code: 0,
        alt_down_mods: 0,
        win_down: false,
        win_pending: false,
        win_delivered: false,
        win_consumed: false,
        win_shortcut: false,
        win_code: 0,
        win_down_mods: 0,
        pointer_valid: false,
        pointer_owner: 0,
        pointer_id: 0,
        pointer_capture_valid: false,
        pointer_capture_owner: 0,
        pointer_capture_id: 0,
    };
}

static mut UI: UiState = UiState::EMPTY;

#[derive(Clone, Copy)]
struct ShellState {
    owner: u64,
    ready: bool,
    dirty: bool,
    outstanding: u64,
}

static mut SHELL_STATE: ShellState = ShellState {
    owner: 0,
    ready: false,
    dirty: false,
    outstanding: 0,
};

static mut TEST_NOTIFY_ENABLED: bool = false;

fn test_notify_enabled() -> bool {
    // SAFETY: single-threaded user process; set once from the spawn case.
    unsafe { *core::ptr::addr_of!(TEST_NOTIFY_ENABLED) }
}

fn ui() -> &'static mut UiState {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(UI) }
}

fn shell_state() -> &'static mut ShellState {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(SHELL_STATE) }
}

fn shell_owner() -> u64 {
    shell_state().owner
}

fn mark_state_dirty() {
    shell_state().dirty = true;
}

fn send_shell_command(command: u64) {
    let owner = shell_owner();
    if owner == 0 {
        return;
    }
    let message = sys::Message {
        kind: sys::MSG_SHELL_COMMAND,
        flags: 0,
        sender_pid: 0,
        arg0: command,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let _ = sys::channel_send(owner, &message);
}

fn send_shell_dismiss(reason: u64) -> bool {
    let Some((owner, _id)) = visible_flyout() else {
        return false;
    };
    let message = sys::Message {
        kind: sys::MSG_SHELL_DISMISS,
        flags: 0,
        sender_pid: 0,
        arg0: reason,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let _ = sys::channel_send(owner, &message);
    true
}

fn visible_flyout() -> Option<(u64, u64)> {
    let count = *window_count();
    let mut index = count;
    while index != 0 {
        index -= 1;
        let window = windows()[index];
        if window.used && window.visible && window.shell && window.flyout {
            return Some((window.owner, window.id));
        }
    }
    None
}

fn find_shell_target(x: i64, y: i64) -> Option<usize> {
    let count = *window_count();
    let mut pass = 0usize;
    while pass < 2 {
        let mut index = count;
        while index != 0 {
            index -= 1;
            let window = windows()[index];
            if !window.used || !window.visible || !window.shell {
                continue;
            }
            if pass == 0 && !window.flyout {
                continue;
            }
            if pass == 1 && window.flyout {
                continue;
            }
            let lx = x - window.x;
            let ly = y - window.y;
            if lx >= 0 && ly >= 0 && lx < window.w && ly < window.h {
                if !window.flyout || in_rounded_r(lx, ly, window.w, window.h, FLYOUT_RADIUS) {
                    return Some(index);
                }
            }
        }
        pass += 1;
    }
    None
}

fn font() -> &'static Font<'static> {
    // SAFETY: single-threaded user process; FONT is initialised once in user_main.
    unsafe { &*core::ptr::addr_of!(FONT) }
}

fn font_mut() -> &'static mut Font<'static> {
    // SAFETY: single-threaded user process; written once in user_main.
    unsafe { &mut *core::ptr::addr_of_mut!(FONT) }
}

fn title_scratch() -> &'static mut [u32; TITLE_SCRATCH_W * TITLE_SCRATCH_H] {
    // SAFETY: single-threaded user process; used only while rebuilding one title.
    unsafe { &mut *core::ptr::addr_of_mut!(TITLE_SCRATCH) }
}

/// Render a window title with the shared toolkit `TitleBar` widget into a
/// bounded scratch canvas, then keep only a 1-bit text mask per window. This
/// keeps the compositor image small while still drawing titles with the toolkit.
fn clear_title(index: usize) {
    // SAFETY: single-threaded user process.
    unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            TITLES[index][byte] = 0;
            byte += 1;
        }
        TITLE_LENS[index] = 0;
        let mut word = 0usize;
        while word < TITLE_MASK_WORDS {
            TITLE_MASKS[index][word] = 0;
            word += 1;
        }
    }
}

fn move_title(from: usize, to: usize) {
    if from == to {
        return;
    }
    // SAFETY: single-threaded user process.
    unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            TITLES[to][byte] = TITLES[from][byte];
            byte += 1;
        }
        TITLE_LENS[to] = TITLE_LENS[from];
        TITLE_MASK_OFFSET[to] = TITLE_MASK_OFFSET[from];
        let mut word = 0usize;
        while word < TITLE_MASK_WORDS {
            TITLE_MASKS[to][word] = TITLE_MASKS[from][word];
            word += 1;
        }
    }
}

fn rebuild_title_mask(index: usize) {
    let window_w = windows()[index].w;
    let area_w = window_w.clamp(1, TITLE_SCRATCH_W as i64);
    let mask_offset = (window_w - area_w).max(0);
    // SAFETY: single-threaded user process.
    unsafe {
        TITLE_MASK_OFFSET[index] = mask_offset;
    }
    let mut title = [0u8; 32];
    // SAFETY: single-threaded user process.
    unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            title[byte] = TITLES[index][byte];
            byte += 1;
        }
    }
    let title_len = unsafe { TITLE_LENS[index].min(32) };
    let scratch = title_scratch();
    let mut clear = 0usize;
    while clear < scratch.len() {
        scratch[clear] = 0;
        clear += 1;
    }
    let mut canvas = Canvas::new(&mut scratch[..], TITLE_SCRATCH_W as i64, TITLE_SCRATCH_H as i64);
    let rect = UiRect::new(0, 0, area_w, TITLE_H);
    TitleBar::draw(
        &mut canvas,
        font(),
        &theme::DARK,
        rect,
        &title[..title_len],
    );
    let text_color = theme::DARK.color_title_text;
    // SAFETY: single-threaded user process.
    unsafe {
        let mut word = 0usize;
        while word < TITLE_MASK_WORDS {
            TITLE_MASKS[index][word] = 0;
            word += 1;
        }
        let mut row = 0usize;
        while row < TITLE_MASK_ROWS {
            let mut col = 0usize;
            while col < area_w as usize && col < TITLE_MASK_ROW_WORDS * 64 {
                if scratch[row * TITLE_SCRATCH_W + col] == text_color {
                    TITLE_MASKS[index][row * TITLE_MASK_ROW_WORDS + col / 64] |=
                        1u64 << (col % 64);
                }
                col += 1;
            }
            row += 1;
        }
    }
}

fn display() -> &'static Display {
    // SAFETY: single-threaded user process; set once before the event loop.
    unsafe { &*core::ptr::addr_of!(DISPLAY) }
}

fn windows() -> &'static mut [Window; MAX_WINDOWS] {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(WINDOWS) }
}

fn window_count() -> &'static mut usize {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(WINDOW_COUNT) }
}

fn damage() -> &'static mut [Rect; MAX_DAMAGE] {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(DAMAGE) }
}

fn damage_count() -> &'static mut usize {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(DAMAGE_COUNT) }
}

fn frame_count() -> &'static mut u64 {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(FRAME_COUNT) }
}

fn idle_logged() -> &'static mut bool {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(IDLE_LOGGED) }
}

fn total_pixels() -> &'static mut u64 {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(TOTAL_PIXELS) }
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn subtract_rect(rect: Rect, cut: Rect, out: &mut [Rect; MAX_WORK], count: &mut usize) {
    if !overlaps(rect, cut) {
        if *count < MAX_WORK {
            out[*count] = rect;
            *count += 1;
        }
        return;
    }
    let mut push = |x: i64, y: i64, w: i64, h: i64| {
        if w > 0 && h > 0 && *count < MAX_WORK {
            out[*count] = Rect { x, y, w, h };
            *count += 1;
        }
    };
    // Top strip.
    push(rect.x, rect.y, rect.w, cut.y - rect.y);
    // Bottom strip.
    push(
        rect.x,
        cut.y + cut.h,
        rect.w,
        (rect.y + rect.h) - (cut.y + cut.h),
    );
    let y0 = rect.y.max(cut.y);
    let y1 = (rect.y + rect.h).min(cut.y + cut.h);
    if y1 > y0 {
        // Left strip.
        push(rect.x, y0, cut.x - rect.x, y1 - y0);
        // Right strip.
        push(
            cut.x + cut.w,
            y0,
            (rect.x + rect.w) - (cut.x + cut.w),
            y1 - y0,
        );
    }
}

fn add_damage(x: i64, y: i64, w: i64, h: i64) {
    let screen = display();
    let mut x0 = x;
    let mut y0 = y;
    let mut x1 = x + w;
    let mut y1 = y + h;
    if x0 < 0 {
        x0 = 0;
    }
    if y0 < 0 {
        y0 = 0;
    }
    if x1 > screen.width {
        x1 = screen.width;
    }
    if y1 > screen.height {
        y1 = screen.height;
    }
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut work = [Rect::EMPTY; MAX_WORK];
    let mut work_count = 1usize;
    work[0] = Rect {
        x: x0,
        y: y0,
        w: x1 - x0,
        h: y1 - y0,
    };
    let existing_count = *damage_count();
    let mut index = 0usize;
    while index < existing_count {
        let cut = damage()[index];
        let mut next = [Rect::EMPTY; MAX_WORK];
        let mut next_count = 0usize;
        let mut piece = 0usize;
        while piece < work_count {
            subtract_rect(work[piece], cut, &mut next, &mut next_count);
            piece += 1;
        }
        if next_count == 0 {
            return;
        }
        work = next;
        work_count = next_count;
        index += 1;
    }
    let mut count = *damage_count();
    if count + work_count > MAX_DAMAGE {
        // Fallback: one full-screen rectangle is always correct and bounded.
        damage()[0] = Rect {
            x: 0,
            y: 0,
            w: screen.width,
            h: screen.height,
        };
        *damage_count() = 1;
        return;
    }
    let mut piece = 0usize;
    while piece < work_count {
        damage()[count] = work[piece];
        count += 1;
        piece += 1;
    }
    *damage_count() = count;
}

fn in_rounded(lx: i64, ly: i64, w: i64, h: i64) -> bool {
    in_rounded_r(lx, ly, w, h, RADIUS)
}

fn in_rounded_r(lx: i64, ly: i64, w: i64, h: i64, radius: i64) -> bool {
    if radius <= 0 {
        return true;
    }
    let r = radius;
    let check = |dx: i64, dy: i64| -> bool { dx * dx + dy * dy <= r * r };
    if lx < r && ly < r {
        return check(r - 1 - lx, r - 1 - ly);
    }
    if lx >= w - r && ly < r {
        return check(lx - (w - r), r - 1 - ly);
    }
    if lx < r && ly >= h - r {
        return check(r - 1 - lx, ly - (h - r));
    }
    if lx >= w - r && ly >= h - r {
        return check(lx - (w - r), ly - (h - r));
    }
    true
}

fn pack_color(screen: &Display, color: u32) -> u32 {
    screen.pack(
        ((color >> 16) & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        (color & 0xff) as u8,
    )
}

fn is_focused(window: &Window) -> bool {
    let state = ui();
    state.focused_valid && state.focused_owner == window.owner && state.focused_id == window.id
}

fn window_pixel(index: usize, window: &Window, px: i64, py: i64) -> u32 {
    let screen = display();
    let lx = px - window.x;
    let ly = py - window.y;
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    if lx < 0 || ly < 0 || lx >= outer_w || ly >= outer_h {
        return pack_color(screen, DESKTOP_COLOR);
    }
    if window.shell {
        if window.flyout && !in_rounded_r(lx, ly, window.w, window.h, FLYOUT_RADIUS) {
            return pack_color(screen, DESKTOP_COLOR);
        }
        let offset = ((ly as u64) * (window.w as u64) + lx as u64) * 4;
        if offset + 4 <= window.buffer_size {
            // SAFETY: the shell buffer is mapped for the whole window and the
            // offset was checked against the validated size.
            let value = unsafe {
                core::ptr::read_volatile((window.buffer_ptr + offset) as *const u32)
            };
            let r = ((value >> 16) & 0xff) as u8;
            let g = ((value >> 8) & 0xff) as u8;
            let b = (value & 0xff) as u8;
            return screen.pack(r, g, b);
        }
        return pack_color(screen, DESKTOP_COLOR);
    }
    if !in_rounded(lx, ly, outer_w, outer_h) {
        return pack_color(screen, DESKTOP_COLOR);
    }
    let border_color = if is_focused(window) {
        FOCUS_BORDER_COLOR
    } else {
        BORDER_COLOR
    };
    if lx < BORDER || lx >= outer_w - BORDER || ly < BORDER || ly >= outer_h - BORDER {
        return pack_color(screen, border_color);
    }
    if ly < BORDER + TITLE_H {
        let tx = lx - BORDER;
        let ty = ly - BORDER;
        let mask_x = unsafe { TITLE_MASK_OFFSET[index] };
        let mx = tx - mask_x;
        if mx >= 0 && ty >= 0 && mx < (TITLE_MASK_ROW_WORDS * 64) as i64 && ty < TITLE_H {
            let col = mx as usize;
            let row = ty as usize;
            if col < TITLE_MASK_ROW_WORDS * 64 {
                // SAFETY: single-threaded user process.
                let word = unsafe { TITLE_MASKS[index][row * TITLE_MASK_ROW_WORDS + col / 64] };
                if word & (1u64 << (col % 64)) != 0 {
                    return pack_color(screen, theme::DARK.color_title_text);
                }
            }
        }
        return pack_color(screen, TITLE_COLOR);
    }
    let cx = lx - BORDER;
    let cy = ly - BORDER - TITLE_H;
    if cx >= 0 && cy >= 0 && cx < window.w && cy < window.h {
        let offset = ((cy as u64) * (window.w as u64) + cx as u64) * 4;
        if offset + 4 <= window.buffer_size {
            // SAFETY: the client buffer is mapped read/write for the whole
            // window and the offset was checked against the validated size.
            let value = unsafe {
                core::ptr::read_volatile((window.buffer_ptr + offset) as *const u32)
            };
            let r = ((value >> 16) & 0xff) as u8;
            let g = ((value >> 8) & 0xff) as u8;
            let b = (value & 0xff) as u8;
            return screen.pack(r, g, b);
        }
    }
    pack_color(screen, border_color)
}

fn cursor_shape(lx: i64, ly: i64) -> bool {
    if lx < 0 || ly < 0 || lx >= CURSOR_W || ly >= CURSOR_H {
        return false;
    }
    let head = ly < 12 && lx <= ly;
    let tail = ly >= 8 && ly < CURSOR_H && lx >= 4 && lx <= 7;
    head || tail
}

fn cursor_pixel_at(lx: i64, ly: i64) -> Option<u32> {
    if !cursor_shape(lx, ly) {
        return None;
    }
    let edge = !cursor_shape(lx - 1, ly)
        || !cursor_shape(lx + 1, ly)
        || !cursor_shape(lx, ly - 1)
        || !cursor_shape(lx, ly + 1);
    Some(if edge { 0x0000_0000 } else { 0x00ff_ffff })
}

fn compose_base_pixel(px: i64, py: i64) -> u32 {
    let screen = display();
    let count = *window_count();
    // Base layer: topmost app window, or the desktop when Win+D is active.
    let mut base = pack_color(screen, DESKTOP_COLOR);
    if !ui().desktop_shown {
        let mut index = count;
        while index != 0 {
            index -= 1;
            let window = windows()[index];
            if !window.used || !window.visible || window.shell {
                continue;
            }
            if px >= window.x
                && py >= window.y
                && px < window.x + window.outer_w()
                && py < window.y + window.outer_h()
            {
                base = window_pixel(index, &window, px, py);
                break;
            }
        }
    }
    // Shell taskbar stays above app windows; flyouts stay above the taskbar.
    let mut pass = 0usize;
    while pass < 2 {
        let mut index = count;
        while index != 0 {
            index -= 1;
            let window = windows()[index];
            if !window.used || !window.visible || !window.shell {
                continue;
            }
            if pass == 0 && window.flyout {
                continue;
            }
            if pass == 1 && !window.flyout {
                continue;
            }
            let lx = px - window.x;
            let ly = py - window.y;
            if lx >= 0 && ly >= 0 && lx < window.w && ly < window.h {
                if window.flyout && !in_rounded_r(lx, ly, window.w, window.h, FLYOUT_RADIUS) {
                    continue;
                }
                return window_pixel(index, &window, px, py);
            }
        }
        pass += 1;
    }
    base
}

fn compose_pixel(px: i64, py: i64) -> u32 {
    let base = compose_base_pixel(px, py);
    let state = ui();
    if let Some(color) = cursor_pixel_at(px - state.cursor_x, py - state.cursor_y) {
        return pack_color(display(), color);
    }
    base
}

fn present() {
    let count = *damage_count();
    if count == 0 {
        return;
    }
    let screen = display();
    let mut pixels = 0u64;
    let mut index = 0usize;
    while index < count {
        let rect = damage()[index];
        let mut py = rect.y;
        while py < rect.y + rect.h {
            let mut px = rect.x;
            while px < rect.x + rect.w {
                let color = compose_pixel(px, py);
                screen.write_pixel(px, py, color);
                pixels += 1;
                px += 1;
            }
            py += 1;
        }
        index += 1;
    }
    *damage_count() = 0;
    *frame_count() += 1;
    *total_pixels() += pixels;
    *idle_logged() = false;
    put(b"FORGEFRAME: m4a compositor frame=");
    put_u64(*frame_count());
    put(b" windows=");
    put_u64(*window_count() as u64);
    put(b" damage_rects=");
    put_u64(count as u64);
    put(b" pixels-copied=");
    put_u64(pixels);
    put(b"\r\n");
}

fn find_window(owner: u64, id: u64) -> Option<usize> {
    let count = *window_count();
    let mut index = 0usize;
    while index < count {
        let window = windows()[index];
        if window.used && window.owner == owner && window.id == id {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn remove_window(index: usize) {
    let count = *window_count();
    if index >= count {
        return;
    }
    let mut current = index;
    while current + 1 < count {
        windows()[current] = windows()[current + 1];
        move_title(current + 1, current);
        current += 1;
    }
    windows()[count - 1] = Window::EMPTY;
    clear_title(count - 1);
    *window_count() = count - 1;
}

fn raise_window(index: usize) {
    let count = *window_count();
    if index + 1 >= count {
        return;
    }
    let window = windows()[index];
    let mut temp_title = [0u8; 32];
    // SAFETY: single-threaded user process.
    unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            temp_title[byte] = TITLES[index][byte];
            byte += 1;
        }
        let temp_len = TITLE_LENS[index];
        let mut word = 0usize;
        while word < TITLE_MASK_WORDS {
            TITLE_TEMP_MASK[word] = TITLE_MASKS[index][word];
            word += 1;
        }
        let mut current = index;
        while current + 1 < count {
            windows()[current] = windows()[current + 1];
            move_title(current + 1, current);
            current += 1;
        }
        windows()[count - 1] = window;
        byte = 0;
        while byte < 32 {
            TITLES[count - 1][byte] = temp_title[byte];
            byte += 1;
        }
        TITLE_LENS[count - 1] = temp_len;
        word = 0;
        while word < TITLE_MASK_WORDS {
            TITLE_MASKS[count - 1][word] = TITLE_TEMP_MASK[word];
            word += 1;
        }
    }
}

fn clamp_position(x: i64, y: i64, outer_w: i64, outer_h: i64) -> (i64, i64) {
    let screen = display();
    let max_x = (screen.width - outer_w).max(0);
    let max_y = (screen.height - outer_h).max(0);
    (x.clamp(0, max_x), y.clamp(0, max_y))
}

fn send_ack(owner: u64, id: u64, code: i64) {
    let message = sys::Message {
        kind: sys::MSG_ACK,
        flags: 0,
        sender_pid: 0,
        arg0: id,
        arg1: code as u64,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let result = sys::channel_send(owner, &message);
    if result != 0 {
        put(b"FORGEFRAME: m4a compositor ack-failed peer=");
        put_u64(owner);
        put(b" ret=");
        put_i64(result);
        put(b"\r\n");
    }
}

fn refuse_create(
    owner: u64,
    id: u64,
    handle: u64,
    code: i64,
    reason: &[u8],
    max: usize,
    close_handle: bool,
) {
    // Handle 0 is a valid passed handle when the table slot is zero, so close
    // whenever the message carried MSG_FLAG_PASS_HANDLE, not only handle != 0.
    if close_handle {
        let _ = sys::handle_close(handle);
    }
    put(b"FORGEFRAME: m4a compositor window-refused owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b" reason=");
    put(reason);
    if max != 0 {
        put(b" max=");
        put_u64(max as u64);
    }
    put(b" ret=");
    put_i64(code);
    put(b"\r\n");
    send_ack(owner, id, code);
}

fn handle_create(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let x = message.arg1 as i64;
    let y = message.arg2 as i64;
    let w = message.arg3 as i64;
    let h = message.arg4 as i64;
    let handle = message.handle;
    let shell = message.flags & sys::MSG_FLAG_SHELL != 0;
    let flyout = message.flags & sys::MSG_FLAG_SHELL_FLYOUT != 0;
    let initial_hidden = message.flags & sys::MSG_FLAG_INITIAL_HIDDEN != 0;
    let passed_handle = message.flags & sys::MSG_FLAG_PASS_HANDLE != 0;
    if (flyout && !shell) || !passed_handle || (shell && shell_owner() != owner) {
        refuse_create(owner, id, handle, -1, b"bad-request", 0, passed_handle);
        return;
    }
    if find_window(owner, id).is_some() {
        refuse_create(owner, id, handle, -1, b"duplicate-window", 0, true);
        return;
    }
    if *window_count() >= MAX_WINDOWS {
        refuse_create(owner, id, handle, -11, b"window-limit", MAX_WINDOWS, true);
        return;
    }
    let max_w = if shell { MAX_SHELL_W } else { MAX_W };
    let max_h = if shell { MAX_SHELL_H } else { MAX_H };
    if w < MIN_W || h < MIN_H || w > max_w || h > max_h {
        refuse_create(owner, id, handle, -1, b"bad-size", 0, true);
        return;
    }
    let screen = display();
    if shell {
        let mut shell_count = 0usize;
        let mut index = 0usize;
        let count = *window_count();
        while index < count {
            let window = windows()[index];
            if window.used && window.shell && window.owner == owner {
                shell_count += 1;
            }
            index += 1;
        }
        // M4F: scaled flyouts grow to 1280x1024 and the 200 percent taskbar
        // reaches 96 px; the shell surface cap still bounds all four surfaces.
        if shell_count >= 4 || (flyout && (w > 1280 || h > 1024)) || (!flyout && h > 128) {
            refuse_create(owner, id, handle, -11, b"shell-limit", 4, true);
            return;
        }
    }
    let outer_w = if shell { w } else { w + 2 * BORDER };
    let outer_h = if shell { h } else { h + TITLE_H + 2 * BORDER };
    if outer_w > screen.width || outer_h > screen.height {
        refuse_create(owner, id, handle, -1, b"screen-bounds", 0, true);
        return;
    }
    let needed = (w as u64) * (h as u64) * 4;
    let size = sys::shm_size(handle);
    if size < 0 || (size as u64) < needed {
        refuse_create(owner, id, handle, -1, b"bad-buffer", 0, true);
        return;
    }
    let buffer_ptr = sys::shm_map(handle);
    if buffer_ptr < 0 {
        refuse_create(owner, id, handle, -11, b"map-failed", MAX_WINDOWS + 8, true);
        return;
    }
    let (cx, cy) = clamp_position(x, y, outer_w, outer_h);
    let visible = if shell { !initial_hidden } else { true };
    let index = *window_count();
    windows()[index] = Window {
        used: true,
        owner,
        id,
        x: cx,
        y: cy,
        w,
        h,
        visible,
        buffer_handle: handle,
        buffer_ptr: buffer_ptr as u64,
        buffer_size: size as u64,
        pointer_events: message.flags & sys::MSG_FLAG_POINTER_EVENTS != 0,
        shell,
        flyout,
        minimized: false,
    };
    clear_title(index);
    *window_count() = index + 1;
    if !shell {
        mark_state_dirty();
    }
    if visible {
        add_damage(cx, cy, outer_w, outer_h);
        present();
    }
    put(b"FORGEFRAME: m4a compositor window-create owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b" x=");
    put_i64(cx);
    put(b" y=");
    put_i64(cy);
    put(b" w=");
    put_i64(w);
    put(b" h=");
    put_i64(h);
    put(b" outer=");
    put_i64(outer_w);
    put(b"x");
    put_i64(outer_h);
    put(b" z=");
    put_u64(index as u64);
    put(b"\r\n");
    send_ack(owner, id, 0);
}

fn handle_destroy(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let window = windows()[index];
    add_damage(window.x, window.y, window.outer_w(), window.outer_h());
    let _ = sys::shm_unmap(window.buffer_ptr);
    let _ = sys::handle_close(window.buffer_handle);
    forget_window_state(window.owner, window.id);
    if !window.shell {
        mark_state_dirty();
    }
    remove_window(index);
    present();
    put(b"FORGEFRAME: m4a compositor window-destroy owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b"\r\n");
    send_ack(owner, id, 0);
}

fn handle_move(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let mut window = windows()[index];
    let (nx, ny) = clamp_position(
        message.arg1 as i64,
        message.arg2 as i64,
        window.outer_w(),
        window.outer_h(),
    );
    if nx != window.x || ny != window.y {
        add_damage(window.x, window.y, window.outer_w(), window.outer_h());
        window.x = nx;
        window.y = ny;
        windows()[index] = window;
        add_damage(nx, ny, window.outer_w(), window.outer_h());
        present();
        put(b"FORGEFRAME: m4a compositor window-move owner=");
        put_u64(owner);
        put(b" id=");
        put_u64(id);
        put(b" x=");
        put_i64(nx);
        put(b" y=");
        put_i64(ny);
        put(b"\r\n");
    }
    send_ack(owner, id, 0);
}

fn handle_resize(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let w = message.arg1 as i64;
    let h = message.arg2 as i64;
    let mut window = windows()[index];
    if w < MIN_W || h < MIN_H || w > MAX_W || h > MAX_H {
        send_ack(owner, id, -1);
        return;
    }
    let needed = (w as u64) * (h as u64) * 4;
    if needed > window.buffer_size {
        send_ack(owner, id, -1);
        return;
    }
    let outer_w = w + 2 * BORDER;
    let outer_h = h + TITLE_H + 2 * BORDER;
    let screen = display();
    if outer_w > screen.width || outer_h > screen.height {
        send_ack(owner, id, -1);
        return;
    }
    add_damage(window.x, window.y, window.outer_w(), window.outer_h());
    let (nx, ny) = clamp_position(window.x, window.y, outer_w, outer_h);
    window.x = nx;
    window.y = ny;
    window.w = w;
    window.h = h;
    windows()[index] = window;
    rebuild_title_mask(index);
    add_damage(nx, ny, outer_w, outer_h);
    present();
    put(b"FORGEFRAME: m4a compositor window-resize owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b" w=");
    put_i64(w);
    put(b" h=");
    put_i64(h);
    put(b"\r\n");
    send_ack(owner, id, 0);
}

fn handle_raise(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let count = *window_count();
    if index + 1 < count {
        let window = windows()[index];
        add_damage(window.x, window.y, window.outer_w(), window.outer_h());
        raise_window(index);
        present();
    }
    put(b"FORGEFRAME: m4a compositor window-raise owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b" z=");
    put_u64((count - 1) as u64);
    put(b"\r\n");
    send_ack(owner, id, 0);
}

fn handle_show(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let visible = message.arg1 != 0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let mut window = windows()[index];
    if window.visible != visible {
        if !(window.shell && visible) {
            add_damage(window.x, window.y, window.outer_w(), window.outer_h());
        }
        window.visible = visible;
        if visible {
            window.minimized = false;
        }
        windows()[index] = window;
        if !window.shell {
            mark_state_dirty();
        }
        if !(window.shell && visible) {
            present();
        }
        put(b"FORGEFRAME: m4a compositor window-show owner=");
        put_u64(owner);
        put(b" id=");
        put_u64(id);
        put(b" visible=");
        put_u64(if visible { 1 } else { 0 });
        put(b"\r\n");
    }
    send_ack(owner, id, 0);
}

fn handle_set_title(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let words = [message.arg1, message.arg2, message.arg3, message.arg4];
    let mut title = [0u8; 32];
    let mut len = 0usize;
    let mut word = 0usize;
    while word < 4 {
        let bytes = words[word].to_le_bytes();
        let mut byte = 0usize;
        while byte < 8 {
            if bytes[byte] == 0 {
                break;
            }
            let position = word * 8 + byte;
            title[position] = bytes[byte];
            len = position + 1;
            byte += 1;
        }
        if len < word * 8 + 8 {
            break;
        }
        word += 1;
    }
    let window = windows()[index];
    if window.shell {
        send_ack(owner, id, 0);
        return;
    }
    // SAFETY: single-threaded user process.
    unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            TITLES[index][byte] = title[byte];
            byte += 1;
        }
        TITLE_LENS[index] = len;
    }
    rebuild_title_mask(index);
    add_damage(window.x + BORDER, window.y + BORDER, window.w, TITLE_H);
    present();
    mark_state_dirty();
    put(b"FORGEFRAME: m4d compositor title-set owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b" len=");
    put_u64(len as u64);
    put(b" title=");
    put(&title[..len]);
    put(b"\r\n");
    send_ack(owner, id, 0);
}

fn handle_update(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let dx = message.arg1 as i64;
    let dy = message.arg2 as i64;
    let dw = message.arg3 as i64;
    let dh = message.arg4 as i64;
    let window = windows()[index];
    let Some(right) = dx.checked_add(dw) else {
        send_ack(owner, id, -1);
        return;
    };
    let Some(bottom) = dy.checked_add(dh) else {
        send_ack(owner, id, -1);
        return;
    };
    if dx < 0 || dy < 0 || dw <= 0 || dh <= 0 || right > window.w || bottom > window.h {
        send_ack(owner, id, -1);
        return;
    }
    let content_x = if window.shell { window.x } else { window.x + BORDER };
    let content_y = if window.shell {
        window.y
    } else {
        window.y + BORDER + TITLE_H
    };
    add_damage(content_x + dx, content_y + dy, dw, dh);
    present();
    send_ack(owner, id, 0);
}

fn handle_peer_gone(message: &sys::Message) {
    let owner = message.sender_pid;
    let was_shell = owner != 0 && owner == shell_owner();
    let mut removed = 0u64;
    let mut removed_app = false;
    let mut index = 0usize;
    while index < *window_count() {
        let window = windows()[index];
        if window.used && window.owner == owner {
            add_damage(window.x, window.y, window.outer_w(), window.outer_h());
            let _ = sys::shm_unmap(window.buffer_ptr);
            let _ = sys::handle_close(window.buffer_handle);
            forget_window_state(window.owner, window.id);
            if !window.shell {
                removed_app = true;
            }
            remove_window(index);
            removed += 1;
        } else {
            index += 1;
        }
    }
    if was_shell {
        let shell = shell_state();
        shell.owner = 0;
        shell.ready = false;
        shell.dirty = false;
        shell.outstanding = 0;
    } else {
        let target = shell_owner();
        if target != 0 {
            let wake = sys::Message {
                kind: sys::MSG_SHELL_REAP,
                flags: 0,
                sender_pid: 0,
                arg0: owner,
                arg1: 0,
                arg2: 0,
                arg3: 0,
                arg4: 0,
                handle: 0,
            };
            let _ = sys::channel_send(target, &wake);
        }
        if removed_app {
            mark_state_dirty();
        }
    }
    if removed > 0 {
        present();
    }
    put(b"FORGEFRAME: m4a compositor peer-gone pid=");
    put_u64(owner);
    put(b" windows-removed=");
    put_u64(removed);
    put(b"\r\n");
}

fn forget_window_state(owner: u64, id: u64) {
    let was_focused = {
        let state = ui();
        state.focused_valid && state.focused_owner == owner && state.focused_id == id
    };
    if was_focused {
        release_focus_modifiers(owner, id);
    }
    let state = ui();
    if state.focused_valid && state.focused_owner == owner && state.focused_id == id {
        state.focused_valid = false;
        state.focused_owner = 0;
        state.focused_id = 0;
    }
    if state.drag_active && state.drag_owner == owner && state.drag_id == id {
        state.drag_active = false;
    }
}

fn hit_test(x: i64, y: i64) -> Option<(usize, bool)> {
    if ui().desktop_shown {
        return None;
    }
    let count = *window_count();
    let mut index = count;
    while index != 0 {
        index -= 1;
        let window = windows()[index];
        if !window.used || !window.visible || window.shell {
            continue;
        }
        let lx = x - window.x;
        let ly = y - window.y;
        let outer_w = window.outer_w();
        let outer_h = window.outer_h();
        if lx >= 0
            && ly >= 0
            && lx < outer_w
            && ly < outer_h
            && in_rounded(lx, ly, outer_w, outer_h)
        {
            let in_title = lx >= BORDER
                && lx < outer_w - BORDER
                && ly >= BORDER
                && ly < BORDER + TITLE_H;
            return Some((index, in_title));
        }
    }
    None
}

fn handle_click(x: i64, y: i64, down: bool) -> bool {
    if !down {
        let state = ui();
        if state.drag_active {
            let owner = state.drag_owner;
            let id = state.drag_id;
            state.drag_active = false;
            put(b"FORGEFRAME: m4b compositor drag-end owner=");
            put_u64(owner);
            put(b" id=");
            put_u64(id);
            put(b"\r\n");
        }
        return false;
    }
    if find_shell_target(x, y).is_some() {
        // Shell surfaces never change app focus or z-order.
        return false;
    }
    if visible_flyout().is_some() {
        // Pointer press outside an open flyout dismisses it; press is consumed.
        let _ = send_shell_dismiss(5);
        return true;
    }
    if ui().desktop_shown {
        put(b"FORGEFRAME: m4b compositor click-ignored reason=desktop-shown\r\n");
        return false;
    }
    let Some((index, in_title)) = hit_test(x, y) else {
        let state = ui();
        state.drag_active = false;
        if state.focused_valid {
            let old_owner = state.focused_owner;
            let old_id = state.focused_id;
            release_focus_modifiers(old_owner, old_id);
            let state = ui();
            if let Some(old_index) = find_window(old_owner, old_id) {
                let old = windows()[old_index];
                add_damage(old.x, old.y, old.outer_w(), old.outer_h());
            }
            state.focused_valid = false;
            state.focused_owner = 0;
            state.focused_id = 0;
            mark_state_dirty();
            present();
            put(b"FORGEFRAME: m4b compositor focus-none action=desktop-click\r\n");
        }
        return false;
    };
    let count = *window_count();
    let clicked = windows()[index];
    let was_top = index + 1 == count;
    if !was_top {
        add_damage(clicked.x, clicked.y, clicked.outer_w(), clicked.outer_h());
        raise_window(index);
    }
    let top_index = count - 1;
    let window = windows()[top_index];
    let state = ui();
    let focus_changed = !state.focused_valid
        || state.focused_owner != window.owner
        || state.focused_id != window.id;
    if focus_changed {
        if state.focused_valid {
            let old_owner = state.focused_owner;
            let old_id = state.focused_id;
            release_focus_modifiers(old_owner, old_id);
            if let Some(old_index) = find_window(old_owner, old_id) {
                let old = windows()[old_index];
                add_damage(old.x, old.y, old.outer_w(), old.outer_h());
            }
        }
        let state = ui();
        state.focused_valid = true;
        state.focused_owner = window.owner;
        state.focused_id = window.id;
        add_damage(window.x, window.y, window.outer_w(), window.outer_h());
        mark_state_dirty();
    }
    if in_title {
        state.drag_active = true;
        state.drag_owner = window.owner;
        state.drag_id = window.id;
        state.drag_dx = x - window.x;
        state.drag_dy = y - window.y;
    } else {
        state.drag_active = false;
    }
    if focus_changed || !was_top {
        present();
    }
    put(b"FORGEFRAME: m4b compositor click-focus owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b" z=");
    put_u64(top_index as u64);
    put(b" title=");
    put_u64(if in_title { 1 } else { 0 });
    put(b"\r\n");
    false
}

fn handle_mouse_move(dx: i64, dy: i64) {
    let screen = display();
    let state = ui();
    let old_x = state.cursor_x;
    let old_y = state.cursor_y;
    let max_x = (screen.width - CURSOR_W).max(0);
    let max_y = (screen.height - CURSOR_H).max(0);
    let nx = (old_x + dx).clamp(0, max_x);
    let ny = (old_y + dy).clamp(0, max_y);
    if nx == old_x && ny == old_y {
        return;
    }
    add_damage(old_x, old_y, CURSOR_W, CURSOR_H);
    add_damage(nx, ny, CURSOR_W, CURSOR_H);
    state.cursor_x = nx;
    state.cursor_y = ny;
    let drag_active = state.drag_active;
    let drag_owner = state.drag_owner;
    let drag_id = state.drag_id;
    let drag_dx = state.drag_dx;
    let drag_dy = state.drag_dy;
    if drag_active {
        if let Some(index) = find_window(drag_owner, drag_id) {
            let mut window = windows()[index];
            let (wx, wy) = clamp_position(
                nx - drag_dx,
                ny - drag_dy,
                window.outer_w(),
                window.outer_h(),
            );
            if wx != window.x || wy != window.y {
                add_damage(window.x, window.y, window.outer_w(), window.outer_h());
                window.x = wx;
                window.y = wy;
                windows()[index] = window;
                add_damage(wx, wy, window.outer_w(), window.outer_h());
                put(b"FORGEFRAME: m4b compositor window-drag owner=");
                put_u64(drag_owner);
                put(b" id=");
                put_u64(drag_id);
                put(b" x=");
                put_i64(wx);
                put(b" y=");
                put_i64(wy);
                put(b"\r\n");
            }
        }
    }
    present();
    put(b"FORGEFRAME: m4b compositor cursor x=");
    put_i64(nx);
    put(b" y=");
    put_i64(ny);
    put(b"\r\n");
}

fn cycle_focus(direction: i64) {
    let state = ui();
    if state.desktop_shown {
        return;
    }
    let count = *window_count();
    let mut visible = [0usize; MAX_WINDOWS];
    let mut visible_count = 0usize;
    let mut index = 0usize;
    while index < count {
        let window = windows()[index];
        if window.used && window.visible && !window.shell {
            visible[visible_count] = index;
            visible_count += 1;
        }
        index += 1;
    }
    if visible_count == 0 {
        return;
    }
    let focused_pos = if state.focused_valid {
        let mut found = None;
        let mut pos = 0usize;
        while pos < visible_count {
            let candidate = windows()[visible[pos]];
            if candidate.owner == state.focused_owner && candidate.id == state.focused_id {
                found = Some(pos);
                break;
            }
            pos += 1;
        }
        found
    } else {
        None
    };
    let target_pos = match focused_pos {
        Some(pos) => {
            if direction < 0 {
                (pos + visible_count - 1) % visible_count
            } else {
                (pos + 1) % visible_count
            }
        }
        None => visible_count - 1,
    };
    let target_index = visible[target_pos];
    let target = windows()[target_index];
    let old_owner = state.focused_owner;
    let old_id = state.focused_id;
    let old_focused = state.focused_valid;
    if old_focused {
        release_focus_modifiers(old_owner, old_id);
    }
    add_damage(target.x, target.y, target.outer_w(), target.outer_h());
    if target_index + 1 < count {
        raise_window(target_index);
    }
    let raised = windows()[count - 1];
    if old_focused {
        if let Some(old_index) = find_window(old_owner, old_id) {
            let old = windows()[old_index];
            if old.owner != raised.owner || old.id != raised.id {
                add_damage(old.x, old.y, old.outer_w(), old.outer_h());
            }
        }
    }
    add_damage(raised.x, raised.y, raised.outer_w(), raised.outer_h());
    let state = ui();
    state.focused_valid = true;
    state.focused_owner = raised.owner;
    state.focused_id = raised.id;
    mark_state_dirty();
    present();
    put(b"FORGEFRAME: m4b compositor focus-cycle owner=");
    put_u64(raised.owner);
    put(b" id=");
    put_u64(raised.id);
    put(b" z=");
    put_u64((count - 1) as u64);
    put(b" mode=alt-tab direction=");
    put_i64(direction);
    put(b"\r\n");
}

fn toggle_desktop() {
    let state = ui();
    state.desktop_shown = !state.desktop_shown;
    let shown = state.desktop_shown;
    state.drag_active = false;
    let screen = display();
    add_damage(0, 0, screen.width, screen.height);
    present();
    put(b"FORGEFRAME: m4b compositor desktop-toggle shown=");
    put_u64(if shown { 1 } else { 0 });
    put(b" windows=");
    put_u64(*window_count() as u64);
    put(b"\r\n");
}

fn send_input_to_client(owner: u64, id: u64, event: &sys::InputEvent) -> i64 {
    let message = sys::Message {
        kind: sys::MSG_INPUT,
        flags: 0,
        sender_pid: 0,
        arg0: (event.kind as u64) | ((event.mods as u64) << 32),
        arg1: (event.code as u64) | (((event.value as u32) as u64) << 32),
        arg2: ((event.dx as u32) as u64) | (((event.dy as u32) as u64) << 32),
        arg3: id,
        arg4: 0,
        handle: 0,
    };
    let result = sys::channel_send(owner, &message);
    put(b"FORGEFRAME: m4b compositor key-route owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b" kind=");
    put_u64(event.kind as u64);
    put(b" code=");
    put_u64(event.code as u64);
    put(b" mods=");
    put_u64(event.mods as u64);
    put(b" result=");
    put_i64(result);
    put(b"\r\n");
    result
}

fn log_shortcut_mod(kind: u32, code: u32, mods: u32) {
    put(b"FORGEFRAME: m4b compositor shortcut-mod kind=");
    put_u64(kind as u64);
    put(b" code=");
    put_u64(code as u64);
    put(b" mods=");
    put_u64(mods as u64);
    put(b" action=consume\r\n");
}

fn send_modifier_event(owner: u64, id: u64, kind: u32, code: u32, mods: u32) -> i64 {
    let event = sys::InputEvent {
        kind,
        mods,
        code,
        value: 0,
        dx: 0,
        dy: 0,
        reserved: 0,
    };
    send_input_to_client(owner, id, &event)
}

fn focused_window() -> Option<(u64, u64)> {
    let state = ui();
    if state.focused_valid && find_window(state.focused_owner, state.focused_id).is_some() {
        Some((state.focused_owner, state.focused_id))
    } else {
        None
    }
}

/// Keyboard modifier events go to the open flyout when one has focus;
/// otherwise they go to the focused app window.
fn modifier_target() -> Option<(u64, u64)> {
    if let Some((owner, id)) = visible_flyout() {
        Some((owner, id))
    } else {
        focused_window()
    }
}

fn is_alt_code(code: u32) -> bool {
    code == 0x38 || code == 0x138
}

fn is_win_code(code: u32) -> bool {
    code == 0x15B || code == 0x15C
}

/// Documented shortcuts in docs/design-language.md: Win+E, Win+D,
/// Win+Left/Right, Win+Up/Down, Win+X and Win+L. Win+D is implemented now;
/// the others are reserved and consumed by the compositor.
fn is_win_shortcut(code: u32) -> bool {
    matches!(
        code,
        0x12 | 0x20 | 0x14B | 0x14D | 0x148 | 0x150 | 0x2D | 0x26 | 0x1E | 0x31
    )
}

fn handle_modifier_down(is_alt: bool, event: &sys::InputEvent) {
    let already_down = {
        let state = ui();
        if is_alt {
            state.alt_down
        } else {
            state.win_down
        }
    };
    if already_down {
        return;
    }
    let state = ui();
    if is_alt {
        state.alt_down = true;
        state.alt_pending = true;
        state.alt_delivered = false;
        state.alt_consumed = false;
        state.alt_shortcut = false;
        state.alt_code = event.code;
        state.alt_down_mods = event.mods;
    } else {
        state.win_down = true;
        state.win_pending = true;
        state.win_delivered = false;
        state.win_consumed = false;
        state.win_shortcut = false;
        state.win_code = event.code;
        state.win_down_mods = event.mods;
    }
}

fn handle_modifier_up(is_alt: bool, event: &sys::InputEvent) {
    let (down, pending, delivered, consumed, shortcut, code, down_mods) = {
        let state = ui();
        if is_alt {
            (
                state.alt_down,
                state.alt_pending,
                state.alt_delivered,
                state.alt_consumed,
                state.alt_shortcut,
                state.alt_code,
                state.alt_down_mods,
            )
        } else {
            (
                state.win_down,
                state.win_pending,
                state.win_delivered,
                state.win_consumed,
                state.win_shortcut,
                state.win_code,
                state.win_down_mods,
            )
        }
    };
    if !down {
        return;
    }
    if delivered {
        if let Some((owner, id)) = modifier_target() {
            let _ = send_modifier_event(owner, id, sys::INPUT_KEY_UP, code, event.mods);
        }
    } else if pending {
        if !is_alt && shell_owner() != 0 {
            // M4C: a lone Win tap toggles the Start menu.
            send_shell_command(1);
        } else if let Some((owner, id)) = modifier_target() {
            let _ = send_modifier_event(owner, id, sys::INPUT_KEY_DOWN, code, down_mods);
            let _ = send_modifier_event(owner, id, sys::INPUT_KEY_UP, code, event.mods);
        }
    } else if consumed && shortcut {
        log_shortcut_mod(2, code, event.mods);
    }
    let state = ui();
    if is_alt {
        state.alt_down = false;
        state.alt_pending = false;
        state.alt_delivered = false;
        state.alt_consumed = false;
        state.alt_shortcut = false;
    } else {
        state.win_down = false;
        state.win_pending = false;
        state.win_delivered = false;
        state.win_consumed = false;
        state.win_shortcut = false;
    }
}

/// Deliver a held modifier down to the focused client before a non-shortcut
/// key, so the client sees a balanced modifier pair and the key's modifier
/// state. If the modifier was consumed by a shortcut, this re-delivers it to
/// the new focus only when another key actually needs it.
fn flush_modifier_to_focus(is_alt: bool) {
    let (down, delivered, code, mods) = {
        let state = ui();
        if is_alt {
            (
                state.alt_down,
                state.alt_delivered,
                state.alt_code,
                state.alt_down_mods,
            )
        } else {
            (
                state.win_down,
                state.win_delivered,
                state.win_code,
                state.win_down_mods,
            )
        }
    };
    if !down || delivered {
        return;
    }
    let mut delivered_now = false;
    if let Some((owner, id)) = modifier_target() {
        let result = send_modifier_event(owner, id, sys::INPUT_KEY_DOWN, code, mods);
        delivered_now = result == 0;
    }
    let state = ui();
    if is_alt {
        state.alt_delivered = delivered_now;
        state.alt_pending = false;
        state.alt_consumed = !delivered_now;
        state.alt_shortcut = false;
    } else {
        state.win_delivered = delivered_now;
        state.win_pending = false;
        state.win_consumed = !delivered_now;
        state.win_shortcut = false;
    }
}

/// Consume a held modifier for a compositor shortcut. If the client already
/// received the modifier down, send a balanced up to the old focus first.
fn consume_modifier_for_shortcut(is_alt: bool) {
    let (down, pending, delivered, consumed, shortcut, code, mods) = {
        let state = ui();
        if is_alt {
            (
                state.alt_down,
                state.alt_pending,
                state.alt_delivered,
                state.alt_consumed,
                state.alt_shortcut,
                state.alt_code,
                state.alt_down_mods,
            )
        } else {
            (
                state.win_down,
                state.win_pending,
                state.win_delivered,
                state.win_consumed,
                state.win_shortcut,
                state.win_code,
                state.win_down_mods,
            )
        }
    };
    if !down {
        return;
    }
    if delivered {
        if let Some((owner, id)) = modifier_target() {
            let up_mods = mods & !(if is_alt { sys::MOD_ALT } else { sys::MOD_WIN });
            let _ = send_modifier_event(owner, id, sys::INPUT_KEY_UP, code, up_mods);
        }
    }
    let should_log = pending || delivered;
    let state = ui();
    if is_alt {
        state.alt_delivered = false;
        state.alt_pending = false;
        state.alt_consumed = true;
        state.alt_shortcut = true;
    } else {
        state.win_delivered = false;
        state.win_pending = false;
        state.win_consumed = true;
        state.win_shortcut = true;
    }
    if should_log && !(consumed && shortcut) {
        log_shortcut_mod(1, code, mods);
    }
}

/// Release any modifier state held by the old focused client when focus
/// changes. Delivered modifiers get a balanced up; pending modifiers get a
/// balanced down/up pair. A still-held physical modifier is re-delivered to
/// the new focus only if a later non-shortcut key needs it.
fn release_focus_modifiers(owner: u64, id: u64) {
    let (alt_delivered, alt_pending, alt_code, alt_mods) = {
        let state = ui();
        (
            state.alt_delivered,
            state.alt_pending,
            state.alt_code,
            state.alt_down_mods,
        )
    };
    if alt_delivered {
        let _ = send_modifier_event(
            owner,
            id,
            sys::INPUT_KEY_UP,
            alt_code,
            alt_mods & !sys::MOD_ALT,
        );
        let state = ui();
        state.alt_delivered = false;
        if state.alt_down {
            state.alt_consumed = true;
        }
        state.alt_shortcut = false;
        put(b"FORGEFRAME: m4b compositor modifier-release mod=alt reason=focus-change\r\n");
    } else if alt_pending {
        let _ = send_modifier_event(owner, id, sys::INPUT_KEY_DOWN, alt_code, alt_mods);
        let _ = send_modifier_event(
            owner,
            id,
            sys::INPUT_KEY_UP,
            alt_code,
            alt_mods & !sys::MOD_ALT,
        );
        let state = ui();
        state.alt_pending = false;
        if state.alt_down {
            state.alt_consumed = true;
        }
        state.alt_shortcut = false;
        put(b"FORGEFRAME: m4b compositor modifier-tap mod=alt reason=focus-change\r\n");
    }
    let (win_delivered, win_pending, win_code, win_mods) = {
        let state = ui();
        (
            state.win_delivered,
            state.win_pending,
            state.win_code,
            state.win_down_mods,
        )
    };
    if win_delivered {
        let _ = send_modifier_event(
            owner,
            id,
            sys::INPUT_KEY_UP,
            win_code,
            win_mods & !sys::MOD_WIN,
        );
        let state = ui();
        state.win_delivered = false;
        if state.win_down {
            state.win_consumed = true;
        }
        state.win_shortcut = false;
        put(b"FORGEFRAME: m4b compositor modifier-release mod=win reason=focus-change\r\n");
    } else if win_pending {
        let _ = send_modifier_event(owner, id, sys::INPUT_KEY_DOWN, win_code, win_mods);
        let _ = send_modifier_event(
            owner,
            id,
            sys::INPUT_KEY_UP,
            win_code,
            win_mods & !sys::MOD_WIN,
        );
        let state = ui();
        state.win_pending = false;
        if state.win_down {
            state.win_consumed = true;
        }
        state.win_shortcut = false;
        put(b"FORGEFRAME: m4b compositor modifier-tap mod=win reason=focus-change\r\n");
    }
}

fn route_key_to_focus(event: &sys::InputEvent) {
    if let Some((flyout_owner, flyout_id)) = visible_flyout() {
        let _ = send_input_to_client(flyout_owner, flyout_id, event);
        return;
    }
    let (valid, owner, id) = {
        let state = ui();
        (state.focused_valid, state.focused_owner, state.focused_id)
    };
    if valid && find_window(owner, id).is_some() {
        let _ = send_input_to_client(owner, id, event);
        return;
    }
    if valid {
        ui().focused_valid = false;
    }
    put(b"FORGEFRAME: m4b compositor key-unrouted kind=");
    put_u64(event.kind as u64);
    put(b" code=");
    put_u64(event.code as u64);
    put(b" reason=no-focus\r\n");
}

fn handle_key(event: &sys::InputEvent) {
    if is_alt_code(event.code) {
        if event.kind == sys::INPUT_KEY_DOWN {
            handle_modifier_down(true, event);
        } else {
            handle_modifier_up(true, event);
        }
        return;
    }
    if is_win_code(event.code) {
        if event.kind == sys::INPUT_KEY_DOWN {
            handle_modifier_down(false, event);
        } else {
            handle_modifier_up(false, event);
        }
        return;
    }
    if event.kind == sys::INPUT_KEY_DOWN {
        let (alt_down, win_down) = {
            let state = ui();
            (state.alt_down, state.win_down)
        };
        if alt_down && event.code == 0x0F {
            consume_modifier_for_shortcut(true);
            ui().shortcut_key = event.code;
            let direction = if event.mods & sys::MOD_SHIFT != 0 { 1 } else { -1 };
            put(b"FORGEFRAME: m4b compositor shortcut-action name=alt-tab\r\n");
            if visible_flyout().is_some() {
                let _ = send_shell_dismiss(6);
            }
            cycle_focus(direction);
            return;
        }
        if win_down && is_win_shortcut(event.code) {
            consume_modifier_for_shortcut(false);
            ui().shortcut_key = event.code;
            if event.code == 0x20 {
                put(b"FORGEFRAME: m4b compositor shortcut-action name=win-d\r\n");
                send_shell_command(4);
                toggle_desktop();
            } else if event.code == 0x12 {
                put(b"FORGEFRAME: m4b compositor shortcut-action name=win-e\r\n");
                send_shell_command(5);
            } else if event.code == 0x1E {
                put(b"FORGEFRAME: m4b compositor shortcut-action name=win-a\r\n");
                send_shell_command(2);
            } else if event.code == 0x31 {
                put(b"FORGEFRAME: m4b compositor shortcut-action name=win-n\r\n");
                send_shell_command(3);
            } else {
                put(b"FORGEFRAME: m4b compositor shortcut-action name=win-reserved code=");
                put_u64(event.code as u64);
                put(b" action=consume\r\n");
            }
            return;
        }
        flush_modifier_to_focus(true);
        flush_modifier_to_focus(false);
        if ui().desktop_shown {
            put(b"FORGEFRAME: m4b compositor key-unrouted reason=desktop-shown\r\n");
            return;
        }
        route_key_to_focus(event);
        return;
    }
    let shortcut_key = ui().shortcut_key;
    if shortcut_key == event.code {
        ui().shortcut_key = 0;
        put(b"FORGEFRAME: m4b compositor shortcut-keyup code=");
        put_u64(event.code as u64);
        put(b"\r\n");
        return;
    }
    if ui().desktop_shown {
        put(b"FORGEFRAME: m4b compositor key-unrouted reason=desktop-shown\r\n");
        return;
    }
    route_key_to_focus(event);
}

fn find_pointer_target(x: i64, y: i64) -> Option<usize> {
    if let Some(index) = find_shell_target(x, y) {
        return Some(index);
    }
    if ui().desktop_shown {
        return None;
    }
    let count = *window_count();
    let mut index = count;
    while index != 0 {
        index -= 1;
        let window = windows()[index];
        if window.used
            && window.visible
            && !window.shell
            && window.pointer_events
            && x >= window.x
            && y >= window.y
            && x < window.x + window.outer_w()
            && y < window.y + window.outer_h()
        {
            return Some(index);
        }
    }
    None
}

fn pointer_local(window: &Window, x: i64, y: i64) -> (i64, i64) {
    if window.shell {
        (x - window.x, y - window.y)
    } else {
        (
            x - (window.x + BORDER),
            y - (window.y + BORDER + TITLE_H),
        )
    }
}

fn send_pointer_event(
    owner: u64,
    id: u64,
    kind: u32,
    code: u32,
    value: i32,
    dx: i64,
    dy: i64,
) {
    let event = sys::InputEvent {
        kind,
        mods: 0,
        code,
        value,
        dx: dx as i32,
        dy: dy as i32,
        reserved: 0,
    };
    let _ = send_input_to_client(owner, id, &event);
}

fn route_pointer_move(x: i64, y: i64) {
    let new_index = find_pointer_target(x, y);
    let (old_valid, old_owner, old_id) = {
        let state = ui();
        (state.pointer_valid, state.pointer_owner, state.pointer_id)
    };
    let new_target = new_index.map(|index| {
        let window = windows()[index];
        (window.owner, window.id)
    });
    if old_valid && new_target != Some((old_owner, old_id)) {
        if let Some(index) = find_window(old_owner, old_id) {
            let window = windows()[index];
            let (lx, ly) = pointer_local(&window, x, y);
            send_pointer_event(
                old_owner,
                old_id,
                sys::INPUT_MOUSE_MOVE,
                0,
                0,
                lx,
                ly,
            );
        }
    }
    if let Some(index) = new_index {
        let window = windows()[index];
        let (lx, ly) = pointer_local(&window, x, y);
        send_pointer_event(
            window.owner,
            window.id,
            sys::INPUT_MOUSE_MOVE,
            0,
            0,
            lx,
            ly,
        );
        let state = ui();
        state.pointer_valid = true;
        state.pointer_owner = window.owner;
        state.pointer_id = window.id;
    } else {
        let state = ui();
        state.pointer_valid = false;
        state.pointer_owner = 0;
        state.pointer_id = 0;
    }
}

fn route_pointer_down(x: i64, y: i64, button: u32) {
    let Some(index) = find_pointer_target(x, y) else {
        let state = ui();
        state.pointer_capture_valid = false;
        state.pointer_capture_owner = 0;
        state.pointer_capture_id = 0;
        return;
    };
    let window = windows()[index];
    let (lx, ly) = pointer_local(&window, x, y);
    send_pointer_event(
        window.owner,
        window.id,
        sys::INPUT_MOUSE_DOWN,
        button,
        0,
        lx,
        ly,
    );
    let state = ui();
    state.pointer_capture_valid = true;
    state.pointer_capture_owner = window.owner;
    state.pointer_capture_id = window.id;
}

fn route_pointer_up(x: i64, y: i64, button: u32) {
    let (valid, owner, id) = {
        let state = ui();
        (
            state.pointer_capture_valid,
            state.pointer_capture_owner,
            state.pointer_capture_id,
        )
    };
    if !valid {
        return;
    }
    if let Some(index) = find_window(owner, id) {
        let window = windows()[index];
        let (lx, ly) = pointer_local(&window, x, y);
        send_pointer_event(owner, id, sys::INPUT_MOUSE_UP, button, 0, lx, ly);
    }
    let state = ui();
    state.pointer_capture_valid = false;
    state.pointer_capture_owner = 0;
    state.pointer_capture_id = 0;
}

fn route_pointer_wheel(x: i64, y: i64, value: i32) {
    if let Some(index) = find_shell_target(x, y) {
        let window = windows()[index];
        let (lx, ly) = pointer_local(&window, x, y);
        send_pointer_event(
            window.owner,
            window.id,
            sys::INPUT_MOUSE_WHEEL,
            0,
            value,
            lx,
            ly,
        );
        return;
    }
    if visible_flyout().is_some() || ui().desktop_shown {
        return;
    }
    let mut target = find_pointer_target(x, y);
    if target.is_none() {
        let (valid, owner, id) = {
            let state = ui();
            (state.focused_valid, state.focused_owner, state.focused_id)
        };
        if valid {
            if let Some(index) = find_window(owner, id) {
                if windows()[index].pointer_events {
                    target = Some(index);
                }
            }
        }
    }
    if let Some(index) = target {
        let window = windows()[index];
        let (lx, ly) = pointer_local(&window, x, y);
        send_pointer_event(
            window.owner,
            window.id,
            sys::INPUT_MOUSE_WHEEL,
            0,
            value,
            lx,
            ly,
        );
    }
}

fn handle_input_event(event: &sys::InputEvent) {
    match event.kind {
        sys::INPUT_MOUSE_MOVE => {
            handle_mouse_move(event.dx as i64, event.dy as i64);
            let (x, y) = {
                let state = ui();
                (state.cursor_x, state.cursor_y)
            };
            route_pointer_move(x, y);
        }
        sys::INPUT_MOUSE_DOWN => {
            if event.code == 0 {
                let state = ui();
                let x = state.cursor_x;
                let y = state.cursor_y;
                let suppress = handle_click(x, y, true);
                if !suppress {
                    route_pointer_down(x, y, event.code);
                }
            }
        }
        sys::INPUT_MOUSE_UP => {
            if event.code == 0 {
                let state = ui();
                let x = state.cursor_x;
                let y = state.cursor_y;
                handle_click(x, y, false);
                route_pointer_up(x, y, event.code);
            }
        }
        sys::INPUT_MOUSE_WHEEL => {
            put(b"FORGEFRAME: m4b compositor wheel value=");
            put_i64(event.value as i64);
            put(b"\r\n");
            let (x, y) = {
                let state = ui();
                (state.cursor_x, state.cursor_y)
            };
            route_pointer_wheel(x, y, event.value);
        }
        sys::INPUT_KEY_DOWN | sys::INPUT_KEY_UP => handle_key(event),
        _ => {
            put(b"FORGEFRAME: m4b compositor unknown-input kind=");
            put_u64(event.kind as u64);
            put(b"\r\n");
        }
    }
}

fn focus_window_index(index: usize) -> bool {
    let window = windows()[index];
    let (valid, old_owner, old_id) = {
        let state = ui();
        (state.focused_valid, state.focused_owner, state.focused_id)
    };
    if valid && old_owner == window.owner && old_id == window.id {
        return false;
    }
    if valid {
        release_focus_modifiers(old_owner, old_id);
        if let Some(old_index) = find_window(old_owner, old_id) {
            let old = windows()[old_index];
            add_damage(old.x, old.y, old.outer_w(), old.outer_h());
        }
    }
    let state = ui();
    state.focused_valid = true;
    state.focused_owner = window.owner;
    state.focused_id = window.id;
    add_damage(window.x, window.y, window.outer_w(), window.outer_h());
    true
}

fn clear_focus() -> bool {
    let (valid, old_owner, old_id) = {
        let state = ui();
        (state.focused_valid, state.focused_owner, state.focused_id)
    };
    if !valid {
        return false;
    }
    release_focus_modifiers(old_owner, old_id);
    if let Some(old_index) = find_window(old_owner, old_id) {
        let old = windows()[old_index];
        add_damage(old.x, old.y, old.outer_w(), old.outer_h());
    }
    let state = ui();
    state.focused_valid = false;
    state.focused_owner = 0;
    state.focused_id = 0;
    true
}

fn handle_shell_hello(message: &sys::Message) {
    let owner = message.sender_pid;
    if owner == 0 {
        return;
    }
    let shell = shell_state();
    if shell.owner != 0 && shell.owner != owner {
        put(b"FORGEFRAME: m4c compositor shell-hello rejected owner=");
        put_u64(owner);
        put(b"\r\n");
        return;
    }
    shell.owner = owner;
    shell.ready = false;
    shell.dirty = true;
    shell.outstanding = 0;
    let screen = display();
    let reply = sys::Message {
        kind: sys::MSG_SHELL_SCREEN,
        flags: 0,
        sender_pid: 0,
        arg0: screen.width as u64,
        arg1: screen.height as u64,
        arg2: crate::ui::scale::percent() as u64,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let _ = sys::channel_send(owner, &reply);
    put(b"FORGEFRAME: m4c compositor shell-hello owner=");
    put_u64(owner);
    put(b" width=");
    put_i64(screen.width);
    put(b" height=");
    put_i64(screen.height);
    put(b"\r\n");
}

fn handle_shell_ready(message: &sys::Message) {
    let owner = message.sender_pid;
    if owner == 0 || owner != shell_owner() {
        return;
    }
    let shell = shell_state();
    shell.ready = true;
    shell.dirty = true;
    put(b"FORGEFRAME: m4c compositor shell-ready owner=");
    put_u64(owner);
    put(b"\r\n");
}

fn handle_state_ack() {
    let shell = shell_state();
    if shell.outstanding > 0 {
        shell.outstanding -= 1;
    }
}

fn title_words(index: usize) -> [u64; 4] {
    let mut bytes = [0u8; 32];
    // SAFETY: index is a live window index and the compositor is single-threaded.
    unsafe {
        let mut i = 0usize;
        while i < 32 {
            bytes[i] = TITLES[index][i];
            i += 1;
        }
    }
    let mut words = [0u64; 4];
    let mut w = 0usize;
    while w < 4 {
        let base = w * 8;
        words[w] = (bytes[base] as u64)
            | ((bytes[base + 1] as u64) << 8)
            | ((bytes[base + 2] as u64) << 16)
            | ((bytes[base + 3] as u64) << 24)
            | ((bytes[base + 4] as u64) << 32)
            | ((bytes[base + 5] as u64) << 40)
            | ((bytes[base + 6] as u64) << 48)
            | ((bytes[base + 7] as u64) << 56);
        w += 1;
    }
    words
}

fn maybe_send_state() {
    let owner = {
        let shell = shell_state();
        if shell.owner == 0 || !shell.ready || !shell.dirty || shell.outstanding > 0 {
            return;
        }
        shell.owner
    };
    let total = *window_count();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < total {
        let window = windows()[i];
        if window.used && !window.shell && count < MAX_META {
            count += 1;
        }
        i += 1;
    }
    let (focus_valid, focus_owner, focus_id) = {
        let state = ui();
        (state.focused_valid, state.focused_owner, state.focused_id)
    };
    let mut sent = 0u64;
    if count == 0 {
        let message = sys::Message {
            kind: sys::MSG_WINDOW_STATE,
            flags: 0,
            sender_pid: 0,
            arg0: 0,
            arg1: 0,
            arg2: 0,
            arg3: 0,
            arg4: 0,
            handle: 0,
        };
        if sys::channel_send(owner, &message) == 0 {
            sent = 1;
        }
    } else {
        let mut index = 0usize;
        i = 0;
        while i < total && index < count {
            let window = windows()[i];
            i += 1;
            if !window.used || window.shell {
                continue;
            }
            let mut flags = 0u64;
            if focus_valid && focus_owner == window.owner && focus_id == window.id {
                flags |= 1;
            }
            if window.visible {
                flags |= 2;
            }
            if window.minimized {
                flags |= 4;
            }
            let words = title_words(i - 1);
            let arg0 = (window.owner & 0xffff)
                | ((window.id & 0xffff) << 16)
                | (flags << 32)
                | ((index as u64) << 40)
                | ((count as u64) << 48);
            let message = sys::Message {
                kind: sys::MSG_WINDOW_STATE,
                flags: 0,
                sender_pid: 0,
                arg0,
                arg1: words[0],
                arg2: words[1],
                arg3: words[2],
                arg4: words[3],
                handle: 0,
            };
            if sys::channel_send(owner, &message) == 0 {
                sent += 1;
            }
            index += 1;
        }
    }
    let expected = if count == 0 { 1 } else { count as u64 };
    let shell = shell_state();
    if sent == expected {
        shell.dirty = false;
        shell.outstanding = sent;
    } else {
        shell.dirty = true;
        shell.outstanding = sent;
    }
}

fn handle_test_notify(message: &sys::Message) {
    let owner = message.sender_pid;
    let target = shell_owner();
    if !test_notify_enabled() {
        send_ack(owner, 0, -1);
        return;
    }
    if target == 0 || !shell_state().ready {
        send_ack(owner, 0, -3);
        return;
    }
    let forward = sys::Message {
        kind: sys::MSG_SHELL_NOTIFY,
        flags: 0,
        sender_pid: 0,
        arg0: message.arg0,
        arg1: message.arg1,
        arg2: message.arg2,
        arg3: message.arg3,
        arg4: message.arg4,
        handle: 0,
    };
    let result = sys::channel_send(target, &forward);
    if result == 0 {
        send_ack(owner, 0, 0);
    } else {
        send_ack(owner, 0, result);
    }
}

fn handle_activate(message: &sys::Message) {
    let sender = message.sender_pid;
    if sender != shell_owner() {
        send_ack(sender, message.arg1, -1);
        return;
    }
    let target_owner = message.arg0;
    let target_id = message.arg1;
    let Some(index) = find_window(target_owner, target_id) else {
        send_ack(sender, target_id, -1);
        return;
    };
    let mut window = windows()[index];
    if window.shell {
        send_ack(sender, target_id, -1);
        return;
    }
    if !window.visible || window.minimized {
        add_damage(window.x, window.y, window.outer_w(), window.outer_h());
        window.visible = true;
        window.minimized = false;
        windows()[index] = window;
    }
    let count = *window_count();
    if index + 1 < count {
        add_damage(window.x, window.y, window.outer_w(), window.outer_h());
        raise_window(index);
    }
    let top_index = count - 1;
    focus_window_index(top_index);
    let top = windows()[top_index];
    add_damage(top.x, top.y, top.outer_w(), top.outer_h());
    present();
    mark_state_dirty();
    send_ack(sender, target_id, 0);
}

fn handle_minimize(message: &sys::Message) {
    let sender = message.sender_pid;
    if sender != shell_owner() {
        send_ack(sender, message.arg1, -1);
        return;
    }
    let target_owner = message.arg0;
    let target_id = message.arg1;
    let Some(index) = find_window(target_owner, target_id) else {
        send_ack(sender, target_id, -1);
        return;
    };
    let mut window = windows()[index];
    if window.shell {
        send_ack(sender, target_id, -1);
        return;
    }
    if window.visible {
        add_damage(window.x, window.y, window.outer_w(), window.outer_h());
    }
    window.visible = false;
    window.minimized = true;
    windows()[index] = window;
    let (focus_valid, focus_owner, focus_id) = {
        let state = ui();
        (state.focused_valid, state.focused_owner, state.focused_id)
    };
    if focus_valid && focus_owner == window.owner && focus_id == window.id {
        clear_focus();
    }
    present();
    mark_state_dirty();
    send_ack(sender, target_id, 0);
}

fn handle_message(message: &sys::Message) {
    match message.kind {
        sys::MSG_WINDOW_CREATE => handle_create(message),
        sys::MSG_WINDOW_DESTROY => handle_destroy(message),
        sys::MSG_WINDOW_MOVE => handle_move(message),
        sys::MSG_WINDOW_RESIZE => handle_resize(message),
        sys::MSG_WINDOW_RAISE => handle_raise(message),
        sys::MSG_WINDOW_SHOW => handle_show(message),
        sys::MSG_BUFFER_UPDATE => handle_update(message),
        sys::MSG_WINDOW_SET_TITLE => handle_set_title(message),
        sys::MSG_WINDOW_ACTIVATE => handle_activate(message),
        sys::MSG_WINDOW_MINIMIZE => handle_minimize(message),
        sys::MSG_SHELL_HELLO => handle_shell_hello(message),
        sys::MSG_SHELL_READY => handle_shell_ready(message),
        sys::MSG_SHELL_STATE_ACK => handle_state_ack(),
        sys::MSG_TEST_NOTIFY => handle_test_notify(message),
        sys::MSG_PEER_GONE => handle_peer_gone(message),
        sys::MSG_NOOP => {}
        _ => {
            put(b"FORGEFRAME: m4a compositor unknown-message kind=");
            put_u64(message.kind as u64);
            put(b" owner=");
            put_u64(message.sender_pid);
            put(b"\r\n");
        }
    }
    maybe_send_state();
}

fn current_ticks() -> u64 {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    if result == 0 {
        info.ticks
    } else {
        0
    }
}

fn crash_now() -> ! {
    // Trigger a real #DE in ring 3 so the kernel records reason=divide-error.
    // SAFETY: the instruction deliberately divides by zero; the kernel catches
    // the user fault and removes only this process.
    unsafe {
        core::arch::asm!(
            "xor rdx, rdx",
            "xor rax, rax",
            "xor rcx, rcx",
            "div rcx",
            options(nostack, nomem)
        );
    }
    sys::exit(98)
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    let mut info = sys::FbInfo::ZERO;
    let result = sys::fb_map(&mut info);
    if result != 0 {
        put(b"FORGEFRAME: m4a compositor fb-map-failed ret=");
        put_i64(result);
        put(b"\r\n");
        sys::exit(2);
    }
    // M4C gate passes case 1 to enable the test-only notification hook.
    // SAFETY: single-threaded process; written once before use.
    unsafe {
        *core::ptr::addr_of_mut!(TEST_NOTIFY_ENABLED) = case == 1;
    }
    // M4F: the kernel passes the selected display scale in FbInfo.reserved.
    if matches!(info.reserved, 100 | 125 | 150 | 200) {
        ui::scale::set_percent(info.reserved as i64);
    }
    put(b"FORGEFRAME: m4f compositor scale=");
    put_i64(ui::scale::percent());
    put(b" percent\r\n");
    // SAFETY: single-threaded process; DISPLAY/TOTAL_PIXELS are written once
    // before use.
    unsafe {
        *core::ptr::addr_of_mut!(TOTAL_PIXELS) = 0;
        *core::ptr::addr_of_mut!(DISPLAY) = Display {
            base: info.base,
            width: info.width as i64,
            height: info.height as i64,
            pitch: info.pitch,
            bpp: info.bpp,
            r_size: info.red_size,
            r_shift: info.red_shift,
            g_size: info.green_size,
            g_shift: info.green_shift,
            b_size: info.blue_size,
            b_shift: info.blue_shift,
        };
    }
    put(b"FORGEFRAME: m4a compositor ready width=");
    put_u64(info.width);
    put(b" height=");
    put_u64(info.height);
    put(b" pitch=");
    put_u64(info.pitch);
    put(b" bpp=");
    put_u64(info.bpp);
    put(b" cache=uncached nx=yes\r\n");

    let max_cursor_x = ((info.width as i64) - CURSOR_W).max(0);
    let max_cursor_y = ((info.height as i64) - CURSOR_H).max(0);
    let cursor_x = ((info.width as i64) / 2).clamp(0, max_cursor_x);
    let cursor_y = ((info.height as i64) / 2).clamp(0, max_cursor_y);
    {
        let state = ui();
        *state = UiState::EMPTY;
        state.cursor_x = cursor_x;
        state.cursor_y = cursor_y;
    }
    put(b"FORGEFRAME: m4b compositor cursor-init x=");
    put_i64(cursor_x);
    put(b" y=");
    put_i64(cursor_y);
    put(b" w=");
    put_i64(CURSOR_W);
    put(b" h=");
    put_i64(CURSOR_H);
    put(b"\r\n");

    *font_mut() = font::embedded_font();
    put(b"FORGEFRAME: m4d compositor font valid=");
    put(if font().is_valid() { b"yes" } else { b"no" });
    put(b" reason=");
    put(font().reason().as_bytes());
    put(b"\r\n");

    add_damage(0, 0, info.width as i64, info.height as i64);
    present();

    let crash_case = case == 2;
    let start_ticks = current_ticks();
    loop {
        if !*idle_logged() {
            put(b"FORGEFRAME: m4a compositor idle frames=");
            put_u64(*frame_count());
            put(b" total-pixels=");
            put_u64(*total_pixels());
            put(b" action=input-read-block\r\n");
            *idle_logged() = true;
        }
        let mut event = sys::InputEvent::EMPTY;
        let input = sys::input_read(&mut event);
        if input == 0 {
            handle_input_event(&event);
        } else if input == 1 {
            let mut message = sys::Message::EMPTY;
            let received = sys::channel_recv(&mut message);
            if received != 0 {
                put(b"FORGEFRAME: m4a compositor recv-error ret=");
                put_i64(received);
                put(b"\r\n");
                sys::exit(3);
            }
            handle_message(&message);
        } else {
            put(b"FORGEFRAME: m4b compositor input-read-error ret=");
            put_i64(input);
            put(b"\r\n");
            sys::exit(3);
        }
        if crash_case {
            let now = current_ticks();
            if now.saturating_sub(start_ticks) >= 300 {
                put(b"FORGEFRAME: m4a compositor crash-now ticks=");
                put_u64(now.saturating_sub(start_ticks));
                put(b"\r\n");
                crash_now();
            }
        }
    }
}
