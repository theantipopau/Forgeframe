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
#[path = "settings_core.rs"]
mod settings_core;

use core::arch::global_asm;
use ui::draw::Canvas;
use ui::font::{self, Font};
use ui::scale;
use ui::theme;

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
const CURSOR_W: i64 = 12;
const CURSOR_H: i64 = 18;
const CURSOR_PAD: i64 = 4;
const CURSOR_CACHE_W: i64 = CURSOR_W + 2 * CURSOR_PAD;
const CURSOR_CACHE_H: i64 = CURSOR_H + 2 * CURSOR_PAD;
const CURSOR_CACHE_LEN: usize = (CURSOR_CACHE_W * CURSOR_CACHE_H) as usize;
// Window/flyout animation kinds (M4V-2).
const ANIM_NONE: u8 = 0;
const ANIM_OPEN: u8 = 1;
const ANIM_CLOSE: u8 = 2;
const ANIM_MINIMIZE: u8 = 3;
const ANIM_RESTORE: u8 = 4;
const ANIM_FLYOUT_SHOW: u8 = 5;

const BORDER: i64 = 2;
const TITLE_H: i64 = 32;
const RADIUS: i64 = 8;
const BUTTON_W: i64 = 32;
const ICON_SIZE: i64 = 16;
const TITLE_LEFT_PAD: i64 = 32;
const WALLPAPER_MAX_W: usize = 2560;
const WALLPAPER_MAX_H: usize = 1440;
const MIN_W: i64 = 32;
const MIN_H: i64 = 24;
const MAX_W: i64 = 1600;
const MAX_H: i64 = 960;
const MAX_SHELL_W: i64 = 2560;
const MAX_SHELL_H: i64 = 1440;
const FLYOUT_RADIUS: i64 = 12;
const MAX_META: usize = 8;

const MAX_WINDOWS: usize = 64;
/// M4H bounded close timeout: 500 ticks = 5 s at 100 Hz (matches
/// `WINDOW_CLOSE_TIMEOUT_TICKS` in kernel/src/ipc.rs and docs).
const CLOSE_TIMEOUT_TICKS: u64 = 500;
const MAX_DAMAGE: usize = 32;
const MAX_WORK: usize = 16;
const TITLE_MASK_COLS: usize = 512;
const TITLE_MASK_ROW_WORDS: usize = TITLE_MASK_COLS / 64;
const TITLE_MASK_ROWS: usize = 32;
const TITLE_MASK_WORDS: usize = TITLE_MASK_ROW_WORDS * TITLE_MASK_ROWS;
const TITLE_SLOT_COUNT: usize = 8;
const TITLE_SLOT_NONE: u8 = 0xFF;
const TITLE_SCRATCH_W: usize = 32;
const TITLE_SCRATCH_H: usize = 32;
const ICON_MASK_WORDS: usize = 16;
const WALLPAPER_MAX_RUNS: usize = 16384;
const WALLPAPER_ROW_W: usize = 2560;
// Blur cache: one RGB565 cell per 20 px block of the wallpaper for each
// pattern theme, built once per theme/wallpaper and sampled with bilinear
// filtering for mica and acrylic. No live blur of other windows.
const BLUR_STEP: i64 = 20;
const BLUR_MAX_W: usize = 96;
const BLUR_MAX_H: usize = 64;
const BLUR_SEED: u32 = 0x4D34_5631;
const ACTIVE_BLUR_RESERVED: usize = 2 * BLUR_MAX_W * BLUR_MAX_H * 2;

#[path = "wallpaper_data.rs"]
mod wallpaper_data;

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

    fn unpack(&self, color: u32) -> u32 {
        let channel = |size: u64, shift: u64| -> u32 {
            if size == 0 {
                return 0;
            }
            let bits = size.min(8);
            let mask = (1u32 << bits) - 1;
            let value = (color >> shift) & mask;
            if bits < 8 {
                (value * 255) / mask
            } else {
                value
            }
        };
        let r = channel(self.r_size, self.r_shift);
        let g = channel(self.g_size, self.g_shift);
        let b = channel(self.b_size, self.b_shift);
        (r << 16) | (g << 8) | b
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
    maximized: bool,
    restore_x: i64,
    restore_y: i64,
    close_deadline: u64,
    key_drop_logged: bool,
    input_blocked_since: u64,
    input_stalled: bool,
    anim_kind: u8,
    anim_start_ns: u64,
    anim_dur_ns: u64,
    anim_x0: i64,
    anim_y0: i64,
    anim_x1: i64,
    anim_y1: i64,
    anim_w0: i64,
    anim_h0: i64,
    anim_w1: i64,
    anim_h1: i64,
    anim_a0: u8,
    anim_a1: u8,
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
        maximized: false,
        restore_x: 0,
        restore_y: 0,
        close_deadline: 0,
        key_drop_logged: false,
        input_blocked_since: 0,
        input_stalled: false,
        anim_kind: ANIM_NONE,
        anim_start_ns: 0,
        anim_dur_ns: 0,
        anim_x0: 0,
        anim_y0: 0,
        anim_x1: 0,
        anim_y1: 0,
        anim_w0: 0,
        anim_h0: 0,
        anim_w1: 0,
        anim_h1: 0,
        anim_a0: 0,
        anim_a1: 0,
    };

    fn outer_w(&self) -> i64 {
        if self.shell {
            self.w
        } else if self.maximized {
            display().width
        } else {
            self.w + 2 * border_px()
        }
    }

    fn outer_h(&self) -> i64 {
        if self.shell {
            self.h
        } else if self.maximized {
            (display().height - scale::px(48)).max(self.h)
        } else {
            self.h + title_h_px() + 2 * border_px()
        }
    }
}

fn border_px() -> i64 {
    scale::px(BORDER)
}

fn title_h_px() -> i64 {
    scale::px(TITLE_H)
}

fn radius_px() -> i64 {
    scale::px(RADIUS)
}

fn button_w_px() -> i64 {
    scale::px(BUTTON_W)
}

fn icon_size_px() -> i64 {
    scale::px(ICON_SIZE)
}

fn title_text_x() -> i64 {
    border_px() + scale::px(TITLE_LEFT_PAD)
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
static mut KEY_ROUTE_DROPS: u64 = 0;
const PENDING_INPUT_MAX: usize = 512;
/// A client whose channel stays full for this many ticks is treated as hung:
/// its queued input is dropped and reported instead of blocking other clients.
/// A healthy client can take several ticks to process a batch and queue its
/// redraw (the 8-slot channel fills after four key events), so the stall
/// threshold must cover a full redraw before it counts as hung.
const INPUT_STALL_TICKS: u64 = 50;
/// Ticks of quiet (no input event and no queued channel work) before the
/// compositor logs its idle marker. Desktop gates wait for that marker before
/// a screenshot, so it must come after every frame queued for the last flush;
/// a client that was just sent input gets this long to queue its redraw. The
/// wait is a bounded input_read block, so the CPU stays idle during the grace.
const IDLE_GRACE_TICKS: u64 = 10;
/// A shell state snapshot whose ACKs stall for this many ticks is resent. A
/// full 8-message channel queue can refuse a shell ACK, so the handshake must
/// never wait forever for an ACK that was dropped.
const STATE_RETRY_TICKS: u64 = 10;

#[derive(Clone, Copy)]
struct PendingInput {
    owner: u64,
    id: u64,
    event: sys::InputEvent,
}

impl PendingInput {
    const EMPTY: Self = Self {
        owner: 0,
        id: 0,
        event: sys::InputEvent::EMPTY,
    };
}

static mut PENDING_INPUT: [PendingInput; PENDING_INPUT_MAX] = [PendingInput::EMPTY; PENDING_INPUT_MAX];
static mut PENDING_HEAD: usize = 0;
static mut PENDING_LEN: usize = 0;
const INPUT_BATCH_MAX: usize = 32;
static mut INPUT_BATCH: [sys::InputEvent; INPUT_BATCH_MAX] = [sys::InputEvent::EMPTY; INPUT_BATCH_MAX];
static mut IDLE_LOGGED: bool = false;
static mut FONT: Font<'static> = Font::fallback("uninit");
static mut TITLE_UI_FONT: ui::ui_font::UiFont<'static> =
    ui::ui_font::UiFont::fallback("ui-font-not-loaded");
static mut TITLE_UI_FONT_VALID: bool = false;
static mut TITLE_SCRATCH: [u32; TITLE_SCRATCH_W * TITLE_SCRATCH_H] =
    [0; TITLE_SCRATCH_W * TITLE_SCRATCH_H];
static mut TITLES: [[u8; 32]; MAX_WINDOWS] = [[0; 32]; MAX_WINDOWS];
static mut TITLE_LENS: [usize; MAX_WINDOWS] = [0; MAX_WINDOWS];
static mut TITLE_MASKS: [[u64; TITLE_MASK_WORDS]; TITLE_SLOT_COUNT] =
    [[0; TITLE_MASK_WORDS]; TITLE_SLOT_COUNT];
static mut TITLE_SLOTS: [u8; MAX_WINDOWS] = [TITLE_SLOT_NONE; MAX_WINDOWS];
static mut ICON_MASKS: [[u64; ICON_MASK_WORDS]; MAX_WINDOWS] =
    [[0; ICON_MASK_WORDS]; MAX_WINDOWS];
static mut CYCLE_KEYS: [(u64, u64); MAX_WINDOWS] = [(0, 0); MAX_WINDOWS];
static mut CYCLE_LEN: usize = 0;
static mut CYCLE_POS: usize = 0;
struct WallpaperCache {
    ready: bool,
    w: i64,
    h: i64,
    runs: usize,
    r: [u8; WALLPAPER_MAX_RUNS],
    g: [u8; WALLPAPER_MAX_RUNS],
    b: [u8; WALLPAPER_MAX_RUNS],
    lengths: [u16; WALLPAPER_MAX_RUNS],
    row_start: [u16; WALLPAPER_MAX_H],
    row_end: [u16; WALLPAPER_MAX_H],
}

impl WallpaperCache {
    const EMPTY: Self = Self {
        ready: false,
        w: 0,
        h: 0,
        runs: 0,
        r: [0; WALLPAPER_MAX_RUNS],
        g: [0; WALLPAPER_MAX_RUNS],
        b: [0; WALLPAPER_MAX_RUNS],
        lengths: [0; WALLPAPER_MAX_RUNS],
        row_start: [0; WALLPAPER_MAX_H],
        row_end: [0; WALLPAPER_MAX_H],
    };
}

/// Cached wallpaper runs for the two pattern themes: 0 dark, 1 light.
static mut WALLPAPERS: [WallpaperCache; 2] =
    [WallpaperCache::EMPTY, WallpaperCache::EMPTY];
static mut WALLPAPER_ROW_BUF: [u32; WALLPAPER_ROW_W] = [0; WALLPAPER_ROW_W];

const CLIP_MAX: usize = sys::CLIPBOARD_MAX;

/// M4J desktop clipboard service state. The compositor owns the only copy of
/// the clipboard text. `owner` is the pid that published it; the clipboard is
/// cleared when that process or the desktop session ends.
struct Clipboard {
    owner: u64,
    len: usize,
    generation: u64,
    data: [u8; CLIP_MAX],
}

impl Clipboard {
    const EMPTY: Self = Self {
        owner: 0,
        len: 0,
        generation: 0,
        data: [0; CLIP_MAX],
    };
}

static mut CLIPBOARD: Clipboard = Clipboard::EMPTY;

fn clipboard() -> &'static mut Clipboard {
    // SAFETY: single-threaded compositor process; borrows stay short.
    unsafe { &mut *core::ptr::addr_of_mut!(CLIPBOARD) }
}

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
    hover_btn: u8,
    hover_btn_owner: u64,
    hover_btn_id: u64,
    pressed_btn: u8,
    pressed_btn_owner: u64,
    pressed_btn_id: u64,
    last_title_ticks: u64,
    last_title_owner: u64,
    last_title_id: u64,
    clipboard_grant: bool,
    clipboard_grant_owner: u64,
    clipboard_grant_id: u64,
    settings_grant: bool,
    settings_grant_owner: u64,
    settings_grant_id: u64,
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
        hover_btn: 0,
        hover_btn_owner: 0,
        hover_btn_id: 0,
        pressed_btn: 0,
        pressed_btn_owner: 0,
        pressed_btn_id: 0,
        last_title_ticks: 0,
        last_title_owner: 0,
        last_title_id: 0,
        clipboard_grant: false,
        clipboard_grant_owner: 0,
        clipboard_grant_id: 0,
        settings_grant: false,
        settings_grant_owner: 0,
        settings_grant_id: 0,
    };
}

static mut UI: UiState = UiState::EMPTY;

#[derive(Clone, Copy)]
struct ShellState {
    owner: u64,
    ready: bool,
    dirty: bool,
    outstanding: u64,
    outstanding_since: u64,
    retry_at: u64,
}

static mut SHELL_STATE: ShellState = ShellState {
    owner: 0,
    ready: false,
    dirty: false,
    outstanding: 0,
    outstanding_since: 0,
    retry_at: 0,
};

/// Replies the compositor could not deliver because the receiver channel was
/// full. A dropped ACK would leave a client blocked in `wait_ack` forever, so
/// the reply is retried once the client drains its channel.
const PENDING_ACKS_MAX: usize = 64;

#[derive(Clone, Copy)]
struct PendingAck {
    owner: u64,
    id: u64,
    code: i64,
}

static mut PENDING_ACKS: [PendingAck; PENDING_ACKS_MAX] = [PendingAck {
    owner: 0,
    id: 0,
    code: 0,
}; PENDING_ACKS_MAX];
static mut PENDING_ACK_COUNT: usize = 0;

static mut TEST_NOTIFY_ENABLED: bool = false;
static mut SETTINGS: settings_core::Settings = settings_core::Settings::DEFAULT;
static mut SETTINGS_FROM_FILE: bool = false;

fn settings() -> settings_core::Settings {
    // SAFETY: single-threaded user process.
    unsafe { *core::ptr::addr_of!(SETTINGS) }
}

fn current_theme() -> theme::Theme {
    settings().resolved_theme()
}

static mut ACTIVE_THEME: theme::Theme = theme::DARK;

fn active_theme() -> &'static theme::Theme {
    // SAFETY: single-threaded user process; refreshed on scale/settings change.
    unsafe { &*core::ptr::addr_of!(ACTIVE_THEME) }
}

/// Recompute the scaled active theme once for settings/scale changes so the
/// per-pixel compositor paths do not rebuild the token struct every pixel.
fn refresh_active_theme() {
    let s = settings();
    let scaled = s
        .resolved_theme()
        .scaled(scale::percent())
        .with_reduced_motion(s.reduced_motion);
    // SAFETY: single-threaded user process.
    unsafe {
        *core::ptr::addr_of_mut!(ACTIVE_THEME) = scaled;
    }
}

// ---------------------------------------------------------------------------
// M4V-2 motion state and anti-aliased cursor cache
// ---------------------------------------------------------------------------

static mut FRAME_NOW_NS: u64 = 0;
static mut LAST_MOTION_PRESENT_NS: u64 = 0;
static mut NEXT_MOTION_FRAME_NS: u64 = 0;
static mut MOTION_LOG_UNTIL_NS: u64 = 0;
static mut FRAME_VISUAL: [(i64, i64, i64, i64, u8); MAX_WINDOWS] =
    [(0, 0, 0, 0, 255); MAX_WINDOWS];
static mut CURSOR_CACHE: [u32; CURSOR_CACHE_LEN] = [0; CURSOR_CACHE_LEN];
static mut CURSOR_CACHE_HC: [u32; CURSOR_CACHE_LEN] = [0; CURSOR_CACHE_LEN];
static mut CURSOR_AA_READY: bool = false;

// M4V-2 animation cache: the static background under one animating window and
// a pre-rendered RGBA layer of that window, both in anonymous RAM. Animation
// frames then scale, slide and fade the cached layer over the cached
// background with simple per-pixel arithmetic instead of full compositing.
const ANIM_CACHE_MARGIN: i64 = 48;
static mut ANIM_SKIP_INDEX: i32 = -1;
/// Bounding box of the visible non-shell windows at full opacity, updated
/// once per present. Pixels outside it cannot be covered by an opaque window,
/// so the top-opaque pre-scan in compose_base_pixel can be skipped.
static mut APP_BODY_MIN_X: i64 = 1;
static mut APP_BODY_MAX_X: i64 = 0;
static mut APP_BODY_MIN_Y: i64 = 1;
static mut APP_BODY_MAX_Y: i64 = 0;
/// Bounding box of every visible app window plus the largest shadow reach.
/// Pixels outside it cannot see any app window body or shadow.
static mut APP_REACH_MIN_X: i64 = 1;
static mut APP_REACH_MAX_X: i64 = 0;
static mut APP_REACH_MIN_Y: i64 = 1;
static mut APP_REACH_MAX_Y: i64 = 0;
static mut ANIM_CACHE_ACTIVE: bool = false;
static mut ANIM_CACHE_BASE: u64 = 0;
static mut ANIM_CACHE_LAYER: u64 = 0;
static mut ANIM_CACHE_PAGES: u64 = 0;
static mut ANIM_CACHE_INDEX: usize = 0;
static mut ANIM_CACHE_OWNER: u64 = 0;
static mut ANIM_CACHE_ID: u64 = 0;
static mut ANIM_CACHE_BX: i64 = 0;
static mut ANIM_CACHE_BY: i64 = 0;
static mut ANIM_CACHE_BW: i64 = 0;
static mut ANIM_CACHE_BH: i64 = 0;
static mut ANIM_CACHE_NX: i64 = 0;
static mut ANIM_CACHE_NY: i64 = 0;
static mut ANIM_CACHE_NW: i64 = 0;
static mut ANIM_CACHE_NH: i64 = 0;
static mut ANIM_CACHE_LW: i64 = 0;
static mut ANIM_CACHE_LH: i64 = 0;

/// Bounded pool of compositor-owned close snapshots. A closing window is
/// removed from the window table, handle and mapping at once so it stops
/// counting toward the 64-window client cap and holds no client resource
/// during the leave motion. At most MAX_CLOSE_SNAPSHOTS close animations play
/// at the same time from compositor anonymous memory; a close beyond that
/// limit skips the animation and completes immediately. Snapshots never use
/// a client handle, client mapping or window slot.
const MAX_CLOSE_SNAPSHOTS: usize = 4;

#[derive(Clone, Copy)]
struct CloseSnapshot {
    active: bool,
    owner: u64,
    id: u64,
    layer: u64,
    base: u64,
    native_w: i64,
    native_h: i64,
    pages: u64,
    start_ns: u64,
    dur_ns: u64,
    x0: i64,
    y0: i64,
    w0: i64,
    h0: i64,
    x1: i64,
    y1: i64,
    w1: i64,
    h1: i64,
    a0: u8,
    a1: u8,
}

impl CloseSnapshot {
    const EMPTY: Self = Self {
        active: false,
        owner: 0,
        id: 0,
        layer: 0,
        base: 0,
        native_w: 0,
        native_h: 0,
        pages: 0,
        start_ns: 0,
        dur_ns: 0,
        x0: 0,
        y0: 0,
        w0: 0,
        h0: 0,
        x1: 0,
        y1: 0,
        w1: 0,
        h1: 0,
        a0: 0,
        a1: 0,
    };
}

static mut CLOSE_SNAPSHOTS: [CloseSnapshot; MAX_CLOSE_SNAPSHOTS] =
    [CloseSnapshot::EMPTY; MAX_CLOSE_SNAPSHOTS];

fn motion_enabled() -> bool {
    !active_theme().reduced_motion
}

fn motion_now() -> u64 {
    let now = sys::clock_ns();
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(FRAME_NOW_NS) = now;
    }
    now
}

fn motion_curve_for(kind: u8) -> theme::MotionCurve {
    match kind {
        ANIM_CLOSE | ANIM_MINIMIZE => active_theme().motion_leave,
        _ => active_theme().motion_enter,
    }
}

fn anim_progress(window: &Window, now: u64) -> u32 {
    if window.anim_kind == ANIM_NONE {
        return 1000;
    }
    let dur_ms = window.anim_dur_ns / 1_000_000;
    if dur_ms == 0 {
        return 1000;
    }
    ui::motion::progress(
        window.anim_start_ns,
        now,
        dur_ms,
        motion_curve_for(window.anim_kind),
    )
}

fn lerp_i64(from: i64, to: i64, p: u32) -> i64 {
    from + (to - from) * p as i64 / 1000
}

fn lerp_u8(from: u8, to: u8, p: u32) -> u8 {
    (from as i64 + ((to as i64 - from as i64) * p as i64) / 1000).clamp(0, 255) as u8
}

fn update_frame_visuals(now: u64) {
    let count = *window_count();
    let mut index = 0usize;
    while index < MAX_WINDOWS {
        // SAFETY: single-threaded compositor process.
        let visual = unsafe { &mut *core::ptr::addr_of_mut!(FRAME_VISUAL) };
        if index < count {
            let window = windows()[index];
            if window.anim_kind == ANIM_NONE {
                visual[index] = (
                    window.x,
                    window.y,
                    window.outer_w(),
                    window.outer_h(),
                    255,
                );
            } else {
                let p = anim_progress(&window, now);
                visual[index] = (
                    lerp_i64(window.anim_x0, window.anim_x1, p),
                    lerp_i64(window.anim_y0, window.anim_y1, p),
                    lerp_i64(window.anim_w0, window.anim_w1, p),
                    lerp_i64(window.anim_h0, window.anim_h1, p),
                    lerp_u8(window.anim_a0, window.anim_a1, p),
                );
            }
        } else {
            visual[index] = (0, 0, 0, 0, 255);
        }
        index += 1;
    }
}

fn frame_visual(index: usize) -> (i64, i64, i64, i64, u8) {
    // SAFETY: single-threaded compositor process; index < MAX_WINDOWS.
    unsafe { (*core::ptr::addr_of!(FRAME_VISUAL))[index] }
}

fn anim_cache_release() {
    // SAFETY: single-threaded compositor process.
    unsafe {
        let pages = *core::ptr::addr_of!(ANIM_CACHE_PAGES);
        let base = *core::ptr::addr_of!(ANIM_CACHE_BASE);
        if pages != 0 && base != 0 {
            let _ = sys::unmap_anon(base);
        }
        *core::ptr::addr_of_mut!(ANIM_CACHE_PAGES) = 0;
        *core::ptr::addr_of_mut!(ANIM_CACHE_BASE) = 0;
        *core::ptr::addr_of_mut!(ANIM_CACHE_LAYER) = 0;
        *core::ptr::addr_of_mut!(ANIM_CACHE_ACTIVE) = false;
        *core::ptr::addr_of_mut!(ANIM_SKIP_INDEX) = -1;
    }
}

fn anim_layer_pixel(index: usize, window: &Window, px: i64, py: i64) -> u32 {
    let screen = display();
    let theme = active_theme();
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    let lx = px - window.x;
    let ly = py - window.y;
    if window.shell {
        let radius = theme.radius_lg.max(1);
        let shadow = ui::surface::shadow_alpha_at(
            theme, 2, px, py, window.x, window.y, outer_w, outer_h, radius,
        );
        let cov = ui::draw::rounded_coverage(lx, ly, outer_w, outer_h, radius);
        if cov == 0 {
            return (shadow as u32) << 24;
        }
        let mut surface = acrylic_pixel(screen, theme, px, py);
        if let Some(value) = shell_buffer_pixel(window, lx, ly) {
            if (value >> 24) != 0xff {
                surface = value & 0x00ff_ffff;
            }
        }
        let stroke_cov = ui::draw::stroke_coverage(
            lx,
            ly,
            outer_w,
            outer_h,
            radius,
            theme.stroke_width.max(1),
        );
        if stroke_cov != 0 && theme.stroke_strong.alpha != 0 {
            let alpha = ((theme.stroke_strong.alpha as u32 * stroke_cov + 8) / 16).min(255) as u8;
            surface = blend_rgb(theme.stroke_strong.rgb, surface, alpha);
        }
        let alpha = ((cov as u32 * 255 + 8) / 16).min(255) as u8;
        return ((alpha as u32) << 24) | (surface & 0x00ff_ffff);
    }
    let radius = radius_px();
    let stroke_w = theme.stroke_width.max(1);
    let focused = is_focused(window);
    let elevation = if focused { 3 } else { 1 };
    let shadow = ui::surface::shadow_alpha_at(
        theme, elevation, px, py, window.x, window.y, outer_w, outer_h, radius,
    );
    let cov = ui::draw::rounded_coverage(lx, ly, outer_w, outer_h, radius);
    if cov == 0 {
        return (shadow as u32) << 24;
    }
    let mut surface = screen.unpack(window_pixel(index, window, px, py));
    if !focused && theme.name != "high-contrast" {
        surface = blend_rgb(0x000000, surface, 22);
    }
    let stroke_cov = ui::draw::stroke_coverage(lx, ly, outer_w, outer_h, radius, stroke_w);
    if stroke_cov != 0 {
        let (stroke_rgb, stroke_alpha) = if focused {
            if theme.name == "high-contrast" {
                (0x00ff_ffffu32, 255u8)
            } else {
                (theme.color_accent, 255u8)
            }
        } else {
            (theme.stroke_subtle.rgb, theme.stroke_subtle.alpha)
        };
        if stroke_alpha != 0 {
            let alpha = ((stroke_alpha as u32 * stroke_cov + 8) / 16).min(255) as u8;
            surface = blend_rgb(stroke_rgb, surface, alpha);
        }
    }
    let alpha = ((cov as u32 * 255 + 8) / 16).min(255) as u8;
    ((alpha as u32) << 24) | (surface & 0x00ff_ffff)
}

fn anim_cache_build(
    index: usize,
    x0: i64,
    y0: i64,
    w0: i64,
    h0: i64,
    x1: i64,
    y1: i64,
    w1: i64,
    h1: i64,
) {
    anim_cache_release();
    let window = windows()[index];
    let screen = display();
    let m = ANIM_CACHE_MARGIN;
    let min_x = (x0.min(x1) - m).max(0);
    let min_y = (y0.min(y1) - m).max(0);
    let max_x = (x0 + w0).max(x1 + w1) + m;
    let max_y = (y0 + h0).max(y1 + h1) + m;
    let max_x = max_x.min(screen.width);
    let max_y = max_y.min(screen.height);
    let bw = max_x - min_x;
    let bh = max_y - min_y;
    if bw <= 0 || bh <= 0 {
        return;
    }
    let nw = window.outer_w();
    let nh = window.outer_h();
    let lw = nw + 2 * m;
    let lh = nh + 2 * m;
    let layer_pixels = lw * lh;
    let base_pixels = bw * bh;
    if layer_pixels <= 0 || base_pixels <= 0 {
        return;
    }
    let total_bytes = (layer_pixels + base_pixels) as u64 * 4;
    let pages = (total_bytes + 4095) / 4096;
    if pages == 0 || pages > 1024 {
        return;
    }
    let mapped = sys::map_anon(pages);
    if mapped <= 0 {
        return;
    }
    let base_ptr = mapped as *mut u32;
    let layer_ptr = unsafe { base_ptr.add(base_pixels as usize) };
    // Pre-render the window layer at its native rect. FRAME_VISUAL is set to
    // the native rect while the layer is captured so window_pixel samples the
    // window buffer unscaled.
    let visual = unsafe { &mut *core::ptr::addr_of_mut!(FRAME_VISUAL) };
    visual[index] = (window.x, window.y, nw, nh, 255);
    let mut ly = 0i64;
    while ly < lh {
        let py = window.y - m + ly;
        let mut lx = 0i64;
        while lx < lw {
            let px = window.x - m + lx;
            let value = anim_layer_pixel(index, &window, px, py);
            // SAFETY: pointer covers the mapped layer region; index checked.
            unsafe {
                core::ptr::write_volatile(layer_ptr.add((ly * lw + lx) as usize), value);
            }
            lx += 1;
        }
        ly += 1;
    }
    // Capture the static background under the animation bounds with the
    // animating window skipped by compose_base_pixel.
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(ANIM_SKIP_INDEX) = index as i32;
    }
    let mut by = 0i64;
    while by < bh {
        let py = min_y + by;
        let mut bx = 0i64;
        while bx < bw {
            let px = min_x + bx;
            let value = compose_base_pixel(px, py);
            // SAFETY: pointer covers the mapped base region; index checked.
            unsafe {
                core::ptr::write_volatile(base_ptr.add((by * bw + bx) as usize), value);
            }
            bx += 1;
        }
        by += 1;
    }
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(ANIM_SKIP_INDEX) = -1;
        *core::ptr::addr_of_mut!(ANIM_CACHE_BASE) = base_ptr as u64;
        *core::ptr::addr_of_mut!(ANIM_CACHE_LAYER) = layer_ptr as u64;
        *core::ptr::addr_of_mut!(ANIM_CACHE_PAGES) = pages;
        *core::ptr::addr_of_mut!(ANIM_CACHE_INDEX) = index;
        *core::ptr::addr_of_mut!(ANIM_CACHE_OWNER) = window.owner;
        *core::ptr::addr_of_mut!(ANIM_CACHE_ID) = window.id;
        *core::ptr::addr_of_mut!(ANIM_CACHE_BX) = min_x;
        *core::ptr::addr_of_mut!(ANIM_CACHE_BY) = min_y;
        *core::ptr::addr_of_mut!(ANIM_CACHE_BW) = bw;
        *core::ptr::addr_of_mut!(ANIM_CACHE_BH) = bh;
        *core::ptr::addr_of_mut!(ANIM_CACHE_NX) = window.x;
        *core::ptr::addr_of_mut!(ANIM_CACHE_NY) = window.y;
        *core::ptr::addr_of_mut!(ANIM_CACHE_NW) = nw;
        *core::ptr::addr_of_mut!(ANIM_CACHE_NH) = nh;
        *core::ptr::addr_of_mut!(ANIM_CACHE_LW) = lw;
        *core::ptr::addr_of_mut!(ANIM_CACHE_LH) = lh;
        *core::ptr::addr_of_mut!(ANIM_CACHE_ACTIVE) = true;
    }
}

fn anim_cache_pixel(px: i64, py: i64) -> Option<u32> {
    // SAFETY: single-threaded compositor process.
    unsafe {
        if !*core::ptr::addr_of!(ANIM_CACHE_ACTIVE) {
            return None;
        }
        let bx = *core::ptr::addr_of!(ANIM_CACHE_BX);
        let by = *core::ptr::addr_of!(ANIM_CACHE_BY);
        let bw = *core::ptr::addr_of!(ANIM_CACHE_BW);
        let bh = *core::ptr::addr_of!(ANIM_CACHE_BH);
        if px < bx || py < by || px >= bx + bw || py >= by + bh {
            return None;
        }
        let base_ptr = *core::ptr::addr_of!(ANIM_CACHE_BASE) as *const u32;
        let mut color = core::ptr::read_volatile(base_ptr.add(((py - by) * bw + (px - bx)) as usize));
        let index = *core::ptr::addr_of!(ANIM_CACHE_INDEX);
        let owner = *core::ptr::addr_of!(ANIM_CACHE_OWNER);
        let id = *core::ptr::addr_of!(ANIM_CACHE_ID);
        if index < *window_count() {
            let window = windows()[index];
            if window.used && window.owner == owner && window.id == id && window.visible {
                let nw = *core::ptr::addr_of!(ANIM_CACHE_NW);
                let nh = *core::ptr::addr_of!(ANIM_CACHE_NH);
                let lw = *core::ptr::addr_of!(ANIM_CACHE_LW);
                let lh = *core::ptr::addr_of!(ANIM_CACHE_LH);
                let (vx, vy, vw, vh, fade) = frame_visual(index);
                if vw > 0 && vh > 0 && fade != 0 {
                    // Map screen pixel to native layer space, including the
                    // scaled shadow margin around the visual rect.
                    let relx = px - vx;
                    let rely = py - vy;
                    let lx = ANIM_CACHE_MARGIN
                        + if vw != nw { relx * nw / vw } else { relx };
                    let ly = ANIM_CACHE_MARGIN
                        + if vh != nh { rely * nh / vh } else { rely };
                    if lx >= 0 && ly >= 0 && lx < lw && ly < lh {
                        let layer_ptr = *core::ptr::addr_of!(ANIM_CACHE_LAYER) as *const u32;
                        let value = core::ptr::read_volatile(layer_ptr.add((ly * lw + lx) as usize));
                        let la = (value >> 24) as u32;
                        let alpha = (la * fade as u32 + 127) / 255;
                        let screen = display();
                        if alpha >= 255 {
                            color = screen.pack(
                                ((value >> 16) & 0xff) as u8,
                                ((value >> 8) & 0xff) as u8,
                                (value & 0xff) as u8,
                            );
                        } else if alpha != 0 {
                            let rgb = value & 0x00ff_ffff;
                            let base = screen.unpack(color);
                            let blended = ui::motion::mix(base, rgb, alpha * 1000 / 255);
                            color = screen.pack(
                                ((blended >> 16) & 0xff) as u8,
                                ((blended >> 8) & 0xff) as u8,
                                (blended & 0xff) as u8,
                            );
                        }
                    }
                }
            }
        }
        Some(color)
    }
}

fn close_snapshots() -> &'static mut [CloseSnapshot; MAX_CLOSE_SNAPSHOTS] {
    // SAFETY: single-threaded compositor process; borrows stay short.
    unsafe { &mut *core::ptr::addr_of_mut!(CLOSE_SNAPSHOTS) }
}

fn close_snapshot_any_active() -> bool {
    let mut slot = 0usize;
    while slot < MAX_CLOSE_SNAPSHOTS {
        if close_snapshots()[slot].active {
            return true;
        }
        slot += 1;
    }
    false
}

fn close_snapshot_progress(snap: &CloseSnapshot, now: u64) -> u32 {
    let dur_ms = snap.dur_ns / 1_000_000;
    if dur_ms == 0 {
        return 1000;
    }
    ui::motion::progress(snap.start_ns, now, dur_ms, active_theme().motion_leave)
}

fn close_snapshot_finish(slot: usize) {
    let snap = close_snapshots()[slot];
    if !snap.active {
        return;
    }
    add_damage(snap.x0, snap.y0, snap.w0, snap.h0);
    if snap.pages != 0 && snap.layer != 0 {
        let _ = sys::unmap_anon(snap.layer);
    }
    close_snapshots()[slot] = CloseSnapshot::EMPTY;
    put(b"FORGEFRAME: m4v2 compositor motion-end kind=close owner=");
    put_u64(snap.owner);
    put(b" id=");
    put_u64(snap.id);
    put(b" removed=yes\r\n");
}

/// Cached background under the whole snapshot native rect, at the current
/// screen pixel. Used instead of recomposing the live desktop every frame.
fn close_snapshot_base_at(px: i64, py: i64) -> Option<u32> {
    // SAFETY: present() set FRAME_NOW_NS for this frame.
    let now = unsafe { *core::ptr::addr_of!(FRAME_NOW_NS) };
    let mut slot = 0usize;
    while slot < MAX_CLOSE_SNAPSHOTS {
        let snap = close_snapshots()[slot];
        if snap.active {
            let p = close_snapshot_progress(&snap, now);
            let vx = lerp_i64(snap.x0, snap.x1, p);
            let vy = lerp_i64(snap.y0, snap.y1, p);
            let vw = lerp_i64(snap.w0, snap.w1, p);
            let vh = lerp_i64(snap.h0, snap.h1, p);
            let fade = lerp_u8(snap.a0, snap.a1, p);
            if fade != 0 && px >= vx && py >= vy && px < vx + vw && py < vy + vh {
                let bx = px - snap.x0;
                let by = py - snap.y0;
                if bx >= 0 && by >= 0 && bx < snap.native_w && by < snap.native_h {
                    let base = snap.base as *const u32;
                    // SAFETY: base covers native_w*native_h u32 pixels for the
                    // active snapshot; bx/by checked.
                    let value = unsafe {
                        core::ptr::read_volatile(
                            base.add((by * snap.native_w + bx) as usize),
                        )
                    };
                    return Some(value);
                }
            }
        }
        slot += 1;
    }
    None
}

/// Composite every active close snapshot over a packed screen pixel. The
/// snapshot layer and base are compositor anon memory; the released client
/// window is already gone.
fn close_snapshot_over(px: i64, py: i64, packed: u32) -> u32 {
    let screen = display();
    // SAFETY: present() set FRAME_NOW_NS for this frame.
    let now = unsafe { *core::ptr::addr_of!(FRAME_NOW_NS) };
    let mut color = screen.unpack(packed);
    let mut slot = 0usize;
    while slot < MAX_CLOSE_SNAPSHOTS {
        let snap = close_snapshots()[slot];
        if snap.active {
            let p = close_snapshot_progress(&snap, now);
            let vx = lerp_i64(snap.x0, snap.x1, p);
            let vy = lerp_i64(snap.y0, snap.y1, p);
            let vw = lerp_i64(snap.w0, snap.w1, p);
            let vh = lerp_i64(snap.h0, snap.h1, p);
            let fade = lerp_u8(snap.a0, snap.a1, p);
            if fade != 0 && vw > 0 && vh > 0 {
                let relx = px - vx;
                let rely = py - vy;
                if relx >= 0 && rely >= 0 && relx < vw && rely < vh {
                    let lx = if vw != snap.native_w {
                        relx * snap.native_w / vw
                    } else {
                        relx
                    };
                    let ly = if vh != snap.native_h {
                        rely * snap.native_h / vh
                    } else {
                        rely
                    };
                    if lx >= 0 && ly >= 0 && lx < snap.native_w && ly < snap.native_h {
                        let layer = snap.layer as *const u32;
                        // SAFETY: the layer mapping covers native_w*native_h
                        // u32 pixels for the active snapshot; lx/ly checked.
                        let value = unsafe {
                            core::ptr::read_volatile(
                                layer.add((ly * snap.native_w + lx) as usize),
                            )
                        };
                        let la = (value >> 24) & 0xff;
                        let alpha = (la * fade as u32 + 127) / 255;
                        let rgb = value & 0x00ff_ffff;
                        if alpha >= 255 {
                            color = rgb;
                        } else if alpha != 0 {
                            color = ui::motion::mix(color, rgb, alpha * 1000 / 255);
                        }
                    }
                }
            }
        }
        slot += 1;
    }
    screen.pack(
        ((color >> 16) & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        (color & 0xff) as u8,
    )
}

/// Capture the closing window into a compositor-owned snapshot. Returns false
/// when motion is off, the snapshot pool is full or the snapshot cannot be
/// allocated; the close then completes with no animation.
fn close_snapshot_start(index: usize) -> bool {
    let window = windows()[index];
    if window.shell || !window.visible || !motion_enabled() {
        return false;
    }
    let dur_ms = active_theme().motion_ms(active_theme().motion_normal_ms);
    if dur_ms == 0 {
        return false;
    }
    let mut slot = MAX_CLOSE_SNAPSHOTS;
    let mut probe = 0usize;
    while probe < MAX_CLOSE_SNAPSHOTS {
        if !close_snapshots()[probe].active {
            slot = probe;
            break;
        }
        probe += 1;
    }
    if slot == MAX_CLOSE_SNAPSHOTS {
        return false;
    }
    let nw = window.outer_w();
    let nh = window.outer_h();
    if nw <= 0 || nh <= 0 {
        return false;
    }
    let pixels = (nw as u64) * (nh as u64);
    // Layer plus cached background, both native rect, in one mapping.
    let bytes = pixels.saturating_mul(8);
    let pages = (bytes + 4095) / 4096;
    if pages == 0 || pages > 1024 {
        return false;
    }
    let mapped = sys::map_anon(pages);
    if mapped <= 0 {
        return false;
    }
    let layer = mapped as *mut u32;
    // SAFETY: the mapping covers 2 * pixels u32 words; pixels > 0.
    let base = unsafe { layer.add(pixels as usize) };
    // Capture the window layer at its native rect before the slot, handle and
    // buffer mapping are released.
    let visual = unsafe { &mut *core::ptr::addr_of_mut!(FRAME_VISUAL) };
    visual[index] = (window.x, window.y, nw, nh, 255);
    let mut ly = 0i64;
    while ly < nh {
        let mut lx = 0i64;
        while lx < nw {
            let value = anim_layer_pixel(index, &window, window.x + lx, window.y + ly);
            // SAFETY: the layer mapping covers nw*nh u32 pixels; lx/ly checked.
            unsafe {
                core::ptr::write_volatile(layer.add((ly * nw + lx) as usize), value);
            }
            lx += 1;
        }
        ly += 1;
    }
    // Capture the desktop under the window once, with the closing window
    // skipped, so animation frames never recomposite the live desktop.
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(ANIM_SKIP_INDEX) = index as i32;
    }
    ly = 0;
    while ly < nh {
        let mut lx = 0i64;
        while lx < nw {
            let value = compose_base_pixel(window.x + lx, window.y + ly);
            // SAFETY: the base region covers nw*nh u32 pixels; lx/ly checked.
            unsafe {
                core::ptr::write_volatile(base.add((ly * nw + lx) as usize), value);
            }
            lx += 1;
        }
        ly += 1;
    }
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(ANIM_SKIP_INDEX) = -1;
    }
    let end_w = nw * 96 / 100;
    let end_h = nh * 96 / 100;
    let end_x = window.x + (nw - end_w) / 2;
    let end_y = window.y + (nh - end_h) / 2;
    let now = motion_now();
    close_snapshots()[slot] = CloseSnapshot {
        active: true,
        owner: window.owner,
        id: window.id,
        layer: mapped as u64,
        base: base as u64,
        native_w: nw,
        native_h: nh,
        pages,
        start_ns: now,
        dur_ns: dur_ms.saturating_mul(1_000_000),
        x0: window.x,
        y0: window.y,
        w0: nw,
        h0: nh,
        x1: end_x,
        y1: end_y,
        w1: end_w,
        h1: end_h,
        a0: 255,
        a1: 0,
    };
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(NEXT_MOTION_FRAME_NS) = now.saturating_add(ui::motion::FRAME_NS);
        *core::ptr::addr_of_mut!(MOTION_LOG_UNTIL_NS) = now.saturating_add(80_000_000);
    }
    add_damage(window.x, window.y, nw, nh);
    put(b"FORGEFRAME: m4v2 compositor motion-start kind=close owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b" dur-us=");
    put_u64(dur_ms.saturating_mul(1000));
    put(b" curve=leave\r\n");
    true
}

fn motion_any_active() -> bool {
    if close_snapshot_any_active() {
        return true;
    }
    let count = *window_count();
    let mut index = 0usize;
    while index < count {
        if windows()[index].anim_kind != ANIM_NONE {
            return true;
        }
        index += 1;
    }
    false
}

fn anim_skipped(index: usize) -> bool {
    // SAFETY: single-threaded compositor process.
    unsafe { *core::ptr::addr_of!(ANIM_SKIP_INDEX) == index as i32 }
}

fn motion_start(
    index: usize,
    kind: u8,
    x0: i64,
    y0: i64,
    w0: i64,
    h0: i64,
    x1: i64,
    y1: i64,
    w1: i64,
    h1: i64,
    a0: u8,
    a1: u8,
    token_ms: u64,
) {
    let dur_ms = active_theme().motion_ms(token_ms);
    if dur_ms == 0 || !motion_enabled() {
        return;
    }
    anim_cache_build(index, x0, y0, w0, h0, x1, y1, w1, h1);
    let now = motion_now();
    let mut window = windows()[index];
    window.anim_kind = kind;
    window.anim_start_ns = now;
    window.anim_dur_ns = dur_ms.saturating_mul(1_000_000);
    window.anim_x0 = x0;
    window.anim_y0 = y0;
    window.anim_x1 = x1;
    window.anim_y1 = y1;
    window.anim_w0 = w0;
    window.anim_h0 = h0;
    window.anim_w1 = w1;
    window.anim_h1 = h1;
    window.anim_a0 = a0;
    window.anim_a1 = a1;
    windows()[index] = window;
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(NEXT_MOTION_FRAME_NS) = now.saturating_add(ui::motion::FRAME_NS);
        *core::ptr::addr_of_mut!(MOTION_LOG_UNTIL_NS) = now.saturating_add(80_000_000);
    }
    let m = ANIM_CACHE_MARGIN;
    add_window_damage(x0 - m, y0 - m, w0 + 2 * m, h0 + 2 * m);
    add_window_damage(x1 - m, y1 - m, w1 + 2 * m, h1 + 2 * m);
    put(b"FORGEFRAME: m4v2 compositor motion-start kind=");
    put(
        match kind {
            ANIM_OPEN => &b"open"[..],
            ANIM_CLOSE => &b"close"[..],
            ANIM_MINIMIZE => &b"minimize"[..],
            ANIM_RESTORE => &b"restore"[..],
            ANIM_FLYOUT_SHOW => &b"flyout-show"[..],
            _ => &b"none"[..],
        },
    );
    put(b" owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b" dur-us=");
    put_u64(dur_ms.saturating_mul(1000));
    put(b" curve=");
    put(match kind {
        ANIM_CLOSE | ANIM_MINIMIZE => &b"leave"[..],
        _ => &b"enter"[..],
    });
    put(b"\r\n");
}

fn start_open_animation(index: usize) {
    let window = windows()[index];
    if window.shell || !window.visible {
        return;
    }
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    let start_w = outer_w * 94 / 100;
    let start_h = outer_h * 94 / 100;
    let start_x = window.x + (outer_w - start_w) / 2;
    let start_y = window.y + (outer_h - start_h) / 2;
    motion_start(
        index,
        ANIM_OPEN,
        start_x,
        start_y,
        start_w,
        start_h,
        window.x,
        window.y,
        outer_w,
        outer_h,
        0,
        255,
        active_theme().motion_normal_ms,
    );
}

fn taskbar_target_rect(window: &Window) -> (i64, i64, i64, i64) {
    let screen = display();
    let taskbar_h = scale::px(48);
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    let w = (outer_w * 20 / 100).max(16);
    let h = (outer_h * 20 / 100).max(16);
    let cx = screen.width / 2;
    let cy = screen.height - taskbar_h / 2;
    (cx - w / 2, cy - h / 2, w, h)
}

fn start_minimize_animation(index: usize) {
    let window = windows()[index];
    if window.shell || !window.visible || window.anim_kind == ANIM_MINIMIZE {
        return;
    }
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    let (tx, ty, tw, th) = taskbar_target_rect(&window);
    motion_start(
        index,
        ANIM_MINIMIZE,
        window.x,
        window.y,
        outer_w,
        outer_h,
        tx,
        ty,
        tw,
        th,
        255,
        0,
        active_theme().motion_normal_ms,
    );
}

fn start_restore_animation(index: usize) {
    let window = windows()[index];
    if window.shell {
        return;
    }
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    let (tx, ty, tw, th) = taskbar_target_rect(&window);
    motion_start(
        index,
        ANIM_RESTORE,
        tx,
        ty,
        tw,
        th,
        window.x,
        window.y,
        outer_w,
        outer_h,
        0,
        255,
        active_theme().motion_normal_ms,
    );
}

fn start_flyout_animation(index: usize) {
    let window = windows()[index];
    if !window.shell || !window.flyout || !window.visible {
        return;
    }
    let offset = scale::px(14);
    motion_start(
        index,
        ANIM_FLYOUT_SHOW,
        window.x,
        window.y + offset,
        window.w,
        window.h,
        window.x,
        window.y,
        window.w,
        window.h,
        0,
        255,
        active_theme().motion_normal_ms,
    );
}

/// Immediate window teardown without starting an animation or presenting.
fn remove_window_now(index: usize) -> Window {
    let window = windows()[index];
    let _ = sys::shm_unmap(window.buffer_ptr);
    let _ = sys::handle_close(window.buffer_handle);
    forget_window_state(window.owner, window.id);
    if !window.shell {
        mark_state_dirty();
    }
    remove_window(index);
    window
}

/// Complete one window animation now. Returns true when the window was removed.
fn finish_window_anim(index: usize, now: u64) -> bool {
    let kind = windows()[index].anim_kind;
    if kind == ANIM_NONE {
        return false;
    }
    let mut window = windows()[index];
    let owner = window.owner;
    let id = window.id;
    window.anim_kind = ANIM_NONE;
    window.anim_start_ns = 0;
    window.anim_dur_ns = 0;
    let final_x = window.x;
    let final_y = window.y;
    let final_w = window.outer_w();
    let final_h = window.outer_h();
    let m = ANIM_CACHE_MARGIN;
    add_window_damage(final_x - m, final_y - m, final_w + 2 * m, final_h + 2 * m);
    if kind == ANIM_CLOSE {
        remove_window_now(index);
        put(b"FORGEFRAME: m4v2 compositor motion-end kind=close owner=");
        put_u64(owner);
        put(b" id=");
        put_u64(id);
        put(b" removed=yes\r\n");
        return true;
    }
    if kind == ANIM_MINIMIZE {
        window.visible = false;
        window.minimized = true;
    } else if kind == ANIM_RESTORE || kind == ANIM_FLYOUT_SHOW {
        window.visible = true;
        window.minimized = false;
    }
    windows()[index] = window;
    put(b"FORGEFRAME: m4v2 compositor motion-end kind=");
    put(
        match kind {
            ANIM_OPEN => &b"open"[..],
            ANIM_MINIMIZE => &b"minimize"[..],
            ANIM_RESTORE => &b"restore"[..],
            ANIM_FLYOUT_SHOW => &b"flyout-show"[..],
            _ => &b"none"[..],
        },
    );
    put(b" owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b" visible=");
    put_u64(if window.visible { 1 } else { 0 });
    put(b" minimized=");
    put_u64(if window.minimized { 1 } else { 0 });
    put(b" removed=no\r\n");
    let _ = now;
    false
}

/// Finish all running animations immediately (new input never waits). Close
/// animations complete their teardown first, so input sees the final desktop.
fn motion_snap_all() {
    if !motion_any_active() {
        return;
    }
    let now = sys::clock_ns();
    let mut index = 0usize;
    while index < *window_count() {
        if windows()[index].anim_kind != ANIM_NONE {
            if finish_window_anim(index, now) {
                continue;
            }
        }
        index += 1;
    }
    let mut slot = 0usize;
    while slot < MAX_CLOSE_SNAPSHOTS {
        let snap = close_snapshots()[slot];
        if snap.active {
            add_damage(snap.x0, snap.y0, snap.w0, snap.h0);
            close_snapshot_finish(slot);
        }
        slot += 1;
    }
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(NEXT_MOTION_FRAME_NS) = 0;
        *core::ptr::addr_of_mut!(MOTION_LOG_UNTIL_NS) = now.saturating_add(80_000_000);
    }
    put(b"FORGEFRAME: m4v2 compositor motion-snap reason=input\r\n");
    if *damage_count() > 0 {
        present();
    }
    anim_cache_release();
}

/// Advance every running animation by one 60 Hz frame.
fn motion_tick(now: u64) {
    let mut active = false;
    let mut index = 0usize;
    while index < *window_count() {
        let window = windows()[index];
        if window.anim_kind != ANIM_NONE {
            let (sx, sy, sw, sh) = (window.anim_x0, window.anim_y0, window.anim_w0, window.anim_h0);
            let (ex, ey, ew, eh) = (window.anim_x1, window.anim_y1, window.anim_w1, window.anim_h1);
            let m = ANIM_CACHE_MARGIN;
            add_window_damage(sx - m, sy - m, sw + 2 * m, sh + 2 * m);
            add_window_damage(ex - m, ey - m, ew + 2 * m, eh + 2 * m);
            if anim_progress(&window, now) >= 1000 {
                if finish_window_anim(index, now) {
                    continue;
                }
            } else {
                active = true;
            }
        }
        index += 1;
    }
    let mut slot = 0usize;
    while slot < MAX_CLOSE_SNAPSHOTS {
        let snap = close_snapshots()[slot];
        if snap.active {
            add_damage(snap.x0, snap.y0, snap.w0, snap.h0);
            if close_snapshot_progress(&snap, now) >= 1000 {
                close_snapshot_finish(slot);
            } else {
                active = true;
            }
        }
        slot += 1;
    }
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(NEXT_MOTION_FRAME_NS) = if active {
            now.saturating_add(ui::motion::FRAME_NS)
        } else {
            0
        };
        if active || *damage_count() > 0 {
            *core::ptr::addr_of_mut!(MOTION_LOG_UNTIL_NS) = now.saturating_add(80_000_000);
        }
    }
    let idle = !active && !motion_any_active();
    if idle {
        anim_cache_release();
    }
    if *damage_count() > 0 {
        present();
    }
    if idle {
        put(b"FORGEFRAME: m4v2 compositor motion-idle frame=0\r\n");
    }
}

// Anti-aliased cursor with a soft shadow baked into a small static cache. The
// hotspot is at cache (CURSOR_PAD, CURSOR_PAD); the cache covers the 12x18 arrow
// plus 4 px of shadow on every side.
fn cursor_inside_fx(x: f64, y: f64) -> bool {
    let head = y >= 0.0 && y < 12.0 && x >= 0.0 && x <= y;
    let tail = y >= 8.0 && y < 18.0 && x >= 4.0 && x <= 7.0;
    head || tail
}

fn build_cursor_cache() {
    // SAFETY: single-threaded compositor process.
    let cache = unsafe { &mut *core::ptr::addr_of_mut!(CURSOR_CACHE) };
    let hc_cache = unsafe { &mut *core::ptr::addr_of_mut!(CURSOR_CACHE_HC) };
    let mut fill = [0u8; CURSOR_CACHE_LEN];
    let mut y = 0i64;
    while y < CURSOR_CACHE_H {
        let mut x = 0i64;
        while x < CURSOR_CACHE_W {
            let lx = x - CURSOR_PAD;
            let ly = y - CURSOR_PAD;
            let mut hits = 0u32;
            let mut sy = 0usize;
            while sy < 4 {
                let mut sx = 0usize;
                while sx < 4 {
                    let px = lx as f64 + (sx as f64 + 0.5) / 4.0;
                    let py = ly as f64 + (sy as f64 + 0.5) / 4.0;
                    if cursor_inside_fx(px, py) {
                        hits += 1;
                    }
                    sx += 1;
                }
                sy += 1;
            }
            fill[(y * CURSOR_CACHE_W + x) as usize] = (hits * 255 / 16) as u8;
            x += 1;
        }
        y += 1;
    }
    let sample = |arr: &[u8; CURSOR_CACHE_LEN], x: i64, y: i64| -> u32 {
        if x < 0 || y < 0 || x >= CURSOR_CACHE_W || y >= CURSOR_CACHE_H {
            0
        } else {
            arr[(y * CURSOR_CACHE_W + x) as usize] as u32
        }
    };
    y = 0;
    while y < CURSOR_CACHE_H {
        let mut x = 0i64;
        while x < CURSOR_CACHE_W {
            let idx = (y * CURSOR_CACHE_W + x) as usize;
            let f = fill[idx] as u32;
            let mut outline = f;
            let mut dy = -1i64;
            while dy <= 1 {
                let mut dx = -1i64;
                while dx <= 1 {
                    outline = outline.max(sample(&fill, x + dx, y + dy));
                    dx += 1;
                }
                dy += 1;
            }
            // Soft shadow: 5x5 average of shape coverage offset +2,+2.
            let mut sum = 0u32;
            dy = -2;
            while dy <= 2 {
                let mut dx = -2i64;
                while dx <= 2 {
                    sum += sample(&fill, x - 2 + dx, y - 2 + dy);
                    dx += 1;
                }
                dy += 1;
            }
            let blur = sum / 25;
            let shadow_a = blur * 120 / 255;
            let white = if outline > 0 { f * 255 / outline } else { 0 };
            // High contrast: opaque solid fill, no shadow, no partial alpha
            // beyond the one-pixel AA edge (matches solid masks).
            let hc_a = if outline >= 128 { 255u32 } else { 0 };
            let hc_rgb = if outline > 0 && f * 2 >= outline {
                0x00ff_ffffu32
            } else {
                0u32
            };
            hc_cache[idx] = (hc_a << 24) | hc_rgb;
            let final_a = outline + shadow_a * (255 - outline) / 255;
            if final_a == 0 {
                cache[idx] = 0;
            } else {
                let r = ((white * outline) / final_a).min(255);
                let rgb = (r << 16) | (r << 8) | r;
                cache[idx] = (final_a.min(255) << 24) | rgb;
            }
            x += 1;
        }
        y += 1;
    }
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(CURSOR_AA_READY) = true;
    }
    put(b"FORGEFRAME: m4v2 compositor cursor aa=yes shadow=soft w=");
    put_i64(CURSOR_W);
    put(b" h=");
    put_i64(CURSOR_H);
    put(b" damage=");
    put_i64(CURSOR_CACHE_W);
    put(b"x");
    put_i64(CURSOR_CACHE_H);
    put(b"\r\n");
}

/// Report and initialise the blur and 9-slice shadow caches for the active
/// theme. High contrast logs a disabled blur cache and builds zero-alpha tiles.
fn log_render_caches() {
    let theme = active_theme();
    let shadow_bytes = ui::surface::prepare_shadows(theme, radius_px());
    put(b"FORGEFRAME: m4v1c compositor shadow-cache levels=4 bytes=");
    put_u64(shadow_bytes as u64);
    put(b" reserved=");
    put_u64(ui::surface::shadow_cache_reserved() as u64);
    put(b"\r\n");
    let index = settings().theme;
    if index == 2 || theme.name == "high-contrast" {
        put(b"FORGEFRAME: m4v1c compositor blur-cache theme=high-contrast enabled=no bytes=0 reserved=");
        put_u64(ACTIVE_BLUR_RESERVED as u64);
        put(b"\r\n");
    } else {
        ensure_blur(if index == 1 { 1 } else { 0 }, display());
    }
}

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

fn send_theme_message(owner: u64) {
    let s = settings();
    let message = sys::Message {
        kind: sys::MSG_THEME,
        flags: 0,
        sender_pid: 0,
        arg0: s.theme,
        arg1: s.accent as u64,
        arg2: s.wallpaper_mode(),
        arg3: if s.wallpaper == settings_core::WALLPAPER_DEFAULT {
            0
        } else {
            s.wallpaper as u64
        },
        arg4: 0,
        handle: 0,
    };
    let _ = sys::channel_send(owner, &message);
}

fn log_settings_changed(s: &settings_core::Settings, owner: u64) {
    let token = ui::theme::accent_token(s.accent);
    let mut hex_buf = [0u8; 8];
    let hex_len = if s.wallpaper == settings_core::WALLPAPER_DEFAULT {
        0
    } else {
        settings_core::write_hex(&mut hex_buf, 0, s.wallpaper)
    };
    let wallpaper: &[u8] = if hex_len == 0 {
        b"default"
    } else {
        &hex_buf[..hex_len]
    };
    put(b"FORGEFRAME: m4k compositor settings changed owner=");
    put_u64(owner);
    put(b" theme=");
    put(settings_core::theme_name(s.theme));
    put(b" accent=");
    put(token.name.as_bytes());
    put(b" wallpaper=");
    put(wallpaper);
    put(b"\r\n");
}

/// Select the settings state, notify every live client and the shell once,
/// repaint the screen and log the new state.
fn apply_settings_state(next: settings_core::Settings, owner: u64) {
    // SAFETY: single-threaded user process.
    unsafe {
        *core::ptr::addr_of_mut!(SETTINGS) = next;
    }
    refresh_active_theme();
    refresh_shared_font();
    wallpaper_prepare(next.theme);
    log_render_caches();
    let mut owners = [0u64; MAX_WINDOWS];
    let mut owner_count = 0usize;
    let count = *window_count();
    let mut i = 0usize;
    while i < count {
        let window = windows()[i];
        if window.used && window.owner != 0 {
            let mut seen = false;
            let mut j = 0usize;
            while j < owner_count {
                if owners[j] == window.owner {
                    seen = true;
                    break;
                }
                j += 1;
            }
            if !seen {
                owners[owner_count] = window.owner;
                owner_count += 1;
                send_theme_message(window.owner);
            }
        }
        i += 1;
    }
    let screen = display();
    add_damage(0, 0, screen.width, screen.height);
    present();
    mark_state_dirty();
    let selected = next.resolved_theme();
    put(b"FORGEFRAME: m4j compositor theme index=");
    put_u64(next.theme);
    put(b" name=");
    put(selected.name.as_bytes());
    put(b"\r\n");
    log_settings_changed(&next, owner);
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

/// Render a window title into a bounded scratch canvas, then keep only a
/// compact 1-bit text mask from a small shared pool. The compositor draws
/// the frame, icon and control buttons; the toolkit supplies the typeface and
/// app icons.
fn clear_title(index: usize) {
    // SAFETY: single-threaded user process.
    unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            TITLES[index][byte] = 0;
            byte += 1;
        }
        TITLE_LENS[index] = 0;
        TITLE_SLOTS[index] = TITLE_SLOT_NONE;
    }
    rebuild_window_masks(index);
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
        TITLE_SLOTS[to] = TITLE_SLOTS[from];
        let mut word = 0usize;
        while word < ICON_MASK_WORDS {
            ICON_MASKS[to][word] = ICON_MASKS[from][word];
            word += 1;
        }
    }
}

fn rebuild_window_masks(index: usize) {
    rebuild_title_mask(index);
    rebuild_icon_mask(index);
}

fn icon_id_for_title(title: &[u8]) -> usize {
    let starts = |prefix: &[u8]| -> bool {
        title.len() >= prefix.len() && &title[..prefix.len()] == prefix
    };
    if starts(b"Files") {
        1
    } else if starts(b"Terminal") {
        2
    } else {
        9
    }
}

fn alloc_title_slot(index: usize) -> Option<usize> {
    // SAFETY: single-threaded user process.
    unsafe {
        let existing = TITLE_SLOTS[index];
        if existing != TITLE_SLOT_NONE && (existing as usize) < TITLE_SLOT_COUNT {
            return Some(existing as usize);
        }
        let mut slot = 0usize;
        while slot < TITLE_SLOT_COUNT {
            let mut used = false;
            let mut other = 0usize;
            while other < MAX_WINDOWS {
                if TITLE_SLOTS[other] == slot as u8 {
                    used = true;
                    break;
                }
                other += 1;
            }
            if !used {
                TITLE_SLOTS[index] = slot as u8;
                return Some(slot);
            }
            slot += 1;
        }
    }
    None
}

fn title_ui_font_ready() -> bool {
    // SAFETY: single-threaded user process; written once when the font loads.
    unsafe { *core::ptr::addr_of!(TITLE_UI_FONT_VALID) }
}

fn title_ui_font() -> &'static ui::ui_font::UiFont<'static> {
    // SAFETY: single-threaded user process; the parsed font borrows a live
    // read-only mapping of the sealed shared font object.
    unsafe { &*core::ptr::addr_of!(TITLE_UI_FONT) }
}

fn load_title_ui_font(handle: u64) {
    let mapped = sys::shm_map_read_only(handle);
    if mapped <= 0 {
        return;
    }
    let ptr = mapped as *const u8;
    // SAFETY: the sealed shared font object is immutable for the process
    // lifetime; `shared_font().bytes` is the validated object size.
    let data: &'static [u8] = unsafe { core::slice::from_raw_parts(ptr, shared_font().bytes as usize) };
    match ui::ui_font::UiFont::parse(data) {
        Ok(parsed) => {
            // SAFETY: single-threaded compositor; written before titles render.
            unsafe {
                core::ptr::write(core::ptr::addr_of_mut!(TITLE_UI_FONT), parsed);
                core::ptr::write(core::ptr::addr_of_mut!(TITLE_UI_FONT_VALID), true);
            }
            put(b"FORGEFRAME: m4v1 compositor title-font=inter source=shm\r\n");
        }
        Err(_) => {
            unsafe {
                core::ptr::write(core::ptr::addr_of_mut!(TITLE_UI_FONT_VALID), false);
            }
        }
    }
}

fn title_ui_atlas() -> Option<usize> {
    if !title_ui_font_ready() {
        return None;
    }
    let token = ui::theme::TYPE_RAMP.body_strong;
    let physical = scale::px_at(token.size_px as i64, scale::percent());
    title_ui_font().atlas_index(physical, token.weight)
}

fn title_text_y() -> i64 {
    if let Some(atlas) = title_ui_atlas() {
        if let Some(info) = title_ui_font().atlas_info(atlas) {
            return ((title_h_px() - info.line_height) / 2).max(0);
        }
    }
    let body_scale = scale::font_scale_at(1, scale::percent());
    (title_h_px() - font::CELL_HEIGHT * body_scale) / 2
}

fn rebuild_title_mask(index: usize) {
    let mut title = [0u8; 32];
    // SAFETY: single-threaded user process.
    let title_len = unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            title[byte] = TITLES[index][byte];
            byte += 1;
        }
        TITLE_LENS[index].min(32)
    };
    if title_len == 0 {
        // SAFETY: single-threaded user process.
        unsafe {
            TITLE_SLOTS[index] = TITLE_SLOT_NONE;
        }
        return;
    }
    let Some(slot) = alloc_title_slot(index) else {
        return;
    };
    // SAFETY: single-threaded user process.
    unsafe {
        let mut word = 0usize;
        while word < TITLE_MASK_WORDS {
            TITLE_MASKS[slot][word] = 0;
            word += 1;
        }
    }
    let scratch = title_scratch();
    if let Some(atlas) = title_ui_atlas() {
        let ui_font = title_ui_font();
        let mut char_index = 0usize;
        while char_index < title_len {
            let prefix_width = ui_font.text_width(atlas, &title[..char_index]);
            if prefix_width >= TITLE_MASK_COLS as i64 {
                break;
            }
            let mut clear = 0usize;
            while clear < TITLE_SCRATCH_W * TITLE_SCRATCH_H {
                scratch[clear] = 0;
                clear += 1;
            }
            let mut canvas =
                Canvas::new(&mut scratch[..], TITLE_SCRATCH_W as i64, TITLE_SCRATCH_H as i64);
            let glyph = &title[char_index..char_index + 1];
            ui_font.draw_text_top(&mut canvas, atlas, 0, 0, glyph, 0x00ff_ffff);
            let mut gy = 0i64;
            while gy < TITLE_MASK_ROWS as i64 && gy < TITLE_SCRATCH_H as i64 {
                let mut gx = 0i64;
                while gx < TITLE_SCRATCH_W as i64 {
                    let col = prefix_width + gx;
                    if col >= TITLE_MASK_COLS as i64 {
                        break;
                    }
                    if scratch[(gy * TITLE_SCRATCH_W as i64 + gx) as usize] != 0 {
                        // SAFETY: single-threaded user process; indices are in bounds.
                        unsafe {
                            let row = gy as usize;
                            let c = col as usize;
                            TITLE_MASKS[slot][row * TITLE_MASK_ROW_WORDS + c / 64] |=
                                1u64 << (c % 64);
                        }
                    }
                    gx += 1;
                }
                gy += 1;
            }
            char_index += 1;
        }
        return;
    }
    let body_scale = scale::font_scale_at(1, scale::percent());
    let advance = 8 * body_scale;
    let mut char_index = 0usize;
    while char_index < title_len {
        let mut clear = 0usize;
        while clear < TITLE_SCRATCH_W * TITLE_SCRATCH_H {
            scratch[clear] = 0;
            clear += 1;
        }
        let mut canvas =
            Canvas::new(&mut scratch[..], TITLE_SCRATCH_W as i64, TITLE_SCRATCH_H as i64);
        let glyph = &title[char_index..char_index + 1];
        font::draw_text(&mut canvas, font(), 0, 0, glyph, body_scale, 0x00ff_ffff);
        let base_col = char_index as i64 * advance;
        let mut gy = 0i64;
        while gy < TITLE_MASK_ROWS as i64 {
            let mut gx = 0i64;
            while gx < 16 && (gy / body_scale) < font::CELL_HEIGHT {
                let col = base_col + gx;
                if gx < advance
                    && col >= 0
                    && col < TITLE_MASK_COLS as i64
                    && scratch[(gy * TITLE_SCRATCH_W as i64 + gx) as usize] == 0x00ff_ffff
                {
                    // SAFETY: single-threaded user process; indices are in bounds.
                    unsafe {
                        let row = gy as usize;
                        let c = col as usize;
                        TITLE_MASKS[slot][row * TITLE_MASK_ROW_WORDS + c / 64] |=
                            1u64 << (c % 64);
                    }
                }
                gx += 1;
            }
            gy += 1;
        }
        char_index += 1;
    }
}

fn rebuild_icon_mask(index: usize) {
    let mut title = [0u8; 32];
    // SAFETY: single-threaded user process.
    let title_len = unsafe {
        let mut byte = 0usize;
        while byte < 32 {
            title[byte] = TITLES[index][byte];
            byte += 1;
        }
        TITLE_LENS[index].min(32)
    };
    let icon_id = icon_id_for_title(&title[..title_len]);
    let box_px = icon_size_px().clamp(1, 32) as usize;
    let scratch = title_scratch();
    let mut clear = 0usize;
    while clear < TITLE_SCRATCH_W * TITLE_SCRATCH_H {
        scratch[clear] = 0;
        clear += 1;
    }
    let mut canvas = Canvas::new(&mut scratch[..], TITLE_SCRATCH_W as i64, TITLE_SCRATCH_H as i64);
    let scaled_theme = current_theme().scaled(scale::percent());
    let drawn = ui::icons::embedded().draw_box(
        &mut canvas,
        0,
        0,
        ICON_SIZE,
        scale::percent(),
        icon_id,
        &scaled_theme,
        0x00ff_ffff,
    );
    if !drawn {
        // Fallback placeholder: a simple window outline.
        let stroke = (box_px / 8).max(1);
        let mut y = 1usize;
        while y + 1 < box_px {
            let mut x = 1usize;
            while x + 1 < box_px {
                let edge = x < 1 + stroke
                    || x + 1 + stroke >= box_px
                    || y < 1 + stroke
                    || y + 1 + stroke >= box_px
                    || y == box_px / 3;
                if edge {
                    scratch[y * TITLE_SCRATCH_W + x] = 0x00ff_ffff;
                }
                x += 1;
            }
            y += 1;
        }
    }
    // SAFETY: single-threaded user process.
    unsafe {
        let mut word = 0usize;
        while word < ICON_MASK_WORDS {
            ICON_MASKS[index][word] = 0;
            word += 1;
        }
        let mut row = 0usize;
        while row < box_px {
            let mut col = 0usize;
            while col < box_px {
                if row < TITLE_SCRATCH_H && col < TITLE_SCRATCH_W
                    && scratch[row * TITLE_SCRATCH_W + col] == 0x00ff_ffff
                {
                    let bit = row * 32 + col;
                    ICON_MASKS[index][bit / 64] |= 1u64 << (bit % 64);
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

fn key_route_drops() -> &'static mut u64 {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(KEY_ROUTE_DROPS) }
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

/// Extra damage margin for the widest elevation shadow (offset + blur) plus
/// anti-aliased corner pixels. Zero-alpha high contrast uses only the 3 px AA
/// margin, so no shadow pixels are dirtied there.
fn shadow_margin() -> i64 {
    let theme = active_theme();
    let mut margin = 3i64;
    let mut index = 0usize;
    while index < 4 {
        let shadow = theme.elevations[index];
        let extent = shadow.dy as i64 + shadow.blur as i64;
        if extent + 3 > margin {
            margin = extent + 3;
        }
        index += 1;
    }
    margin
}

/// Dirty a window rectangle including the shadow area outside it so window
/// creation, moves, focus changes and flyout show/hide repaint shadows.
fn add_window_damage(x: i64, y: i64, w: i64, h: i64) {
    let margin = shadow_margin();
    add_damage(x - margin, y - margin, w + 2 * margin, h + 2 * margin);
}

fn in_rounded(lx: i64, ly: i64, w: i64, h: i64) -> bool {
    in_rounded_r(lx, ly, w, h, radius_px())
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

fn blend_channel(fg: u32, bg: u32, alpha: u32) -> u32 {
    (fg * alpha + bg * (255 - alpha) + 127) / 255
}

fn blend_rgb(fg: u32, bg: u32, alpha: u8) -> u32 {
    let a = alpha as u32;
    let r = blend_channel((fg >> 16) & 0xff, (bg >> 16) & 0xff, a);
    let g = blend_channel((fg >> 8) & 0xff, (bg >> 8) & 0xff, a);
    let b = blend_channel(fg & 0xff, bg & 0xff, a);
    (r << 16) | (g << 8) | b
}

fn wallpaper_lerp(a: u8, b: u8, t: i64) -> u8 {
    let value = a as i64 + ((b as i64 - a as i64) * t) / 255;
    value.clamp(0, 255) as u8
}

#[derive(Clone, Copy)]
struct MappedShape {
    x0: i64,
    y0: i64,
    rw: i64,
    rh: i64,
    r: i64,
    sw: i64,
    color: u32,
    alpha: u8,
}

fn wallpaper_cache(index: usize) -> &'static WallpaperCache {
    // SAFETY: single-threaded user process; caches are built once and read only.
    unsafe { &*core::ptr::addr_of!(WALLPAPERS[index]) }
}

fn wallpaper_cache_mut(index: usize) -> &'static mut WallpaperCache {
    // SAFETY: single-threaded user process; only one cache is built at a time.
    unsafe { &mut *core::ptr::addr_of_mut!(WALLPAPERS[index]) }
}

/// Dark and light use the SVG run cache; high contrast uses a plain solid
/// colour from its token set, so it needs no cache build.
fn wallpaper_prepare(index: u64) {
    if index == 1 {
        wallpaper_build(1);
    } else if index != 2 {
        wallpaper_build(0);
    }
}

#[derive(Clone, Copy)]
struct BlurCache {
    ready: bool,
    theme_index: u64,
    wallpaper: u32,
    w: i64,
    h: i64,
    pixels: [u16; BLUR_MAX_W * BLUR_MAX_H],
}

impl BlurCache {
    const EMPTY: Self = Self {
        ready: false,
        theme_index: 0,
        wallpaper: 0,
        w: 0,
        h: 0,
        pixels: [0; BLUR_MAX_W * BLUR_MAX_H],
    };
}

/// Blur cache per pattern theme: 0 dark, 1 light. High contrast has none.
static mut BLUR_CACHES: [BlurCache; 2] = [BlurCache::EMPTY, BlurCache::EMPTY];

fn blur_cache(index: usize) -> &'static mut BlurCache {
    // SAFETY: single-threaded user process; the cache is rebuilt only when the
    // theme or wallpaper key changes and is read-only between builds.
    unsafe { &mut *core::ptr::addr_of_mut!(BLUR_CACHES[index.min(1)]) }
}

fn pack_rgb565(r: u32, g: u32, b: u32) -> u16 {
    (((r >> 3) & 0x1f) << 11 | ((g >> 2) & 0x3f) << 5 | ((b >> 3) & 0x1f)) as u16
}

fn unpack_rgb565(value: u16) -> u32 {
    let r = ((value >> 11) & 0x1f) as u32;
    let g = ((value >> 5) & 0x3f) as u32;
    let b = (value & 0x1f) as u32;
    let r = (r << 3) | (r >> 2);
    let g = (g << 2) | (g >> 4);
    let b = (b << 3) | (b >> 2);
    (r << 16) | (g << 8) | b
}

/// 4x4 ordered Bayer threshold (0..15) for dithering the RGB565 blur cache
/// when it is expanded back to 8-bit RGB. The pattern hides 5/6-bit steps
/// across the large bilinear wallpaper wash.
fn bayer4(x: i64, y: i64) -> i32 {
    const MATRIX: [u8; 16] = [0, 8, 2, 10, 12, 4, 14, 6, 3, 11, 1, 9, 15, 7, 13, 5];
    MATRIX[((y as usize & 3) << 2) | (x as usize & 3)] as i32
}

fn dither_rgb565_expand(color: u32, px: i64, py: i64) -> u32 {
    let step = bayer4(px, py) - 7;
    let clamp = |value: u32, delta: i32| -> u32 { (value as i32 + delta).clamp(0, 255) as u32 };
    let r = clamp((color >> 16) & 0xff, step / 2);
    let g = clamp((color >> 8) & 0xff, step / 3);
    let b = clamp(color & 0xff, step / 2);
    (r << 16) | (g << 8) | b
}

/// Build the blurred wallpaper cache for `index` once per theme and wallpaper
/// selection. Every cell averages a 3x3 sample grid of the rendered wallpaper.
fn ensure_blur(index: usize, screen: &Display) {
    let current = settings();
    let cache = blur_cache(index);
    if cache.ready
        && cache.theme_index == index as u64
        && cache.wallpaper == current.wallpaper
    {
        return;
    }
    // 20 px cells cover 1920x1080 (96x54). 2560x1440 uses 28 px cells
    // (92x52) so both fit the same fixed 96x64 cache budget.
    let step = if screen.width > 1920 || screen.height > 1080 {
        28
    } else {
        BLUR_STEP
    };
    let cw = ((screen.width + step - 1) / step).clamp(1, BLUR_MAX_W as i64);
    let ch = ((screen.height + step - 1) / step).clamp(1, BLUR_MAX_H as i64);
    cache.w = cw;
    cache.h = ch;
    let mut cy = 0i64;
    while cy < ch {
        let sample_y = (cy * step + step / 2).min(screen.height - 1);
        let mut cx = 0i64;
        while cx < cw {
            let sample_x = (cx * step + step / 2).min(screen.width - 1);
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut sy = -1i64;
            while sy <= 1 {
                let py = (sample_y + sy * 8).clamp(0, screen.height - 1);
                let mut sx = -1i64;
                while sx <= 1 {
                    let px = (sample_x + sx * 8).clamp(0, screen.width - 1);
                    let rgb = screen.unpack(wallpaper_pixel(screen, px, py));
                    sr += (rgb >> 16) & 0xff;
                    sg += (rgb >> 8) & 0xff;
                    sb += rgb & 0xff;
                    sx += 1;
                }
                sy += 1;
            }
            cache.pixels[cy as usize * BLUR_MAX_W + cx as usize] =
                pack_rgb565(sr / 9, sg / 9, sb / 9);
            cx += 1;
        }
        cy += 1;
    }
    cache.theme_index = index as u64;
    cache.wallpaper = current.wallpaper;
    cache.ready = true;
    let theme_name: &[u8] = if index == 1 { b"light" } else { b"dark" };
    put(b"FORGEFRAME: m4v1c compositor blur-cache theme=");
    put(theme_name);
    put(b" cells=");
    put_i64(cw);
    put(b"x");
    put_i64(ch);
    put(b" bytes=");
    put_u64((cw * ch * 2) as u64);
    put(b" reserved=");
    put_u64(ACTIVE_BLUR_RESERVED as u64);
    put(b" builds=1\r\n");
    put(b"FORGEFRAME: m4v2 compositor blur-cache theme=");
    put(theme_name);
    put(b" cells=");
    put_i64(cw);
    put(b"x");
    put_i64(ch);
    put(b" bytes=");
    put_u64((cw * ch * 2) as u64);
    put(b" reserved=");
    put_u64(ACTIVE_BLUR_RESERVED as u64);
    put(b" upsample=bilinear dither=bayer4x4\r\n");
}

/// Bilinear sample of the cached blurred wallpaper in RGB, with no tint.
fn blur_sample(index: usize, screen: &Display, px: i64, py: i64) -> u32 {
    ensure_blur(index, screen);
    let cache = blur_cache(index);
    if cache.w <= 0 || cache.h <= 0 {
        return DESKTOP_COLOR;
    }
    let cw = cache.w;
    let ch = cache.h;
    let max_x = (screen.width - 1).max(1);
    let max_y = (screen.height - 1).max(1);
    let fx = (px.clamp(0, screen.width - 1) * (cw - 1) * 256) / max_x;
    let fy = (py.clamp(0, screen.height - 1) * (ch - 1) * 256) / max_y;
    let gx = (fx >> 8).clamp(0, cw - 1);
    let gy = (fy >> 8).clamp(0, ch - 1);
    let gx1 = (gx + 1).min(cw - 1);
    let gy1 = (gy + 1).min(ch - 1);
    let tx = fx & 255;
    let ty = fy & 255;
    let at = |ix: i64, iy: i64| -> u32 {
        unpack_rgb565(cache.pixels[iy as usize * BLUR_MAX_W + ix as usize])
    };
    let c00 = at(gx, gy);
    let c10 = at(gx1, gy);
    let c01 = at(gx, gy1);
    let c11 = at(gx1, gy1);
    let mix = |a: u32, b: u32, c: u32, d: u32, ch: u32| -> u32 {
        let top = (a >> ch) & 0xff;
        let bot = (c >> ch) & 0xff;
        let t = (top * (256 - tx as u32) + ((b >> ch) & 0xff) * tx as u32) >> 8;
        let u = (bot * (256 - tx as u32) + ((d >> ch) & 0xff) * tx as u32) >> 8;
        (t * (256 - ty as u32) + u * ty as u32) >> 8
    };
    let r = mix(c00, c10, c01, c11, 16);
    let g = mix(c00, c10, c01, c11, 8);
    let b = mix(c00, c10, c01, c11, 0);
    dither_rgb565_expand((r << 16) | (g << 8) | b, px, py)
}

fn perturb_rgb(color: u32, delta: i32) -> u32 {
    let clamp = |v: u32| -> u32 { ((v as i32 + delta).clamp(0, 255)) as u32 };
    let r = clamp((color >> 16) & 0xff);
    let g = clamp((color >> 8) & 0xff);
    let b = clamp(color & 0xff);
    (r << 16) | (g << 8) | b
}

/// Mica window surface: cached blurred wallpaper tinted once with the theme
/// layer colour. High contrast returns the opaque flat layer with no blur.
fn mica_pixel(screen: &Display, theme: &theme::Theme, px: i64, py: i64) -> u32 {
    let index = settings().theme;
    if index == 2 || theme.name == "high-contrast" {
        return theme.surface_layer;
    }
    let blurred = blur_sample(if index == 1 { 1 } else { 0 }, screen, px, py);
    blend_rgb(theme.surface_layer, blurred, 196)
}

/// Acrylic flyout surface: cached blurred wallpaper plus flyout tint and a
/// deterministic fine noise texture. High contrast returns flat black.
fn acrylic_pixel(screen: &Display, theme: &theme::Theme, px: i64, py: i64) -> u32 {
    let index = settings().theme;
    if index == 2 || theme.name == "high-contrast" {
        return theme.surface_flyout;
    }
    let blurred = blur_sample(if index == 1 { 1 } else { 0 }, screen, px, py);
    let tinted = blend_rgb(theme.surface_flyout, blurred, 208);
    perturb_rgb(tinted, ui::draw::noise(px, py, BLUR_SEED))
}

fn wallpaper_build(cache_index: usize) {
    let cache = wallpaper_cache_mut(cache_index);
    if cache.ready {
        return;
    }
    let screen = display();
    let cw = screen.width.clamp(1, WALLPAPER_MAX_W as i64);
    let ch = screen.height.clamp(1, WALLPAPER_MAX_H as i64);
    let data = wallpaper_data::select(cache_index as u64, screen.width, screen.height);
    let top_r = ((data.bg_top >> 16) & 0xff) as u8;
    let top_g = ((data.bg_top >> 8) & 0xff) as u8;
    let top_b = (data.bg_top & 0xff) as u8;
    let bot_r = ((data.bg_bottom >> 16) & 0xff) as u8;
    let bot_g = ((data.bg_bottom >> 8) & 0xff) as u8;
    let bot_b = (data.bg_bottom & 0xff) as u8;
    let mut mapped = [MappedShape {
        x0: 0,
        y0: 0,
        rw: 0,
        rh: 0,
        r: 0,
        sw: 0,
        color: 0,
        alpha: 0,
    }; 16];
    let mut shape_count = 0usize;
    let mut index = 0usize;
    while index < data.shapes.len() && shape_count < mapped.len() {
        let shape = data.shapes[index];
        let x0 = shape.x * cw / data.view_w;
        let y0 = shape.y * ch / data.view_h;
        let x1 = (shape.x + shape.w) * cw / data.view_w;
        let y1 = (shape.y + shape.h) * ch / data.view_h;
        let rw = x1 - x0;
        let rh = y1 - y0;
        if rw > 0 && rh > 0 {
            let mut r = 0i64;
            if shape.rx > 0 {
                r = shape.rx * cw / data.view_w;
                let max_r = rw.min(rh) / 2;
                if r > max_r {
                    r = max_r;
                }
            }
            let sw = if shape.stroke > 0 {
                ((shape.stroke * cw + data.view_w / 2) / data.view_w).max(1)
            } else {
                0
            };
            mapped[shape_count] = MappedShape {
                x0,
                y0,
                rw,
                rh,
                r,
                sw,
                color: shape.color,
                alpha: shape.alpha,
            };
            shape_count += 1;
        }
        index += 1;
    }
    // Render every screen pixel once into a compact run-length cache: the
    // gradient base plus the SVG shapes, coalesced into runs per row.
    let mut total_runs = 0usize;
    let mut y = 0i64;
    while y < ch {
        let t = if ch > 1 { (y * 255) / (ch - 1) } else { 0 };
        let r = wallpaper_lerp(top_r, bot_r, t) as u32;
        let g = wallpaper_lerp(top_g, bot_g, t) as u32;
        let b = wallpaper_lerp(top_b, bot_b, t) as u32;
        let base = (r << 16) | (g << 8) | b;
        // SAFETY: single-threaded process; row buffer is private scratch.
        let row = unsafe { &mut *core::ptr::addr_of_mut!(WALLPAPER_ROW_BUF) };
        let mut x = 0i64;
        while x < cw {
            row[x as usize] = base;
            x += 1;
        }
        let mut shape_index = 0usize;
        while shape_index < shape_count {
            let shape = mapped[shape_index];
            if y < shape.y0 || y >= shape.y0 + shape.rh {
                shape_index += 1;
                continue;
            }
            let ly = y - shape.y0;
            let start_x = shape.x0.max(0);
            let end_x = (shape.x0 + shape.rw).min(cw);
            let mut px = start_x;
            while px < end_x {
                let lx = px - shape.x0;
                let inside = in_rounded_r(lx, ly, shape.rw, shape.rh, shape.r);
                let ink = if shape.sw > 0 {
                    if shape.rw <= 2 * shape.sw || shape.rh <= 2 * shape.sw {
                        false
                    } else if lx >= shape.sw
                        && ly >= shape.sw
                        && lx < shape.rw - shape.sw
                        && ly < shape.rh - shape.sw
                    {
                        !in_rounded_r(
                            lx - shape.sw,
                            ly - shape.sw,
                            shape.rw - 2 * shape.sw,
                            shape.rh - 2 * shape.sw,
                            (shape.r - shape.sw).max(0),
                        )
                    } else {
                        inside
                    }
                } else {
                    inside
                };
                if ink {
                    row[px as usize] = blend_rgb(shape.color, row[px as usize], shape.alpha);
                }
                px += 1;
            }
            shape_index += 1;
        }
        let row_start = total_runs;
        x = 0;
        while x < cw && total_runs < WALLPAPER_MAX_RUNS {
            let color = row[x as usize];
            let run_start = x;
            x += 1;
            while x < cw && row[x as usize] == color && (x - run_start) < 65535 {
                x += 1;
            }
            cache.r[total_runs] = ((color >> 16) & 0xff) as u8;
            cache.g[total_runs] = ((color >> 8) & 0xff) as u8;
            cache.b[total_runs] = (color & 0xff) as u8;
            cache.lengths[total_runs] = (x - run_start) as u16;
            total_runs += 1;
        }
        cache.row_start[y as usize] = row_start as u16;
        cache.row_end[y as usize] = total_runs as u16;
        y += 1;
    }
    cache.w = cw;
    cache.h = ch;
    cache.runs = total_runs;
    cache.ready = true;
    put(b"FORGEFRAME: m4g compositor wallpaper source=svg theme=");
    put(if cache_index == 1 { b"light" } else { b"dark" });
    put(b" size=");
    put_i64(cw);
    put(b"x");
    put_i64(ch);
    put(b" cached=yes runs=");
    put_u64(total_runs as u64);
    put(b" native=");
    put_i64(data.view_w);
    put(b"x");
    put_i64(data.view_h);
    put(b"\r\n");
}

fn wallpaper_pixel(screen: &Display, px: i64, py: i64) -> u32 {
    let current = settings();
    let selected = current.theme;
    if selected == 2 {
        // High contrast removes the wallpaper pattern and uses one opaque
        // colour from the high-contrast token set; it ignores accent and
        // solid wallpaper choices.
        return pack_color(screen, theme::HIGH_CONTRAST.color_bg);
    }
    if current.wallpaper != settings_core::WALLPAPER_DEFAULT {
        return pack_color(screen, current.wallpaper);
    }
    let cache = wallpaper_cache(if selected == 1 { 1 } else { 0 });
    if !cache.ready {
        return pack_color(screen, DESKTOP_COLOR);
    }
    if px >= 0 && py >= 0 && px < cache.w && py < cache.h {
        let start = cache.row_start[py as usize] as usize;
        let end = (cache.row_end[py as usize] as usize).min(cache.runs);
        let mut pos = 0i64;
        let mut idx = start;
        while idx < end {
            let len = cache.lengths[idx] as i64;
            if px < pos + len {
                let rgb = ((cache.r[idx] as u32) << 16)
                    | ((cache.g[idx] as u32) << 8)
                    | (cache.b[idx] as u32);
                return pack_color(screen, rgb);
            }
            pos += len;
            idx += 1;
        }
    }
    pack_color(screen, DESKTOP_COLOR)
}

fn button_at(window: &Window, x: i64, y: i64) -> u8 {
    if window.shell || !window.visible {
        return 0;
    }
    let lx = x - window.x;
    let ly = y - window.y;
    let b = border_px();
    let th = title_h_px();
    let ow = window.outer_w();
    if ly < b || ly >= b + th {
        return 0;
    }
    let bw = button_w_px();
    let start = ow - b - 3 * bw;
    if lx < start || lx >= ow - b {
        return 0;
    }
    let slot = ((lx - start) / bw).clamp(0, 2);
    match slot {
        0 => 1,
        1 => 2,
        _ => 3,
    }
}

fn button_rect_local(window: &Window, btn: u8) -> (i64, i64, i64, i64) {
    let slot = match btn {
        1 => 0i64,
        2 => 1,
        _ => 2,
    };
    let bw = button_w_px();
    let b = border_px();
    let x = window.outer_w() - b - 3 * bw + slot * bw;
    (x, b, bw, title_h_px())
}

fn button_state(window: &Window, btn: u8) -> (bool, bool) {
    let state = ui();
    let hovered = state.hover_btn == btn
        && state.hover_btn_owner == window.owner
        && state.hover_btn_id == window.id;
    let pressed = state.pressed_btn == btn
        && state.pressed_btn_owner == window.owner
        && state.pressed_btn_id == window.id;
    (hovered, pressed)
}

fn button_glyph(btn: u8, ux: i64, uy: i64) -> bool {
    let g = scale::px(16);
    if ux < 0 || uy < 0 || ux >= g || uy >= g {
        return false;
    }
    let stroke = scale::px(2).max(1);
    match btn {
        1 => {
            let w = scale::px(10);
            let h = stroke;
            let x0 = (g - w) / 2;
            let y0 = (g - h) / 2;
            ux >= x0 && ux < x0 + w && uy >= y0 && uy < y0 + h
        }
        2 => {
            let side = scale::px(10);
            let x0 = (g - side) / 2;
            let y0 = (g - side) / 2;
            if ux < x0 || uy < y0 || ux >= x0 + side || uy >= y0 + side {
                return false;
            }
            let dx = ux - x0;
            let dy = uy - y0;
            dx < stroke || dy < stroke || dx >= side - stroke || dy >= side - stroke
        }
        3 => {
            let limit = stroke - 1;
            let d1 = (ux - uy).abs();
            let d2 = (ux + uy - (g - 1)).abs();
            d1 <= limit || d2 <= limit
        }
        _ => {
            let side = scale::px(8);
            let off = scale::px(3);
            let back = (g - side - off) / 2;
            let inner = |ox: i64, oy: i64| -> bool {
                ux >= ox && uy >= oy && ux < ox + side && uy < oy + side
            };
            let ring = |ox: i64, oy: i64| -> bool {
                if !inner(ox, oy) {
                    return false;
                }
                let dx = ux - ox;
                let dy = uy - oy;
                dx < stroke || dy < stroke || dx >= side - stroke || dy >= side - stroke
            };
            ring(back + off, back + off) || ring(back, back)
        }
    }
}

/// Read one raw value from a shell shared buffer. Alpha 0xFF marks a
/// transparent flyout pixel that the compositor fills with acrylic.
fn shell_buffer_pixel(window: &Window, lx: i64, ly: i64) -> Option<u32> {
    if lx < 0 || ly < 0 || lx >= window.w || ly >= window.h {
        return None;
    }
    let offset = ((ly as u64) * (window.w as u64) + lx as u64) * 4;
    if offset + 4 > window.buffer_size {
        return None;
    }
    // SAFETY: the shell buffer is mapped for the whole window and the offset
    // was checked against the validated size.
    Some(unsafe { core::ptr::read_volatile((window.buffer_ptr + offset) as *const u32) })
}

fn window_pixel(index: usize, window: &Window, px: i64, py: i64) -> u32 {
    let screen = display();
    let (vx, vy, vw, vh, _fade) = frame_visual(index);
    let slx = px - vx;
    let sly = py - vy;
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    if slx < 0 || sly < 0 || slx >= vw || sly >= vh || vw <= 0 || vh <= 0 {
        return wallpaper_pixel(screen, px, py);
    }
    // Sample the unscaled window buffer through the animated visual rect so
    // open/close scale and taskbar minimise/restore are true transforms.
    let lx = if vw != outer_w { slx * outer_w / vw } else { slx };
    let ly = if vh != outer_h { sly * outer_h / vh } else { sly };
    if window.shell {
        if window.flyout && !in_rounded_r(lx, ly, window.w, window.h, FLYOUT_RADIUS) {
            return wallpaper_pixel(screen, px, py);
        }
        if let Some(value) = shell_buffer_pixel(window, lx, ly) {
            return screen.pack(
                ((value >> 16) & 0xff) as u8,
                ((value >> 8) & 0xff) as u8,
                (value & 0xff) as u8,
            );
        }
        return wallpaper_pixel(screen, px, py);
    }
    let theme = active_theme();
    let b = border_px();
    let th = title_h_px();
    let focused = is_focused(window);
    // The 1 px stroke and rounded anti-aliasing are composited over this
    // surface in compose_base_pixel; the border band holds the flat layer.
    if lx < b || lx >= outer_w - b || ly < b || ly >= outer_h - b {
        return pack_color(screen, theme.surface_layer);
    }
    if ly < b + th {
        let bw = button_w_px();
        let buttons_start = outer_w - b - 3 * bw;
        let mut base = mica_pixel(screen, theme, px, py);
        if ly == b + th - 1 {
            base = blend_rgb(theme.stroke_subtle.rgb, base, theme.stroke_subtle.alpha);
        }
        if lx >= buttons_start {
            let slot = ((lx - buttons_start) / bw).clamp(0, 2);
            let btn = match slot {
                0 => 1,
                1 => 2,
                _ => 3,
            };
            let (bx, by, bw, bh) = button_rect_local(window, btn);
            let (hovered, pressed) = button_state(window, btn);
            let fill = if pressed {
                theme.color_pressed
            } else if hovered {
                theme.color_hover
            } else {
                0
            };
            let ux = lx - bx;
            let uy = ly - by;
            let g = scale::px(16);
            let gx = (bw - g) / 2;
            let gy = (bh - g) / 2;
            if ux >= gx && ux < gx + g && uy >= gy && uy < gy + g && button_glyph(btn, ux - gx, uy - gy) {
                let ink = if focused || hovered || pressed {
                    theme.color_title_text
                } else {
                    theme.color_text_muted
                };
                return pack_color(screen, ink);
            }
            if fill != 0 {
                return pack_color(screen, fill);
            }
            return pack_color(screen, base);
        }
        let ink = if focused {
            theme.color_title_text
        } else {
            theme.color_text_muted
        };
        let icon_box = icon_size_px();
        let ix = b + scale::px(8);
        let iy = b + (th - icon_box) / 2;
        if lx >= ix && lx < ix + icon_box && ly >= iy && ly < iy + icon_box {
            let col = (lx - ix) as usize;
            let row = (ly - iy) as usize;
            if col < 32 && row < 32 {
                let bit = row * 32 + col;
                // SAFETY: single-threaded user process.
                let word = unsafe { ICON_MASKS[index][bit / 64] };
                if word & (1u64 << (bit % 64)) != 0 {
                    return pack_color(screen, ink);
                }
            }
        }
        let tx0 = title_text_x();
        let text_limit = buttons_start - scale::px(4);
        if lx >= tx0 && lx < text_limit {
            let mx = lx - tx0;
            let ty = title_text_y();
            let my = ly - b - ty;
            // SAFETY: single-threaded user process.
            let slot = unsafe { TITLE_SLOTS[index] };
            if slot != TITLE_SLOT_NONE
                && (slot as usize) < TITLE_SLOT_COUNT
                && mx >= 0
                && mx < TITLE_MASK_COLS as i64
                && my >= 0
                && my < TITLE_MASK_ROWS as i64
            {
                let col = mx as usize;
                let row = my as usize;
                // SAFETY: single-threaded user process.
                let word = unsafe {
                    TITLE_MASKS[slot as usize][row * TITLE_MASK_ROW_WORDS + col / 64]
                };
                if word & (1u64 << (col % 64)) != 0 {
                    return pack_color(screen, ink);
                }
            }
        }
        return pack_color(screen, base);
    }
    let cx = lx - b;
    let cy = ly - b - th;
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
    pack_color(screen, theme.surface_layer)
}

fn cursor_pixel_at(lx: i64, ly: i64) -> Option<u32> {
    let cx = lx + CURSOR_PAD;
    let cy = ly + CURSOR_PAD;
    if cx < 0 || cy < 0 || cx >= CURSOR_CACHE_W || cy >= CURSOR_CACHE_H {
        return None;
    }
    // SAFETY: single-threaded compositor process; cache was built at startup.
    let value = unsafe {
        let ready = *core::ptr::addr_of!(CURSOR_AA_READY);
        if !ready {
            return None;
        }
        let cache = if active_theme().name == "high-contrast" {
            &*core::ptr::addr_of!(CURSOR_CACHE_HC)
        } else {
            &*core::ptr::addr_of!(CURSOR_CACHE)
        };
        cache[(cy * CURSOR_CACHE_W + cx) as usize]
    };
    if (value >> 24) == 0 {
        None
    } else {
        Some(value)
    }
}

fn cursor_damage(x: i64, y: i64) {
    add_damage(
        x - CURSOR_PAD,
        y - CURSOR_PAD,
        CURSOR_CACHE_W,
        CURSOR_CACHE_H,
    );
}

/// Blend black over `color` `count` times with the same shadow alpha. Used
/// for coincident stacked windows, where every shadow has the same geometry
/// and alpha; repeated squaring keeps the per-pixel work logarithmic.
fn blend_black_repeat(color: u32, alpha: u8, count: u32) -> u32 {
    if alpha == 0 || count == 0 {
        return color;
    }
    if count == 1 {
        return blend_rgb(0x000000, color, alpha);
    }
    // Fixed-point keep factor (1 - alpha/255)^count in Q16.
    let mut base = ((255u64 - alpha as u64) * 65536 + 127) / 255;
    let mut keep = 65536u64;
    let mut n = count as u64;
    while n != 0 {
        if n & 1 != 0 {
            keep = (keep * base + 32768) >> 16;
        }
        base = (base * base + 32768) >> 16;
        n >>= 1;
    }
    let kept = ((keep * 255 + 32768) >> 16).min(255) as u8;
    blend_rgb(0x000000, color, 255 - kept)
}

fn compose_base_pixel(px: i64, py: i64) -> u32 {
    let screen = display();
    let count = *window_count();
    let theme = active_theme();
    let high_contrast = theme.name == "high-contrast";
    // Internal colour is 0x00RRGGBB; pack once at the end.
    let mut color = screen.unpack(wallpaper_pixel(screen, px, py));
    if !ui().desktop_shown {
        let radius = radius_px();
        let stroke_w = theme.stroke_width.max(1);
        // Largest screen-space reach of any elevation shadow (blur plus
        // vertical offset). Windows outside this reach of the pixel cannot
        // draw its body or shadow, so skip them before shadow sampling.
        let mut max_margin = 0i64;
        let mut elevation_index = 0usize;
        while elevation_index < theme.elevations.len() {
            let token = theme.elevations[elevation_index];
            if token.alpha != 0 && token.blur > 0 {
                let blur = token.blur as i64;
                let dy = token.dy as i64;
                let margin = blur + if dy < 0 { -dy } else { dy };
                if margin > max_margin {
                    max_margin = margin;
                }
            }
            elevation_index += 1;
        }
        // Windows stack bottom-to-top. Find the topmost window whose opaque
        // full-coverage interior contains this pixel: every lower window and
        // its shadow is overwritten at this pixel, so skip them.
        let mut top_opaque: i32 = -1;
        // SAFETY: single-threaded compositor process; the box was written by
        // present() and can only be too large (never skip a needed opaque
        // window, because a missed scan simply draws every window in order).
        let (body_min_x, body_max_x, body_min_y, body_max_y) = unsafe {
            (
                *core::ptr::addr_of!(APP_BODY_MIN_X),
                *core::ptr::addr_of!(APP_BODY_MAX_X),
                *core::ptr::addr_of!(APP_BODY_MIN_Y),
                *core::ptr::addr_of!(APP_BODY_MAX_Y),
            )
        };
        if px >= body_min_x && px < body_max_x && py >= body_min_y && py < body_max_y {
            let mut scan = count;
            while scan != 0 {
                scan -= 1;
                if anim_skipped(scan) {
                    continue;
                }
                let window = &windows()[scan];
                if !window.used || !window.visible || window.shell {
                    continue;
                }
                let (vx, vy, vw, vh, fade) = frame_visual(scan);
                if fade != 255 || vw <= 0 || vh <= 0 {
                    continue;
                }
                let lx = px - vx;
                let ly = py - vy;
                if lx < 0 || ly < 0 || lx >= vw || ly >= vh {
                    continue;
                }
                if ui::draw::rounded_coverage(lx, ly, vw, vh, radius) >= 16 {
                    top_opaque = scan as i32;
                    break;
                }
            }
        }
        // SAFETY: single-threaded compositor process; stale reach boxes are
        // always a superset of the windows that still draw here.
        let (reach_min_x, reach_max_x, reach_min_y, reach_max_y) = unsafe {
            (
                *core::ptr::addr_of!(APP_REACH_MIN_X),
                *core::ptr::addr_of!(APP_REACH_MAX_X),
                *core::ptr::addr_of!(APP_REACH_MIN_Y),
                *core::ptr::addr_of!(APP_REACH_MAX_Y),
            )
        };
        let mut index = 0usize;
        while index < count {
            if px < reach_min_x
                || px >= reach_max_x
                || py < reach_min_y
                || py >= reach_max_y
            {
                break;
            }
            if anim_skipped(index) {
                index += 1;
                continue;
            }
            let window = &windows()[index];
            if !window.used || !window.visible || window.shell {
                index += 1;
                continue;
            }
            if top_opaque >= 0 && index < top_opaque as usize {
                index += 1;
                continue;
            }
            let outer_w = window.outer_w();
            let outer_h = window.outer_h();
            let (vx, vy, vw, vh, fade) = frame_visual(index);
            if px < vx - max_margin
                || px >= vx + vw + max_margin
                || py < vy - max_margin
                || py >= vy + vh + max_margin
            {
                index += 1;
                continue;
            }
            let focused = is_focused(window);
            // Focused windows use the dialog shadow; inactive windows the
            // lighter raised shadow. High contrast tokens are zero alpha.
            let elevation = if focused { 3 } else { 1 };
            let shadow_raw = if top_opaque >= 0 && index == top_opaque as usize {
                0
            } else {
                ui::surface::shadow_alpha_at(
                    theme,
                    elevation,
                    px,
                    py,
                    vx,
                    vy,
                    vw,
                    vh,
                    radius,
                )
            };
            let shadow = ((shadow_raw as u32 * fade as u32 + 127) / 255) as u8;
            let lx = px - vx;
            let ly = py - vy;
            let in_body = lx >= 0 && ly >= 0 && lx < vw && ly < vh;
            if shadow != 0 {
                if !in_body && top_opaque < 0 {
                    // Coincident stacked windows (same rect, fade and focus)
                    // all cast the same shadow at this pixel. Combine the run
                    // and skip their bodies, which do not contain the pixel.
                    let mut group = 1u32;
                    let mut next = index + 1;
                    while next < count {
                        if anim_skipped(next) {
                            next += 1;
                            continue;
                        }
                        let other = &windows()[next];
                        if !other.used || !other.visible || other.shell {
                            next += 1;
                            continue;
                        }
                        let (ox, oy, ow, oh, ofade) = frame_visual(next);
                        if ox != vx
                            || oy != vy
                            || ow != vw
                            || oh != vh
                            || ofade != fade
                            || is_focused(other) != focused
                        {
                            break;
                        }
                        group += 1;
                        next += 1;
                    }
                    if group > 1 {
                        color = blend_black_repeat(color, shadow, group);
                        index = next;
                        continue;
                    }
                }
                color = blend_rgb(0x000000, color, shadow);
            }
            if in_body {
                let cov = ui::draw::rounded_coverage(lx, ly, vw, vh, radius);
                if cov != 0 {
                    let mut surface = screen.unpack(window_pixel(index, window, px, py));
                    // Inactive windows dim slightly; high contrast keeps full
                    // contrast.
                    if !focused && !high_contrast {
                        surface = blend_rgb(0x000000, surface, 22);
                    }
                    let stroke_cov = ui::draw::stroke_coverage(lx, ly, vw, vh, radius, stroke_w);
                    if stroke_cov != 0 {
                        let (stroke_rgb, stroke_alpha) = if focused {
                            if high_contrast {
                                (0x00ff_ffffu32, 255u8)
                            } else {
                                (theme.color_accent, 255u8)
                            }
                        } else {
                            (theme.stroke_subtle.rgb, theme.stroke_subtle.alpha)
                        };
                        if stroke_alpha != 0 {
                            let alpha = ((stroke_alpha as u32 * stroke_cov + 8) / 16).min(255) as u8;
                            surface = blend_rgb(stroke_rgb, surface, alpha);
                        }
                    }
                    let alpha = ((cov as u32 * fade as u32 + 8) / 16).min(255) as u8;
                    if alpha >= 255 {
                        color = surface;
                    } else if alpha != 0 {
                        color = blend_rgb(surface, color, alpha);
                    }
                }
            }
            let _ = (outer_w, outer_h);
            index += 1;
        }
    }
    // Shell taskbar (and any non-flyout shell surface) stays above apps.
    let mut index = count;
    while index != 0 {
        index -= 1;
        if anim_skipped(index) {
            continue;
        }
        let window = windows()[index];
        if !window.used || !window.visible || !window.shell || window.flyout {
            continue;
        }
        let lx = px - window.x;
        let ly = py - window.y;
        if lx >= 0 && ly >= 0 && lx < window.w && ly < window.h {
            if let Some(value) = shell_buffer_pixel(&window, lx, ly) {
                color = value & 0x00ff_ffff;
            }
            break;
        }
    }
    // Acrylic flyouts composite bottom-to-top with elevation 2 shadow,
    // anti-aliased rounded corners, tint plus fine noise and a 1 px edge
    // stroke. Shell content pixels stay opaque over the acrylic backdrop.
    let flyout_radius = theme.radius_lg.max(1);
    let stroke_w = theme.stroke_width.max(1);
    index = 0;
    while index < count {
        if anim_skipped(index) {
            index += 1;
            continue;
        }
        let window = windows()[index];
        if !window.used || !window.visible || !window.shell || !window.flyout {
            index += 1;
            continue;
        }
        let (fx, fy, fw, fh, fade) = frame_visual(index);
        let shadow_raw = ui::surface::shadow_alpha_at(
            theme,
            2,
            px,
            py,
            fx,
            fy,
            fw,
            fh,
            flyout_radius,
        );
        let shadow = ((shadow_raw as u32 * fade as u32 + 127) / 255) as u8;
        if shadow != 0 {
            color = blend_rgb(0x000000, color, shadow);
        }
        let lx = px - fx;
        let ly = py - fy;
        let cov = ui::draw::rounded_coverage(lx, ly, fw, fh, flyout_radius);
        if cov != 0 {
            let mut surface = acrylic_pixel(screen, theme, px, py);
            if let Some(value) = shell_buffer_pixel(&window, lx, ly) {
                if (value >> 24) != 0xff {
                    surface = value & 0x00ff_ffff;
                }
            }
            let stroke_cov = ui::draw::stroke_coverage(lx, ly, fw, fh, flyout_radius, stroke_w);
            if stroke_cov != 0 && theme.stroke_strong.alpha != 0 {
                let alpha = ((theme.stroke_strong.alpha as u32 * stroke_cov + 8) / 16).min(255) as u8;
                surface = blend_rgb(theme.stroke_strong.rgb, surface, alpha);
            }
            // 1 px light top highlight on flyouts (M4V-1 finish), over the stroke.
            let highlight = scale::px(1).max(1);
            if ly >= 0 && ly < highlight && lx >= flyout_radius && lx < fw - flyout_radius {
                let alpha = if theme.color_text < 0x0080_8080 { 255 } else { 64 };
                surface = blend_rgb(0x00FF_FFFF, surface, alpha);
            }
            let alpha = ((cov as u32 * fade as u32 + 8) / 16).min(255) as u8;
            if alpha >= 255 {
                color = surface;
            } else if alpha != 0 {
                color = blend_rgb(surface, color, alpha);
            }
        }
        index += 1;
    }
    pack_color(screen, color)
}

fn compose_pixel(px: i64, py: i64) -> u32 {
    let screen = display();
    let snap_active = close_snapshot_any_active();
    let mut color = if snap_active {
        if let Some(value) = close_snapshot_base_at(px, py) {
            value
        } else if let Some(value) = anim_cache_pixel(px, py) {
            value
        } else {
            compose_base_pixel(px, py)
        }
    } else if let Some(value) = anim_cache_pixel(px, py) {
        value
    } else {
        compose_base_pixel(px, py)
    };
    if snap_active {
        color = close_snapshot_over(px, py, color);
    }
    let state = ui();
    if let Some(value) = cursor_pixel_at(px - state.cursor_x, py - state.cursor_y) {
        let alpha = (value >> 24) as u8;
        let rgb = value & 0x00ff_ffff;
        let blended = ui::draw::blend_over(screen.unpack(color), rgb, alpha);
        return pack_color(screen, blended);
    }
    color
}

fn present() {
    let count = *damage_count();
    if count == 0 {
        return;
    }
    let screen = display();
    let now_ns = sys::clock_ns();
    // SAFETY: single-threaded compositor process.
    unsafe {
        *core::ptr::addr_of_mut!(FRAME_NOW_NS) = now_ns;
    }
    update_frame_visuals(now_ns);
    {
        let wcount = *window_count();
        let mut min_x = 1i64;
        let mut max_x = 0i64;
        let mut min_y = 1i64;
        let mut max_y = 0i64;
        let mut reach_min_x = 1i64;
        let mut reach_max_x = 0i64;
        let mut reach_min_y = 1i64;
        let mut reach_max_y = 0i64;
        let theme = active_theme();
        let mut reach_margin = 0i64;
        let mut elevation_index = 0usize;
        while elevation_index < theme.elevations.len() {
            let token = theme.elevations[elevation_index];
            if token.alpha != 0 && token.blur > 0 {
                let blur = token.blur as i64;
                let dy = token.dy as i64;
                let margin = blur + if dy < 0 { -dy } else { dy };
                if margin > reach_margin {
                    reach_margin = margin;
                }
            }
            elevation_index += 1;
        }
        let mut wi = 0usize;
        while wi < wcount {
            let window = &windows()[wi];
            if window.used && window.visible && !window.shell && !anim_skipped(wi) {
                let (vx, vy, vw, vh, fade) = frame_visual(wi);
                if fade != 0 && vw > 0 && vh > 0 {
                    let rx0 = vx - reach_margin;
                    let ry0 = vy - reach_margin;
                    let rx1 = vx + vw + reach_margin;
                    let ry1 = vy + vh + reach_margin;
                    if rx0 < reach_min_x {
                        reach_min_x = rx0;
                    }
                    if ry0 < reach_min_y {
                        reach_min_y = ry0;
                    }
                    if rx1 > reach_max_x {
                        reach_max_x = rx1;
                    }
                    if ry1 > reach_max_y {
                        reach_max_y = ry1;
                    }
                }
                if fade == 255 && vw > 0 && vh > 0 {
                    if vx < min_x {
                        min_x = vx;
                    }
                    if vy < min_y {
                        min_y = vy;
                    }
                    if vx + vw > max_x {
                        max_x = vx + vw;
                    }
                    if vy + vh > max_y {
                        max_y = vy + vh;
                    }
                }
            }
            wi += 1;
        }
        // SAFETY: single-threaded compositor process.
        unsafe {
            *core::ptr::addr_of_mut!(APP_BODY_MIN_X) = min_x;
            *core::ptr::addr_of_mut!(APP_BODY_MAX_X) = max_x;
            *core::ptr::addr_of_mut!(APP_BODY_MIN_Y) = min_y;
            *core::ptr::addr_of_mut!(APP_BODY_MAX_Y) = max_y;
            *core::ptr::addr_of_mut!(APP_REACH_MIN_X) = reach_min_x;
            *core::ptr::addr_of_mut!(APP_REACH_MAX_X) = reach_max_x;
            *core::ptr::addr_of_mut!(APP_REACH_MIN_Y) = reach_min_y;
            *core::ptr::addr_of_mut!(APP_REACH_MAX_Y) = reach_max_y;
        }
    }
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
    // M4V-2 frame-interval figure for animation gates (60 Hz while motion is
    // running; absent on idle frames).
    let log_motion = motion_any_active() || {
        // SAFETY: single-threaded compositor process.
        now_ns < unsafe { *core::ptr::addr_of!(MOTION_LOG_UNTIL_NS) }
    };
    if log_motion {
        // SAFETY: single-threaded compositor process.
        let previous = unsafe {
            let last = &mut *core::ptr::addr_of_mut!(LAST_MOTION_PRESENT_NS);
            let prev = *last;
            *last = now_ns;
            prev
        };
        let dt_us = if previous == 0 {
            0
        } else {
            now_ns.saturating_sub(previous) / 1000
        };
        put(b"FORGEFRAME: m4v2 compositor motion-present frame=");
        put_u64(*frame_count());
        put(b" dt-us=");
        put_u64(dt_us);
        put(b" damage-rects=");
        put_u64(count as u64);
        put(b" pixels-copied=");
        put_u64(pixels);
        put(b"\r\n");
    }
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
    // Keep the single window-animation cache pointing at the same window after
    // slots shift; drop it when its window is the one removed.
    // SAFETY: single-threaded compositor process.
    unsafe {
        if *core::ptr::addr_of!(ANIM_CACHE_ACTIVE) {
            let cached = *core::ptr::addr_of!(ANIM_CACHE_INDEX);
            if cached == index {
                anim_cache_release();
            } else if cached > index {
                *core::ptr::addr_of_mut!(ANIM_CACHE_INDEX) = cached - 1;
            }
        }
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
        let temp_slot = TITLE_SLOTS[index];
        let mut temp_icon = [0u64; ICON_MASK_WORDS];
        let mut word = 0usize;
        while word < ICON_MASK_WORDS {
            temp_icon[word] = ICON_MASKS[index][word];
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
        TITLE_SLOTS[count - 1] = temp_slot;
        word = 0;
        while word < ICON_MASK_WORDS {
            ICON_MASKS[count - 1][word] = temp_icon[word];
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

fn send_ack_now(owner: u64, id: u64, code: i64) -> i64 {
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
    sys::channel_send(owner, &message)
}

fn log_ack_failed(owner: u64, result: i64) {
    put(b"FORGEFRAME: m4a compositor ack-failed peer=");
    put_u64(owner);
    put(b" ret=");
    put_i64(result);
    put(b"\r\n");
}

fn remove_pending_ack(index: usize) {
    // SAFETY: single-threaded compositor process.
    unsafe {
        let acks = &mut *core::ptr::addr_of_mut!(PENDING_ACKS);
        let count = *core::ptr::addr_of!(PENDING_ACK_COUNT);
        let mut j = index;
        while j + 1 < count {
            acks[j] = acks[j + 1];
            j += 1;
        }
        *core::ptr::addr_of_mut!(PENDING_ACK_COUNT) = count - 1;
    }
}

fn flush_pending_acks() {
    let mut i = 0usize;
    loop {
        // SAFETY: single-threaded compositor process.
        let count = unsafe { *core::ptr::addr_of!(PENDING_ACK_COUNT) };
        if i >= count {
            return;
        }
        // SAFETY: single-threaded compositor process; i < count.
        let ack = unsafe { (*core::ptr::addr_of!(PENDING_ACKS))[i] };
        let result = send_ack_now(ack.owner, ack.id, ack.code);
        if result == 0 {
            remove_pending_ack(i);
        } else if result == sys::E_QUEUE_FULL {
            // Still full: keep the reply queued for a later retry.
            i += 1;
        } else {
            log_ack_failed(ack.owner, result);
            remove_pending_ack(i);
        }
    }
}

fn send_ack(owner: u64, id: u64, code: i64) {
    let result = send_ack_now(owner, id, code);
    if result == 0 {
        return;
    }
    if result == sys::E_QUEUE_FULL {
        // SAFETY: single-threaded compositor process.
        unsafe {
            let count = *core::ptr::addr_of!(PENDING_ACK_COUNT);
            if count < PENDING_ACKS_MAX {
                let acks = &mut *core::ptr::addr_of_mut!(PENDING_ACKS);
                acks[count] = PendingAck { owner, id, code };
                *core::ptr::addr_of_mut!(PENDING_ACK_COUNT) = count + 1;
                return;
            }
        }
    }
    log_ack_failed(owner, result);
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


// ---------------------------------------------------------------------------
// M4V-1 shared read-only UI font
// ---------------------------------------------------------------------------

const FONT_PATH_PREFIX: &[u8] = b"/disk/system/fonts/forgeframe-sans-";
const FONT_PATH_SUFFIX: &[u8] = b".fffont";
const FONT_MAX_BYTES: usize = 3 * 1024 * 1024;
const FONT_READ_CHUNK: usize = 4096;
const FONT_PAGE_BYTES: u64 = 4096;

#[derive(Clone, Copy)]
struct SharedFont {
    valid: bool,
    handle: u64,
    pages: u64,
    bytes: u64,
    atlases: u64,
    glyphs: u64,
    scale: i64,
    generation: u64,
    reason_code: u64,
}

const NO_SHARED_FONT: SharedFont = SharedFont {
    valid: false,
    handle: 0,
    pages: 0,
    bytes: 0,
    atlases: 0,
    glyphs: 0,
    scale: 0,
    generation: 0,
    reason_code: 0,
};

static mut SHARED_FONT: SharedFont = NO_SHARED_FONT;

fn shared_font() -> SharedFont {
    // SAFETY: single-threaded compositor process; SharedFont is Copy.
    unsafe { *core::ptr::addr_of!(SHARED_FONT) }
}

fn shared_font_mut() -> &'static mut SharedFont {
    // SAFETY: single-threaded compositor process.
    unsafe { &mut *core::ptr::addr_of_mut!(SHARED_FONT) }
}

fn font_path(scale: i64, buf: &mut [u8; 64]) -> usize {
    let mut len = 0usize;
    let mut i = 0usize;
    while i < FONT_PATH_PREFIX.len() {
        buf[len] = FONT_PATH_PREFIX[i];
        len += 1;
        i += 1;
    }
    let value = if scale > 0 { scale as u64 } else { 0 };
    let mut digits = [0u8; 8];
    let mut count = 0usize;
    let mut v = value;
    loop {
        digits[count] = b'0' + (v % 10) as u8;
        count += 1;
        v /= 10;
        if v == 0 || count >= digits.len() {
            break;
        }
    }
    while count != 0 {
        count -= 1;
        buf[len] = digits[count];
        len += 1;
    }
    i = 0;
    while i < FONT_PATH_SUFFIX.len() {
        buf[len] = FONT_PATH_SUFFIX[i];
        len += 1;
        i += 1;
    }
    len
}

fn font_elapsed_us(start_ns: u64) -> u64 {
    sys::clock_ns().saturating_sub(start_ns) / 1000
}

fn font_fail(
    path: &[u8],
    scale: i64,
    generation: u64,
    reason: &'static str,
    code: u64,
    bytes: usize,
    start_ns: u64,
) -> bool {
    *shared_font_mut() = SharedFont {
        valid: false,
        handle: 0,
        pages: 0,
        bytes: 0,
        atlases: 0,
        glyphs: 0,
        scale,
        generation,
        reason_code: code,
    };
    unsafe {
        core::ptr::write(core::ptr::addr_of_mut!(TITLE_UI_FONT_VALID), false);
    }
    put(b"FORGEFRAME: m4v1 compositor ui-font path=");
    put(path);
    put(b" scale=");
    put_i64(scale);
    put(b" status=fallback reason=");
    put(reason.as_bytes());
    put(b" source=console-font bytes=");
    put_u64(bytes as u64);
    put(b" atlases=0 glyphs=0 pages=0 seal=none load-us=");
    put_u64(font_elapsed_us(start_ns));
    put(b"\r\n");
    false
}

/// Load the current scale's FFFONT2 file into one shared-memory object, fill
/// it through the writable mapping, validate it with the untrusted parser and
/// unmap the writable mapping. The handle stays in the compositor's handle
/// table for passing to window owners.
#[inline(never)]
fn shared_font_load(scale: i64) -> bool {
    let start_ns = sys::clock_ns();
    let generation = shared_font().generation.wrapping_add(1);
    let mut path_buf = [0u8; 64];
    let path_len = font_path(scale, &mut path_buf);
    let path = &path_buf[..path_len];

    let mut stat = sys::VfsStat::ZERO;
    if sys::stat(path, &mut stat) != 0 {
        return font_fail(path, scale, generation, "ui-font-missing", 1, 0, start_ns);
    }
    if stat.size == 0 || stat.size > FONT_MAX_BYTES as u64 {
        return font_fail(
            path,
            scale,
            generation,
            "ui-font-bad-size",
            2,
            stat.size as usize,
            start_ns,
        );
    }
    let size = stat.size as usize;
    let fd = sys::open_flags(path, sys::O_READ);
    if fd < 0 {
        return font_fail(
            path,
            scale,
            generation,
            "ui-font-open-failed",
            3,
            size,
            start_ns,
        );
    }
    let pages = (stat.size + FONT_PAGE_BYTES - 1) / FONT_PAGE_BYTES;
    let handle = sys::shm_create(pages * FONT_PAGE_BYTES);
    if handle < 0 {
        let _ = sys::close(fd as u64);
        return font_fail(
            path,
            scale,
            generation,
            "ui-font-create-failed",
            4,
            size,
            start_ns,
        );
    }
    let handle = handle as u64;
    let mapped = sys::shm_map(handle);
    if mapped <= 0 {
        let _ = sys::close(fd as u64);
        let _ = sys::handle_close(handle);
        return font_fail(
            path,
            scale,
            generation,
            "ui-font-map-failed",
            5,
            size,
            start_ns,
        );
    }
    let ptr = mapped as *mut u8;
    let mut total = 0usize;
    let mut read_failed = false;
    while total < size {
        let want = (size - total).min(FONT_READ_CHUNK);
        // SAFETY: `ptr` is a live writable shared mapping of `pages * 4096`
        // bytes and `want` stays within the file size.
        let slice = unsafe { core::slice::from_raw_parts_mut(ptr.add(total), want) };
        let n = sys::read(fd as u64, slice);
        if n < 0 {
            read_failed = true;
            break;
        }
        if n == 0 {
            break;
        }
        total += n as usize;
    }
    let _ = sys::close(fd as u64);
    if read_failed || total != size {
        let _ = sys::shm_unmap(mapped as u64);
        let _ = sys::handle_close(handle);
        return font_fail(
            path,
            scale,
            generation,
            "ui-font-read-failed",
            6,
            size,
            start_ns,
        );
    }
    // SAFETY: the mapping is live for `size` bytes; the parser treats it as
    // untrusted input and only reads it.
    let data: &[u8] = unsafe { core::slice::from_raw_parts(ptr, size) };
    let (atlases, glyphs) = match ui::ui_font::UiFont::parse(data) {
        Ok(font) => (font.atlas_count() as u64, font.glyph_count() as u64),
        Err(reason) => {
            let _ = sys::shm_unmap(mapped as u64);
            let _ = sys::handle_close(handle);
            return font_fail(path, scale, generation, reason, 7, size, start_ns);
        }
    };
    if sys::shm_unmap(mapped as u64) != 0 {
        let _ = sys::handle_close(handle);
        return font_fail(
            path,
            scale,
            generation,
            "ui-font-unmap-failed",
            8,
            size,
            start_ns,
        );
    }
    if sys::shm_seal_ro(handle) != 0 {
        let _ = sys::handle_close(handle);
        return font_fail(
            path,
            scale,
            generation,
            "ui-font-seal-failed",
            9,
            size,
            start_ns,
        );
    }
    *shared_font_mut() = SharedFont {
        valid: true,
        handle,
        pages,
        bytes: size as u64,
        atlases,
        glyphs,
        scale,
        generation,
        reason_code: 0,
    };
    load_title_ui_font(handle);
    put(b"FORGEFRAME: m4v1 compositor ui-font path=");
    put(path);
    put(b" scale=");
    put_i64(scale);
    put(b" status=ok reason=ok source=shm bytes=");
    put_u64(size as u64);
    let recorded = shared_font();
    put(b" atlases=");
    put_u64(recorded.atlases);
    put(b" glyphs=");
    put_u64(recorded.glyphs);
    put(b" pages=");
    put_u64(pages);
    put(b" shm-handle=");
    put_u64(handle);
    put(b" seal=ok writable-map=unmapped load-us=");
    put_u64(font_elapsed_us(start_ns));
    put(b"\r\n");
    true
}

fn send_font_message(owner: u64) {
    let f = shared_font();
    let (flags, handle) = if f.valid {
        (sys::MSG_FLAG_PASS_HANDLE, f.handle)
    } else {
        (0u32, 0u64)
    };
    let message = sys::Message {
        kind: sys::MSG_FONT,
        flags,
        sender_pid: 0,
        arg0: f.scale as u64,
        arg1: f.generation,
        arg2: f.reason_code,
        arg3: f.bytes,
        arg4: f.pages,
        handle,
    };
    let _ = sys::channel_send(owner, &message);
}

fn broadcast_shared_font() {
    let mut owners = [0u64; MAX_WINDOWS];
    let mut owner_count = 0usize;
    let count = *window_count();
    let mut i = 0usize;
    while i < count {
        let window = windows()[i];
        if window.used && window.owner != 0 {
            let mut seen = false;
            let mut j = 0usize;
            while j < owner_count {
                if owners[j] == window.owner {
                    seen = true;
                    break;
                }
                j += 1;
            }
            if !seen {
                owners[owner_count] = window.owner;
                owner_count += 1;
                send_font_message(window.owner);
            }
        }
        i += 1;
    }
}

/// On a settings/theme change: reuse the object when the scale (and so the
/// atlas set) is unchanged. If the scale needs other atlases, build a new
/// object, pass it to every live client and then release the old handle.
fn refresh_shared_font() {
    let scale = ui::scale::percent();
    let old = shared_font();
    if old.generation != 0 && old.scale == scale {
        put(b"FORGEFRAME: m4v1 compositor ui-font reuse scale=");
        put_i64(scale);
        put(b" generation=");
        put_u64(old.generation);
        put(b" reason=atlases-unchanged\r\n");
    } else {
        let had_old = old.valid;
        let old_handle = old.handle;
        let old_generation = old.generation;
        let _ = shared_font_load(scale);
        let now = shared_font();
        broadcast_shared_font();
        if had_old {
            let _ = sys::handle_close(old_handle);
            put(b"FORGEFRAME: m4v1 compositor ui-font release handle=");
            put_u64(old_handle);
            put(b" generation=");
            put_u64(old_generation);
            put(b" replaced-by=");
            put_u64(now.generation);
            put(b"\r\n");
        }
    }
    refresh_shared_icons();
}

// ---------------------------------------------------------------------------
// M4V-2 shared read-only FFICON2 icons
// ---------------------------------------------------------------------------

const ICON_PATH_PREFIX: &[u8] = b"/disk/system/icons/forgeframe-icons-";
const ICON_PATH_SUFFIX: &[u8] = b".fficon";
const ICON_MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
struct SharedIcons {
    valid: bool,
    handle: u64,
    pages: u64,
    bytes: u64,
    scale: i64,
    generation: u64,
    reason_code: u64,
}

const NO_SHARED_ICONS: SharedIcons = SharedIcons {
    valid: false,
    handle: 0,
    pages: 0,
    bytes: 0,
    scale: 0,
    generation: 0,
    reason_code: 0,
};

static mut SHARED_ICONS: SharedIcons = NO_SHARED_ICONS;

fn shared_icons() -> SharedIcons {
    // SAFETY: single-threaded compositor process; SharedIcons is Copy.
    unsafe { *core::ptr::addr_of!(SHARED_ICONS) }
}

fn shared_icons_mut() -> &'static mut SharedIcons {
    // SAFETY: single-threaded compositor process.
    unsafe { &mut *core::ptr::addr_of_mut!(SHARED_ICONS) }
}

fn icon_path(scale: i64, buf: &mut [u8; 64]) -> usize {
    let mut len = 0usize;
    let mut i = 0usize;
    while i < ICON_PATH_PREFIX.len() {
        buf[len] = ICON_PATH_PREFIX[i];
        len += 1;
        i += 1;
    }
    let value = if scale > 0 { scale as u64 } else { 0 };
    let mut digits = [0u8; 8];
    let mut count = 0usize;
    let mut v = value;
    loop {
        digits[count] = b'0' + (v % 10) as u8;
        count += 1;
        v /= 10;
        if v == 0 || count >= digits.len() {
            break;
        }
    }
    while count != 0 {
        count -= 1;
        buf[len] = digits[count];
        len += 1;
    }
    i = 0;
    while i < ICON_PATH_SUFFIX.len() {
        buf[len] = ICON_PATH_SUFFIX[i];
        len += 1;
        i += 1;
    }
    len
}

fn icon_fail(
    path: &[u8],
    scale: i64,
    generation: u64,
    reason: &'static str,
    code: u64,
    bytes: usize,
    start_ns: u64,
) -> bool {
    *shared_icons_mut() = SharedIcons {
        valid: false,
        handle: 0,
        pages: 0,
        bytes: 0,
        scale,
        generation,
        reason_code: code,
    };
    put(b"FORGEFRAME: m4v2 compositor ui-icons path=");
    put(path);
    put(b" scale=");
    put_i64(scale);
    put(b" status=fallback reason=");
    put(reason.as_bytes());
    put(b" source=embedded-ff1 bytes=");
    put_u64(bytes as u64);
    put(b" icons=0 glyphs=0 pages=0 seal=none load-us=");
    put_u64(font_elapsed_us(start_ns));
    put(b"\r\n");
    false
}

#[inline(never)]
fn shared_icons_load(scale: i64) -> bool {
    let start_ns = sys::clock_ns();
    let generation = shared_icons().generation.wrapping_add(1);
    let mut path_buf = [0u8; 64];
    let path_len = icon_path(scale, &mut path_buf);
    let path = &path_buf[..path_len];
    let mut stat = sys::VfsStat::ZERO;
    if sys::stat(path, &mut stat) != 0 {
        return icon_fail(path, scale, generation, "ui-icons-missing", 1, 0, start_ns);
    }
    if stat.size == 0 || stat.size > ICON_MAX_BYTES as u64 {
        return icon_fail(
            path,
            scale,
            generation,
            "ui-icons-bad-size",
            2,
            stat.size as usize,
            start_ns,
        );
    }
    let size = stat.size as usize;
    let fd = sys::open_flags(path, sys::O_READ);
    if fd < 0 {
        return icon_fail(
            path,
            scale,
            generation,
            "ui-icons-open-failed",
            3,
            size,
            start_ns,
        );
    }
    let pages = (stat.size + FONT_PAGE_BYTES - 1) / FONT_PAGE_BYTES;
    let handle = sys::shm_create(pages * FONT_PAGE_BYTES);
    if handle < 0 {
        let _ = sys::close(fd as u64);
        return icon_fail(
            path,
            scale,
            generation,
            "ui-icons-create-failed",
            4,
            size,
            start_ns,
        );
    }
    let handle = handle as u64;
    let mapped = sys::shm_map(handle);
    if mapped <= 0 {
        let _ = sys::close(fd as u64);
        let _ = sys::handle_close(handle);
        return icon_fail(
            path,
            scale,
            generation,
            "ui-icons-map-failed",
            5,
            size,
            start_ns,
        );
    }
    let ptr = mapped as *mut u8;
    let mut total = 0usize;
    let mut read_failed = false;
    while total < size {
        let want = (size - total).min(FONT_READ_CHUNK);
        // SAFETY: `ptr` is a live writable mapping of `pages * 4096` bytes and
        // `want` stays within the file size.
        let slice = unsafe { core::slice::from_raw_parts_mut(ptr.add(total), want) };
        let n = sys::read(fd as u64, slice);
        if n < 0 {
            read_failed = true;
            break;
        }
        if n == 0 {
            break;
        }
        total += n as usize;
    }
    let _ = sys::close(fd as u64);
    if read_failed || total != size {
        let _ = sys::shm_unmap(mapped as u64);
        let _ = sys::handle_close(handle);
        return icon_fail(
            path,
            scale,
            generation,
            "ui-icons-read-failed",
            6,
            size,
            start_ns,
        );
    }
    // SAFETY: the mapping is live for `size` bytes; the parser treats it as
    // untrusted input and only reads it.
    let data: &[u8] = unsafe { core::slice::from_raw_parts(ptr, size) };
    let (icons, glyphs) = match ui::icons::IconBlob::parse(data) {
        Ok(blob) => (blob.icon_count() as u64, blob.glyph_count() as u64),
        Err(reason) => {
            let _ = sys::shm_unmap(mapped as u64);
            let _ = sys::handle_close(handle);
            return icon_fail(path, scale, generation, reason, 7, size, start_ns);
        }
    };
    if sys::shm_unmap(mapped as u64) != 0 {
        let _ = sys::handle_close(handle);
        return icon_fail(
            path,
            scale,
            generation,
            "ui-icons-unmap-failed",
            8,
            size,
            start_ns,
        );
    }
    if sys::shm_seal_ro(handle) != 0 {
        let _ = sys::handle_close(handle);
        return icon_fail(
            path,
            scale,
            generation,
            "ui-icons-seal-failed",
            9,
            size,
            start_ns,
        );
    }
    *shared_icons_mut() = SharedIcons {
        valid: true,
        handle,
        pages,
        bytes: size as u64,
        scale,
        generation,
        reason_code: 0,
    };
    put(b"FORGEFRAME: m4v2 compositor ui-icons path=");
    put(path);
    put(b" scale=");
    put_i64(scale);
    put(b" status=ok reason=ok source=shm bytes=");
    put_u64(size as u64);
    put(b" icons=");
    put_u64(icons);
    put(b" glyphs=");
    put_u64(glyphs);
    put(b" pages=");
    put_u64(pages);
    put(b" shm-handle=");
    put_u64(handle);
    put(b" seal=ok writable-map=unmapped load-us=");
    put_u64(font_elapsed_us(start_ns));
    put(b"\r\n");
    true
}

fn send_icons_message(owner: u64) {
    let i = shared_icons();
    let (flags, handle) = if i.valid {
        (sys::MSG_FLAG_PASS_HANDLE, i.handle)
    } else {
        (0u32, 0u64)
    };
    let message = sys::Message {
        kind: sys::MSG_ICONS,
        flags,
        sender_pid: 0,
        arg0: i.scale as u64,
        arg1: i.generation,
        arg2: i.reason_code,
        arg3: i.bytes,
        arg4: i.pages,
        handle,
    };
    let _ = sys::channel_send(owner, &message);
}

fn broadcast_shared_icons() {
    let mut owners = [0u64; MAX_WINDOWS];
    let mut owner_count = 0usize;
    let count = *window_count();
    let mut i = 0usize;
    while i < count {
        let window = windows()[i];
        if window.used && window.owner != 0 {
            let mut seen = false;
            let mut j = 0usize;
            while j < owner_count {
                if owners[j] == window.owner {
                    seen = true;
                    break;
                }
                j += 1;
            }
            if !seen {
                owners[owner_count] = window.owner;
                owner_count += 1;
                send_icons_message(window.owner);
            }
        }
        i += 1;
    }
}

fn refresh_shared_icons() {
    let scale = ui::scale::percent();
    let old = shared_icons();
    if old.generation != 0 && old.scale == scale {
        put(b"FORGEFRAME: m4v2 compositor ui-icons reuse scale=");
        put_i64(scale);
        put(b" generation=");
        put_u64(old.generation);
        put(b" reason=blobs-unchanged\r\n");
        return;
    }
    let had_old = old.valid;
    let old_handle = old.handle;
    let old_generation = old.generation;
    let _ = shared_icons_load(scale);
    let now = shared_icons();
    broadcast_shared_icons();
    if had_old {
        let _ = sys::handle_close(old_handle);
        put(b"FORGEFRAME: m4v2 compositor ui-icons release handle=");
        put_u64(old_handle);
        put(b" generation=");
        put_u64(old_generation);
        put(b" replaced-by=");
        put_u64(now.generation);
        put(b"\r\n");
    }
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
        // reaches 96 px. M4L-3 adds the network tooltip, so the shell surface
        // cap bounds the taskbar, Start, Quick Settings, Notifications and
        // tooltip surfaces.
        if shell_count >= 5 || (flyout && (w > 1280 || h > 1024)) || (!flyout && h > 128) {
            refuse_create(owner, id, handle, -11, b"shell-limit", 5, true);
            return;
        }
    }
    let outer_w = if shell { w } else { w + 2 * border_px() };
    let outer_h = if shell { h } else { h + title_h_px() + 2 * border_px() };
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
        maximized: false,
        restore_x: 0,
        restore_y: 0,
        close_deadline: 0,
        key_drop_logged: false,
        input_blocked_since: 0,
        input_stalled: false,
        anim_kind: ANIM_NONE,
        anim_start_ns: 0,
        anim_dur_ns: 0,
        anim_x0: 0,
        anim_y0: 0,
        anim_x1: 0,
        anim_y1: 0,
        anim_w0: 0,
        anim_h0: 0,
        anim_w1: 0,
        anim_h1: 0,
        anim_a0: 0,
        anim_a1: 0,
    };
    clear_title(index);
    *window_count() = index + 1;
    if !shell {
        mark_state_dirty();
    }
    if visible {
        add_window_damage(cx, cy, outer_w, outer_h);
        start_open_animation(index);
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
    send_font_message(owner);
    send_icons_message(owner);
    // Keep the M4A/M4B demo protocol intact at defaults: a client that expects
    // one ACK per update must not receive an unsolicited MSG_THEME. Default
    // clients already use the default dark/blue/default wallpaper tokens;
    // any non-default session sends the full theme after the create ACK.
    let s = settings();
    let defaults = s.theme == settings_core::Settings::DEFAULT.theme
        && s.accent == settings_core::Settings::DEFAULT.accent
        && s.wallpaper == settings_core::Settings::DEFAULT.wallpaper;
    if !shell && !defaults {
        send_theme_message(owner);
    }
}

fn destroy_window_at(index: usize) -> Window {
    let window = windows()[index];
    add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
    let _ = sys::shm_unmap(window.buffer_ptr);
    let _ = sys::handle_close(window.buffer_handle);
    forget_window_state(window.owner, window.id);
    if !window.shell {
        mark_state_dirty();
    }
    remove_window(index);
    present();
    put(b"FORGEFRAME: m4a compositor window-destroy owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b"\r\n");
    window
}

fn handle_destroy(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        send_ack(owner, id, -1);
        return;
    };
    let window = windows()[index];
    // Capture a bounded compositor-owned snapshot for the leave motion before
    // the client window goes away. Motion off, a full snapshot pool or a
    // failed allocation skips the animation and completes at once.
    let _ = close_snapshot_start(index);
    add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
    // Release the window slot, buffer handle and mapping immediately so a
    // closing window does not count toward the 64-window cap or hold client
    // resources while the snapshot plays.
    let _ = sys::shm_unmap(window.buffer_ptr);
    let _ = sys::handle_close(window.buffer_handle);
    forget_window_state(window.owner, window.id);
    if !window.shell {
        mark_state_dirty();
    }
    remove_window(index);
    put(b"FORGEFRAME: m4a compositor window-destroy owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b"\r\n");
    present();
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
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
        window.x = nx;
        window.y = ny;
        windows()[index] = window;
        add_window_damage(nx, ny, window.outer_w(), window.outer_h());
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
    let outer_w = w + 2 * border_px();
    let outer_h = h + title_h_px() + 2 * border_px();
    let screen = display();
    if outer_w > screen.width || outer_h > screen.height {
        send_ack(owner, id, -1);
        return;
    }
    add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
    let (nx, ny) = clamp_position(window.x, window.y, outer_w, outer_h);
    window.x = nx;
    window.y = ny;
    window.w = w;
    window.h = h;
    windows()[index] = window;
    add_window_damage(nx, ny, outer_w, outer_h);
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
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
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
        // Expand damage even for shell flyouts so their elevation shadow is
        // painted/cleared outside the surface rectangle.
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
        window.visible = visible;
        if visible {
            window.minimized = false;
        }
        windows()[index] = window;
        if window.shell && window.flyout && visible {
            start_flyout_animation(index);
        } else if !visible && window.anim_kind != ANIM_NONE {
            let mut clear = windows()[index];
            clear.anim_kind = ANIM_NONE;
            clear.anim_start_ns = 0;
            clear.anim_dur_ns = 0;
            windows()[index] = clear;
        } else if !window.shell && visible {
            add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
            start_open_animation(index);
        }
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
    rebuild_window_masks(index);
    add_damage(
        window.x + border_px(),
        window.y + border_px(),
        (window.outer_w() - 2 * border_px()).max(0),
        title_h_px(),
    );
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

/// Ask a client to close transient popups (context menus) because focus or the
/// pointer moved outside its window or the desktop shell was clicked.
fn notify_popup_dismiss(owner: u64, id: u64, reason: &[u8]) {
    if owner == 0 {
        return;
    }
    if find_window(owner, id).is_none() {
        return;
    }
    let message = sys::Message {
        kind: sys::MSG_POPUP_DISMISS,
        flags: 0,
        sender_pid: 0,
        arg0: id,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    if sys::channel_send(owner, &message) == 0 {
        put(b"FORGEFRAME: m4j compositor popup-dismiss owner=");
        put_u64(owner);
        put(b" id=");
        put_u64(id);
        put(b" reason=");
        put(reason);
        put(b"\r\n");
    }
}

fn handle_clipboard_set(message: &sys::Message) {
    let owner = message.sender_pid;
    let requested = message.arg0.min(usize::MAX as u64) as usize;
    if owner == 0 || message.flags & sys::MSG_FLAG_PASS_HANDLE == 0 {
        put(b"FORGEFRAME: m4j clipboard refused action=set owner=");
        put_u64(owner);
        put(b" reason=no-buffer\r\n");
        return;
    }
    let handle = message.handle;
    let size = sys::shm_size(handle);
    if size < 0 {
        let _ = sys::handle_close(handle);
        put(b"FORGEFRAME: m4j clipboard refused action=set owner=");
        put_u64(owner);
        put(b" reason=bad-handle\r\n");
        return;
    }
    let addr = sys::shm_map(handle);
    if addr < 0 {
        let _ = sys::handle_close(handle);
        put(b"FORGEFRAME: m4j clipboard refused action=set owner=");
        put_u64(owner);
        put(b" reason=map-failed\r\n");
        return;
    }
    let available = (size as usize).min(CLIP_MAX);
    let len = requested.min(CLIP_MAX).min(available);
    let clip = clipboard();
    if len > 0 {
        // SAFETY: the kernel mapped the shared object read/write for this
        // process and `len` is clamped to the object size and the clipboard bound.
        let source = unsafe { core::slice::from_raw_parts(addr as *const u8, len) };
        clip.data[..len].copy_from_slice(source);
    }
    clip.owner = owner;
    clip.len = len;
    clip.generation = clip.generation.wrapping_add(1);
    let _ = sys::shm_unmap(addr as u64);
    let _ = sys::handle_close(handle);
    put(b"FORGEFRAME: m4j clipboard set owner=");
    put_u64(owner);
    put(b" bytes=");
    put_u64(len as u64);
    put(b" requested=");
    put_u64(requested as u64);
    put(b" max=");
    put_u64(CLIP_MAX as u64);
    put(b" gen=");
    put_u64(clip.generation);
    put(b"\r\n");
}

fn clipboard_reply_empty(requester: u64) {
    let reply = sys::Message {
        kind: sys::MSG_CLIPBOARD_DATA,
        flags: 0,
        sender_pid: 0,
        arg0: 0,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let _ = sys::channel_send(requester, &reply);
}

fn clear_settings_grant() {
    let state = ui();
    state.settings_grant = false;
    state.settings_grant_owner = 0;
    state.settings_grant_id = 0;
}

fn clear_clipboard_grant() {
    let state = ui();
    state.clipboard_grant = false;
    state.clipboard_grant_owner = 0;
    state.clipboard_grant_id = 0;
    clear_settings_grant();
}

/// Record that the focused window received a user input event that can cause
/// a paste: Ctrl+V, a menu activation key, or a left mouse click. The grant is
/// consumed by the next successful clipboard read and cleared on focus change,
/// minimise and window teardown.
fn grant_clipboard_input(owner: u64, id: u64) {
    {
        let state = ui();
        let focused = state.focused_valid
            && state.focused_owner == owner
            && state.focused_id == id
            && !state.desktop_shown;
        if !focused {
            return;
        }
    }
    let Some(index) = find_window(owner, id) else {
        return;
    };
    let window = windows()[index];
    if window.shell || !window.visible || window.minimized {
        return;
    }
    let state = ui();
    state.clipboard_grant = true;
    state.clipboard_grant_owner = owner;
    state.clipboard_grant_id = id;
    state.settings_grant = true;
    state.settings_grant_owner = owner;
    state.settings_grant_id = id;
}

fn handle_settings_change(message: &sys::Message) {
    let requester = message.sender_pid;
    let theme = message.arg0;
    let accent = message.arg1 as usize;
    let mode = message.arg2;
    let colour = message.arg3 as u32;
    let valid = requester != 0
        && theme <= 2
        && accent < ui::theme::ACCENT_COUNT
        && (mode == sys::WALLPAPER_MODE_DEFAULT || mode == sys::WALLPAPER_MODE_SOLID)
        && (mode == sys::WALLPAPER_MODE_DEFAULT || colour != settings_core::WALLPAPER_DEFAULT);
    if !valid {
        put(b"FORGEFRAME: m4k compositor settings refused requester=");
        put_u64(requester);
        put(b" reason=bad-request\r\n");
        return;
    }
    let state = ui();
    let count = *window_count();
    let mut index = 0usize;
    let mut found: Option<usize> = None;
    while index < count {
        let window = windows()[index];
        if window.used && !window.shell && window.owner == requester {
            let focused_here = state.focused_valid
                && state.focused_owner == requester
                && state.focused_id == window.id;
            if found.is_none() || focused_here {
                found = Some(index);
            }
            if focused_here {
                break;
            }
        }
        index += 1;
    }
    let reason: &'static [u8] = match found {
        None => &b"unfocused"[..],
        Some(index) => {
            let window = windows()[index];
            let focused_here = !state.desktop_shown
                && state.focused_valid
                && state.focused_owner == requester
                && state.focused_id == window.id;
            if window.minimized || !window.visible {
                &b"minimized"[..]
            } else if !focused_here {
                &b"unfocused"[..]
            } else if !state.settings_grant
                || state.settings_grant_owner != requester
                || state.settings_grant_id != window.id
            {
                &b"no-input"[..]
            } else {
                &b""[..]
            }
        }
    };
    if !reason.is_empty() {
        put(b"FORGEFRAME: m4k compositor settings refused requester=");
        put_u64(requester);
        put(b" reason=");
        put(reason);
        put(b"\r\n");
        return;
    }
    clear_settings_grant();
    let next = settings_core::Settings {
        theme,
        accent,
        wallpaper: if mode == sys::WALLPAPER_MODE_SOLID {
            colour
        } else {
            settings_core::WALLPAPER_DEFAULT
        },
        reduced_motion: settings().reduced_motion,
    };
    apply_settings_state(next, requester);
}

fn handle_clipboard_get(message: &sys::Message) {
    let requester = message.sender_pid;
    let has_handle = message.flags & sys::MSG_FLAG_PASS_HANDLE != 0;
    if requester == 0 || !has_handle {
        put(b"FORGEFRAME: m4j clipboard refused action=get requester=");
        put_u64(requester);
        put(b" reason=no-buffer\r\n");
        return;
    }
    let handle = message.handle;
    let (allowed, reason): (bool, &'static [u8]) = {
        let state = ui();
        let count = *window_count();
        let mut index = 0usize;
        let mut found: Option<usize> = None;
        while index < count {
            let window = windows()[index];
            if window.used && !window.shell && window.owner == requester {
                let focused_here = state.focused_valid
                    && state.focused_owner == requester
                    && state.focused_id == window.id;
                if found.is_none() || focused_here {
                    found = Some(index);
                }
                if focused_here {
                    break;
                }
            }
            index += 1;
        }
        match found {
            None => (false, &b"unfocused"[..]),
            Some(index) => {
                let window = windows()[index];
                let focused_here = !state.desktop_shown
                    && state.focused_valid
                    && state.focused_owner == requester
                    && state.focused_id == window.id;
                if window.minimized || !window.visible {
                    (false, &b"minimized"[..])
                } else if !focused_here {
                    (false, &b"unfocused"[..])
                } else if !state.clipboard_grant
                    || state.clipboard_grant_owner != requester
                    || state.clipboard_grant_id != window.id
                {
                    (false, &b"no-input"[..])
                } else {
                    (true, &b""[..])
                }
            }
        }
    };
    if !allowed {
        let _ = sys::handle_close(handle);
        clipboard_reply_empty(requester);
        put(b"FORGEFRAME: m4j clipboard refused action=get requester=");
        put_u64(requester);
        put(b" reason=");
        put(reason);
        put(b"\r\n");
        return;
    }
    clear_clipboard_grant();
    let size = sys::shm_size(handle);
    if size < 0 {
        let _ = sys::handle_close(handle);
        clipboard_reply_empty(requester);
        return;
    }
    let addr = sys::shm_map(handle);
    if addr < 0 {
        let _ = sys::handle_close(handle);
        clipboard_reply_empty(requester);
        return;
    }
    let requested = message.arg0.min(CLIP_MAX as u64) as usize;
    let clip = clipboard();
    let len = clip
        .len
        .min(requested)
        .min((size as usize).min(CLIP_MAX));
    if len > 0 {
        // SAFETY: the kernel mapped the shared object read/write for this
        // process and `len` is clamped to both object size and `clip.len`.
        let target = unsafe { core::slice::from_raw_parts_mut(addr as *mut u8, len) };
        target.copy_from_slice(&clip.data[..len]);
    }
    let owner = clip.owner;
    let generation = clip.generation;
    let _ = sys::shm_unmap(addr as u64);
    let _ = sys::handle_close(handle);
    let reply = sys::Message {
        kind: sys::MSG_CLIPBOARD_DATA,
        flags: 0,
        sender_pid: 0,
        arg0: len as u64,
        arg1: owner,
        arg2: generation,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let sent = sys::channel_send(requester, &reply);
    put(b"FORGEFRAME: m4j clipboard get owner=");
    put_u64(owner);
    put(b" requester=");
    put_u64(requester);
    put(b" bytes=");
    put_u64(len as u64);
    put(b" sent=");
    put_u64(if sent == 0 { 1 } else { 0 });
    put(b"\r\n");
}

fn clipboard_clear(reason: &[u8], owner: u64) {
    let clip = clipboard();
    if clip.owner == 0 && clip.len == 0 {
        return;
    }
    let bytes = clip.len;
    let previous = clip.owner;
    clip.owner = 0;
    clip.len = 0;
    clip.generation = clip.generation.wrapping_add(1);
    put(b"FORGEFRAME: m4j clipboard clear reason=");
    put(reason);
    put(b" owner=");
    put_u64(owner);
    put(b" previous-owner=");
    put_u64(previous);
    put(b" bytes=");
    put_u64(bytes as u64);
    put(b"\r\n");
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
    let content_x = if window.shell { window.x } else { window.x + border_px() };
    let content_y = if window.shell {
        window.y
    } else {
        window.y + border_px() + title_h_px()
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
            // A closing window keeps its buffer until the close scale/fade
            // animation finishes; finish_window_anim removes it.
            if window.anim_kind == ANIM_CLOSE && !window.shell {
                index += 1;
                continue;
            }
            add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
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
    if owner != 0 {
        let clip = clipboard();
        if clip.owner == owner {
            clipboard_clear(b"owner-exit", owner);
        }
    }
    if was_shell {
        clipboard_clear(b"session-end", owner);
        let shell = shell_state();
        shell.owner = 0;
        shell.ready = false;
        shell.dirty = false;
        shell.outstanding = 0;
        shell.outstanding_since = 0;
        shell.retry_at = 0;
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
    {
        let state = ui();
        if state.clipboard_grant_owner == owner && state.clipboard_grant_id == id {
            state.clipboard_grant = false;
            state.clipboard_grant_owner = 0;
            state.clipboard_grant_id = 0;
        }
        if state.settings_grant_owner == owner && state.settings_grant_id == id {
            state.settings_grant = false;
            state.settings_grant_owner = 0;
            state.settings_grant_id = 0;
        }
    }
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
    if state.hover_btn != 0 && state.hover_btn_owner == owner && state.hover_btn_id == id {
        state.hover_btn = 0;
        state.hover_btn_owner = 0;
        state.hover_btn_id = 0;
    }
    if state.pressed_btn != 0 && state.pressed_btn_owner == owner && state.pressed_btn_id == id {
        state.pressed_btn = 0;
        state.pressed_btn_owner = 0;
        state.pressed_btn_id = 0;
    }
    if state.last_title_owner == owner && state.last_title_id == id {
        state.last_title_owner = 0;
        state.last_title_id = 0;
        state.last_title_ticks = 0;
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
            let b = border_px();
            let in_title = lx >= b
                && lx < outer_w - b
                && ly >= b
                && ly < b + title_h_px();
            return Some((index, in_title));
        }
    }
    None
}

fn update_hover(x: i64, y: i64) {
    let mut new_btn = 0u8;
    let mut new_owner = 0u64;
    let mut new_id = 0u64;
    if !ui().desktop_shown && visible_flyout().is_none() && find_shell_target(x, y).is_none() {
        if let Some((index, _in_title)) = hit_test(x, y) {
            let window = windows()[index];
            let btn = button_at(&window, x, y);
            if btn != 0 {
                new_btn = btn;
                new_owner = window.owner;
                new_id = window.id;
            }
        }
    }
    let (old_btn, old_owner, old_id, changed) = {
        let state = ui();
        let changed = state.hover_btn != new_btn
            || state.hover_btn_owner != new_owner
            || state.hover_btn_id != new_id;
        let old = (state.hover_btn, state.hover_btn_owner, state.hover_btn_id);
        if changed {
            state.hover_btn = new_btn;
            state.hover_btn_owner = new_owner;
            state.hover_btn_id = new_id;
        }
        (old.0, old.1, old.2, changed)
    };
    if !changed {
        return;
    }
    if old_btn != 0 {
        if let Some(i) = find_window(old_owner, old_id) {
            let w = windows()[i];
            add_damage(w.x, w.y, w.outer_w(), title_h_px() + 2 * border_px());
        }
    }
    if new_btn != 0 {
        if let Some(i) = find_window(new_owner, new_id) {
            let w = windows()[i];
            add_damage(w.x, w.y, w.outer_w(), title_h_px() + 2 * border_px());
        }
    }
}

fn minimize_window(index: usize, source: &[u8]) {
    let mut window = windows()[index];
    if window.shell || !window.visible {
        return;
    }
    clear_clipboard_grant();
    if motion_enabled() && window.anim_kind != ANIM_MINIMIZE {
        // Minimise to the taskbar: keep the buffer visible during the scale
        // and fade, mark it minimised at once so hit testing skips it.
        window.minimized = true;
        windows()[index] = window;
        start_minimize_animation(index);
    } else {
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
        window.visible = false;
        window.minimized = true;
        windows()[index] = window;
    }
    let (focus_valid, focus_owner, focus_id) = {
        let state = ui();
        (state.focused_valid, state.focused_owner, state.focused_id)
    };
    if focus_valid && focus_owner == window.owner && focus_id == window.id {
        clear_focus();
    }
    let (cx, cy) = {
        let state = ui();
        (state.cursor_x, state.cursor_y)
    };
    update_hover(cx, cy);
    present();
    mark_state_dirty();
    put(b"FORGEFRAME: m4g compositor window-action action=minimize source=");
    put(source);
    put(b" owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b"\r\n");
}

fn toggle_maximize(index: usize, source: &[u8]) {
    let mut window = windows()[index];
    if window.shell {
        return;
    }
    add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
    let action: &[u8];
    if window.maximized {
        window.maximized = false;
        let (nx, ny) = clamp_position(
            window.restore_x,
            window.restore_y,
            window.outer_w(),
            window.outer_h(),
        );
        window.x = nx;
        window.y = ny;
        action = b"restore";
    } else {
        window.restore_x = window.x;
        window.restore_y = window.y;
        window.maximized = true;
        window.x = 0;
        window.y = 0;
        action = b"maximize";
    }
    windows()[index] = window;
    add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
    let (cx, cy) = {
        let state = ui();
        (state.cursor_x, state.cursor_y)
    };
    update_hover(cx, cy);
    present();
    mark_state_dirty();
    put(b"FORGEFRAME: m4g compositor window-action action=");
    put(action);
    put(b" source=");
    put(source);
    put(b" owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b" x=");
    put_i64(window.x);
    put(b" y=");
    put_i64(window.y);
    put(b" outer=");
    put_i64(window.outer_w());
    put(b"x");
    put_i64(window.outer_h());
    put(b"\r\n");
}

fn close_window(index: usize) {
    let window = windows()[index];
    if window.shell {
        return;
    }
    // M4H close protocol: ask the owner to close with MSG_WINDOW_CLOSE. The
    // client destroys its own window (after any confirmation). A client that
    // does not answer within CLOSE_TIMEOUT_TICKS is destroyed by the
    // compositor fallback. If the request cannot be queued, fall back to the
    // compositor destroy path at once.
    let request = sys::Message {
        kind: sys::MSG_WINDOW_CLOSE,
        flags: 0,
        sender_pid: 0,
        arg0: window.id,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let sent = sys::channel_send(window.owner, &request);
    if sent == 0 {
        put(b"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner=");
        put_u64(window.owner);
        put(b" id=");
        put_u64(window.id);
        put(b"\r\n");
        if windows()[index].close_deadline == 0 {
            windows()[index].close_deadline = current_ticks().saturating_add(CLOSE_TIMEOUT_TICKS);
        }
        return;
    }
    if sent == sys::E_QUEUE_FULL {
        // The client is not reading its channel. Keep the close request on the
        // bounded timeout path so a hung window is still destroyed cleanly.
        put(b"FORGEFRAME: m4g compositor window-action action=close source=button close-request=pending ret=");
        put_i64(sent);
        put(b" owner=");
        put_u64(window.owner);
        put(b" id=");
        put_u64(window.id);
        put(b"\r\n");
        if windows()[index].close_deadline == 0 {
            windows()[index].close_deadline = current_ticks().saturating_add(CLOSE_TIMEOUT_TICKS);
        }
        return;
    }
    put(b"FORGEFRAME: m4g compositor window-action action=close source=button close-request=failed ret=");
    put_i64(sent);
    put(b" owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b"\r\n");
    destroy_window_at(index);
}

/// Earliest pending close deadline across live windows.
fn next_close_deadline() -> Option<u64> {
    let mut earliest: Option<u64> = None;
    let count = *window_count();
    let mut index = 0usize;
    while index < count {
        let window = windows()[index];
        if window.used
            && !window.shell
            && window.close_deadline != 0
            && (earliest.is_none() || window.close_deadline < earliest.unwrap_or(u64::MAX))
        {
            earliest = Some(window.close_deadline);
        }
        index += 1;
    }
    earliest
}

/// Fallback cleanup for a client that did not answer MSG_WINDOW_CLOSE within
/// `CLOSE_TIMEOUT_TICKS`: destroy its window (unmap buffer, forget focus,
/// remove window, tell the shell) and let the next redraw update the screen.
/// Returns true when at least one window was destroyed.
fn check_close_timeouts(now: u64) -> bool {
    let mut destroyed = false;
    let mut index = 0usize;
    loop {
        if index >= *window_count() {
            break;
        }
        let window = windows()[index];
        if window.used
            && !window.shell
            && window.close_deadline != 0
            && now >= window.close_deadline
        {
            put(b"FORGEFRAME: m4g compositor window-action action=close source=timeout close-request=timeout owner=");
            put_u64(window.owner);
            put(b" id=");
            put_u64(window.id);
            put(b"\r\n");
            destroy_window_at(index);
            destroyed = true;
            continue;
        }
        index += 1;
    }
    destroyed
}

/// M4J right-button press: raise and focus the app window under the pointer
/// and send the right-button event to it. Right-click on the desktop shell or
/// empty desktop only dismisses open app popups.
fn handle_right_click(x: i64, y: i64) -> bool {
    if find_shell_target(x, y).is_some() || visible_flyout().is_some() || ui().desktop_shown {
        let state = ui();
        if state.focused_valid {
            let owner = state.focused_owner;
            let id = state.focused_id;
            notify_popup_dismiss(owner, id, b"outside-click");
        }
        return true;
    }
    let Some(index) = find_pointer_target(x, y) else {
        let state = ui();
        if state.focused_valid {
            let owner = state.focused_owner;
            let id = state.focused_id;
            notify_popup_dismiss(owner, id, b"outside-click");
        }
        return true;
    };
    let count = *window_count();
    let clicked = windows()[index];
    let was_top = index + 1 == count;
    if !was_top {
        add_window_damage(clicked.x, clicked.y, clicked.outer_w(), clicked.outer_h());
        raise_window(index);
    }
    let top_index = count - 1;
    let window = windows()[top_index];
    let state = ui();
    let focus_changed = !state.focused_valid
        || state.focused_owner != window.owner
        || state.focused_id != window.id;
    if focus_changed {
        state.clipboard_grant = false;
        state.clipboard_grant_owner = 0;
        state.clipboard_grant_id = 0;
        state.settings_grant = false;
        state.settings_grant_owner = 0;
        state.settings_grant_id = 0;
        if state.focused_valid {
            let old_owner = state.focused_owner;
            let old_id = state.focused_id;
            if old_owner != window.owner || old_id != window.id {
                notify_popup_dismiss(old_owner, old_id, b"focus-change");
            }
            release_focus_modifiers(old_owner, old_id);
            if let Some(old_index) = find_window(old_owner, old_id) {
                let old = windows()[old_index];
                add_window_damage(old.x, old.y, old.outer_w(), old.outer_h());
            }
        }
        let state = ui();
        state.focused_valid = true;
        state.focused_owner = window.owner;
        state.focused_id = window.id;
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
        mark_state_dirty();
    }
    if focus_changed || !was_top {
        present();
    }
    let (lx, ly) = pointer_local(&window, x, y);
    put(b"FORGEFRAME: m4j compositor right-click owner=");
    put_u64(window.owner);
    put(b" id=");
    put_u64(window.id);
    put(b" x=");
    put_i64(lx);
    put(b" y=");
    put_i64(ly);
    put(b"\r\n");
    false
}

fn handle_click(x: i64, y: i64, down: bool) -> bool {
    if !down {
        let (pressed, po, pid) = {
            let state = ui();
            (state.pressed_btn, state.pressed_btn_owner, state.pressed_btn_id)
        };
        if pressed != 0 {
            {
                let state = ui();
                state.pressed_btn = 0;
                state.pressed_btn_owner = 0;
                state.pressed_btn_id = 0;
            }
            let Some(index) = find_window(po, pid) else {
                present();
                return true;
            };
            let window = windows()[index];
            let same_window = hit_test(x, y)
                .map(|(hi, _)| {
                    let w = windows()[hi];
                    w.owner == po && w.id == pid
                })
                .unwrap_or(false);
            let over = same_window && button_at(&window, x, y) == pressed;
            add_damage(window.x, window.y, window.outer_w(), title_h_px() + 2 * border_px());
            if over {
                match pressed {
                    1 => {
                        minimize_window(index, b"button");
                        return true;
                    }
                    2 => {
                        toggle_maximize(index, b"button");
                        return true;
                    }
                    3 => {
                        close_window(index);
                        return true;
                    }
                    _ => {}
                }
            }
            present();
            return true;
        }
        let (drag_active, owner, id) = {
            let state = ui();
            (state.drag_active, state.drag_owner, state.drag_id)
        };
        if drag_active {
            let state = ui();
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
        // Shell surfaces never change app focus or z-order. An open app popup
        // closes because the click landed outside the app window.
        let state = ui();
        if state.focused_valid {
            let owner = state.focused_owner;
            let id = state.focused_id;
            notify_popup_dismiss(owner, id, b"outside-click");
        }
        return false;
    }
    if visible_flyout().is_some() {
        // Pointer press outside an open flyout dismisses it; press is consumed.
        let state = ui();
        if state.focused_valid {
            let owner = state.focused_owner;
            let id = state.focused_id;
            notify_popup_dismiss(owner, id, b"outside-click");
        }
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
            notify_popup_dismiss(old_owner, old_id, b"outside-click");
            release_focus_modifiers(old_owner, old_id);
            let state = ui();
            if let Some(old_index) = find_window(old_owner, old_id) {
                let old = windows()[old_index];
                add_window_damage(old.x, old.y, old.outer_w(), old.outer_h());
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
        add_window_damage(clicked.x, clicked.y, clicked.outer_w(), clicked.outer_h());
        raise_window(index);
    }
    let top_index = count - 1;
    let window = windows()[top_index];
    let state = ui();
    let focus_changed = !state.focused_valid
        || state.focused_owner != window.owner
        || state.focused_id != window.id;
    if focus_changed {
        state.clipboard_grant = false;
        state.clipboard_grant_owner = 0;
        state.clipboard_grant_id = 0;
        state.settings_grant = false;
        state.settings_grant_owner = 0;
        state.settings_grant_id = 0;
        if state.focused_valid {
            let old_owner = state.focused_owner;
            let old_id = state.focused_id;
            notify_popup_dismiss(old_owner, old_id, b"focus-change");
            release_focus_modifiers(old_owner, old_id);
            if let Some(old_index) = find_window(old_owner, old_id) {
                let old = windows()[old_index];
                add_window_damage(old.x, old.y, old.outer_w(), old.outer_h());
            }
        }
        let state = ui();
        state.focused_valid = true;
        state.focused_owner = window.owner;
        state.focused_id = window.id;
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
        mark_state_dirty();
    }
    let btn = button_at(&window, x, y);
    if btn != 0 {
        let state = ui();
        state.drag_active = false;
        state.pressed_btn = btn;
        state.pressed_btn_owner = window.owner;
        state.pressed_btn_id = window.id;
        add_damage(window.x, window.y, window.outer_w(), title_h_px() + 2 * border_px());
        present();
        put(b"FORGEFRAME: m4g compositor button-press button=");
        put_u64(btn as u64);
        put(b" owner=");
        put_u64(window.owner);
        put(b" id=");
        put_u64(window.id);
        put(b"\r\n");
        return true;
    }
    let now = current_ticks();
    let double = {
        let state = ui();
        let double = in_title
            && state.last_title_owner == window.owner
            && state.last_title_id == window.id
            && now.saturating_sub(state.last_title_ticks) <= 40;
        if double {
            state.last_title_owner = 0;
            state.last_title_id = 0;
            state.last_title_ticks = 0;
        } else if in_title {
            state.last_title_owner = window.owner;
            state.last_title_id = window.id;
            state.last_title_ticks = now;
        }
        double
    };
    if double {
        {
            let state = ui();
            state.drag_active = false;
        }
        toggle_maximize(top_index, b"title-double-click");
        return true;
    }
    let state = ui();
    if in_title {
        if window.maximized {
            state.drag_active = false;
        } else {
            state.drag_active = true;
            state.drag_owner = window.owner;
            state.drag_id = window.id;
            state.drag_dx = x - window.x;
            state.drag_dy = y - window.y;
        }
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
    cursor_damage(old_x, old_y);
    cursor_damage(nx, ny);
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
            if !window.maximized {
                let (wx, wy) = clamp_position(
                    nx - drag_dx,
                    ny - drag_dy,
                    window.outer_w(),
                    window.outer_h(),
                );
                if wx != window.x || wy != window.y {
                    add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
                    window.x = wx;
                    window.y = wy;
                    windows()[index] = window;
                    add_window_damage(wx, wy, window.outer_w(), window.outer_h());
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
    }
    if drag_active {
        update_hover(-1, -1);
    } else {
        update_hover(nx, ny);
    }
    present();
    put(b"FORGEFRAME: m4b compositor cursor x=");
    put_i64(nx);
    put(b" y=");
    put_i64(ny);
    put(b"\r\n");
}

fn cycle_keys() -> &'static mut [(u64, u64); MAX_WINDOWS] {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(CYCLE_KEYS) }
}

fn cycle_len() -> &'static mut usize {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(CYCLE_LEN) }
}

fn cycle_pos() -> &'static mut usize {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(CYCLE_POS) }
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
    let keys = cycle_keys();
    let len = cycle_len();
    let pos = cycle_pos();
    // Continue the snapshot only while focus is still on the window this cycle
    // last selected and the visible window set is unchanged. Any other focus
    // change starts a fresh z-order walk.
    let mut continued = *len == visible_count && state.focused_valid;
    if continued {
        let current = keys[*pos];
        if current.0 != state.focused_owner || current.1 != state.focused_id {
            continued = false;
        }
    }
    if continued {
        let mut vi = 0usize;
        while vi < visible_count {
            let window = windows()[visible[vi]];
            let mut found = false;
            let mut ki = 0usize;
            while ki < visible_count {
                if keys[ki].0 == window.owner && keys[ki].1 == window.id {
                    found = true;
                    break;
                }
                ki += 1;
            }
            if !found {
                continued = false;
                break;
            }
            vi += 1;
        }
    }
    let target_index;
    if continued {
        let next_pos = if direction < 0 {
            (*pos + visible_count - 1) % visible_count
        } else {
            (*pos + 1) % visible_count
        };
        *pos = next_pos;
        let target_key = keys[next_pos];
        let mut found_index = None;
        let mut vi = 0usize;
        while vi < visible_count {
            let candidate = windows()[visible[vi]];
            if candidate.owner == target_key.0 && candidate.id == target_key.1 {
                found_index = Some(visible[vi]);
                break;
            }
            vi += 1;
        }
        target_index = match found_index {
            Some(value) => value,
            None => return,
        };
    } else {
        *len = visible_count;
        let mut vi = 0usize;
        while vi < visible_count {
            let window = windows()[visible[vi]];
            keys[vi] = (window.owner, window.id);
            vi += 1;
        }
        let focused_pos = if state.focused_valid {
            let mut found = None;
            let mut vi = 0usize;
            while vi < visible_count {
                let candidate = windows()[visible[vi]];
                if candidate.owner == state.focused_owner && candidate.id == state.focused_id {
                    found = Some(vi);
                    break;
                }
                vi += 1;
            }
            found
        } else {
            None
        };
        let next_pos = match focused_pos {
            Some(found) => {
                if direction < 0 {
                    (found + visible_count - 1) % visible_count
                } else {
                    (found + 1) % visible_count
                }
            }
            None => visible_count - 1,
        };
        *pos = next_pos;
        target_index = visible[next_pos];
    }
    let target = windows()[target_index];
    let old_owner = state.focused_owner;
    let old_id = state.focused_id;
    let old_focused = state.focused_valid;
    if old_focused {
        release_focus_modifiers(old_owner, old_id);
    }
    add_window_damage(target.x, target.y, target.outer_w(), target.outer_h());
    if target_index + 1 < count {
        raise_window(target_index);
    }
    let raised = windows()[count - 1];
    if old_focused {
        if let Some(old_index) = find_window(old_owner, old_id) {
            let old = windows()[old_index];
            if old.owner != raised.owner || old.id != raised.id {
                add_window_damage(old.x, old.y, old.outer_w(), old.outer_h());
            }
        }
    }
    add_window_damage(raised.x, raised.y, raised.outer_w(), raised.outer_h());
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
    state.clipboard_grant = false;
    state.clipboard_grant_owner = 0;
    state.clipboard_grant_id = 0;
    state.settings_grant = false;
    state.settings_grant_owner = 0;
    state.settings_grant_id = 0;
    let screen = display();
    add_damage(0, 0, screen.width, screen.height);
    present();
    put(b"FORGEFRAME: m4b compositor desktop-toggle shown=");
    put_u64(if shown { 1 } else { 0 });
    put(b" windows=");
    put_u64(*window_count() as u64);
    put(b"\r\n");
}

fn pending_input_len() -> usize {
    // SAFETY: single-threaded user process.
    unsafe { *core::ptr::addr_of!(PENDING_LEN) }
}

fn pending_input_push(owner: u64, id: u64, event: &sys::InputEvent) -> bool {
    // SAFETY: single-threaded user process.
    unsafe {
        let len = *core::ptr::addr_of!(PENDING_LEN);
        if len >= PENDING_INPUT_MAX {
            return false;
        }
        let head = *core::ptr::addr_of!(PENDING_HEAD);
        let index = (head + len) % PENDING_INPUT_MAX;
        let queue = &mut *core::ptr::addr_of_mut!(PENDING_INPUT);
        queue[index] = PendingInput {
            owner,
            id,
            event: *event,
        };
        *core::ptr::addr_of_mut!(PENDING_LEN) = len + 1;
        true
    }
}

fn pending_input_peek() -> Option<PendingInput> {
    // SAFETY: single-threaded user process.
    unsafe {
        if *core::ptr::addr_of!(PENDING_LEN) == 0 {
            return None;
        }
        let head = *core::ptr::addr_of!(PENDING_HEAD);
        let queue = &*core::ptr::addr_of!(PENDING_INPUT);
        Some(queue[head % PENDING_INPUT_MAX])
    }
}

fn pending_input_pop() {
    // SAFETY: single-threaded user process.
    unsafe {
        let len = *core::ptr::addr_of!(PENDING_LEN);
        if len == 0 {
            return;
        }
        let head = *core::ptr::addr_of!(PENDING_HEAD);
        *core::ptr::addr_of_mut!(PENDING_HEAD) = (head + 1) % PENDING_INPUT_MAX;
        *core::ptr::addr_of_mut!(PENDING_LEN) = len - 1;
    }
}

fn note_input_delivered(owner: u64, id: u64, event: &sys::InputEvent) {
    let qualifying = match event.kind {
        sys::INPUT_KEY_DOWN => {
            (event.mods & sys::MOD_CTRL != 0 && event.code == 0x2F)
                || event.code == 0x1C
                || event.code == 0x39
        }
        sys::INPUT_MOUSE_DOWN => event.code == 0,
        _ => false,
    };
    if qualifying {
        grant_clipboard_input(owner, id);
    }
}

fn log_key_route(
    owner: u64,
    id: u64,
    event: &sys::InputEvent,
    result: i64,
    drops: u64,
    first_drop: bool,
) {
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
    put(b" key-drops=");
    put_u64(drops);
    put(b"\r\n");
    if first_drop {
        put(b"FORGEFRAME: m4b compositor key-drop owner=");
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
        put(b" total=");
        put_u64(drops);
        put(b"\r\n");
    }
}

fn log_input_drop(owner: u64, id: u64, event: &sys::InputEvent) -> i64 {
    let total = key_route_drops();
    *total += 1;
    let drops = *total;
    let mut first_drop = false;
    if let Some(index) = find_window(owner, id) {
        let window = &mut windows()[index];
        if !window.key_drop_logged {
            window.key_drop_logged = true;
            first_drop = true;
        }
    }
    log_key_route(
        owner,
        id,
        event,
        sys::E_QUEUE_FULL,
        drops,
        first_drop,
    );
    sys::E_QUEUE_FULL
}

fn input_message(window_id: u64, event: &sys::InputEvent) -> sys::Message {
    sys::Message {
        kind: sys::MSG_INPUT,
        flags: 0,
        sender_pid: 0,
        arg0: (event.kind as u64) | ((event.mods as u64) << 32),
        arg1: (event.code as u64) | (((event.value as u32) as u64) << 32),
        arg2: ((event.dx as u32) as u64) | (((event.dy as u32) as u64) << 32),
        arg3: window_id,
        arg4: 0,
        handle: 0,
    }
}

/// Drop every queued event for one hung window, reporting each drop through
/// the normal key-drop path so the count is never hidden.
#[inline(never)]
fn drop_pending_for_window(owner: u64, id: u64) {
    // SAFETY: single-threaded user process; the queue is a static ring.
    unsafe {
        let head = *core::ptr::addr_of!(PENDING_HEAD);
        let len = *core::ptr::addr_of!(PENDING_LEN);
        let mut keep = 0usize;
        let mut offset = 0usize;
        while offset < len {
            let item = (*(core::ptr::addr_of!(PENDING_INPUT)))[(head + offset) % PENDING_INPUT_MAX];
            if item.owner == owner && item.id == id {
                log_input_drop(item.owner, item.id, &item.event);
            } else {
                (*(core::ptr::addr_of_mut!(PENDING_INPUT)))[(head + keep) % PENDING_INPUT_MAX] = item;
                keep += 1;
            }
            offset += 1;
        }
        *core::ptr::addr_of_mut!(PENDING_LEN) = keep;
        if keep == 0 {
            *core::ptr::addr_of_mut!(PENDING_HEAD) = 0;
        }
    }
}

/// Deliver buffered input events while the client's channel has room. A full
/// channel leaves the event queued for a short grace period; a client that
/// keeps its channel full is marked stalled, its queued events are dropped and
/// reported, and other clients keep receiving input in order.
fn flush_pending_input() {
    loop {
        let Some(item) = pending_input_peek() else {
            return;
        };
        let message = input_message(item.id, &item.event);
        let result = sys::channel_send(item.owner, &message);
        let mut stalled_drop = false;
        if result == sys::E_QUEUE_FULL {
            if let Some(index) = find_window(item.owner, item.id) {
                let now = current_ticks();
                let window = &mut windows()[index];
                if window.input_blocked_since == 0 {
                    window.input_blocked_since = now;
                    return;
                }
                if now.saturating_sub(window.input_blocked_since) < INPUT_STALL_TICKS {
                    return;
                }
                window.input_stalled = true;
                stalled_drop = true;
            } else {
                pending_input_pop();
                log_input_drop(item.owner, item.id, &item.event);
                continue;
            }
        }
        if stalled_drop {
            drop_pending_for_window(item.owner, item.id);
            continue;
        }
        pending_input_pop();
        if result == 0 {
            if let Some(index) = find_window(item.owner, item.id) {
                let window = &mut windows()[index];
                window.input_blocked_since = 0;
                window.input_stalled = false;
            }
            note_input_delivered(item.owner, item.id, &item.event);
        }
        let drops = *key_route_drops();
        log_key_route(item.owner, item.id, &item.event, result, drops, false);
    }
}

fn send_input_to_client(owner: u64, id: u64, event: &sys::InputEvent) -> i64 {
    // A stalled client still gets a direct attempt per event so it can recover
    // if it starts reading again. Otherwise every routed input event enters the
    // pending queue first: the main loop coalesces a fast burst while polling
    // the kernel ring, then flushes the queue in order once input goes quiet.
    let stalled = find_window(owner, id)
        .map(|index| windows()[index].input_stalled)
        .unwrap_or(false);
    if stalled {
        let message = input_message(id, event);
        let result = sys::channel_send(owner, &message);
        if result == 0 {
            if let Some(index) = find_window(owner, id) {
                let window = &mut windows()[index];
                window.input_blocked_since = 0;
                window.input_stalled = false;
            }
            note_input_delivered(owner, id, event);
            let drops = *key_route_drops();
            log_key_route(owner, id, event, result, drops, false);
            return 0;
        }
        if result == sys::E_QUEUE_FULL {
            return log_input_drop(owner, id, event);
        }
        let drops = *key_route_drops();
        log_key_route(owner, id, event, result, drops, false);
        return result;
    }
    if pending_input_push(owner, id, event) {
        return 0;
    }
    log_input_drop(owner, id, event)
}

#[inline(never)]
fn spin_user(iterations: u32) {
    let mut spin = 0u32;
    while spin < iterations {
        spin = spin.wrapping_add(1);
        core::hint::black_box(spin);
    }
}

/// Drain the kernel input ring in batches without blocking and queue every
/// event until the ring stays empty for one full tick. The user-mode spin
/// between syscalls lets pending keyboard IRQs run while interrupts are
/// enabled, so the 16-byte PS/2 queue does not overflow.
#[inline(never)]
fn capture_input_burst() {
    let mut quiet = current_ticks();
    let mut idle_loops = 0u32;
    loop {
        let events = unsafe { &mut *core::ptr::addr_of_mut!(INPUT_BATCH) };
        let count = sys::input_read_batch(&mut events[..]);
        if count < 0 {
            put(b"FORGEFRAME: m4b compositor input-read-error ret=");
            put_i64(count);
            put(b"\r\n");
            sys::exit(3);
        }
        if count > 0 {
            let mut index = 0usize;
            while index < count as usize {
                // Every event of the batch is routed: when the pending queue is
                // full send_input_to_client counts the drop through the normal
                // key-drop path instead of losing the rest of the batch.
                handle_input_event(&events[index]);
                index += 1;
            }
            spin_user(1024);
            idle_loops = 0;
            quiet = current_ticks();
            continue;
        }
        spin_user(16384);
        idle_loops += 1;
        if idle_loops >= 2 {
            idle_loops = 0;
            let now = current_ticks();
            if now.saturating_sub(quiet) >= 1 {
                return;
            }
        }
    }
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
/// the others are reserved and consumed by the compositor. Alt+Tab is the
/// only Alt shortcut; theme changes go through the Settings app (M4K).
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
            x - (window.x + border_px()),
            y - (window.y + border_px() + title_h_px()),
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
    // New input snaps or cancels any running animation before it is handled.
    if motion_any_active() {
        motion_snap_all();
    }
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
            } else if event.code == sys::MOUSE_RIGHT {
                let state = ui();
                let x = state.cursor_x;
                let y = state.cursor_y;
                let suppress = handle_right_click(x, y);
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
            } else if event.code == sys::MOUSE_RIGHT {
                let state = ui();
                let x = state.cursor_x;
                let y = state.cursor_y;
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
    clear_clipboard_grant();
    if valid {
        notify_popup_dismiss(old_owner, old_id, b"focus-change");
        release_focus_modifiers(old_owner, old_id);
        if let Some(old_index) = find_window(old_owner, old_id) {
            let old = windows()[old_index];
            add_window_damage(old.x, old.y, old.outer_w(), old.outer_h());
        }
    }
    let state = ui();
    state.focused_valid = true;
    state.focused_owner = window.owner;
    state.focused_id = window.id;
    add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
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
    clear_clipboard_grant();
    notify_popup_dismiss(old_owner, old_id, b"focus-change");
    release_focus_modifiers(old_owner, old_id);
    if let Some(old_index) = find_window(old_owner, old_id) {
        let old = windows()[old_index];
        add_window_damage(old.x, old.y, old.outer_w(), old.outer_h());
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
    shell.outstanding_since = 0;
    shell.retry_at = 0;
    let screen = display();
    // M4K: carry the startup settings with the screen size so the shell applies
    // the persisted theme/accent/wallpaper without a second disk read.
    let s = settings();
    let from_file = unsafe { *core::ptr::addr_of!(SETTINGS_FROM_FILE) };
    let mut packed = s.theme & 0xFF;
    packed |= ((s.accent as u64) & 0xFF) << 8;
    if from_file {
        packed |= 1 << 16;
    }
    if s.reduced_motion {
        packed |= 1 << 24;
    }
    let reply = sys::Message {
        kind: sys::MSG_SHELL_SCREEN,
        flags: 0,
        sender_pid: 0,
        arg0: screen.width as u64,
        arg1: screen.height as u64,
        arg2: crate::ui::scale::percent() as u64,
        arg3: packed,
        arg4: s.wallpaper as u64,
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
    shell.outstanding = 0;
    shell.outstanding_since = 0;
    shell.retry_at = 0;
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

/// Bounded wait until a stalled shell state snapshot is retried. Returns 0
/// when no retry is pending.
fn state_retry_wait() -> u64 {
    let mut wait = 0u64;
    let shell = shell_state();
    if shell.owner != 0 && shell.ready {
        let now = current_ticks();
        if shell.outstanding > 0 {
            let elapsed = now.saturating_sub(shell.outstanding_since);
            wait = if elapsed >= STATE_RETRY_TICKS {
                1
            } else {
                STATE_RETRY_TICKS - elapsed
            };
        } else if shell.dirty && shell.retry_at > now {
            wait = shell.retry_at - now;
        }
    }
    // Undelivered ACKs also need a bounded wait so they are retried even
    // when the compositor would otherwise block with no new input.
    let pending_acks = unsafe { *core::ptr::addr_of!(PENDING_ACK_COUNT) };
    if pending_acks > 0 && (wait == 0 || wait > STATE_RETRY_TICKS) {
        wait = STATE_RETRY_TICKS;
    }
    wait
}

fn maybe_send_state() {
    flush_pending_acks();
    let now = current_ticks();
    let owner = {
        let shell = shell_state();
        if shell.owner == 0 || !shell.ready {
            return;
        }
        if shell.outstanding > 0 {
            // A full 8-message channel queue can refuse a shell state ACK.
            // Resend the whole snapshot after a short stall so the shell
            // cannot miss the final state (for example the last window close).
            if now.saturating_sub(shell.outstanding_since) < STATE_RETRY_TICKS {
                return;
            }
            shell.outstanding = 0;
            shell.dirty = true;
        }
        if !shell.dirty || now < shell.retry_at {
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
        shell.retry_at = 0;
    } else {
        shell.dirty = true;
        shell.outstanding = sent;
        // Pace resends so a full receiver queue cannot be refilled on every
        // ACK; the snapshot is retried once the shell has drained its channel.
        shell.retry_at = now.saturating_add(STATE_RETRY_TICKS);
    }
    shell.outstanding_since = now;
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
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
        let was_minimized = window.minimized;
        window.visible = true;
        window.minimized = false;
        windows()[index] = window;
        if motion_enabled() {
            if was_minimized {
                start_restore_animation(index);
            } else {
                start_open_animation(index);
            }
        }
    }
    let count = *window_count();
    if index + 1 < count {
        add_window_damage(window.x, window.y, window.outer_w(), window.outer_h());
        raise_window(index);
    }
    let top_index = count - 1;
    focus_window_index(top_index);
    let top = windows()[top_index];
    add_window_damage(top.x, top.y, top.outer_w(), top.outer_h());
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
    if windows()[index].shell {
        send_ack(sender, target_id, -1);
        return;
    }
    minimize_window(index, b"taskbar");
    send_ack(sender, target_id, 0);
}

/// Client answered `MSG_WINDOW_CLOSE` with `MSG_WINDOW_CLOSE_ACK`: the client
/// owns the close (for example while showing a confirmation prompt), so the
/// compositor cancels this window's timeout. A silent client never sends this
/// and is still cleaned up by `check_close_timeouts`.
fn handle_close_ack(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let Some(index) = find_window(owner, id) else {
        return;
    };
    if windows()[index].shell || windows()[index].close_deadline == 0 {
        return;
    }
    windows()[index].close_deadline = 0;
    put(b"FORGEFRAME: m4g compositor window-action action=close source=client close-request=deferred owner=");
    put_u64(owner);
    put(b" id=");
    put_u64(id);
    put(b"\r\n");
}

fn handle_screen_query(message: &sys::Message) {
    let screen = display();
    let taskbar = scale::px(48);
    let work_h = (screen.height - taskbar).max(1);
    let count = *window_count();
    let mut slot = 0u64;
    let mut index = 0usize;
    while index < count {
        let window = windows()[index];
        if window.used && !window.shell {
            slot += 1;
        }
        index += 1;
    }
    let reply = sys::Message {
        kind: sys::MSG_SCREEN_INFO,
        flags: 0,
        sender_pid: 0,
        arg0: screen.width as u64,
        arg1: work_h as u64,
        arg2: scale::percent() as u64,
        arg3: slot,
        arg4: 0,
        handle: 0,
    };
    let _ = sys::channel_send(message.sender_pid, &reply);
}

fn handle_message(message: &sys::Message) {
    match message.kind {
        sys::MSG_SCREEN_QUERY => handle_screen_query(message),
        sys::MSG_WINDOW_CREATE => handle_create(message),
        sys::MSG_WINDOW_DESTROY => handle_destroy(message),
        sys::MSG_WINDOW_CLOSE_ACK => handle_close_ack(message),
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
        sys::MSG_CLIPBOARD_SET => handle_clipboard_set(message),
        sys::MSG_CLIPBOARD_GET => handle_clipboard_get(message),
        sys::MSG_SETTINGS_CHANGE => handle_settings_change(message),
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
    if result > 0 {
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

    build_cursor_cache();
    *font_mut() = font::embedded_font();
    put(b"FORGEFRAME: m4d compositor font valid=");
    put(if font().is_valid() { b"yes" } else { b"no" });
    put(b" reason=");
    put(font().reason().as_bytes());
    put(b"\r\n");

    let (loaded, from_file) = settings_core::load_with_source(put, b"compositor");
    // SAFETY: single-threaded user process; written once before use.
    unsafe {
        *core::ptr::addr_of_mut!(SETTINGS) = loaded;
        *core::ptr::addr_of_mut!(SETTINGS_FROM_FILE) = from_file;
    }
    refresh_active_theme();
    wallpaper_build(if loaded.theme == 1 { 1 } else { 0 });
    log_render_caches();
    shared_font_load(ui::scale::percent());
    shared_icons_load(ui::scale::percent());
    put(b"FORGEFRAME: m4v2 compositor motion mode=");
    put(if loaded.reduced_motion {
        &b"reduced"[..]
    } else {
        &b"full"[..]
    });
    put(b" frame-us=");
    put_u64(ui::motion::FRAME_NS / 1000);
    put(b" reduced-motion=");
    put(if loaded.reduced_motion { &b"on"[..] } else { &b"off"[..] });
    put(b"\r\n");
    add_damage(0, 0, info.width as i64, info.height as i64);
    present();

    let crash_case = case == 2;
    let start_ticks = current_ticks();
    let mut capturing = false;
    loop {
        if capturing && pending_input_len() > 0 {
            // Poll the kernel ring without blocking or logging so a fast key
            // burst cannot overflow the 512-event ring while the client channel
            // is full. Once input goes quiet, flush the queued burst in order.
            capture_input_burst();
            maybe_send_state();
            capturing = false;
        }
        if pending_input_len() > 0 {
            flush_pending_input();
            if pending_input_len() == 0 {
                continue;
            }
        }
        let pending = pending_input_len() > 0;
        if !pending && !motion_any_active() && !*idle_logged() {
            // M4L2 screenshot sync: log the idle marker only after a bounded
            // input_read grace wait and a final nonblocking poll prove that the
            // input ring is empty and no channel work is queued. The marker
            // then means every damage rectangle queued for the last flush was
            // copied and the compositor is about to block; desktop gates wait
            // for it before a screenshot. A client that was just sent input
            // wakes the compositor through channel work during the grace, so
            // its redraw is queued before the marker is logged. Blocking in
            // input_read (instead of spinning) keeps the CPU idle.
            let mut probe = sys::InputEvent::EMPTY;
            let quiet = sys::input_read_timeout(&mut probe, IDLE_GRACE_TICKS);
            let mut got_input = false;
            let mut ready_to_block = false;
            if quiet == 0 {
                handle_input_event(&probe);
                maybe_send_state();
                if pending_input_len() > 0 {
                    capturing = true;
                }
                got_input = true;
            } else if quiet == sys::INPUT_READ_TIMEOUT {
                let poll = sys::input_read_timeout(&mut probe, sys::INPUT_READ_POLL);
                if poll == 0 {
                    handle_input_event(&probe);
                    maybe_send_state();
                    if pending_input_len() > 0 {
                        capturing = true;
                    }
                    got_input = true;
                } else if poll == sys::INPUT_READ_TIMEOUT {
                    ready_to_block = true;
                } else if poll != 1 {
                    put(b"FORGEFRAME: m4b compositor input-read-error ret=");
                    put_i64(poll);
                    put(b"\r\n");
                    sys::exit(3);
                }
            } else if quiet != 1 {
                put(b"FORGEFRAME: m4b compositor input-read-error ret=");
                put_i64(quiet);
                put(b"\r\n");
                sys::exit(3);
            }
            if ready_to_block {
                put(b"FORGEFRAME: m4a compositor idle frames=");
                put_u64(*frame_count());
                put(b" total-pixels=");
                put_u64(*total_pixels());
                put(b" action=input-read-block\r\n");
                *idle_logged() = true;
            }
            if got_input {
                continue;
            }
        }
        let now = current_ticks();
        if check_close_timeouts(now) {
            maybe_send_state();
        }
        if motion_any_active() {
            // M4V-2 animation loop: 60 Hz frames paced on clock_ns and
            // wait_event_ns. Short 2 ms wait slices bound input latency so new
            // input snaps or cancels the animation immediately; a channel
            // message still wakes wait_event_ns at once.
            let now_ns = sys::clock_ns();
            let due = unsafe { *core::ptr::addr_of!(NEXT_MOTION_FRAME_NS) };
            let frame_due = if due == 0 {
                now_ns.saturating_add(ui::motion::FRAME_NS)
            } else {
                due
            };
            let slice = now_ns.saturating_add(ui::motion::INPUT_SLICE_NS);
            let deadline = frame_due.min(slice);
            // Sleep with an absolute ns deadline (ProcessState::BlockedSleep,
            // counted as a live process by the kernel) and poll channel work
            // and input after each short slice; wait_event blocked the
            // compositor in BlockedWaitEvent, which gate liveness checks omit.
            let mask = sys::sleep_until_ns(deadline);
            if mask < 0 {
                put(b"FORGEFRAME: m4v2 compositor wait-event-error ret=");
                put_i64(mask);
                put(b"\r\n");
                sys::exit(3);
            }
            let mut event = sys::InputEvent::EMPTY;
            let mut got_input = false;
            loop {
                let result = sys::input_read_timeout(&mut event, sys::INPUT_READ_POLL);
                if result == 0 {
                    if motion_any_active() {
                        motion_snap_all();
                    }
                    handle_input_event(&event);
                    maybe_send_state();
                    if pending_input_len() > 0 {
                        capturing = true;
                    }
                    got_input = true;
                } else if result == 1 {
                    let mut message = sys::Message::EMPTY;
                    let received = sys::channel_recv(&mut message);
                    if received != 0 {
                        put(b"FORGEFRAME: m4a compositor recv-error ret=");
                        put_i64(received);
                        put(b"\r\n");
                        sys::exit(3);
                    }
                    handle_message(&message);
                    maybe_send_state();
                    got_input = true;
                } else if result == sys::INPUT_READ_TIMEOUT {
                    break;
                } else {
                    put(b"FORGEFRAME: m4b compositor input-read-error ret=");
                    put_i64(result);
                    put(b"\r\n");
                    sys::exit(3);
                }
            }
            if got_input {
                continue;
            }
            let now2 = sys::clock_ns();
            if motion_any_active() {
                let next = unsafe { *core::ptr::addr_of!(NEXT_MOTION_FRAME_NS) };
                if next == 0 || now2 >= next {
                    motion_tick(now2);
                    maybe_send_state();
                }
            }
            continue;
        }
        // Bounded waits while a close request is pending, buffered input is
        // waiting for the client to drain its channel, or a shell state
        // snapshot retry is pending; otherwise block as before.
        let mut timeout = match next_close_deadline() {
            Some(deadline) => deadline.saturating_sub(current_ticks()).max(1),
            None => 0,
        };
        if pending && (timeout == 0 || timeout > 1) {
            timeout = 1;
        }
        let state_wait = state_retry_wait();
        if state_wait > 0 && (timeout == 0 || state_wait < timeout) {
            timeout = state_wait;
        }
        let mut event = sys::InputEvent::EMPTY;
        let input = sys::input_read_timeout(&mut event, timeout);
        if input == 0 {
            handle_input_event(&event);
            maybe_send_state();
            if pending_input_len() > 0 {
                capturing = true;
            }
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
        } else if input == sys::INPUT_READ_TIMEOUT {
            // Bounded close timeout, buffered-input wait or state retry expired.
            maybe_send_state();
        } else {
            put(b"FORGEFRAME: m4b compositor input-read-error ret=");
            put_i64(input);
            put(b"\r\n");
            sys::exit(3);
        }
        if pending_input_len() > 0 && input != 0 {
            flush_pending_input();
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
