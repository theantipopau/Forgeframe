//! Toolkit widgets: label, button, single-line text field, list and title bar.
//!
//! Widgets draw through the bounds-checked [`Canvas`] and never allocate.
//! Focus, hover and pressed state are passed in by the app so the same widget
//! code works for every Forgeframe app.

use super::draw::{Canvas, Color, Rect};
use super::font::Font;
use super::surface;
use super::text;
use super::scale;
use super::motion;
use super::theme::Theme;

pub const MAX_TEXT: usize = 256;
pub const MAX_FIELD_CHARS: usize = 64;
pub const MAX_BUTTON_LABEL: usize = 24;
pub const MAX_LIST_ITEMS: usize = 8;

/// Draw the focus ring inside a rounded control using the theme focus width.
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

#[derive(Clone, Copy)]
pub struct TextBuffer {
    bytes: [u8; MAX_TEXT],
    len: usize,
}

impl TextBuffer {
    pub const fn new() -> Self {
        Self {
            bytes: [0; MAX_TEXT],
            len: 0,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn set(&mut self, text: &[u8]) {
        self.len = 0;
        let mut index = 0usize;
        while index < text.len() && self.len < MAX_TEXT {
            self.bytes[self.len] = text[index];
            self.len += 1;
            index += 1;
        }
    }

    pub fn push(&mut self, byte: u8) -> bool {
        if self.len >= MAX_TEXT {
            return false;
        }
        self.bytes[self.len] = byte;
        self.len += 1;
        true
    }

    pub fn pop(&mut self) -> bool {
        if self.len == 0 {
            return false;
        }
        self.len -= 1;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonState {
    Normal,
    Hover,
    Pressed,
    Disabled,
}

#[derive(Clone, Copy)]
pub struct Label {
    pub rect: Rect,
}

impl Label {
    pub const fn new(rect: Rect) -> Self {
        Self { rect }
    }

    pub fn draw(
        &self,
        canvas: &mut Canvas,
        font: &Font,
        theme: &Theme,
        text: &[u8],
        scale: i64,
        color: Color,
    ) {
        canvas.fill_rect(
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            theme.color_surface,
        );
        let old = canvas.clip();
        canvas.set_clip(self.rect);
        text::draw_text(canvas, font, self.rect.x, self.rect.y, text, scale, color);
        canvas.set_clip(old);
    }
}

#[derive(Clone, Copy)]
pub struct Button {
    pub rect: Rect,
    label_bytes: [u8; MAX_BUTTON_LABEL],
    label_len: usize,
    pub enabled: bool,
}

impl Button {
    pub fn new(rect: Rect, label: &[u8], enabled: bool) -> Self {
        let mut label_bytes = [0u8; MAX_BUTTON_LABEL];
        let mut label_len = 0usize;
        while label_len < label.len() && label_len < MAX_BUTTON_LABEL {
            label_bytes[label_len] = label[label_len];
            label_len += 1;
        }
        Self {
            rect,
            label_bytes,
            label_len,
            enabled,
        }
    }

    pub fn label(&self) -> &[u8] {
        &self.label_bytes[..self.label_len]
    }

    pub fn contains(&self, x: i64, y: i64) -> bool {
        self.rect.contains(x, y)
    }

    /// Draw a primary button: accent fill, contrast-checked accent text and
    /// focus ring. Used for the selected theme and wallpaper controls (M4K).
    pub fn draw_primary(
        &self,
        canvas: &mut Canvas,
        font: &Font,
        theme: &Theme,
        state: ButtonState,
        focused: bool,
    ) {
        let effective = if self.enabled {
            state
        } else {
            ButtonState::Disabled
        };
        let fill = if effective == ButtonState::Pressed {
            theme.color_pressed
        } else {
            theme.color_accent
        };
        let text_color = if effective == ButtonState::Disabled {
            theme.color_text_muted
        } else if effective == ButtonState::Pressed {
            theme.color_button_text
        } else {
            theme.color_accent_text
        };
        canvas.fill_rounded_rect(
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            theme.radius_md,
            fill,
        );
        if focused {
            draw_focus_ring(canvas, self.rect, theme.radius_md, theme);
        } else {
            canvas.stroke_rounded_rect(
                self.rect.x,
                self.rect.y,
                self.rect.w,
                self.rect.h,
                theme.radius_md,
                theme.color_border,
            );
        }
        let scale = theme.font_scale_body;
        let text_w = text::text_width(font, self.label(), scale);
        let tx = self.rect.x + (self.rect.w - text_w) / 2;
        let ty = self.rect.y + (self.rect.h - text::line_height(scale)) / 2;
        let old = canvas.clip();
        canvas.set_clip(self.rect);
        text::draw_text(canvas, font, tx, ty, self.label(), scale, text_color);
        canvas.set_clip(old);
    }

    pub fn draw(
        &self,
        canvas: &mut Canvas,
        font: &Font,
        theme: &Theme,
        state: ButtonState,
        focused: bool,
    ) {
        let effective = if self.enabled {
            state
        } else {
            ButtonState::Disabled
        };
        let fill = match effective {
            ButtonState::Normal => theme.color_button,
            ButtonState::Hover => theme.color_hover,
            ButtonState::Pressed => theme.color_pressed,
            ButtonState::Disabled => theme.color_disabled,
        };
        let text_color = if effective == ButtonState::Disabled {
            theme.color_text_muted
        } else {
            theme.color_button_text
        };
        canvas.fill_rounded_rect(
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            theme.radius_md,
            fill,
        );
        if focused {
            draw_focus_ring(canvas, self.rect, theme.radius_md, theme);
        } else {
            canvas.stroke_rounded_rect(
                self.rect.x,
                self.rect.y,
                self.rect.w,
                self.rect.h,
                theme.radius_md,
                theme.color_border,
            );
        }
        let scale = theme.font_scale_body;
        let text_w = text::text_width(font, self.label(), scale);
        let tx = self.rect.x + (self.rect.w - text_w) / 2;
        let ty = self.rect.y + (self.rect.h - text::line_height(scale)) / 2;
        let old = canvas.clip();
        canvas.set_clip(self.rect);
        text::draw_text(canvas, font, tx, ty, self.label(), scale, text_color);
        canvas.set_clip(old);
    }
}

#[derive(Clone, Copy)]
pub struct TextField {
    pub rect: Rect,
    pub text: TextBuffer,
    pub placeholder: &'static [u8],
    pub max_chars: usize,
}

impl TextField {
    pub const fn new(rect: Rect, placeholder: &'static [u8]) -> Self {
        Self {
            rect,
            text: TextBuffer::new(),
            placeholder,
            max_chars: MAX_FIELD_CHARS,
        }
    }

    /// Raise this field's character limit up to the TextBuffer capacity.
    pub const fn with_max_chars(mut self, max_chars: usize) -> Self {
        self.max_chars = if max_chars > MAX_TEXT { MAX_TEXT } else { max_chars };
        self
    }

    pub fn contains(&self, x: i64, y: i64) -> bool {
        self.rect.contains(x, y)
    }

    pub fn push_char(&mut self, byte: u8) -> bool {
        if self.text.len() >= self.max_chars || byte < 0x20 || byte >= 0x7F {
            return false;
        }
        self.text.push(byte)
    }

    pub fn backspace(&mut self) -> bool {
        self.text.pop()
    }

    pub fn draw(&self, canvas: &mut Canvas, font: &Font, theme: &Theme, focused: bool) {
        canvas.fill_rounded_rect(
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            theme.radius_sm,
            theme.color_field_bg,
        );
        if focused {
            draw_focus_ring(canvas, self.rect, theme.radius_sm, theme);
        } else {
            canvas.stroke_rounded_rect(
                self.rect.x,
                self.rect.y,
                self.rect.w,
                self.rect.h,
                theme.radius_sm,
                theme.color_border,
            );
        }
        let scale = theme.font_scale_body;
        let tx = self.rect.x + theme.space_sm;
        let ty = self.rect.y + (self.rect.h - text::line_height(scale)) / 2;
        let old = canvas.clip();
        canvas.set_clip(self.rect);
        if self.text.len() == 0 {
            text::draw_text(
                canvas,
                font,
                tx,
                ty,
                self.placeholder,
                scale,
                theme.color_text_muted,
            );
        } else {
            text::draw_text(
                canvas,
                font,
                tx,
                ty,
                self.text.as_bytes(),
                scale,
                theme.color_text,
            );
        }
        if focused {
            let cursor_x = tx + text::text_width(font, self.text.as_bytes(), scale);
            canvas.fill_rect(
                cursor_x,
                ty,
                scale::px(2),
                text::line_height(scale),
                theme.color_cursor,
            );
        }
        canvas.set_clip(old);
    }
}

#[derive(Clone, Copy)]
pub struct List {
    pub rect: Rect,
    items: [&'static [u8]; MAX_LIST_ITEMS],
    item_count: usize,
    pub selected: Option<usize>,
    pub scroll: usize,
    pub row_height: i64,
    pub padding: i64,
}

impl List {
    pub fn new(rect: Rect, items: &[&'static [u8]]) -> Self {
        let mut stored: [&'static [u8]; MAX_LIST_ITEMS] = [&[]; MAX_LIST_ITEMS];
        let mut count = 0usize;
        while count < items.len() && count < MAX_LIST_ITEMS {
            stored[count] = items[count];
            count += 1;
        }
        Self {
            rect,
            items: stored,
            item_count: count,
            selected: None,
            scroll: 0,
            row_height: scale::px(32),
            padding: scale::px(4),
        }
    }

    pub fn item_count(&self) -> usize {
        self.item_count
    }

    pub fn item(&self, index: usize) -> Option<&'static [u8]> {
        if index < self.item_count {
            Some(self.items[index])
        } else {
            None
        }
    }

    pub fn visible_rows(&self) -> usize {
        let row_height = self.row_height.max(1);
        let padding = self.padding.max(0);
        let inner_h = (self.rect.h - 2 * padding).max(row_height);
        ((inner_h / row_height).max(1)) as usize
    }

    pub fn max_scroll(&self) -> usize {
        self.item_count.saturating_sub(self.visible_rows())
    }

    pub fn set_scroll(&mut self, scroll: usize) -> bool {
        let clamped = scroll.min(self.max_scroll());
        if clamped == self.scroll {
            return false;
        }
        self.scroll = clamped;
        true
    }

    pub fn scroll_by(&mut self, delta: i64) -> bool {
        let next = (self.scroll as i64 + delta).clamp(0, self.max_scroll() as i64) as usize;
        if next == self.scroll {
            return false;
        }
        self.scroll = next;
        true
    }

    pub fn row_at(&self, x: i64, y: i64) -> Option<usize> {
        if !self.rect.contains(x, y) {
            return None;
        }
        let row_height = self.row_height.max(1);
        let padding = self.padding.max(0);
        let inner_y = y - self.rect.y - padding;
        if inner_y < 0 {
            return None;
        }
        let row = (inner_y / row_height) as usize;
        if row >= self.visible_rows() {
            return None;
        }
        let index = self.scroll + row;
        if index < self.item_count {
            Some(index)
        } else {
            None
        }
    }

    pub fn draw(
        &self,
        canvas: &mut Canvas,
        font: &Font,
        theme: &Theme,
        focused: bool,
        hovered_row: Option<usize>,
    ) {
        canvas.fill_rounded_rect(
            self.rect.x,
            self.rect.y,
            self.rect.w,
            self.rect.h,
            theme.radius_sm,
            theme.color_list_bg,
        );
        if focused {
            draw_focus_ring(canvas, self.rect, theme.radius_sm, theme);
        } else {
            canvas.stroke_rounded_rect(
                self.rect.x,
                self.rect.y,
                self.rect.w,
                self.rect.h,
                theme.radius_sm,
                theme.color_border,
            );
        }
        let old = canvas.clip();
        canvas.set_clip(self.rect);
        let scale = theme.font_scale_body;
        let row_height = self.row_height.max(1);
        let padding = self.padding.max(0);
        let row_x = self.rect.x + padding;
        let row_w = (self.rect.w - 2 * padding - scale::px(8)).max(1);
        let visible = self.visible_rows();
        let mut row = 0usize;
        while row < visible {
            let index = self.scroll + row;
            if index >= self.item_count {
                break;
            }
            let row_y = self.rect.y + padding + (row as i64) * row_height;
            let selected = self.selected == Some(index);
            if selected {
                canvas.fill_rect(row_x, row_y, row_w, row_height, theme.color_selection);
            } else if hovered_row == Some(index) {
                canvas.fill_rect(row_x, row_y, row_w, row_height, theme.color_hover);
            }
            let text_color = if selected {
                theme.color_selection_text
            } else {
                theme.color_text
            };
            let text_y = row_y + (row_height - text::line_height(scale)) / 2;
            text::draw_text(
                canvas,
                font,
                row_x + theme.space_sm,
                text_y,
                self.items[index],
                scale,
                text_color,
            );
            row += 1;
        }
        let max_scroll = self.max_scroll();
        if max_scroll > 0 {
            let track_x = self.rect.x + self.rect.w - scale::px(8);
            let track_y = self.rect.y + padding;
            let track_h = (self.rect.h - 2 * padding).max(1);
            canvas.fill_rect(track_x, track_y, scale::px(4), track_h, theme.color_border);
            let thumb_h = ((track_h as usize * visible) / self.item_count).max(scale::px(8) as usize) as i64;
            let thumb_h = thumb_h.min(track_h);
            let travel = (track_h - thumb_h).max(0);
            let thumb_y = track_y + (travel * self.scroll as i64) / (max_scroll as i64);
            canvas.fill_rect(track_x, thumb_y, scale::px(4), thumb_h, theme.color_accent);
        }
        canvas.set_clip(old);
    }
}

pub const MAX_CONTEXT_ITEMS: usize = 8;
pub const MENU_KEY_NONE: u8 = 0;
pub const MENU_KEY_CONSUMED: u8 = 1;
pub const MENU_KEY_ACTIVATE: u8 = 2;

/// Shared right-click context menu used by Files, Editor and Terminal.
/// It draws only with theme tokens, keeps its rectangle inside the bounds
/// passed to `open_at`, supports mouse hover and keyboard navigation, and
/// closes on Escape or when the app reports an outside click.
#[derive(Clone, Copy)]
pub struct ContextMenu {
    pub open: bool,
    pub rect: Rect,
    items: [&'static [u8]; MAX_CONTEXT_ITEMS],
    enabled: [bool; MAX_CONTEXT_ITEMS],
    count: usize,
    pub selected: usize,
    pub has_selection: bool,
    pub hover: Option<usize>,
    pub row_h: i64,
    pub label_pad: i64,
    opened_ns: u64,
}

impl ContextMenu {
    pub const fn new() -> Self {
        Self {
            open: false,
            rect: Rect::EMPTY,
            items: [&[]; MAX_CONTEXT_ITEMS],
            enabled: [true; MAX_CONTEXT_ITEMS],
            count: 0,
            selected: 0,
            has_selection: false,
            hover: None,
            row_h: 24,
            label_pad: 10,
            opened_ns: 0,
        }
    }

    /// True while the menu fade-in is still running.
    pub fn fade_active(&self, theme: &Theme, now_ns: u64) -> bool {
        self.open && motion::active(self.opened_ns, now_ns, theme.motion_ms(theme.motion_fast_ms))
    }

    /// Menu opacity in 0..=255 for the current fade progress.
    pub fn fade_alpha(&self, theme: &Theme, now_ns: u64) -> u8 {
        let duration = theme.motion_ms(theme.motion_fast_ms);
        if duration == 0 {
            return 255;
        }
        let eased = motion::progress(self.opened_ns, now_ns, duration, theme.motion_enter);
        ((eased * 255 + 500) / 1000).min(255) as u8
    }

    pub fn set_items(&mut self, items: &[(&'static [u8], bool)]) {
        let mut count = 0usize;
        while count < items.len() && count < MAX_CONTEXT_ITEMS {
            self.items[count] = items[count].0;
            self.enabled[count] = items[count].1;
            count += 1;
        }
        self.count = count;
    }

    /// Open the menu at (x, y), clamped so the whole menu stays inside
    /// `bounds` (the window client area, which is always on screen).
    pub fn open_at(
        &mut self,
        x: i64,
        y: i64,
        width: i64,
        row_h: i64,
        label_pad: i64,
        bounds: Rect,
    ) {
        if self.count == 0 {
            self.open = false;
            return;
        }
        let row_h = row_h.max(1);
        let w = width.min(bounds.w.max(1)).max(1);
        let h = ((self.count as i64) * row_h).min(bounds.h.max(1)).max(1);
        let mut mx = x;
        let mut my = y;
        if mx + w > bounds.x + bounds.w {
            mx = bounds.x + bounds.w - w;
        }
        if my + h > bounds.y + bounds.h {
            my = bounds.y + bounds.h - h;
        }
        if mx < bounds.x {
            mx = bounds.x;
        }
        if my < bounds.y {
            my = bounds.y;
        }
        self.rect = Rect::new(mx, my, w, h);
        self.row_h = row_h;
        self.label_pad = label_pad;
        self.selected = 0;
        self.has_selection = false;
        self.hover = None;
        self.open = true;
        self.opened_ns = crate::sys::clock_ns();
    }

    pub fn close(&mut self) {
        self.open = false;
        self.has_selection = false;
        self.hover = None;
    }

    pub fn is_enabled(&self, index: usize) -> bool {
        index < self.count && self.enabled[index]
    }

    pub fn row_at(&self, x: i64, y: i64) -> Option<usize> {
        if !self.open || !self.rect.contains(x, y) {
            return None;
        }
        let row = ((y - self.rect.y) / self.row_h.max(1)) as usize;
        if row < self.count && self.enabled[row] {
            Some(row)
        } else {
            None
        }
    }

    pub fn hover_at(&mut self, x: i64, y: i64) -> bool {
        let next = self.row_at(x, y);
        if next != self.hover {
            self.hover = next;
            true
        } else {
            false
        }
    }

    pub fn activation_index(&self) -> Option<usize> {
        if self.has_selection {
            if self.is_enabled(self.selected) {
                return Some(self.selected);
            }
            return None;
        }
        if let Some(index) = self.hover {
            if self.is_enabled(index) {
                return Some(index);
            }
        }
        let mut index = 0usize;
        while index < self.count {
            if self.enabled[index] {
                return Some(index);
            }
            index += 1;
        }
        None
    }

    fn first_enabled(&self) -> Option<usize> {
        let mut index = 0usize;
        while index < self.count {
            if self.enabled[index] {
                return Some(index);
            }
            index += 1;
        }
        None
    }

    fn last_enabled(&self) -> Option<usize> {
        let mut index = self.count;
        while index > 0 {
            index -= 1;
            if self.enabled[index] {
                return Some(index);
            }
        }
        None
    }

    fn step(&mut self, delta: i64) {
        if !self.has_selection {
            let index = if delta < 0 {
                self.last_enabled()
            } else {
                self.first_enabled()
            };
            if let Some(index) = index {
                self.selected = index;
                self.has_selection = true;
            }
            return;
        }
        let mut index = self.selected as i64;
        loop {
            index += delta;
            if index < 0 || index >= self.count as i64 {
                return;
            }
            if self.enabled[index as usize] {
                self.selected = index as usize;
                return;
            }
        }
    }

    fn select_edge(&mut self, end: bool) {
        let index = if end {
            self.last_enabled()
        } else {
            self.first_enabled()
        };
        if let Some(index) = index {
            self.selected = index;
            self.has_selection = true;
        }
    }

    /// Keyboard navigation: Escape closes, Up/Down/Home/End move the
    /// highlight over enabled items, Enter/Space activates the highlight.
    pub fn handle_key(&mut self, code: u32) -> u8 {
        if !self.open {
            return MENU_KEY_NONE;
        }
        match code {
            0x01 => {
                self.close();
                MENU_KEY_CONSUMED
            }
            0x148 => {
                self.step(-1);
                MENU_KEY_CONSUMED
            }
            0x150 => {
                self.step(1);
                MENU_KEY_CONSUMED
            }
            0x147 => {
                self.select_edge(false);
                MENU_KEY_CONSUMED
            }
            0x14F => {
                self.select_edge(true);
                MENU_KEY_CONSUMED
            }
            0x1C | 0x39 => {
                if self.activation_index().is_some() {
                    MENU_KEY_ACTIVATE
                } else {
                    MENU_KEY_CONSUMED
                }
            }
            _ => MENU_KEY_NONE,
        }
    }

    pub fn draw(&self, canvas: &mut Canvas, font: &Font, theme: &Theme) {
        if !self.open {
            return;
        }
        let r = self.rect;
        // M4V-2 menu fade: the whole menu draws through Canvas opacity so
        // every layer blends over the app content already in the buffer.
        let old_opacity = canvas.opacity();
        let alpha = self.fade_alpha(theme, crate::sys::clock_ns());
        canvas.set_opacity(((old_opacity as u32 * alpha as u32 + 127) / 255) as u8);
        // Layered context menu: 9-slice elevation-2 shadow, rounded AA fill
        // with acrylic noise and a 1 px alpha edge stroke (opaque white in
        // high contrast, no shadow or noise).
        surface::draw_context_menu(canvas, theme, r);
        let scale = theme.font_scale_body;
        let old = canvas.clip();
        canvas.set_clip(r);
        let mut index = 0usize;
        while index < self.count {
            let row_y = r.y + index as i64 * self.row_h;
            let highlighted = (self.has_selection && self.selected == index)
                || self.hover == Some(index);
            if highlighted && self.enabled[index] {
                let inset = 2;
                canvas.fill_rounded_rect(
                    r.x + inset,
                    row_y + 1,
                    (r.w - 2 * inset).max(1),
                    (self.row_h - 2).max(1),
                    (theme.radius_sm - 1).max(0),
                    theme.menu_selection(),
                );
            }
            let color = if !self.enabled[index] {
                theme.color_text_muted
            } else if highlighted {
                theme.menu_selection_text()
            } else {
                theme.color_text
            };
            let ty = row_y + (self.row_h - text::line_height(scale)).max(0) / 2;
            text::draw_text(
                canvas,
                font,
                r.x + self.label_pad,
                ty,
                self.items[index],
                scale,
                color,
            );
            index += 1;
        }
        canvas.set_clip(old);
        canvas.set_opacity(old_opacity);
    }
}

pub struct TitleBar;

impl TitleBar {
    /// Draw a title bar with the title left-aligned after the app icon slot,
    /// matching the window chrome in `docs/specs/window-chrome.md`.
    pub fn draw(
        canvas: &mut Canvas,
        font: &Font,
        theme: &Theme,
        rect: Rect,
        title: &[u8],
    ) {
        canvas.fill_rect(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            theme.color_title_bg,
        );
        if title.is_empty() {
            return;
        }
        let scale = theme.font_scale_body;
        let tx = rect.x + scale::px(32);
        let ty = rect.y + (rect.h - text::line_height(scale)) / 2;
        let old = canvas.clip();
        canvas.set_clip(rect);
        text::draw_text(
            canvas,
            font,
            tx,
            ty,
            title,
            scale,
            theme.color_title_text,
        );
        canvas.set_clip(old);
    }
}
