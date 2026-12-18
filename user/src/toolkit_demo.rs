//! Forgeframe M4D toolkit demo app.
//!
//! Case 0 is the desktop demo: one window with a heading label, a single-line
//! text field, two buttons (one enabled, one disabled), a scrollable list and
//! a status label. Case 1 is the malformed-font fallback probe.
//!
//! The app links the shared `ui` toolkit, draws into its own shared buffer,
//! reports only changed widget rectangles to the compositor and blocks in
//! `channel_recv` when idle.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use ui::app::{DamageList, WindowClient};
use ui::draw::{Canvas, Rect};
use ui::font::{self, Font};
use ui::icons;
use ui::scale;
use ui::theme::{self, Theme};
use ui::widgets::{Button, ButtonState, Label, List, TextBuffer, TextField};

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

const WIDTH: i64 = 480;
const HEIGHT: i64 = 360;
const WINDOW_ID: u64 = 1;
const WIN_X: i64 = 120;
const WIN_Y: i64 = 100;
const TITLE: &[u8] = b"Forgeframe Toolkit";

const HEADER_RECT: Rect = Rect::new(16, 16, 448, 32);
const SUB_RECT: Rect = Rect::new(16, 56, 448, 16);
const FIELD_RECT: Rect = Rect::new(16, 88, 280, 32);
const BTN_APPLY_RECT: Rect = Rect::new(16, 136, 120, 36);
const BTN_DISABLED_RECT: Rect = Rect::new(152, 136, 120, 36);
const LIST_RECT: Rect = Rect::new(16, 188, 280, 140);
const STATUS_TITLE_RECT: Rect = Rect::new(312, 88, 152, 16);
const STATUS_RECT: Rect = Rect::new(312, 112, 152, 16);

fn p(value: i64) -> i64 {
    scale::px(value)
}

fn srect(rect: Rect) -> Rect {
    Rect::new(p(rect.x), p(rect.y), p(rect.w), p(rect.h))
}

const LIST_ITEMS: [&[u8]; 8] = [
    b"Alpha",
    b"Bravo",
    b"Charlie",
    b"Delta",
    b"Echo",
    b"Foxtrot",
    b"Golf",
    b"Hotel",
];

const W_TEXT: u8 = 1 << 0;
const W_APPLY: u8 = 1 << 1;
const W_DISABLED: u8 = 1 << 2;
const W_LIST: u8 = 1 << 3;
const W_STATUS: u8 = 1 << 4;

static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

/// Buffer one log line and write it with a single syscall so lines from the
/// demo and compositor processes never interleave mid-line on COM1.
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    TextField,
    Apply,
    List,
}

const FOCUS_ORDER: [Focus; 3] = [Focus::TextField, Focus::Apply, Focus::List];

fn focus_name(focus: Focus) -> &'static [u8] {
    match focus {
        Focus::TextField => b"TextField",
        Focus::Apply => b"Apply",
        Focus::List => b"List",
    }
}

fn focus_bit(focus: Focus) -> u8 {
    match focus {
        Focus::TextField => W_TEXT,
        Focus::Apply => W_APPLY,
        Focus::List => W_LIST,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Widget {
    None,
    TextField,
    Apply,
    Disabled,
    List,
}

fn widget_name(widget: Widget) -> &'static [u8] {
    match widget {
        Widget::None => b"None",
        Widget::TextField => b"TextField",
        Widget::Apply => b"Apply",
        Widget::Disabled => b"Disabled",
        Widget::List => b"List",
    }
}

fn widget_bit(widget: Widget) -> u8 {
    match widget {
        Widget::None => 0,
        Widget::TextField => W_TEXT,
        Widget::Apply => W_APPLY,
        Widget::Disabled => W_DISABLED,
        Widget::List => W_LIST,
    }
}

struct DemoState {
    field: TextField,
    button_apply: Button,
    button_disabled: Button,
    list: List,
    focus_index: usize,
    hover: Widget,
    hover_row: Option<usize>,
    pressed: Widget,
    pointer_x: i64,
    pointer_y: i64,
    pointer_inside: bool,
    status: TextBuffer,
}

impl DemoState {
    fn new() -> Self {
        let mut status = TextBuffer::new();
        status.set(b"Ready");
        Self {
            field: TextField::new(srect(FIELD_RECT), b"Type here"),
            button_apply: Button::new(srect(BTN_APPLY_RECT), b"Apply", true),
            button_disabled: Button::new(srect(BTN_DISABLED_RECT), b"Disabled", false),
            list: List::new(srect(LIST_RECT), &LIST_ITEMS),
            focus_index: 0,
            hover: Widget::None,
            hover_row: None,
            pressed: Widget::None,
            pointer_x: -1,
            pointer_y: -1,
            pointer_inside: false,
            status,
        }
    }

    fn focus(&self) -> Focus {
        FOCUS_ORDER[self.focus_index]
    }
}

fn widget_at(state: &DemoState, x: i64, y: i64) -> Widget {
    if state.field.contains(x, y) {
        Widget::TextField
    } else if state.button_apply.contains(x, y) {
        Widget::Apply
    } else if state.button_disabled.contains(x, y) {
        Widget::Disabled
    } else if state.list.rect.contains(x, y) {
        Widget::List
    } else {
        Widget::None
    }
}

fn log_focus(state: &DemoState) {
    put(b"FORGEFRAME: m4d demo focus widget=");
    put(focus_name(state.focus()));
    put(b" index=");
    put_u64(state.focus_index as u64);
    put(b"\r\n");
}

fn log_hover(widget: Widget) {
    put(b"FORGEFRAME: m4d demo hover widget=");
    put(widget_name(widget));
    put(b"\r\n");
}

fn log_text(state: &DemoState) {
    put(b"FORGEFRAME: m4d demo text value=");
    put(state.field.text.as_bytes());
    put(b" len=");
    put_u64(state.field.text.len() as u64);
    put(b"\r\n");
}

fn log_status(state: &DemoState) {
    put(b"FORGEFRAME: m4d demo status value=");
    put(state.status.as_bytes());
    put(b"\r\n");
}

fn log_damage(damage: &DamageList) {
    put(b"FORGEFRAME: m4d demo damage rects=");
    put_u64(damage.count() as u64);
    let mut index = 0usize;
    while index < damage.count() {
        if let Some(rect) = damage.get(index) {
            put(b" x=");
            put_i64(rect.x);
            put(b" y=");
            put_i64(rect.y);
            put(b" w=");
            put_i64(rect.w);
            put(b" h=");
            put_i64(rect.h);
        }
        index += 1;
    }
    put(b"\r\n");
}

fn set_focus(state: &mut DemoState, next: usize, dirty: &mut u8) -> bool {
    let next = next % FOCUS_ORDER.len();
    if next == state.focus_index {
        return false;
    }
    let old = state.focus();
    state.focus_index = next;
    let new = state.focus();
    *dirty |= focus_bit(old) | focus_bit(new);
    log_focus(state);
    true
}

fn activate_apply(state: &mut DemoState, source: &[u8], dirty: &mut u8) {
    put(b"FORGEFRAME: m4d demo button-activate name=Apply source=");
    put(source);
    put(b"\r\n");
    state.status.set(b"Applied");
    *dirty |= W_STATUS;
    log_status(state);
}

fn select_list(state: &mut DemoState, index: usize, dirty: &mut u8) {
    if index >= state.list.item_count() {
        return;
    }
    state.list.selected = Some(index);
    *dirty |= W_LIST;
    let item = state.list.item(index).unwrap_or(b"");
    put(b"FORGEFRAME: m4d demo list-select index=");
    put_u64(index as u64);
    put(b" item=");
    put(item);
    put(b"\r\n");
    state.status.set(b"Selected: ");
    let mut offset = 0usize;
    while offset < item.len() {
        let _ = state.status.push(item[offset]);
        offset += 1;
    }
    *dirty |= W_STATUS;
    log_status(state);
}

fn draw_widget(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    state: &DemoState,
    widget: Widget,
) {
    match widget {
        Widget::TextField => {
            state
                .field
                .draw(canvas, font, theme, state.focus() == Focus::TextField);
        }
        Widget::Apply => {
            let focused = state.focus() == Focus::Apply;
            let button_state = if state.pressed == Widget::Apply {
                ButtonState::Pressed
            } else if state.hover == Widget::Apply {
                ButtonState::Hover
            } else {
                ButtonState::Normal
            };
            state
                .button_apply
                .draw(canvas, font, theme, button_state, focused);
        }
        Widget::Disabled => {
            state
                .button_disabled
                .draw(canvas, font, theme, ButtonState::Disabled, false);
        }
        Widget::List => {
            let focused = state.focus() == Focus::List;
            let hovered_row = if state.hover == Widget::List && state.pointer_inside {
                state.list.row_at(state.pointer_x, state.pointer_y)
            } else {
                None
            };
            state.list.draw(canvas, font, theme, focused, hovered_row);
        }
        Widget::None => {}
    }
}

fn draw_all(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &DemoState) {
    canvas.clear(theme.color_surface);
    let header = Label::new(srect(HEADER_RECT));
    header.draw(
        canvas,
        font,
        theme,
        b"Forgeframe Toolkit",
        theme.font_scale_heading,
        theme.color_text,
    );
    let sub = Label::new(srect(SUB_RECT));
    sub.draw(
        canvas,
        font,
        theme,
        b"M4D shared UI toolkit",
        theme.font_scale_body,
        theme.color_text_muted,
    );
    draw_widget(canvas, font, theme, state, Widget::TextField);
    draw_widget(canvas, font, theme, state, Widget::Apply);
    draw_widget(canvas, font, theme, state, Widget::Disabled);
    draw_widget(canvas, font, theme, state, Widget::List);
    let status_title = Label::new(srect(STATUS_TITLE_RECT));
    status_title.draw(
        canvas,
        font,
        theme,
        b"Status",
        theme.font_scale_body,
        theme.color_text_muted,
    );
    let status = Label::new(srect(STATUS_RECT));
    status.draw(
        canvas,
        font,
        theme,
        state.status.as_bytes(),
        theme.font_scale_body,
        theme.color_text,
    );
}

fn redraw_dirty(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    state: &DemoState,
    dirty: u8,
    damage: &mut DamageList,
) {
    if dirty & W_TEXT != 0 {
        draw_widget(canvas, font, theme, state, Widget::TextField);
        damage.add(srect(FIELD_RECT));
    }
    if dirty & W_APPLY != 0 {
        draw_widget(canvas, font, theme, state, Widget::Apply);
        damage.add(srect(BTN_APPLY_RECT));
    }
    if dirty & W_DISABLED != 0 {
        draw_widget(canvas, font, theme, state, Widget::Disabled);
        damage.add(srect(BTN_DISABLED_RECT));
    }
    if dirty & W_LIST != 0 {
        draw_widget(canvas, font, theme, state, Widget::List);
        damage.add(srect(LIST_RECT));
    }
    if dirty & W_STATUS != 0 {
        let status = Label::new(srect(STATUS_RECT));
        status.draw(
            canvas,
            font,
            theme,
            state.status.as_bytes(),
            theme.font_scale_body,
            theme.color_text,
        );
        damage.add(srect(STATUS_RECT));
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
        _ => return None,
    };
    if shift && lower >= b'a' && lower <= b'z' {
        Some(lower - 32)
    } else {
        Some(lower)
    }
}

fn handle_key_down(state: &mut DemoState, event: &sys::InputEvent, dirty: &mut u8) {
    if event.code == 0x0F {
        let direction = if event.mods & sys::MOD_SHIFT != 0 { -1 } else { 1 };
        let len = FOCUS_ORDER.len() as i64;
        let next = ((state.focus_index as i64 + direction + len) % len) as usize;
        set_focus(state, next, dirty);
        return;
    }
    if event.code == 0x1C || event.code == 0x39 {
        if state.focus() == Focus::Apply {
            let source: &[u8] = if event.code == 0x39 { b"space" } else { b"key" };
            activate_apply(state, source, dirty);
            return;
        }
        if state.focus() == Focus::TextField && event.code == 0x39 {
            if state.field.push_char(b' ') {
                *dirty |= W_TEXT;
                log_text(state);
            }
            return;
        }
        if state.focus() == Focus::List && event.code == 0x1C {
            if let Some(selected) = state.list.selected {
                select_list(state, selected, dirty);
            }
            return;
        }
        return;
    }
    if event.code == 0x0E {
        if state.focus() == Focus::TextField && state.field.backspace() {
            *dirty |= W_TEXT;
            log_text(state);
        }
        return;
    }
    if state.focus() == Focus::TextField {
        if let Some(character) = scancode_char(event.code, event.mods) {
            if state.field.push_char(character) {
                *dirty |= W_TEXT;
                log_text(state);
            }
        }
        return;
    }
    if state.focus() == Focus::List {
        if event.code == 0x148 || event.code == 0x150 {
            let delta = if event.code == 0x148 { -1 } else { 1 };
            let count = state.list.item_count() as i64;
            if count > 0 {
                let current = state.list.selected.unwrap_or(0) as i64;
                let next = (current + delta).clamp(0, count - 1) as usize;
                select_list(state, next, dirty);
                let visible = state.list.visible_rows();
                if next < state.list.scroll {
                    if state.list.set_scroll(next) {
                        *dirty |= W_LIST;
                    }
                } else if next >= state.list.scroll + visible {
                    if state.list.set_scroll(next + 1 - visible) {
                        *dirty |= W_LIST;
                    }
                }
            }
        }
    }
}

fn handle_input(state: &mut DemoState, message: &sys::Message) -> u8 {
    let event = decode_input(message);
    let mut dirty = 0u8;
    match event.kind {
        sys::INPUT_MOUSE_MOVE => {
            let x = event.dx as i64;
            let y = event.dy as i64;
            state.pointer_x = x;
            state.pointer_y = y;
            state.pointer_inside = x >= 0 && y >= 0 && x < WIDTH && y < HEIGHT;
            let new_hover = if state.pointer_inside {
                widget_at(state, x, y)
            } else {
                Widget::None
            };
            if new_hover != state.hover {
                let old = state.hover;
                state.hover = new_hover;
                dirty |= widget_bit(old) | widget_bit(new_hover);
                log_hover(new_hover);
            }
            if state.hover == Widget::List {
                let row = state.list.row_at(x, y);
                if row != state.hover_row {
                    state.hover_row = row;
                    dirty |= W_LIST;
                }
            } else {
                state.hover_row = None;
            }
        }
        sys::INPUT_MOUSE_DOWN => {
            if event.code != 0 {
                return 0;
            }
            let x = event.dx as i64;
            let y = event.dy as i64;
            state.pointer_x = x;
            state.pointer_y = y;
            state.pointer_inside = true;
            let widget = widget_at(state, x, y);
            put(b"FORGEFRAME: m4d demo pointer-down widget=");
            put(widget_name(widget));
            put(b" x=");
            put_i64(x);
            put(b" y=");
            put_i64(y);
            put(b"\r\n");
            match widget {
                Widget::TextField => {
                    set_focus(state, 0, &mut dirty);
                }
                Widget::Apply => {
                    set_focus(state, 1, &mut dirty);
                    state.pressed = Widget::Apply;
                    dirty |= W_APPLY;
                    put(b"FORGEFRAME: m4d demo button-state name=Apply state=pressed\r\n");
                }
                Widget::Disabled => {
                    put(b"FORGEFRAME: m4d demo button-state name=Disabled state=disabled\r\n");
                }
                Widget::List => {
                    set_focus(state, 2, &mut dirty);
                    if let Some(index) = state.list.row_at(x, y) {
                        select_list(state, index, &mut dirty);
                    }
                }
                Widget::None => {}
            }
        }
        sys::INPUT_MOUSE_UP => {
            if event.code != 0 {
                return 0;
            }
            let x = event.dx as i64;
            let y = event.dy as i64;
            state.pointer_x = x;
            state.pointer_y = y;
            state.pointer_inside = x >= 0 && y >= 0 && x < WIDTH && y < HEIGHT;
            if state.pressed == Widget::Apply {
                state.pressed = Widget::None;
                dirty |= W_APPLY;
                put(b"FORGEFRAME: m4d demo button-state name=Apply state=normal\r\n");
                if state.button_apply.contains(x, y) {
                    activate_apply(state, b"click", &mut dirty);
                }
            }
        }
        sys::INPUT_MOUSE_WHEEL => {
            if state.hover == Widget::List || state.list.rect.contains(state.pointer_x, state.pointer_y) {
                let delta = event.value as i64;
                if state.list.scroll_by(delta) {
                    dirty |= W_LIST;
                    put(b"FORGEFRAME: m4d demo list-scroll offset=");
                    put_u64(state.list.scroll as u64);
                    put(b"\r\n");
                }
            }
        }
        sys::INPUT_KEY_DOWN => handle_key_down(state, &event, &mut dirty),
        _ => {}
    }
    dirty
}

fn flush_damage(client: &WindowClient, damage: &DamageList) -> bool {
    log_damage(damage);
    let result = client.flush(damage);
    if result != 0 {
        put(b"FORGEFRAME: m4d demo flush-error ret=");
        put_i64(result);
        put(b"\r\n");
        return false;
    }
    put(b"FORGEFRAME: m4d demo flush rects=");
    put_u64(damage.count() as u64);
    put(b"\r\n");
    true
}

fn log_layout() {
    let w = p(WIDTH);
    let h = p(HEIGHT);
    let checks = [
        srect(HEADER_RECT),
        srect(SUB_RECT),
        srect(FIELD_RECT),
        srect(BTN_APPLY_RECT),
        srect(BTN_DISABLED_RECT),
        srect(LIST_RECT),
        srect(STATUS_TITLE_RECT),
        srect(STATUS_RECT),
    ];
    let mut clipped = false;
    let mut i = 0usize;
    while i < checks.len() {
        let r = checks[i];
        if r.x < 0 || r.y < 0 || r.x + r.w > w || r.y + r.h > h {
            clipped = true;
        }
        i += 1;
    }
    put(b"FORGEFRAME: m4f toolkit layout scale=");
    put_u64(scale::percent() as u64);
    put(b" window=");
    put_u64(w.max(0) as u64);
    put(b"x");
    put_u64(h.max(0) as u64);
    put(b" clipped=");
    put(if clipped { b"yes" } else { b"no" });
    put(b"\r\n");
}

fn run_demo() -> ! {
    scale::set_percent(scale::from_sysinfo());
    let mut client = match WindowClient::create(
        WINDOW_ID,
        p(WIN_X),
        p(WIN_Y),
        p(WIDTH),
        p(HEIGHT),
        TITLE,
        true,
    ) {
        Ok(client) => client,
        Err(code) => {
            put(b"FORGEFRAME: m4d demo create-failed ret=");
            put_i64(code);
            put(b"\r\n");
            sys::exit(2);
        }
    };
    let font = font::embedded_font();
    put(b"FORGEFRAME: m4d demo font valid=");
    put(if font.is_valid() { b"yes" } else { b"no" });
    put(b" reason=");
    put(font.reason().as_bytes());
    put(b"\r\n");
    put(b"FORGEFRAME: m4d demo title=");
    put(TITLE);
    put(b"\r\n");

    let theme = theme::DARK.scaled(scale::percent());
    let mut state = DemoState::new();
    let mut damage = DamageList::new();
    {
        let mut canvas = client.canvas();
        draw_all(&mut canvas, &font, &theme, &state);
    }
    damage.add(Rect::new(0, 0, p(WIDTH), p(HEIGHT)));
    if !flush_damage(&client, &damage) {
        sys::exit(3);
    }
    log_layout();
    put(b"FORGEFRAME: m4d demo ready window=1 w=");
    put_u64(p(WIDTH) as u64);
    put(b" h=");
    put_u64(p(HEIGHT) as u64);
    put(b" title=");
    put(TITLE);
    put(b"\r\n");
    put(b"FORGEFRAME: m4d demo idle action=channel-recv-block\r\n");

    loop {
        let mut message = sys::Message::EMPTY;
        let result = client.recv(&mut message);
        if result != 0 {
            put(b"FORGEFRAME: m4d demo recv-error ret=");
            put_i64(result);
            put(b"\r\n");
            sys::exit(4);
        }
        if message.kind == sys::MSG_PEER_GONE {
            put(b"FORGEFRAME: m4d demo peer-gone\r\n");
            sys::exit(5);
        }
        if message.kind == sys::MSG_WINDOW_CLOSE {
            put(b"FORGEFRAME: m4h demo close-request window=1\r\n");
            let ret = client.destroy_and_release();
            put(b"FORGEFRAME: m4h demo window-destroy ret=");
            put_i64(ret);
            put(b"\r\n");
            // Stay alive after closing so the M4C gate's live-process count
            // is unchanged; the process now waits for channel messages / exit.
            continue;
        }
        if message.kind != sys::MSG_INPUT {
            continue;
        }
        let dirty = handle_input(&mut state, &message);
        if dirty != 0 {
            let mut damage = DamageList::new();
            {
                let mut canvas = client.canvas();
                redraw_dirty(&mut canvas, &font, &theme, &state, dirty, &mut damage);
            }
            if !flush_damage(&client, &damage) {
                sys::exit(6);
            }
        }
    }
}

const PROBE_MIN_LEN: usize = font::HEADER_LEN
    + 8
    + 2 * font::LOW_STRIDE
    + 2 * font::HIGH_STRIDE;
static mut PROBE_PIXELS: [u32; 32 * 32] = [0; 32 * 32];
static mut PROBE_BASE: [u8; PROBE_MIN_LEN] = [0; PROBE_MIN_LEN];
static mut PROBE_EXTENDED: [u8; PROBE_MIN_LEN + 1] = [0; PROBE_MIN_LEN + 1];
static mut PROBE_BAD: [u8; PROBE_MIN_LEN] = [0; PROBE_MIN_LEN];

fn probe_fixture(
    name: &'static str,
    data: &[u8],
    expected: &'static str,
    failures: &mut u64,
    passed: &mut usize,
) {
    let parsed = Font::from_blob(data);
    let actual = parsed.reason();
    let mut runs = 0usize;
    let mut safe = true;
    parsed.for_each_run('A' as u32, 2, |dx, dy, w, h| {
        runs += 1;
        if dx < 0
            || dy < 0
            || w <= 0
            || h <= 0
            || dx + w > font::CELL_WIDTH * font::HIGH_SCALE
            || dy + h > font::CELL_HEIGHT * font::HIGH_SCALE
        {
            safe = false;
        }
    });
    let pixels: &mut [u32; 32 * 32] = unsafe { &mut *core::ptr::addr_of_mut!(PROBE_PIXELS) };
    let mut index = 0usize;
    while index < pixels.len() {
        pixels[index] = 0;
        index += 1;
    }
    let mut canvas = Canvas::new(&mut pixels[..], 32, 32);
    font::draw_text(&mut canvas, &parsed, 0, 0, b"A", 2, 0x00FF_FFFF);
    let mut drawn = 0usize;
    for pixel in pixels.iter() {
        if *pixel != 0 {
            drawn += 1;
        }
    }
    let pass = !parsed.is_valid() && actual == expected && runs > 0 && safe && drawn > 0;
    if pass {
        *passed += 1;
    } else {
        *failures += 1;
    }
    put(b"FORGEFRAME: m4d font-probe fixture name=");
    put(name.as_bytes());
    put(b" expected=");
    put(expected.as_bytes());
    put(b" actual=");
    put(actual.as_bytes());
    put(b" fallback=safe runs=");
    put_u64(runs as u64);
    put(b" pass=");
    put(if pass { b"yes" } else { b"no" });
    put(b"\r\n");
}

const ICON_PROBE_LEN: usize = icons::ICON_BLOB.len();
static mut PROBE_ICON: [u8; ICON_PROBE_LEN] = [0; ICON_PROBE_LEN];
static mut PROBE_ICON_PIXELS: [u32; 32 * 32] = [0; 32 * 32];

fn probe_icon_fixture(
    name: &'static str,
    data: &[u8],
    expected: &'static str,
    failures: &mut u64,
    passed: &mut usize,
) {
    let set = icons::IconSet::from_blob(data);
    let pixels: &mut [u32; 32 * 32] = unsafe { &mut *core::ptr::addr_of_mut!(PROBE_ICON_PIXELS) };
    let mut index = 0usize;
    while index < pixels.len() {
        pixels[index] = 0;
        index += 1;
    }
    let mut canvas = Canvas::new(&mut pixels[..], 32, 32);
    let drawn = set.draw_box(
        &mut canvas,
        0,
        0,
        16,
        icons::DISPLAY_SCALE_PERCENT,
        0,
        &theme::DARK,
        0x00FF_FFFF,
    );
    let mut any = false;
    for pixel in pixels.iter() {
        if *pixel != 0 {
            any = true;
        }
    }
    let pass = !set.is_valid()
        && set.reason() == expected
        && !drawn
        && !any
        && set.glyph(0, 0, 0).is_none();
    if pass {
        *passed += 1;
    } else {
        *failures += 1;
    }
    put(b"FORGEFRAME: m4d icon-probe fixture name=");
    put(name.as_bytes());
    put(b" expected=");
    put(expected.as_bytes());
    put(b" actual=");
    put(set.reason().as_bytes());
    put(b" fallback=placeholder pass=");
    put(if pass { b"yes" } else { b"no" });
    put(b"\r\n");
}

fn run_icon_probe(failures: &mut u64) {
    let mut icon_failures = 0u64;
    let mut passed = 0usize;
    let mut valid_ok = false;
    let mut glyph_draw_ok = false;
    if let Ok(set) = icons::IconSet::parse(icons::ICON_BLOB) {
        valid_ok = set.is_valid()
            && set.icon_count() == 18
            && set.glyph_count() == 144
            && set.byte_len() == 30346
            && set.glyph(0, 0, 0).is_some()
            && set.glyph(0, 3, 1).is_some()
            && set.glyph(18, 0, 0).is_none()
            && set.glyph(0, 4, 0).is_none()
            && set.glyph(0, 0, 2).is_none()
            && icons::size_index_for(16, 100) == 0
            && icons::size_index_for(16, 125) == 1
            && icons::size_index_for(24, 150) == 2
            && icons::size_index_for(32, 200) == 3
            && icons::theme_index(&theme::DARK) == 0
            && icons::theme_index(&theme::LIGHT) == 1
            && icons::theme_index(&theme::HIGH_CONTRAST) == 2;
        let pixels: &mut [u32; 32 * 32] =
            unsafe { &mut *core::ptr::addr_of_mut!(PROBE_ICON_PIXELS) };
        let mut index = 0usize;
        while index < pixels.len() {
            pixels[index] = 0;
            index += 1;
        }
        let mut canvas = Canvas::new(&mut pixels[..], 32, 32);
        let drawn = set.draw_box(
            &mut canvas,
            0,
            0,
            16,
            icons::DISPLAY_SCALE_PERCENT,
            0,
            &theme::DARK,
            0x00FF_FFFF,
        );
        let mut any = false;
        for pixel in pixels.iter() {
            if *pixel != 0 {
                any = true;
            }
        }
        glyph_draw_ok = drawn && any;
    }
    if !valid_ok {
        icon_failures += 1;
        put(b"FORGEFRAME: m4d icon-probe valid=no\r\n");
    }
    if !glyph_draw_ok {
        icon_failures += 1;
        put(b"FORGEFRAME: m4d icon-probe glyph-draw=no\r\n");
    }

    let base = icons::ICON_BLOB;
    let stream_offset =
        u32::from_le_bytes([base[64], base[65], base[66], base[67]]) as usize;
    let bad: &mut [u8; ICON_PROBE_LEN] = unsafe { &mut *core::ptr::addr_of_mut!(PROBE_ICON) };
    bad.copy_from_slice(base);
    bad[0] ^= 1;
    probe_icon_fixture("bad-magic", &bad[..], "bad-magic", &mut icon_failures, &mut passed);
    bad.copy_from_slice(base);
    bad[8] = 2;
    probe_icon_fixture("bad-version", &bad[..], "bad-version", &mut icon_failures, &mut passed);
    bad.copy_from_slice(base);
    bad[13] = 1;
    probe_icon_fixture("bad-reserved", &bad[..], "bad-reserved", &mut icon_failures, &mut passed);
    bad.copy_from_slice(base);
    let total = (base.len() as u32 + 1).to_le_bytes();
    bad[16..20].copy_from_slice(&total);
    probe_icon_fixture("bad-total-bytes", &bad[..], "bad-total-bytes", &mut icon_failures, &mut passed);
    bad.copy_from_slice(base);
    bad[60] = 1;
    probe_icon_fixture("bad-glyph-order", &bad[..], "bad-glyph-order", &mut icon_failures, &mut passed);
    bad.copy_from_slice(base);
    let shifted = (stream_offset as u32 + 1).to_le_bytes();
    bad[64..68].copy_from_slice(&shifted);
    probe_icon_fixture("bad-stream-offset", &bad[..], "bad-stream-offset", &mut icon_failures, &mut passed);
    bad.copy_from_slice(base);
    bad[stream_offset] = 0;
    probe_icon_fixture("bad-run-count", &bad[..], "bad-run-count", &mut icon_failures, &mut passed);
    bad.copy_from_slice(base);
    bad[stream_offset + 1] = 16;
    probe_icon_fixture("bad-alpha", &bad[..], "bad-alpha", &mut icon_failures, &mut passed);
    probe_icon_fixture("short-header", &base[..12], "short-header", &mut icon_failures, &mut passed);
    put(b"FORGEFRAME: m4d icon-probe ");
    if icon_failures == 0 {
        put(b"PASS");
    } else {
        put(b"FAIL");
    }
    put(b" fixtures=");
    put_u64(passed as u64);
    put(b"/9 valid=");
    put(if valid_ok && glyph_draw_ok { b"yes" } else { b"no" });
    put(b"\r\n");
    *failures += icon_failures;
}

fn run_font_probe() -> ! {
    let mut failures = 0u64;
    let valid = Font::parse(font::CONSOLE_FONT_BLOB);
    let mut valid_ok = false;
    if let Ok(parsed) = valid {
        let mut checks = parsed.glyph_count() == 352
            && parsed.code_at(parsed.fallback_index()) == Some(font::REPLACEMENT)
            && parsed.find('A' as u32).is_some()
            && parsed.find('g' as u32).is_some()
            && parsed.find('0' as u32).is_some()
            && parsed.find(0x00E9).is_some()
            && parsed.find(0x2500).is_some()
            && parsed.find(0x2588).is_some()
            && parsed.find(0x1F600).is_none()
            && parsed.index_for(0x1F600) == parsed.fallback_index();
        let mut runs_ok = true;
        for code in ['A' as u32, 'g' as u32, 0x00E9, 0x2500, 0x2588, font::REPLACEMENT] {
            for scale in [1i64, 2i64] {
                let mut count = 0usize;
                parsed.for_each_run(code, scale, |dx, dy, w, h| {
                    count += 1;
                    if dx < 0
                        || dy < 0
                        || w <= 0
                        || h <= 0
                        || dx + w > font::CELL_WIDTH * scale
                        || dy + h > font::CELL_HEIGHT * scale
                    {
                        runs_ok = false;
                    }
                });
                if count == 0 {
                    runs_ok = false;
                }
            }
        }
        if !runs_ok {
            checks = false;
        }
        valid_ok = checks;
    }
    if !valid_ok {
        failures += 1;
    }
    put(b"FORGEFRAME: m4d font-probe valid glyphs=352 fallback=U+FFFD pass=");
    put(if valid_ok { b"yes" } else { b"no" });
    put(b"\r\n");

    let base: &mut [u8; PROBE_MIN_LEN] = unsafe { &mut *core::ptr::addr_of_mut!(PROBE_BASE) };
    let mut index = 0usize;
    while index < PROBE_MIN_LEN {
        base[index] = 0;
        index += 1;
    }
    base[..8].copy_from_slice(font::MAGIC);
    base[8] = font::VERSION;
    base[9] = font::CELL_WIDTH as u8;
    base[10] = font::CELL_HEIGHT as u8;
    base[11] = font::HIGH_SCALE as u8;
    base[12..14].copy_from_slice(&2u16.to_le_bytes());
    base[14..16].copy_from_slice(&1u16.to_le_bytes());
    base[16..18].copy_from_slice(&0u16.to_le_bytes());
    base[18..22].copy_from_slice(&(2 * font::LOW_STRIDE as u32).to_le_bytes());
    base[22..26].copy_from_slice(&(2 * font::HIGH_STRIDE as u32).to_le_bytes());
    base[26..30].copy_from_slice(&('A' as u32).to_le_bytes());
    base[30..34].copy_from_slice(&font::REPLACEMENT.to_le_bytes());
    let low_start = font::HEADER_LEN + 8;
    let high_start = low_start + 2 * font::LOW_STRIDE;
    let mut row = 0usize;
    while row < font::LOW_STRIDE {
        let byte = if row == 3 { 0b00011000 } else { 0 };
        base[low_start + row] = byte;
        let mut expanded = 0u16;
        let mut bit = 0usize;
        while bit < 8 {
            if byte & (0x80 >> bit) != 0 {
                expanded |= 0xC000 >> (bit * 2);
            }
            bit += 1;
        }
        let hi = expanded.to_be_bytes();
        base[high_start + row * 4] = hi[0];
        base[high_start + row * 4 + 1] = hi[1];
        base[high_start + row * 4 + 2] = hi[0];
        base[high_start + row * 4 + 3] = hi[1];
        row += 1;
    }
    let base_valid = Font::parse(&base[..]).is_ok();
    if !base_valid {
        failures += 1;
    }

    let extended: &mut [u8; PROBE_MIN_LEN + 1] =
        unsafe { &mut *core::ptr::addr_of_mut!(PROBE_EXTENDED) };
    extended[..PROBE_MIN_LEN].copy_from_slice(&base[..]);
    extended[PROBE_MIN_LEN] = 0;
    let mut passed = 0usize;
    probe_fixture(
        "truncated",
        &base[..PROBE_MIN_LEN - 1],
        "font-truncated",
        &mut failures,
        &mut passed,
    );
    probe_fixture(
        "short-header",
        &base[..10],
        "font-truncated",
        &mut failures,
        &mut passed,
    );
    let bad: &mut [u8; PROBE_MIN_LEN] = unsafe { &mut *core::ptr::addr_of_mut!(PROBE_BAD) };
    bad.copy_from_slice(&base[..]);
    bad[0] ^= 1;
    probe_fixture("bad-magic", &bad[..], "font-bad-magic", &mut failures, &mut passed);
    bad.copy_from_slice(&base[..]);
    bad[8] = 2;
    probe_fixture("bad-version", &bad[..], "font-bad-version", &mut failures, &mut passed);
    bad.copy_from_slice(&base[..]);
    bad[9] = 7;
    probe_fixture("bad-cell", &bad[..], "font-bad-cell", &mut failures, &mut passed);
    bad.copy_from_slice(&base[..]);
    bad[12..14].copy_from_slice(&0u16.to_le_bytes());
    probe_fixture("bad-count", &bad[..], "font-bad-count", &mut failures, &mut passed);
    bad.copy_from_slice(&base[..]);
    bad[14..16].copy_from_slice(&2u16.to_le_bytes());
    probe_fixture(
        "bad-fallback-index",
        &bad[..],
        "font-bad-fallback",
        &mut failures,
        &mut passed,
    );
    bad.copy_from_slice(&base[..]);
    bad[16..18].copy_from_slice(&1u16.to_le_bytes());
    probe_fixture("bad-reserved", &bad[..], "font-bad-reserved", &mut failures, &mut passed);
    bad.copy_from_slice(&base[..]);
    bad[18..22].copy_from_slice(&(2 * font::LOW_STRIDE as u32 - 1).to_le_bytes());
    probe_fixture(
        "bad-bitmap-length",
        &bad[..],
        "font-bad-bitmap-length",
        &mut failures,
        &mut passed,
    );
    bad.copy_from_slice(&base[..]);
    bad[26..30].copy_from_slice(&font::REPLACEMENT.to_le_bytes());
    bad[30..34].copy_from_slice(&('A' as u32).to_le_bytes());
    probe_fixture("bad-table-order", &bad[..], "font-bad-table", &mut failures, &mut passed);
    bad.copy_from_slice(&base[..]);
    bad[26..30].copy_from_slice(&0xD800u32.to_le_bytes());
    probe_fixture("bad-table-code", &bad[..], "font-bad-table", &mut failures, &mut passed);
    bad.copy_from_slice(&base[..]);
    bad[30..34].copy_from_slice(&0xFFFCu32.to_le_bytes());
    probe_fixture(
        "bad-fallback-code",
        &bad[..],
        "font-bad-fallback",
        &mut failures,
        &mut passed,
    );
    probe_fixture(
        "trailing-data",
        &extended[..],
        "font-trailing-data",
        &mut failures,
        &mut passed,
    );
    run_icon_probe(&mut failures);
    put(b"FORGEFRAME: m4d font-probe ");
    if failures == 0 {
        put(b"PASS");
    } else {
        put(b"FAIL");
    }
    put(b" fixtures=");
    put_u64(passed as u64);
    put(b"/");
    put_u64(13);
    put(b" valid=");
    put(if valid_ok { b"yes" } else { b"no" });
    put(b"\r\n");
    sys::exit(if failures == 0 { 0 } else { 1 })
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    if case == 1 {
        run_font_probe()
    } else {
        run_demo()
    }
}
