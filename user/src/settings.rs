//! Forgeframe M4K Settings app (`/disk/bin/settings`).
//!
//! A toolkit window with two sections. Personalisation sends live theme,
//! accent and wallpaper requests to the compositor (`MSG_SETTINGS_CHANGE`);
//! the compositor applies and broadcasts them with `MSG_THEME`. System is
//! read-only and shows the boot display scale and time zone with how to
//! change them, memory and uptime from sysinfo, and the OS version.
//!
//! Accepted changes are saved to `/disk/etc/settings.cfg` through the shared
//! settings core. If saving fails the change still applies for the session
//! and the window shows `Settings will not be saved: <reason>`.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "settings_core.rs"]
mod settings_core;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use settings_core::{Settings, WALLPAPER_DEFAULT};
use ui::app::{DamageList, WindowClient};
use ui::draw::{Canvas, Rect};
use ui::font::{self, Font};
use ui::scale;
use ui::text;
use ui::theme::{self, AccentToken, Theme, ACCENT_COUNT, SOLID_PALETTE};
use ui::ui_font_loader;
use ui::icon_loader;
use ui::widgets::{Button, ButtonState};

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
const WIN_X: i64 = 660;
const WIN_Y: i64 = 40;
const WIN_W: i64 = 600;
const WIN_H: i64 = 480;
const TITLE: &[u8] = b"Settings";

const CONTROL_COUNT: usize = 16;
const THEME_CONTROLS: usize = 3;
const WALLPAPER_DEFAULT_CTRL: usize = 11;
const SOLID_BASE_CTRL: usize = 12;

static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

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
            if byte == b'\n' {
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

fn put_u64(mut value: u64) {
    if value == 0 {
        put(b"0");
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
        put(&digits[count..count + 1]);
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put(b"-");
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
    }
}

fn log_ui_font(info: text::LoadInfo) {
    let mut path_buf = [0u8; 64];
    let path_len = ui_font_loader::path_for_scale(info.scale, &mut path_buf);
    put(b"FORGEFRAME: m4k settings ui-font path=");
    put(&path_buf[..path_len]);
    put(b" scale=");
    put_i64(info.scale);
    put(b" status=");
    put(info.status.as_bytes());
    put(b" reason=");
    put(info.reason.as_bytes());
    put(b" source=");
    put(info.source.as_bytes());
    put(b" bytes=");
    put_u64(info.bytes as u64);
    put(b" atlases=");
    put_u64(info.atlases as u64);
    put(b" glyphs=");
    put_u64(info.glyphs as u64);
    put(b" pages=");
    put_u64(info.pages as u64);
    put(b" load-us=");
    put_u64(info.load_us);
    put(b"\r\n");
}

fn log_settings(prefix: &[u8], s: &Settings) {
    let token = theme::accent_token(s.accent);
    let mut hex = [0u8; 8];
    let hex_len = if s.wallpaper == WALLPAPER_DEFAULT {
        0
    } else {
        settings_core::write_hex(&mut hex, 0, s.wallpaper)
    };
    let wallpaper: &[u8] = if hex_len == 0 {
        b"default"
    } else {
        &hex[..hex_len]
    };
    put(b"FORGEFRAME: m4k settings ");
    put(prefix);
    put(b" theme=");
    put(settings_core::theme_name(s.theme));
    put(b" accent=");
    put(token.name.as_bytes());
    put(b" wallpaper=");
    put(wallpaper);
    put(b"\r\n");
}

struct Buf {
    bytes: [u8; 96],
    len: usize,
}

impl Buf {
    const fn new() -> Self {
        Self {
            bytes: [0; 96],
            len: 0,
        }
    }

    fn push(&mut self, data: &[u8]) {
        let mut i = 0usize;
        while i < data.len() && self.len < 96 {
            self.bytes[self.len] = data[i];
            self.len += 1;
            i += 1;
        }
    }

    fn u64(&mut self, mut value: u64) {
        if value == 0 {
            self.push(b"0");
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
            self.push(&digits[count..count + 1]);
        }
    }

    fn two(&mut self, value: u64) {
        self.push(&[(b'0' + ((value / 10) % 10) as u8)]);
        self.push(&[(b'0' + (value % 10) as u8)]);
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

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

fn p(value: i64) -> i64 {
    scale::px(value)
}

static mut WIN_W_PX: i64 = 0;
static mut WIN_H_PX: i64 = 0;
static mut WIN_X_PX: i64 = 0;
static mut WIN_Y_PX: i64 = 0;

fn win_w() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_W_PX) };
    if runtime > 0 { runtime } else { p(WIN_W) }
}

fn win_h() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_H_PX) };
    if runtime > 0 { runtime } else { p(WIN_H) }
}

fn ox() -> i64 {
    ((win_w() - p(WIN_W)) / 2).max(0)
}

fn oy() -> i64 {
    ((win_h() - p(WIN_H)) / 2).max(0)
}

fn theme_rect(index: usize) -> Rect {
    match index {
        0 => Rect::new(ox() + p(96), oy() + p(44), p(84), p(28)),
        1 => Rect::new(ox() + p(188), oy() + p(44), p(84), p(28)),
        _ => Rect::new(ox() + p(280), oy() + p(44), p(120), p(28)),
    }
}

fn accent_rect(index: usize) -> Rect {
    Rect::new(ox() + p(96 + index as i64 * 44), oy() + p(80), p(36), p(28))
}

fn wallpaper_default_rect() -> Rect {
    Rect::new(ox() + p(96), oy() + p(148), p(88), p(28))
}

fn solid_rect(index: usize) -> Rect {
    Rect::new(ox() + p(192 + index as i64 * 44), oy() + p(148), p(36), p(28))
}

fn control_rect(control: usize) -> Rect {
    if control < THEME_CONTROLS {
        theme_rect(control)
    } else if control < THEME_CONTROLS + ACCENT_COUNT {
        accent_rect(control - THEME_CONTROLS)
    } else if control == WALLPAPER_DEFAULT_CTRL {
        wallpaper_default_rect()
    } else {
        solid_rect(control - SOLID_BASE_CTRL)
    }
}

fn hit_control(x: i64, y: i64) -> i32 {
    let mut i = 0usize;
    while i < CONTROL_COUNT {
        if control_rect(i).contains(x, y) {
            return i as i32;
        }
        i += 1;
    }
    -1
}

fn draw_focus_ring(canvas: &mut Canvas, rect: Rect, radius: i64, theme: &Theme) {
    let width = theme.focus_width.max(1);
    let mut inset = 0i64;
    while inset < width {
        let w = rect.w - 2 * inset;
        let h = rect.h - 2 * inset;
        if w <= 0 || h <= 0 {
            break;
        }
        canvas.stroke_rounded_rect(
            rect.x + inset,
            rect.y + inset,
            w,
            h,
            (radius - inset).max(0),
            theme.color_focus,
        );
        inset += 1;
    }
}

fn draw_selected_ring(canvas: &mut Canvas, rect: Rect, radius: i64, color: u32) {
    canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, radius, color);
    canvas.stroke_rounded_rect(rect.x + 1, rect.y + 1, rect.w - 2, rect.h - 2, (radius - 1).max(0), color);
}

fn draw_swatch(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    rect: Rect,
    rgb: u32,
    text_color: u32,
    glyph: &[u8],
    selected: bool,
    focused: bool,
) {
    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, theme.radius_md, rgb);
    if selected {
        draw_selected_ring(canvas, rect, theme.radius_md, theme.color_text);
    } else {
        canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, theme.radius_md, theme.color_border);
    }
    if !glyph.is_empty() {
        let scale_body = theme.font_scale_body;
        let text_w = text::text_width(font, glyph, scale_body);
        let tx = rect.x + (rect.w - text_w) / 2;
        let ty = rect.y + (rect.h - text::role_height(text::Role::Body)) / 2;
        text::draw_text(canvas, font, tx, ty, glyph, scale_body, text_color);
    }
    if focused {
        draw_focus_ring(canvas, rect, theme.radius_md, theme);
    }
}

fn draw_button(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    rect: Rect,
    label: &[u8],
    selected: bool,
    focused: bool,
    hovered: bool,
) {
    let button = Button::new(rect, label, true);
    let state = if hovered {
        ButtonState::Hover
    } else {
        ButtonState::Normal
    };
    if selected {
        button.draw_primary(canvas, font, theme, state, focused);
    } else {
        button.draw(canvas, font, theme, state, focused);
    }
}

fn accent_glyph(token: &AccentToken) -> [u8; 1] {
    let b = token.name.as_bytes();
    let first = if !b.is_empty() { b[0] } else { b'b' };
    [first.to_ascii_uppercase()]
}

/// Buffer large enough for the M3B (104-byte) through M5B (240-byte) SysInfo
/// layouts, with room for later fields.
const SYSINFO_CAP_BYTES: usize = 512;
const SYSINFO_WORDS: usize = SYSINFO_CAP_BYTES / 8;

// SysInfo field indices (all 8-byte words, matching kernel/src/process.rs).
const SYSINFO_FREE_FRAMES: usize = 0;
const SYSINFO_TOTAL_FRAMES: usize = 1;
const SYSINFO_TICKS: usize = 5;
const SYSINFO_TICK_HZ: usize = 6;
const SYSINFO_DISPLAY_SCALE: usize = 13;
const SYSINFO_TIMEZONE_MINUTES: usize = 16;

/// Tolerant SysInfo reader: requests the full buffer so a kernel with a larger
/// struct (M5B's 240 bytes) copies what it has, and checks the returned length
/// so fields past a smaller struct are treated as absent.
#[derive(Clone, Copy)]
struct SysInfoSnapshot {
    words: [u64; SYSINFO_WORDS],
    len: usize,
}

impl SysInfoSnapshot {
    fn read() -> Option<Self> {
        let mut words = [0u64; SYSINFO_WORDS];
        // SAFETY: the buffer is SYSINFO_CAP_BYTES writable bytes and stays
        // live for the syscall; the kernel validates the range and may copy
        // fewer bytes than requested.
        let ret = sys::sysinfo_raw(
            words.as_mut_ptr() as *mut sys::SysInfo,
            SYSINFO_CAP_BYTES as u64,
        );
        if ret < 0 {
            return None;
        }
        let len = if ret > 0 {
            (ret as usize).min(SYSINFO_CAP_BYTES)
        } else {
            // Older kernels returned 0 for success; zero-filled words past a
            // shorter kernel struct read as absent.
            SYSINFO_CAP_BYTES
        };
        Some(Self { words, len })
    }

    fn word(&self, index: usize) -> Option<u64> {
        if (index + 1) * 8 <= self.len {
            Some(u64::from_le(self.words[index]))
        } else {
            None
        }
    }
}

fn draw_system_lines(canvas: &mut Canvas, font: &Font, theme: &Theme) {
    let info = SysInfoSnapshot::read();
    let body = theme.font_scale_body;
    let color = theme.color_text;
    let muted = theme.color_text_muted;
    let line_h = p(24);

    // Display scale (boot option).
    let mut b = Buf::new();
    b.push(b"Display scale: ");
    let scale_pct = match info.and_then(|snapshot| snapshot.word(SYSINFO_DISPLAY_SCALE)) {
        Some(value) if value > 0 => value,
        _ => scale::percent() as u64,
    };
    b.u64(scale_pct);
    b.push(b"% (boot option forgeframe.scale)");
    let tx = ox() + p(16);
    let ty = oy() + p(244);
    text::draw_text(canvas, font, tx, ty, b.as_bytes(), body, color);
    text::draw_text(
        canvas,
        font,
        tx,
        ty + line_h,
        b"  Change at boot: add forgeframe.scale=125 (100,125,150,200).",
        body,
        muted,
    );

    // Time zone (boot option).
    let offset = info
        .and_then(|snapshot| snapshot.word(SYSINFO_TIMEZONE_MINUTES))
        .map(|value| value as i64)
        .unwrap_or(0);
    let mut b = Buf::new();
    b.push(b"Time zone: ");
    if offset == 600 {
        b.push(b"+10:00 (AEST, Queensland; fixed offset, no daylight saving)");
    } else {
        b.push(b"UTC");
        if offset < 0 {
            b.push(b"-");
        } else {
            b.push(b"+");
        }
        let abs = offset.unsigned_abs();
        b.two(abs / 60);
        b.push(b":");
        b.two(abs % 60);
        b.push(b" (boot option forgeframe.tz)");
    }
    text::draw_text(canvas, font, tx, ty + 2 * line_h, b.as_bytes(), body, color);
    text::draw_text(
        canvas,
        font,
        tx,
        ty + 3 * line_h,
        b"  Change at boot: add forgeframe.tz=+HH:MM (or UTC, -HH:MM).",
        body,
        muted,
    );

    // Memory from sysinfo (4 KiB pages).
    let mut b = Buf::new();
    b.push(b"Memory: ");
    let free = info
        .and_then(|snapshot| snapshot.word(SYSINFO_FREE_FRAMES))
        .map(|value| value / 256)
        .unwrap_or(0);
    let total = info
        .and_then(|snapshot| snapshot.word(SYSINFO_TOTAL_FRAMES))
        .map(|value| value / 256)
        .unwrap_or(0);
    b.u64(free);
    b.push(b" MiB free of ");
    b.u64(total);
    b.push(b" MiB");
    text::draw_text(canvas, font, tx, ty + 4 * line_h, b.as_bytes(), body, color);

    // Uptime from ticks.
    let mut b = Buf::new();
    b.push(b"Uptime: ");
    let hz = info
        .and_then(|snapshot| snapshot.word(SYSINFO_TICK_HZ))
        .filter(|value| *value > 0)
        .unwrap_or(100);
    let secs = info
        .and_then(|snapshot| snapshot.word(SYSINFO_TICKS))
        .map(|value| value / hz)
        .unwrap_or(0);
    b.u64(secs);
    b.push(b" s");
    text::draw_text(canvas, font, tx, ty + 5 * line_h, b.as_bytes(), body, color);

    text::draw_text(
        canvas,
        font,
        tx,
        ty + 6 * line_h,
        b"OS version: Forgeframe OS (M4K)",
        body,
        color,
    );
}

struct App {
    current: Settings,
    theme: Theme,
    focus: usize,
    hover: i32,
    pending: Option<Settings>,
    pending_save: bool,
    warning: [u8; 96],
    warning_len: usize,
}

impl App {
    fn draw(&self, canvas: &mut Canvas, font: &Font) {
        let theme = self.theme;
        canvas.fill_rect(0, 0, win_w(), win_h(), theme.color_bg);
        let card = Rect::new(p(8), p(8), (win_w() - p(16)).max(p(32)), (win_h() - p(16)).max(p(32)));
        canvas.fill_rounded_rect(card.x, card.y, card.w, card.h, theme.radius_lg, theme.surface_card);
        canvas.stroke_rounded_rect_alpha(
            card.x,
            card.y,
            card.w,
            card.h,
            theme.radius_lg,
            theme.stroke_subtle.rgb,
            theme.stroke_subtle.alpha,
            theme.stroke_width.max(1),
        );
        let body = theme.font_scale_body;
        let text = theme.color_text;
        let muted = theme.color_text_muted;
        let tx = ox() + p(16);
        let col_w = (win_w() - 2 * tx).max(p(568));

        text::draw_text(canvas, font, tx, oy() + p(14), b"Personalisation", body, text);
        canvas.fill_rect(tx, oy() + p(36), col_w, p(1), theme.color_border);

        text::draw_text(canvas, font, tx, oy() + p(50), b"Theme", body, muted);
        let labels: [&[u8]; 3] = [b"Dark", b"Light", b"High contrast"];
        let mut i = 0usize;
        while i < 3 {
            let rect = theme_rect(i);
            draw_button(
                canvas,
                font,
                &theme,
                rect,
                labels[i],
                self.current.theme == i as u64,
                self.focus == i,
                self.hover == i as i32,
            );
            i += 1;
        }

        text::draw_text(canvas, font, tx, oy() + p(86), b"Accent", body, muted);
        let mut i = 0usize;
        while i < ACCENT_COUNT {
            let token = theme::accent_token(i);
            let glyph = accent_glyph(&token);
            draw_swatch(
                canvas,
                font,
                &theme,
                accent_rect(i),
                token.rgb,
                token.text,
                &glyph,
                self.current.accent == i,
                self.focus == THEME_CONTROLS + i,
            );
            i += 1;
        }
        let token = theme::accent_token(self.current.accent);
        let mut b = Buf::new();
        b.push(b"Accent: ");
        b.push(token.name.as_bytes());
        text::draw_text(canvas, font, tx, oy() + p(114), b.as_bytes(), body, muted);

        text::draw_text(canvas, font, tx, oy() + p(154), b"Wallpaper", body, muted);
        let default_rect = wallpaper_default_rect();
        draw_button(
            canvas,
            font,
            &theme,
            default_rect,
            b"Default",
            self.current.wallpaper == WALLPAPER_DEFAULT,
            self.focus == WALLPAPER_DEFAULT_CTRL,
            self.hover == WALLPAPER_DEFAULT_CTRL as i32,
        );
        let mut i = 0usize;
        while i < SOLID_PALETTE.len() {
            let rgb = SOLID_PALETTE[i];
            draw_swatch(
                canvas,
                font,
                &theme,
                solid_rect(i),
                rgb,
                0,
                b"",
                self.current.wallpaper == rgb,
                self.focus == SOLID_BASE_CTRL + i,
            );
            i += 1;
        }
        let mut b = Buf::new();
        b.push(b"Wallpaper: ");
        if self.current.wallpaper == WALLPAPER_DEFAULT {
            b.push(b"default");
        } else {
            let mut hex = [0u8; 8];
            let n = settings_core::write_hex(&mut hex, 0, self.current.wallpaper);
            b.push(&hex[..n]);
        }
        text::draw_text(canvas, font, tx, oy() + p(182), b.as_bytes(), body, muted);

        canvas.fill_rect(tx, oy() + p(204), col_w, p(1), theme.color_border);
        text::draw_text(canvas, font, tx, oy() + p(214), b"System", body, text);
        canvas.fill_rect(tx, oy() + p(236), col_w, p(1), theme.color_border);
        draw_system_lines(canvas, font, &theme);

        if self.warning_len > 0 {
            text::draw_text(
                canvas,
                font,
                tx,
                oy() + p(444),
                &self.warning[..self.warning_len],
                body,
                theme.color_text,
            );
        }
    }

    fn set_warning(&mut self, reason: &[u8]) {
        let mut len = 0usize;
        let prefix = b"Settings will not be saved: ";
        let mut i = 0usize;
        while i < prefix.len() && len < 96 {
            self.warning[len] = prefix[i];
            len += 1;
            i += 1;
        }
        i = 0;
        while i < reason.len() && len < 96 {
            self.warning[len] = reason[i];
            len += 1;
            i += 1;
        }
        self.warning_len = len;
        put(b"FORGEFRAME: m4k settings warning text=\"");
        put(&self.warning[..self.warning_len]);
        put(b"\"\r\n");
    }

    fn save_current(&mut self) {
        match settings_core::save(&self.current) {
            Ok(()) => {
                self.warning_len = 0;
                put(b"FORGEFRAME: m4k settings save result=ok path=/disk/etc/settings.cfg\r\n");
            }
            Err(code) => {
                let reason = settings_core::save_reason(code);
                put(b"FORGEFRAME: m4k settings save result=failed reason=");
                put(reason);
                put(b" code=");
                put_i64(code);
                put(b"\r\n");
                self.set_warning(reason);
                log_settings(b"save-warning", &self.current);
            }
        }
    }

    fn activate(&mut self, control: usize) -> (bool, bool) {
        let mut target = self.current;
        if control < THEME_CONTROLS {
            target.theme = control as u64;
        } else if control < THEME_CONTROLS + ACCENT_COUNT {
            target.accent = control - THEME_CONTROLS;
        } else if control == WALLPAPER_DEFAULT_CTRL {
            target.wallpaper = WALLPAPER_DEFAULT;
        } else {
            target.wallpaper = SOLID_PALETTE[control - SOLID_BASE_CTRL];
        }
        if target == self.current {
            return (self.focus != control, false);
        }
        let message = sys::Message {
            kind: sys::MSG_SETTINGS_CHANGE,
            flags: 0,
            sender_pid: 0,
            arg0: target.theme,
            arg1: target.accent as u64,
            arg2: target.wallpaper_mode(),
            arg3: if target.wallpaper == WALLPAPER_DEFAULT {
                0
            } else {
                target.wallpaper as u64
            },
            arg4: 0,
            handle: 0,
        };
        let sent = sys::channel_send(0, &message);
        self.focus = control;
        if sent != 0 {
            put(b"FORGEFRAME: m4k settings request-failed code=");
            put_i64(sent);
            put(b"\r\n");
            return (true, false);
        }
        self.pending = Some(target);
        self.pending_save = true;
        log_settings(b"requested", &target);
        (true, true)
    }

    fn apply_theme_message(&mut self, message: &sys::Message) -> bool {
        let next = Settings {
            theme: message.arg0,
            accent: (message.arg1 as usize).min(ACCENT_COUNT - 1),
            wallpaper: if message.arg2 == sys::WALLPAPER_MODE_SOLID {
                message.arg3 as u32
            } else {
                WALLPAPER_DEFAULT
            },
            reduced_motion: self.current.reduced_motion,
        };
        self.current = next;
        self.theme = next.resolved_theme().scaled(scale::percent());
        log_settings(b"theme", &next);
        if self.pending_save && self.pending == Some(next) {
            self.pending_save = false;
            self.pending = None;
            self.save_current();
        }
        true
    }

    fn handle_input(&mut self, message: &sys::Message) -> (bool, bool) {
        let event = decode_input(message);
        match event.kind {
            sys::INPUT_KEY_DOWN => match event.code {
                0x0F | 0x148 | 0x14B | 0x14D | 0x150 => {
                    let back = event.code == 0x148
                        || event.code == 0x14B
                        || event.mods & sys::MOD_SHIFT != 0;
                    let next = if back {
                        (self.focus + CONTROL_COUNT - 1) % CONTROL_COUNT
                    } else {
                        (self.focus + 1) % CONTROL_COUNT
                    };
                    self.focus = next;
                    (true, false)
                }
                0x1C | 0x39 => self.activate(self.focus),
                _ => (false, false),
            },
            sys::INPUT_MOUSE_MOVE => {
                let hit = hit_control(event.dx as i64, event.dy as i64);
                let changed = hit != self.hover;
                self.hover = hit;
                (changed, false)
            }
            sys::INPUT_MOUSE_DOWN => {
                if event.code != sys::MOUSE_LEFT {
                    return (false, false);
                }
                let hit = hit_control(event.dx as i64, event.dy as i64);
                if hit < 0 {
                    return (false, false);
                }
                let hover_changed = self.hover != hit;
                self.hover = hit;
                let (redraw, request) = self.activate(hit as usize);
                (redraw || hover_changed, request)
            }
            _ => (false, false),
        }
    }
}

fn redraw(client: &mut WindowClient, font: &Font, app: &App) -> i64 {
    {
        let mut canvas = client.canvas();
        app.draw(&mut canvas, font);
    }
    let mut damage = DamageList::new();
    damage.add(Rect::new(0, 0, win_w(), win_h()));
    client.flush_merged(&damage)
}

#[no_mangle]
pub extern "C" fn user_main() -> ! {
    scale::set_percent(scale::from_sysinfo());
    let mut client = match WindowClient::create_default(WINDOW_ID, TITLE, true) {
        Ok(client) => client,
        Err(code) => {
            put(b"FORGEFRAME: m4k settings create-failed ret=");
            put_i64(code);
            put(b"\r\n");
            sys::exit(2);
        }
    };
    unsafe {
        *core::ptr::addr_of_mut!(WIN_W_PX) = client.width;
        *core::ptr::addr_of_mut!(WIN_H_PX) = client.height;
        *core::ptr::addr_of_mut!(WIN_X_PX) = client.x;
        *core::ptr::addr_of_mut!(WIN_Y_PX) = client.y;
    }
    let font = font::embedded_font();
    let mut app = App {
        current: Settings::DEFAULT,
        theme: theme::resolved(0, 0).scaled(scale::percent()),
        focus: 0,
        hover: -1,
        pending: None,
        pending_save: false,
        warning: [0; 96],
        warning_len: 0,
    };
    let _ = redraw(&mut client, &font, &app);
    put(b"FORGEFRAME: m4k settings ready pid=");
    put_i64(sys::getpid());
    put(b" window=1\r\n");
    log_settings(b"theme", &app.current);
    loop {
        let mut first = sys::Message::EMPTY;
        let result = client.recv(&mut first);
        if result != 0 {
            put(b"FORGEFRAME: m4k settings recv-error ret=");
            put_i64(result);
            put(b"\r\n");
            sys::exit(4);
        }
        // Drain every pending message first, then redraw once for the whole
        // burst and send a single merged damage rectangle.
        let mut dirty = false;
        let mut close_requested = false;
        client.drain_pending(Some(&first), &mut |message| {
            if message.kind == sys::MSG_PEER_GONE {
                sys::exit(5);
            }
            if message.kind == sys::MSG_ACK {
                return false;
            }
            if message.kind == sys::MSG_WINDOW_CLOSE {
                close_requested = true;
                return true;
            }
            if message.kind == sys::MSG_INPUT {
                let (redraw_needed, _requested) = app.handle_input(message);
                if redraw_needed {
                    dirty = true;
                }
            } else if message.kind == sys::MSG_FONT {
                if let Some(info) = ui_font_loader::on_message(message) {
                    log_ui_font(info);
                    dirty = true;
                }
            } else if message.kind == sys::MSG_ICONS {
                if let Some(info) = icon_loader::on_message(message) {
                    icon_loader::log(info, put);
                }
            } else if message.kind == sys::MSG_THEME {
                if app.apply_theme_message(message) {
                    dirty = true;
                }
            }
            false
        });
        if close_requested {
            let ret = client.destroy_and_release();
            put(b"FORGEFRAME: m4k settings closed destroy=");
            put_i64(ret);
            put(b"\r\n");
            sys::exit(0);
        }
        if dirty {
            let _ = redraw(&mut client, &font, &app);
        }
    }
}
