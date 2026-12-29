//! Toolkit text facade: FFFONT2 UI text when loaded, console fallback otherwise.
//!
//! Each process starts with no UI font. The compositor passes a shared
//! read-only shared-memory handle in `MSG_FONT`; `ui_font_loader::on_message`
//! maps it read-only and parses the current scale's FFFONT2 atlases. When
//! the handle is missing or invalid, every call here falls back to the
//! embedded Forgeframe Console font with the same layout rules as M4D.
//! Terminal never loads the UI font and keeps Forgeframe Console.

use core::ptr::addr_of_mut;

use super::draw::{Canvas, Color, Rect};
use super::font::{self, Font};
use super::scale;
use super::theme::{self, TypeToken};
use super::ui_font::UiFont;

/// One UI type-ramp role.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Caption,
    Body,
    BodyStrong,
    Subtitle,
    Title,
}

impl Role {
    pub fn token(self) -> TypeToken {
        match self {
            Role::Caption => theme::TYPE_RAMP.caption,
            Role::Body => theme::TYPE_RAMP.body,
            Role::BodyStrong => theme::TYPE_RAMP.body_strong,
            Role::Subtitle => theme::TYPE_RAMP.subtitle,
            Role::Title => theme::TYPE_RAMP.title,
        }
    }

    /// Console scale used only when the UI font is unavailable.
    pub fn fallback_scale(self) -> i64 {
        let percent = scale::percent();
        match self {
            Role::Caption | Role::Body | Role::BodyStrong => {
                scale::font_scale_at(1, percent)
            }
            Role::Subtitle | Role::Title => scale::font_scale_at(2, percent),
        }
    }
}

#[derive(Clone, Copy)]
pub struct LoadInfo {
    pub status: &'static str,
    pub reason: &'static str,
    pub source: &'static str,
    pub bytes: usize,
    pub atlases: usize,
    pub glyphs: usize,
    pub pages: usize,
    pub load_us: u64,
    pub scale: i64,
}

const NO_INFO: LoadInfo = LoadInfo {
    status: "unloaded",
    reason: "ui-font-not-loaded",
    source: "console-font",
    bytes: 0,
    atlases: 0,
    glyphs: 0,
    pages: 0,
    load_us: 0,
    scale: 0,
};

static mut UI_FONT: UiFont<'static> = UiFont::fallback("ui-font-not-loaded");
static mut UI_VALID: bool = false;
static mut UI_INFO: LoadInfo = NO_INFO;

/// Install a parsed UI font for this process. Called once by the loader.
pub fn install(font: UiFont<'static>, source: &'static str, _mapped: bool, scale: i64) -> LoadInfo {
    let info = if font.is_valid() {
        LoadInfo {
            status: "ok",
            reason: "ok",
            source,
            bytes: font.byte_len(),
            atlases: font.atlas_count(),
            glyphs: font.glyph_count(),
            pages: 0,
            load_us: 0,
            scale,
        }
    } else {
        LoadInfo {
            status: "fallback",
            reason: font.reason(),
            source: "console-font",
            bytes: font.byte_len(),
            atlases: 0,
            glyphs: 0,
            pages: 0,
            load_us: 0,
            scale,
        }
    };
    // SAFETY: single-threaded user process; written before text is drawn.
    unsafe {
        core::ptr::write(addr_of_mut!(UI_FONT), font);
        core::ptr::write(addr_of_mut!(UI_VALID), font.is_valid());
        core::ptr::write(addr_of_mut!(UI_INFO), info);
    }
    info
}

/// Attach loader metrics (mapped pages and elapsed microseconds) and keep them
/// in the process-wide load info for later inspection.
pub fn record_metrics(mut info: LoadInfo, pages: usize, load_us: u64) -> LoadInfo {
    info.pages = pages;
    info.load_us = load_us;
    // SAFETY: single-threaded user process; written once at startup.
    unsafe {
        core::ptr::write(addr_of_mut!(UI_INFO), info);
    }
    info
}

/// Record a fallback or missing font without any mapped data.
pub fn record_fallback(
    reason: &'static str,
    source: &'static str,
    bytes: usize,
    scale: i64,
) -> LoadInfo {
    let info = LoadInfo {
        status: "fallback",
        reason,
        source,
        bytes,
        atlases: 0,
        glyphs: 0,
        pages: 0,
        load_us: 0,
        scale,
    };
    // SAFETY: single-threaded user process; written once at startup.
    unsafe {
        core::ptr::write(addr_of_mut!(UI_FONT), UiFont::fallback(reason));
        core::ptr::write(addr_of_mut!(UI_VALID), false);
        core::ptr::write(addr_of_mut!(UI_INFO), info);
    }
    info
}

pub fn load_info() -> LoadInfo {
    // SAFETY: single-threaded user process; LoadInfo is Copy.
    unsafe { core::ptr::read(core::ptr::addr_of!(UI_INFO)) }
}

pub fn is_loaded() -> bool {
    // SAFETY: single-threaded user process; bool read is atomic-sized.
    unsafe { core::ptr::read(core::ptr::addr_of!(UI_VALID)) }
}

#[inline(never)]
fn active_font() -> Option<&'static UiFont<'static>> {
    if !is_loaded() {
        return None;
    }
    // SAFETY: single-threaded user process; UI_FONT is written once at startup
    // and is never mutated again.
    Some(unsafe { &*core::ptr::addr_of!(UI_FONT) })
}

#[inline(never)]
fn role_atlas(role: Role) -> Option<(&'static UiFont<'static>, usize)> {
    let font = active_font()?;
    let token = role.token();
    let physical = scale::px_at(token.size_px as i64, scale::percent());
    let atlas = font.atlas_index(physical, token.weight)?;
    Some((font, atlas))
}

#[inline(never)]
fn role_for_scale(console_scale: i64) -> Role {
    let base = if scale::percent() >= 200 { 2 } else { 1 };
    if console_scale >= base * 2 {
        Role::Subtitle
    } else {
        Role::Body
    }
}

/// Draw text with a role, clipped to the canvas clip. `y` is the top of the
/// line box. Returns the advance width in pixels.
pub fn draw_role(
    canvas: &mut Canvas,
    console: &Font,
    x: i64,
    y: i64,
    text: &[u8],
    role: Role,
    color: Color,
) -> i64 {
    if let Some((font, atlas)) = role_atlas(role) {
        font.draw_text_top(canvas, atlas, x, y, text, color)
    } else {
        let percent = scale::percent();
        let token = role.token();
        let physical = scale::px_at(token.size_px as i64, percent);
        let _ = physical;
        // Fallback console scale mirrors the legacy 1x/2x behaviour.
        let fallback = match role {
            Role::Caption | Role::Body | Role::BodyStrong => scale::font_scale_at(1, percent),
            Role::Subtitle | Role::Title => scale::font_scale_at(2, percent),
        };
        font::draw_text(canvas, console, x, y, text, fallback, color)
    }
}

/// Draw text with a role inside `clip` and restore the previous clip.
pub fn draw_role_clipped(
    canvas: &mut Canvas,
    console: &Font,
    x: i64,
    y: i64,
    text: &[u8],
    role: Role,
    color: Color,
    clip: Rect,
) -> i64 {
    if let Some((font, atlas)) = role_atlas(role) {
        let old = canvas.clip();
        canvas.set_clip(clip);
        let width = font.draw_text_top(canvas, atlas, x, y, text, color);
        canvas.set_clip(old);
        width
    } else {
        let percent = scale::percent();
        let fallback = match role {
            Role::Caption | Role::Body | Role::BodyStrong => scale::font_scale_at(1, percent),
            Role::Subtitle | Role::Title => scale::font_scale_at(2, percent),
        };
        font::draw_text_clipped(canvas, console, x, y, text, fallback, color, clip)
    }
}

/// Advance width for a role (UI font when loaded, console fallback otherwise).
#[inline(never)]
pub fn role_width(console: &Font, text: &[u8], role: Role) -> i64 {
    if let Some((font, atlas)) = role_atlas(role) {
        font.text_width(atlas, text)
    } else {
        let percent = scale::percent();
        let fallback = match role {
            Role::Caption | Role::Body | Role::BodyStrong => scale::font_scale_at(1, percent),
            Role::Subtitle | Role::Title => scale::font_scale_at(2, percent),
        };
        font::text_width(console, text, fallback)
    }
}

/// Cap height in physical pixels for the role's atlas (bitmap height of 'H').
#[inline(never)]
pub fn role_cap_height(role: Role) -> i64 {
    if let Some((font, atlas)) = role_atlas(role) {
        if let Some(glyph) = font.glyph(atlas, b'H' as u32) {
            return glyph.height;
        }
    }
    let percent = scale::percent();
    let fallback = match role {
        Role::Caption | Role::Body | Role::BodyStrong => scale::font_scale_at(1, percent),
        Role::Subtitle | Role::Title => scale::font_scale_at(2, percent),
    };
    font::CELL_HEIGHT * fallback
}

/// Line-box height for a role.
#[inline(never)]
pub fn role_height(role: Role) -> i64 {
    if let Some((font, atlas)) = role_atlas(role) {
        if let Some(info) = font.atlas_info(atlas) {
            return info.line_height;
        }
    }
    let percent = scale::percent();
    let fallback = match role {
        Role::Caption | Role::Body | Role::BodyStrong => scale::font_scale_at(1, percent),
        Role::Subtitle | Role::Title => scale::font_scale_at(2, percent),
    };
    font::CELL_HEIGHT * fallback
}

/// Console-scale compatible wrappers used by the shared widgets and Files.
/// `scale` is the legacy physical console scale. The fast path is inlined so
/// apps that never load the UI font keep their original call depth (the user
/// stack is only 4 KiB).
#[inline(always)]
pub fn draw_text(
    canvas: &mut Canvas,
    console: &Font,
    x: i64,
    y: i64,
    text: &[u8],
    scale: i64,
    color: Color,
) -> i64 {
    if !is_loaded() {
        return font::draw_text(canvas, console, x, y, text, scale, color);
    }
    draw_role(canvas, console, x, y, text, role_for_scale(scale), color)
}

#[inline(always)]
pub fn draw_text_clipped(
    canvas: &mut Canvas,
    console: &Font,
    x: i64,
    y: i64,
    text: &[u8],
    scale: i64,
    color: Color,
    clip: Rect,
) -> i64 {
    if !is_loaded() {
        return font::draw_text_clipped(canvas, console, x, y, text, scale, color, clip);
    }
    draw_role_clipped(canvas, console, x, y, text, role_for_scale(scale), color, clip)
}

#[inline(always)]
pub fn text_width(console: &Font, text: &[u8], scale: i64) -> i64 {
    if !is_loaded() {
        return font::text_width(console, text, scale);
    }
    role_width(console, text, role_for_scale(scale))
}

#[inline(always)]
pub fn line_height(scale: i64) -> i64 {
    if !is_loaded() {
        return font::CELL_HEIGHT * scale;
    }
    role_height(role_for_scale(scale))
}

/// True when an FFFONT2 atlas set is active for this process.
pub fn has_ui_font() -> bool {
    is_loaded()
}
