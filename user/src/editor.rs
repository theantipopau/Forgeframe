//! Forgeframe M4I Editor app (`/disk/bin/editor`).
//!
//! A toolkit text editor with a multi-line text area using the embedded
//! Forgeframe Console font: cursor movement (arrows, Home/End, Ctrl+Home/End,
//! PageUp/PageDown), Shift and mouse selection, cut/copy/paste with an in-app
//! clipboard, undo/redo, and word wrap on/off. The File menu has New, Open,
//! Save and Save As with a simple file picker built on the Files list view.
//! `/ram` files open read-only and Save routes to Save As. Closing with unsaved
//! changes asks Save / Don't save / Cancel through `MSG_WINDOW_CLOSE`.
//!
//! Text is stored as raw bytes. Rendering decodes UTF-8 and shows invalid bytes
//! as U+FFFD; saving writes the original bytes unchanged unless edited. The
//! maximum file size is 65,536 bytes (64 KiB); larger files are refused with a
//! clear message. The document keeps its detected LF or CRLF line endings on
//! save and uses that ending for new lines.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "args.rs"]
mod args;
#[path = "clipboard.rs"]
mod clipboard;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use ui::app::{DamageList, WindowClient};
use ui::draw::{Canvas, Rect};
use ui::font::{self, Font};
use ui::scale;
use ui::text;
use ui::theme::{self, Theme};
use ui::ui_font_loader;
use ui::icon_loader;
use ui::motion;
use ui::widgets::{ContextMenu, TextField, MENU_KEY_ACTIVATE, MENU_KEY_CONSUMED};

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
const TITLE: &[u8] = b"Editor";
const MAX_FILE: usize = 65536;
const MAX_UNDO: usize = 16;
// Undo/redo keep small edit deltas in two fixed slabs so the image stays
// inside the kernel's 256 KiB mapped-page limit (MAX_LOAD_BYTES).
const UNDO_SLAB: usize = 12288;
const PATH_MAX: usize = 128;
const NAME_MAX: usize = 64;
const PICKER_MAX: usize = 16;

const WIDTH: i64 = 720;
const HEIGHT: i64 = 480;
const WIN_X: i64 = 60;
const WIN_Y: i64 = 30;
const MENU_H: i64 = 28;
const STATUS_H: i64 = 24;
const TEXT_X: i64 = 8;
const TEXT_Y: i64 = 34;
const TEXT_W: i64 = 704;
const TEXT_H: i64 = 422;

const FILE_BTN: Rect = Rect::new(4, 2, 44, 24);
const EDIT_BTN: Rect = Rect::new(52, 2, 44, 24);
const WRAP_BTN: Rect = Rect::new(100, 2, 88, 24);
const FILE_MENU: Rect = Rect::new(4, 28, 160, 104);
const EDIT_MENU: Rect = Rect::new(52, 28, 176, 156);
const MENU_ROW_H: i64 = 26;

const PICKER_RECT: Rect = Rect::new(70, 50, 580, 390);
const PICKER_LIST: Rect = Rect::new(86, 108, 548, 216);
const PICKER_HEADER_H: i64 = 24;
const PICKER_ROW_H: i64 = 24;
const PICKER_PAD: i64 = 4;
const PICKER_FIELD: Rect = Rect::new(86, 342, 548, 28);
const PICKER_PRIMARY: Rect = Rect::new(538, 398, 96, 28);
const PICKER_CANCEL: Rect = Rect::new(434, 398, 96, 28);

const PROMPT_RECT: Rect = Rect::new(130, 140, 460, 180);
const PROMPT_SAVE: Rect = Rect::new(184, 274, 110, 28);
const PROMPT_DISCARD: Rect = Rect::new(302, 274, 130, 28);
const PROMPT_CANCEL: Rect = Rect::new(440, 274, 96, 28);

const MENU_NONE: u8 = 0;
const MENU_FILE: u8 = 1;
const MENU_EDIT: u8 = 2;

const PK_OPEN: u8 = 1;
const PK_SAVE_AS: u8 = 2;

const BTN_NONE: u8 = 0;
const BTN_PRIMARY: u8 = 1;
const BTN_CANCEL: u8 = 2;

#[derive(Clone, Copy)]
struct PickerEntry {
    name: [u8; NAME_MAX],
    name_len: usize,
    is_dir: bool,
}

impl PickerEntry {
    const EMPTY: Self = Self {
        name: [0; NAME_MAX],
        name_len: 0,
        is_dir: false,
    };

    fn name_bytes(&self) -> &[u8] {
        &self.name[..self.name_len]
    }
}

#[derive(Clone, Copy)]
struct Picker {
    active: bool,
    mode: u8,
    dir: [u8; PATH_MAX],
    dir_len: usize,
    entries: [PickerEntry; PICKER_MAX],
    count: usize,
    selected: Option<usize>,
    scroll: usize,
    field: TextField,
    hover_row: Option<usize>,
}

impl Picker {
    const fn empty() -> Self {
        Self {
            active: false,
            mode: 0,
            dir: [0; PATH_MAX],
            dir_len: 0,
            entries: [PickerEntry::EMPTY; PICKER_MAX],
            count: 0,
            selected: None,
            scroll: 0,
            field: TextField::new(Rect::EMPTY, b"File name"),
            hover_row: None,
        }
    }

    fn dir_bytes(&self) -> &[u8] {
        &self.dir[..self.dir_len]
    }
}

#[derive(Clone, Copy)]
struct UndoOp {
    pos: u32,
    cur_len: u32,
    put_len: u32,
    data_off: u32,
}

impl UndoOp {
    const EMPTY: Self = Self {
        pos: 0,
        cur_len: 0,
        put_len: 0,
        data_off: 0,
    };
}

struct State {
    buf: [u8; MAX_FILE],
    len: usize,
    path: [u8; PATH_MAX],
    path_len: usize,
    filename: [u8; NAME_MAX],
    filename_len: usize,
    dirty: bool,
    readonly: bool,
    saved_hash: u64,
    crlf: bool,
    cursor: usize,
    anchor: usize,
    sel_active: bool,
    selecting: bool,
    wrap: bool,
    scroll_row: usize,
    h_scroll: usize,
    undo_count: usize,
    redo_count: usize,
    undo_used: usize,
    redo_used: usize,
    scratch: [u8; MAX_FILE],
    paste_pending: bool,
    context: ContextMenu,
    menu_open: u8,
    picker: Picker,
    prompt: u8,
    title_dirty: bool,
    exit_requested: bool,
    exit_after_save: bool,
    status: [u8; 160],
    status_len: usize,
}

impl State {
    const fn empty() -> Self {
        Self {
            buf: [0; MAX_FILE],
            len: 0,
            path: [0; PATH_MAX],
            path_len: 0,
            filename: [0; NAME_MAX],
            filename_len: 0,
            dirty: false,
            readonly: false,
            saved_hash: 0,
            crlf: false,
            cursor: 0,
            anchor: 0,
            sel_active: false,
            selecting: false,
            wrap: true,
            scroll_row: 0,
            h_scroll: 0,
            undo_count: 0,
            redo_count: 0,
            undo_used: 0,
            redo_used: 0,
            scratch: [0; MAX_FILE],
            paste_pending: false,
            context: ContextMenu::new(),
            menu_open: MENU_NONE,
            picker: Picker::empty(),
            prompt: 0,
            title_dirty: false,
            exit_requested: false,
            exit_after_save: false,
            status: [0; 160],
            status_len: 0,
        }
    }

    fn path_bytes(&self) -> &[u8] {
        &self.path[..self.path_len]
    }

    fn filename_bytes(&self) -> &[u8] {
        &self.filename[..self.filename_len]
    }
}

static mut STATE: core::mem::MaybeUninit<State> = core::mem::MaybeUninit::uninit();
static mut UNDO_OPS: [UndoOp; MAX_UNDO] = [UndoOp::EMPTY; MAX_UNDO];
static mut REDO_OPS: [UndoOp; MAX_UNDO] = [UndoOp::EMPTY; MAX_UNDO];
static mut UNDO_DATA: [u8; UNDO_SLAB] = [0; UNDO_SLAB];
static mut REDO_DATA: [u8; UNDO_SLAB] = [0; UNDO_SLAB];
static mut NAME_SCRATCH: [u8; 256] = [0; 256];
static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

fn st() -> &'static mut State {
    // SAFETY: single-threaded user process; run_editor initialises STATE once
    // before any access and borrows stay short. Keeping STATE uninitialised in
    // the image lets it live in .bss, below the kernel 256 KiB spawn limit.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE).cast::<State>() }
}

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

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

fn put_quoted(bytes: &[u8]) {
    put_byte(b'"');
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte >= 0x20 && byte < 0x7f {
            put_byte(byte);
        } else {
            put_byte(b'?');
        }
        index += 1;
    }
    put_byte(b'"');
}

fn put_hex64(value: u64) {
    let digits = b"0123456789abcdef";
    let mut shift = 60i32;
    while shift >= 0 {
        let nibble = ((value >> (shift as u32)) & 0xf) as usize;
        put_byte(digits[nibble]);
        shift -= 4;
    }
}

fn put_bool(value: bool) {
    if value {
        put(b"yes");
    } else {
        put(b"no");
    }
}

fn put_ending(crlf: bool) {
    if crlf {
        put(b"crlf");
    } else {
        put(b"lf");
    }
}

fn log_begin() {
    put(b"FORGEFRAME: m4i editor ");
}

fn log_ui_font(info: text::LoadInfo) {
    let mut path_buf = [0u8; 64];
    let path_len = ui_font_loader::path_for_scale(info.scale, &mut path_buf);
    log_begin();
    put(b"ui-font path=");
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
    put(b"\n");
}

fn log_title(s: &State) {
    log_begin();
    put(b"title name=");
    put_quoted(s.filename_bytes());
    put(b" dirty=");
    put_bool(s.dirty);
    put(b" readonly=");
    put_bool(s.readonly);
    put(b"\n");
}

fn log_status(s: &State) {
    let (line, col) = line_col(s, s.cursor);
    log_begin();
    put(b"status line=");
    put_u64(line as u64);
    put(b" col=");
    put_u64(col as u64);
    put(b" line-ending=");
    put_ending(s.crlf);
    put(b" readonly=");
    put_bool(s.readonly);
    put(b" dirty=");
    put_bool(s.dirty);
    put(b" bytes=");
    put_u64(s.len as u64);
    put(b"\n");
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn p(value: i64) -> i64 {
    scale::px(value)
}

fn sr(rect: Rect) -> Rect {
    Rect::new(p(rect.x), p(rect.y), p(rect.w), p(rect.h))
}

fn font_scale() -> i64 {
    scale::font_scale_at(1, scale::percent())
}

fn cell_w() -> i64 {
    font::CELL_WIDTH * font_scale()
}

fn cell_h() -> i64 {
    font::CELL_HEIGHT * font_scale()
}

static mut WIN_W_PX: i64 = 0;
static mut WIN_H_PX: i64 = 0;
static mut WIN_X_PX: i64 = 0;
static mut WIN_Y_PX: i64 = 0;

fn win_w() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_W_PX) };
    if runtime > 0 { runtime } else { p(WIDTH) }
}

fn win_h() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_H_PX) };
    if runtime > 0 { runtime } else { p(HEIGHT) }
}

fn win_x() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_X_PX) };
    if runtime > 0 { runtime } else { p(WIN_X) }
}

fn win_y() -> i64 {
    let runtime = unsafe { *core::ptr::addr_of!(WIN_Y_PX) };
    if runtime > 0 { runtime } else { p(WIN_Y) }
}

fn text_rect() -> Rect {
    Rect::new(
        p(TEXT_X),
        p(TEXT_Y),
        (win_w() - 2 * p(TEXT_X)).max(p(160)),
        (win_h() - p(TEXT_Y) - p(STATUS_H) - p(2)).max(p(120)),
    )
}

fn cols_wrap() -> usize {
    (text_rect().w / cell_w().max(1)).max(1) as usize
}

fn visible_rows() -> usize {
    (text_rect().h / cell_h().max(1)).max(1) as usize
}

fn set_status(bytes: &[u8]) {
    let s = st();
    let count = bytes.len().min(s.status.len());
    s.status[..count].copy_from_slice(&bytes[..count]);
    s.status_len = count;
}

fn clear_status() {
    st().status_len = 0;
}

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
}

fn path_is_ram(path: &[u8]) -> bool {
    path == b"/ram" || starts_with(path, b"/ram/")
}

fn path_is_disk(path: &[u8]) -> bool {
    path == b"/disk" || starts_with(path, b"/disk/")
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut index = 0usize;
    while index < bytes.len() {
        hash ^= bytes[index] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        index += 1;
    }
    hash
}

fn decode_len(bytes: &[u8], pos: usize, end: usize) -> usize {
    if pos >= end {
        return 0;
    }
    let mut idx = pos;
    let _ = font::decode_utf8(&bytes[..end], &mut idx);
    if idx <= pos {
        1
    } else {
        (idx - pos).min(end - pos)
    }
}

fn prev_char_pos(bytes: &[u8], pos: usize) -> usize {
    if pos == 0 {
        return 0;
    }
    if pos >= 2 && bytes[pos - 2] == b'\r' && bytes[pos - 1] == b'\n' {
        return pos - 2;
    }
    let lower = pos.saturating_sub(4);
    let mut cand = pos;
    while cand > lower {
        cand -= 1;
        let lead = bytes[cand];
        if lead < 0x80 || lead >= 0xC0 {
            let mut idx = cand;
            let code = font::decode_utf8(&bytes[..pos], &mut idx);
            if idx == pos && (code != font::REPLACEMENT || lead == 0xEF) {
                return cand;
            }
        }
    }
    pos - 1
}

fn next_cursor_offset(bytes: &[u8], pos: usize) -> usize {
    if pos >= bytes.len() {
        return bytes.len();
    }
    if bytes[pos] == b'\r' && pos + 1 < bytes.len() && bytes[pos + 1] == b'\n' {
        return pos + 2;
    }
    (pos + decode_len(bytes, pos, bytes.len())).min(bytes.len())
}

fn detect_crlf(bytes: &[u8]) -> bool {
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            return index > 0 && bytes[index - 1] == b'\r';
        }
        index += 1;
    }
    false
}

fn count_invalid(bytes: &[u8]) -> usize {
    let mut index = 0usize;
    let mut count = 0usize;
    while index < bytes.len() {
        let start = index;
        let mut idx = start;
        let code = font::decode_utf8(bytes, &mut idx);
        if idx <= start {
            idx = start + 1;
        }
        let valid_fffd = bytes[start] == 0xEF && idx >= start + 3;
        if code == font::REPLACEMENT && !valid_fffd {
            count += 1;
        }
        index = idx;
    }
    count
}

fn line_col(s: &State, offset: usize) -> (usize, usize) {
    let offset = offset.min(s.len);
    let mut line = 1usize;
    let mut line_start = 0usize;
    let mut index = 0usize;
    while index < offset {
        if s.buf[index] == b'\n' {
            line += 1;
            line_start = index + 1;
        }
        index += 1;
    }
    let mut col = 0usize;
    let mut pos = line_start;
    while pos < offset {
        let step = decode_len(&s.buf[..s.len], pos, offset);
        if step == 0 {
            break;
        }
        pos += step;
        col += 1;
    }
    (line, col + 1)
}

// ---------------------------------------------------------------------------
// Row layout (logical lines, or wrapped visual rows)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Row {
    start: usize,
    end: usize,
    next: usize,
    has_next: bool,
}

fn advance_chars(bytes: &[u8], start: usize, end: usize, count: usize) -> usize {
    let mut pos = start;
    let mut seen = 0usize;
    while pos < end && seen < count {
        let step = decode_len(bytes, pos, end);
        if step == 0 {
            break;
        }
        pos += step;
        seen += 1;
    }
    pos.min(end)
}

fn row_bounds(s: &State, start: usize) -> Row {
    let len = s.len;
    if start >= len {
        return Row {
            start: len,
            end: len,
            next: len,
            has_next: false,
        };
    }
    let mut nl = start;
    while nl < len && s.buf[nl] != b'\n' {
        nl += 1;
    }
    let cols = cols_wrap();
    if nl < len {
        let content_end = if nl > start && s.buf[nl - 1] == b'\r' {
            nl - 1
        } else {
            nl
        };
        let row_end = if s.wrap && start < content_end {
            advance_chars(&s.buf[..len], start, content_end, cols)
        } else {
            content_end
        };
        if row_end < content_end {
            Row {
                start,
                end: row_end,
                next: row_end,
                has_next: true,
            }
        } else {
            Row {
                start,
                end: content_end,
                next: nl + 1,
                has_next: true,
            }
        }
    } else {
        let content_end = len;
        let row_end = if s.wrap && start < content_end {
            advance_chars(&s.buf[..len], start, content_end, cols)
        } else {
            content_end
        };
        if row_end < content_end {
            Row {
                start,
                end: row_end,
                next: row_end,
                has_next: true,
            }
        } else {
            Row {
                start,
                end: content_end,
                next: content_end,
                has_next: false,
            }
        }
    }
}

fn total_rows(s: &State) -> usize {
    let mut count = 0usize;
    let mut start = 0usize;
    loop {
        let row = row_bounds(s, start);
        count += 1;
        if !row.has_next || count > MAX_FILE + 1 {
            break;
        }
        start = row.next;
    }
    count
}

fn row_at_index(s: &State, target: usize) -> Row {
    let mut index = 0usize;
    let mut start = 0usize;
    loop {
        let row = row_bounds(s, start);
        if index == target || !row.has_next {
            return row;
        }
        index += 1;
        start = row.next;
    }
}

fn cursor_row(s: &State) -> (usize, Row) {
    let mut index = 0usize;
    let mut start = 0usize;
    loop {
        let row = row_bounds(s, start);
        let at_wrap_boundary = s.cursor == row.end && row.has_next && row.next == row.end;
        let inside = s.cursor >= row.start
            && s.cursor <= row.end
            && !(at_wrap_boundary && s.cursor != row.start);
        if inside || (row.start == row.end && s.cursor == row.start) {
            return (index, row);
        }
        if !row.has_next {
            return (index, row);
        }
        index += 1;
        start = row.next;
    }
}

fn row_col_at(s: &State, row: &Row, offset: usize) -> usize {
    let mut pos = row.start;
    let limit = offset.min(row.end);
    let mut col = 0usize;
    while pos < limit {
        let step = decode_len(&s.buf[..s.len], pos, row.end);
        if step == 0 {
            break;
        }
        pos += step;
        col += 1;
    }
    col
}

fn row_pos_for_col(s: &State, row: &Row, col: usize) -> usize {
    let mut pos = row.start;
    let mut seen = 0usize;
    while pos < row.end && seen < col {
        let step = decode_len(&s.buf[..s.len], pos, row.end);
        if step == 0 {
            break;
        }
        pos += step;
        seen += 1;
    }
    pos.min(row.end)
}

fn ensure_cursor_visible(s: &mut State) {
    let (index, row) = cursor_row(s);
    let col = row_col_at(s, &row, s.cursor);
    let vis = visible_rows();
    if index < s.scroll_row {
        s.scroll_row = index;
    } else if index >= s.scroll_row + vis {
        s.scroll_row = index + 1 - vis;
    }
    if s.wrap {
        s.h_scroll = 0;
    } else {
        let cols = cols_wrap();
        if col < s.h_scroll {
            s.h_scroll = col;
        } else if col >= s.h_scroll + cols {
            s.h_scroll = col + 1 - cols;
        }
    }
}

// ---------------------------------------------------------------------------
// Undo and redo deltas
// ---------------------------------------------------------------------------

fn undo_ops() -> &'static mut [UndoOp; MAX_UNDO] {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(UNDO_OPS) }
}

fn redo_ops() -> &'static mut [UndoOp; MAX_UNDO] {
    unsafe { &mut *core::ptr::addr_of_mut!(REDO_OPS) }
}

fn undo_data() -> &'static mut [u8; UNDO_SLAB] {
    unsafe { &mut *core::ptr::addr_of_mut!(UNDO_DATA) }
}

fn redo_data() -> &'static mut [u8; UNDO_SLAB] {
    unsafe { &mut *core::ptr::addr_of_mut!(REDO_DATA) }
}

fn drop_oldest_op(
    ops: &mut [UndoOp; MAX_UNDO],
    count: &mut usize,
    used: &mut usize,
    data: &mut [u8; UNDO_SLAB],
) {
    let first = ops[0];
    let drop_bytes = first.data_off as usize + first.put_len as usize;
    let mut index = 1usize;
    while index < *count {
        let mut op = ops[index];
        op.data_off = op.data_off.saturating_sub(drop_bytes as u32);
        ops[index - 1] = op;
        index += 1;
    }
    *count -= 1;
    let remain = used.saturating_sub(drop_bytes);
    let mut pos = 0usize;
    while pos < remain {
        data[pos] = data[drop_bytes + pos];
        pos += 1;
    }
    *used = remain;
}

fn push_undo_op(
    s: &mut State,
    pos: usize,
    payload_len: usize,
    target_cur_len: usize,
    clear_redo: bool,
) -> bool {
    let ops = undo_ops();
    let data = undo_data();
    loop {
        if s.undo_count < MAX_UNDO && s.undo_used + payload_len <= UNDO_SLAB {
            break;
        }
        if s.undo_count == 0 {
            break;
        }
        drop_oldest_op(ops, &mut s.undo_count, &mut s.undo_used, data);
    }
    if payload_len > UNDO_SLAB || s.undo_count == MAX_UNDO {
        if clear_redo {
            s.redo_count = 0;
            s.redo_used = 0;
        }
        return false;
    }
    let off = s.undo_used;
    data[off..off + payload_len].copy_from_slice(&s.buf[pos..pos + payload_len]);
    ops[s.undo_count] = UndoOp {
        pos: pos as u32,
        cur_len: target_cur_len as u32,
        put_len: payload_len as u32,
        data_off: off as u32,
    };
    s.undo_count += 1;
    s.undo_used = off + payload_len;
    if clear_redo {
        s.redo_count = 0;
        s.redo_used = 0;
    }
    true
}

fn push_redo_op(s: &mut State, pos: usize, payload_len: usize, target_cur_len: usize) -> bool {
    let ops = redo_ops();
    let data = redo_data();
    loop {
        if s.redo_count < MAX_UNDO && s.redo_used + payload_len <= UNDO_SLAB {
            break;
        }
        if s.redo_count == 0 {
            break;
        }
        drop_oldest_op(ops, &mut s.redo_count, &mut s.redo_used, data);
    }
    if payload_len > UNDO_SLAB || s.redo_count == MAX_UNDO {
        s.redo_count = 0;
        s.redo_used = 0;
        return false;
    }
    let off = s.redo_used;
    data[off..off + payload_len].copy_from_slice(&s.buf[pos..pos + payload_len]);
    ops[s.redo_count] = UndoOp {
        pos: pos as u32,
        cur_len: target_cur_len as u32,
        put_len: payload_len as u32,
        data_off: off as u32,
    };
    s.redo_count += 1;
    s.redo_used = off + payload_len;
    true
}

fn refresh_dirty(s: &mut State) {
    let was = s.dirty;
    s.dirty = hash_bytes(&s.buf[..s.len]) != s.saved_hash;
    if was != s.dirty {
        s.title_dirty = true;
    }
}

fn apply_history_op(s: &mut State, pos: usize, cur_len: usize, put_len: usize, data: &[u8]) {
    shift_replace(s, pos, cur_len, put_len);
    if put_len != 0 {
        s.buf[pos..pos + put_len].copy_from_slice(&data[..put_len]);
    }
    s.cursor = pos + put_len;
    s.anchor = s.cursor;
    s.sel_active = false;
    s.selecting = false;
    ensure_cursor_visible(s);
}

fn undo(s: &mut State) -> bool {
    if s.undo_count == 0 {
        log_begin();
        put(b"undo available=0 redo=");
        put_u64(s.redo_count as u64);
        put(b"\n");
        return false;
    }
    let ops = undo_ops();
    let data = undo_data();
    let index = s.undo_count - 1;
    let op = ops[index];
    let pos = op.pos as usize;
    let cur = op.cur_len as usize;
    let put_len = op.put_len as usize;
    let off = op.data_off as usize;
    let _ = push_redo_op(s, pos, cur, put_len);
    s.undo_count = index;
    s.undo_used = off;
    apply_history_op(s, pos, cur, put_len, &data[off..off + put_len]);
    refresh_dirty(s);
    log_begin();
    put(b"undo available=");
    put_u64(s.undo_count as u64);
    put(b" redo=");
    put_u64(s.redo_count as u64);
    put(b" hash=");
    put_hex64(hash_bytes(&s.buf[..s.len]));
    put(b"\n");
    log_status(s);
    true
}

fn redo(s: &mut State) -> bool {
    if s.redo_count == 0 {
        log_begin();
        put(b"redo available=0 undo=");
        put_u64(s.undo_count as u64);
        put(b"\n");
        return false;
    }
    let ops = redo_ops();
    let data = redo_data();
    let index = s.redo_count - 1;
    let op = ops[index];
    let pos = op.pos as usize;
    let cur = op.cur_len as usize;
    let put_len = op.put_len as usize;
    let off = op.data_off as usize;
    let _ = push_undo_op(s, pos, cur, put_len, false);
    s.redo_count = index;
    s.redo_used = off;
    apply_history_op(s, pos, cur, put_len, &data[off..off + put_len]);
    refresh_dirty(s);
    log_begin();
    put(b"redo available=");
    put_u64(s.redo_count as u64);
    put(b" undo=");
    put_u64(s.undo_count as u64);
    put(b" hash=");
    put_hex64(hash_bytes(&s.buf[..s.len]));
    put(b"\n");
    log_status(s);
    true
}

// ---------------------------------------------------------------------------
// Editing
// ---------------------------------------------------------------------------

fn selection_bounds(s: &State) -> Option<(usize, usize)> {
    if !s.sel_active || s.anchor == s.cursor {
        return None;
    }
    if s.anchor < s.cursor {
        Some((s.anchor, s.cursor))
    } else {
        Some((s.cursor, s.anchor))
    }
}

fn can_edit(s: &mut State) -> bool {
    if s.readonly {
        set_status(b"Read-only: use Save As");
        log_begin();
        put(b"edit-refused reason=read-only\n");
        return false;
    }
    true
}

fn shift_replace(s: &mut State, pos: usize, remove_len: usize, insert_len: usize) {
    let old_len = s.len;
    let tail = old_len - (pos + remove_len);
    if insert_len > remove_len {
        let mut index = tail;
        while index > 0 {
            index -= 1;
            s.buf[pos + insert_len + index] = s.buf[pos + remove_len + index];
        }
    } else if insert_len < remove_len {
        let mut index = 0usize;
        while index < tail {
            s.buf[pos + insert_len + index] = s.buf[pos + remove_len + index];
            index += 1;
        }
    }
    s.len = old_len - remove_len + insert_len;
}

fn finish_edit(s: &mut State) {
    s.anchor = s.cursor;
    s.sel_active = false;
    s.selecting = false;
    refresh_dirty(s);
    ensure_cursor_visible(s);
}

fn insert_bytes(s: &mut State, data: &[u8]) -> bool {
    if data.is_empty() {
        return false;
    }
    if !can_edit(s) {
        return false;
    }
    if s.len + data.len() > MAX_FILE {
        set_status(b"File is full (max 64 KB)");
        log_begin();
        put(b"edit-refused reason=full\n");
        return false;
    }
    let cursor = s.cursor.min(s.len);
    let _ = push_undo_op(s, cursor, 0, data.len(), true);
    shift_replace(s, cursor, 0, data.len());
    s.buf[cursor..cursor + data.len()].copy_from_slice(data);
    s.cursor = cursor + data.len();
    finish_edit(s);
    true
}

fn delete_range(s: &mut State, start: usize, end: usize) -> bool {
    if start >= end || end > s.len {
        return false;
    }
    if !can_edit(s) {
        return false;
    }
    let _ = push_undo_op(s, start, end - start, 0, true);
    shift_replace(s, start, end - start, 0);
    s.cursor = start;
    finish_edit(s);
    true
}

fn delete_selection(s: &mut State) -> bool {
    if let Some((start, end)) = selection_bounds(s) {
        delete_range(s, start, end)
    } else {
        false
    }
}

fn backspace(s: &mut State) -> bool {
    if delete_selection(s) {
        return true;
    }
    if s.cursor == 0 {
        return false;
    }
    let start = prev_char_pos(&s.buf[..s.len], s.cursor);
    delete_range(s, start, s.cursor)
}

fn delete_forward(s: &mut State) -> bool {
    if delete_selection(s) {
        return true;
    }
    if s.cursor >= s.len {
        return false;
    }
    let end = next_cursor_offset(&s.buf[..s.len], s.cursor);
    delete_range(s, s.cursor, end)
}

fn select_all(s: &mut State) -> bool {
    s.anchor = 0;
    s.cursor = s.len;
    s.sel_active = s.len > 0;
    s.selecting = false;
    ensure_cursor_visible(s);
    log_begin();
    put(b"select-all bytes=");
    put_u64(s.len as u64);
    put(b"\n");
    true
}

fn copy_selection(s: &mut State) -> bool {
    let Some((start, end)) = selection_bounds(s) else {
        log_begin();
        put(b"copy bytes=0\n");
        set_status(b"No selection");
        return false;
    };
    let count = (end - start).min(MAX_FILE).min(clipboard::MAX);
    let hash = hash_bytes(&s.buf[start..start + count]);
    let buf = clipboard::buffer_mut();
    if buf.len() < count {
        set_status(b"Clipboard unavailable");
        return false;
    }
    buf[..count].copy_from_slice(&s.buf[start..start + count]);
    let _ = clipboard::publish(count);
    log_begin();
    put(b"copy bytes=");
    put_u64(count as u64);
    put(b" hash=");
    put_hex64(hash);
    put(b"\n");
    return true;
}

fn cut_selection(s: &mut State) -> bool {
    let Some((start, end)) = selection_bounds(s) else {
        log_begin();
        put(b"cut bytes=0\n");
        set_status(b"No selection");
        return false;
    };
    if !can_edit(s) {
        return false;
    }
    let count = (end - start).min(clipboard::MAX);
    let hash = hash_bytes(&s.buf[start..start + count]);
    let buf = clipboard::buffer_mut();
    if buf.len() < count {
        set_status(b"Clipboard unavailable");
        return false;
    }
    buf[..count].copy_from_slice(&s.buf[start..start + count]);
    let _ = clipboard::publish(count);
    let removed = delete_range(s, start, end);
    log_begin();
    put(b"cut bytes=");
    put_u64(count as u64);
    put(b" hash=");
    put_hex64(hash);
    put(b"\n");
    removed
}

/// Ask the desktop clipboard service for its text. The reply arrives as
/// `MSG_CLIPBOARD_DATA` and is applied by `apply_clipboard_data`.
fn paste_clipboard(s: &mut State) -> bool {
    if !clipboard::init() || !clipboard::request(MAX_FILE.min(clipboard::MAX)) {
        log_begin();
        put(b"paste bytes=0\n");
        set_status(b"Clipboard is empty");
        return false;
    }
    s.paste_pending = true;
    true
}

fn apply_clipboard_data(s: &mut State, message: &sys::Message) -> bool {
    if !s.paste_pending {
        return false;
    }
    s.paste_pending = false;
    let len = (message.arg0 as usize)
        .min(clipboard::MAX)
        .min(clipboard::buffer().len());
    if s.prompt != 0 || s.picker.active {
        return false;
    }
    if len == 0 {
        log_begin();
        put(b"paste bytes=0\n");
        set_status(b"Clipboard is empty");
        return true;
    }
    if !can_edit(s) {
        return true;
    }
    let count = len;
    let (start, end) = match selection_bounds(s) {
        Some((a, b)) => (a, b),
        None => (s.cursor, s.cursor),
    };
    let removed = end - start;
    if s.len - removed + count > MAX_FILE {
        set_status(b"File is full (max 64 KB)");
        log_begin();
        put(b"edit-refused reason=full\n");
        return true;
    }
    let _ = push_undo_op(s, start, removed, count, true);
    shift_replace(s, start, removed, count);
    let data = clipboard::buffer();
    let mut i = 0usize;
    while i < count {
        s.buf[start + i] = data[i];
        i += 1;
    }
    s.cursor = start + count;
    finish_edit(s);
    log_begin();
    put(b"paste bytes=");
    put_u64(count as u64);
    put(b"\n");
    true
}

fn insert_newline(s: &mut State) -> bool {
    let _ = delete_selection(s);
    if s.crlf {
        insert_bytes(s, b"\r\n")
    } else {
        insert_bytes(s, b"\n")
    }
}

fn insert_char(s: &mut State, byte: u8) -> bool {
    if delete_selection(s) {
        // Delete selection is its own undo step; insertion gets another.
    }
    insert_bytes(s, &[byte])
}

// ---------------------------------------------------------------------------
// File operations
// ---------------------------------------------------------------------------

fn set_filename_from_path(s: &mut State, path: &[u8]) {
    let mut last = 0usize;
    let mut index = 0usize;
    while index < path.len() {
        if path[index] == b'/' {
            last = index + 1;
        }
        index += 1;
    }
    let name = &path[last..];
    let count = name.len().min(NAME_MAX);
    s.filename[..count].copy_from_slice(&name[..count]);
    s.filename_len = count;
}

fn reset_document(s: &mut State, path: &[u8], readonly: bool) {
    s.path_len = path.len().min(PATH_MAX);
    s.path[..s.path_len].copy_from_slice(&path[..s.path_len]);
    if s.path_len != 0 {
        let mut last = 0usize;
        let mut index = 0usize;
        while index < s.path_len {
            if s.path[index] == b'/' {
                last = index + 1;
            }
            index += 1;
        }
        let name_len = (s.path_len - last).min(NAME_MAX);
        s.filename[..name_len].copy_from_slice(&s.path[last..last + name_len]);
        s.filename_len = name_len;
    } else {
        let name = b"Untitled";
        s.filename[..name.len()].copy_from_slice(name);
        s.filename_len = name.len();
    }
    s.readonly = readonly;
    s.cursor = 0;
    s.anchor = 0;
    s.sel_active = false;
    s.selecting = false;
    s.scroll_row = 0;
    s.h_scroll = 0;
    s.undo_count = 0;
    s.redo_count = 0;
    s.undo_used = 0;
    s.redo_used = 0;
    s.menu_open = MENU_NONE;
    s.context.close();
    s.paste_pending = false;
    s.dirty = false;
    s.saved_hash = hash_bytes(&s.buf[..s.len]);
    s.title_dirty = true;
}

fn open_path(s: &mut State, path: &[u8]) -> bool {
    if path.is_empty() || path.len() >= PATH_MAX {
        log_begin();
        put(b"open-refused path=");
        put_quoted(path);
        put(b" reason=bad-path\n");
        set_status(b"Could not open file");
        return false;
    }
    let fd = sys::open(path);
    if fd < 0 {
        log_begin();
        put(b"open-refused path=");
        put_quoted(path);
        put(b" reason=open-error code=");
        put_i64(fd);
        put(b"\n");
        set_status(b"Could not open file");
        return false;
    }
    let fd = fd as u64;
    let mut total = 0usize;
    let mut error_code = 0i64;
    let mut too_large = false;
    while total < MAX_FILE {
        let want = (MAX_FILE - total).min(4096);
        let n = sys::read(fd, &mut s.scratch[total..total + want]);
        if n < 0 {
            error_code = n;
            break;
        }
        if n == 0 {
            break;
        }
        total += n as usize;
    }
    if error_code == 0 && total == MAX_FILE {
        let mut extra = [0u8; 1];
        let n = sys::read(fd, &mut extra);
        if n < 0 {
            error_code = n;
        } else if n > 0 {
            too_large = true;
        }
    }
    let _ = sys::close(fd);
    if error_code != 0 {
        log_begin();
        put(b"open-refused path=");
        put_quoted(path);
        put(b" reason=read-error code=");
        put_i64(error_code);
        put(b"\n");
        set_status(b"Could not read file");
        return false;
    }
    if too_large {
        log_begin();
        put(b"open-refused path=");
        put_quoted(path);
        put(b" reason=too-large max=");
        put_u64(MAX_FILE as u64);
        put(b" status=");
        put_quoted(b"File is too large (max 64 KB)");
        put(b"\n");
        set_status(b"File is too large (max 64 KB)");
        return false;
    }
    let len = total;
    let mut copy_index = 0usize;
    while copy_index < len {
        s.buf[copy_index] = s.scratch[copy_index];
        copy_index += 1;
    }
    s.len = len;
    s.crlf = detect_crlf(&s.buf[..len]);
    let invalid = count_invalid(&s.buf[..len]);
    let readonly = path_is_ram(path);
    reset_document(s, path, readonly);
    let (line, col) = line_col(s, 0);
    let _ = (line, col);
    log_begin();
    put(b"open path=");
    put_quoted(path);
    put(b" bytes=");
    put_u64(len as u64);
    put(b" lines=");
    put_u64((count_newlines(&s.buf[..len]) + 1) as u64);
    put(b" line-ending=");
    put_ending(s.crlf);
    put(b" invalid=");
    put_u64(invalid as u64);
    put(b" readonly=");
    put_bool(readonly);
    put(b" hash=");
    put_hex64(hash_bytes(&s.buf[..len]));
    put(b"\n");
    log_status(s);
    clear_status();
    true
}

fn count_newlines(bytes: &[u8]) -> usize {
    let mut count = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            count += 1;
        }
        index += 1;
    }
    count
}

fn save_to_path(s: &mut State, path: &[u8], is_save_as: bool) -> bool {
    if path.is_empty() || path.len() >= PATH_MAX {
        log_begin();
        put(b"save-error path=");
        put_quoted(path);
        put(b" reason=bad-path\n");
        set_status(b"Save failed");
        return false;
    }
    let flags = sys::O_READ | sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC;
    let fd = sys::open_flags(path, flags);
    if fd < 0 {
        log_begin();
        put(b"save-error path=");
        put_quoted(path);
        put(b" reason=open-error code=");
        put_i64(fd);
        put(b"\n");
        set_status(b"Save failed");
        return false;
    }
    let fd = fd as u64;
    let mut offset = 0usize;
    let mut write_error = 0i64;
    while offset < s.len {
        let end = (offset + 4096).min(s.len);
        let written = sys::write(fd, &s.buf[offset..end]);
        if written <= 0 {
            write_error = if written == 0 { sys::E_IO } else { written };
            break;
        }
        offset += written as usize;
    }
    let sync = if write_error == 0 {
        sys::fsync(fd)
    } else {
        write_error
    };
    let _ = sys::close(fd);
    if write_error != 0 || sync != 0 {
        let code = if write_error != 0 { write_error } else { sync };
        let reason: &[u8] = if code == sys::E_NO_SPACE {
            b"disk-full"
        } else {
            b"write-error"
        };
        log_begin();
        put(b"save-error path=");
        put_quoted(path);
        put(b" reason=");
        put(reason);
        put(b" code=");
        put_i64(code);
        put(b"\n");
        set_status(if code == sys::E_NO_SPACE {
            b"Disk full"
        } else {
            b"Save failed"
        });
        return false;
    }
    if is_save_as || s.path_bytes() != path {
        s.path_len = path.len();
        s.path[..s.path_len].copy_from_slice(path);
        set_filename_from_path(s, path);
        s.readonly = false;
        s.title_dirty = true;
    }
    s.dirty = false;
    s.saved_hash = hash_bytes(&s.buf[..s.len]);
    s.crlf = detect_crlf(&s.buf[..s.len]);
    log_begin();
    put(b"save path=");
    put_quoted(path);
    put(b" bytes=");
    put_u64(s.len as u64);
    put(b" fsync=0 result=ok line-ending=");
    put_ending(s.crlf);
    put(b" hash=");
    put_hex64(s.saved_hash);
    put(b"\n");
    log_status(s);
    clear_status();
    true
}

fn save_current(s: &mut State) -> bool {
    if s.path_len == 0 || s.readonly || !path_is_disk(s.path_bytes()) {
        open_picker(s, PK_SAVE_AS);
        return false;
    }
    let mut path = [0u8; PATH_MAX];
    let len = s.path_len;
    path[..len].copy_from_slice(s.path_bytes());
    save_to_path(s, &path[..len], false)
}

fn new_document(s: &mut State) {
    s.len = 0;
    s.cursor = 0;
    s.crlf = false;
    reset_document(s, b"", false);
    log_begin();
    put(b"new title=Untitled\n");
    log_status(s);
    clear_status();
}

// ---------------------------------------------------------------------------
// File picker
// ---------------------------------------------------------------------------

fn log_picker_entries(pk: &Picker) {
    let mut index = 0usize;
    while index < pk.count {
        let entry = pk.entries[index];
        log_begin();
        put(b"picker-entry index=");
        put_u64(index as u64);
        put(b" name=");
        put_quoted(entry.name_bytes());
        put(b" kind=");
        put(if entry.is_dir { b"dir" } else { b"file" });
        put(b"\n");
        index += 1;
    }
    log_begin();
    put(b"picker-list dir=");
    put_quoted(pk.dir_bytes());
    put(b" count=");
    put_u64(pk.count as u64);
    put(b"\n");
}

fn picker_add_entry(pk: &mut Picker, name: &[u8], is_dir: bool) {
    if pk.count >= PICKER_MAX {
        return;
    }
    let index = pk.count;
    let count = name.len().min(NAME_MAX);
    let mut entry = PickerEntry::EMPTY;
    entry.name[..count].copy_from_slice(&name[..count]);
    entry.name_len = count;
    entry.is_dir = is_dir;
    pk.entries[index] = entry;
    pk.count += 1;
}

fn build_child(parent: &[u8], name: &[u8], out: &mut [u8; PATH_MAX]) -> Option<usize> {
    if name.is_empty() || parent.is_empty() {
        return None;
    }
    let needed = parent.len() + 1 + name.len();
    if needed >= PATH_MAX {
        return None;
    }
    out[..parent.len()].copy_from_slice(parent);
    out[parent.len()] = b'/';
    out[parent.len() + 1..needed].copy_from_slice(name);
    Some(needed)
}

fn scan_picker_dir(pk: &mut Picker) {
    pk.entries = [PickerEntry::EMPTY; PICKER_MAX];
    pk.count = 0;
    pk.selected = None;
    pk.scroll = 0;
    pk.hover_row = None;
    picker_add_entry(pk, b"..", true);
    let mut dir = [0u8; PATH_MAX];
    let dir_len = pk.dir_len.min(PATH_MAX);
    dir[..dir_len].copy_from_slice(&pk.dir[..dir_len]);
    let fd = sys::open_flags(&dir[..dir_len], sys::O_READ | sys::O_DIRECTORY);
    if fd < 0 {
        log_begin();
        put(b"picker-error dir=");
        put_quoted(&dir[..dir_len]);
        put(b" code=");
        put_i64(fd);
        put(b"\n");
        log_picker_entries(pk);
        return;
    }
    let fd = fd as u64;
    let scratch = unsafe { &mut *core::ptr::addr_of_mut!(NAME_SCRATCH) };
    let mut index = 0u64;
    loop {
        if pk.count >= PICKER_MAX {
            break;
        }
        let result = sys::readdir_fd(fd, index, &mut scratch[..]);
        index += 1;
        if result < 0 || result == 0 {
            break;
        }
        let name_len = result as usize;
        let name = &scratch[..name_len];
        if name == b"." || name == b".." {
            continue;
        }
        let mut child = [0u8; PATH_MAX];
        let Some(child_len) = build_child(&dir[..dir_len], name, &mut child) else {
            continue;
        };
        let probe = sys::open_flags(&child[..child_len], sys::O_READ | sys::O_DIRECTORY);
        let is_dir = probe >= 0;
        if is_dir {
            let _ = sys::close(probe as u64);
        }
        picker_add_entry(pk, name, is_dir);
    }
    let _ = sys::close(fd);
    log_picker_entries(pk);
}

fn default_dir(s: &State, out: &mut [u8; PATH_MAX]) -> usize {
    let path = s.path_bytes();
    if path_is_disk(path) {
        let mut last = 0usize;
        let mut index = 0usize;
        while index < path.len() {
            if path[index] == b'/' {
                last = index;
            }
            index += 1;
        }
        if last > 0 {
            let len = last.min(PATH_MAX);
            out[..len].copy_from_slice(&path[..len]);
            return len;
        }
    }
    out[..5].copy_from_slice(b"/disk");
    5
}

fn open_picker(s: &mut State, mode: u8) {
    let mut dir = [0u8; PATH_MAX];
    let dir_len = default_dir(s, &mut dir);
    let mut prefill = [0u8; NAME_MAX];
    let prefill_len = if mode == PK_SAVE_AS && s.filename_len != 0 && s.path_len != 0 {
        let count = s.filename_len.min(NAME_MAX);
        prefill[..count].copy_from_slice(&s.filename[..count]);
        count
    } else {
        0
    };
    {
        let pk = &mut s.picker;
        pk.active = true;
        pk.mode = mode;
        pk.dir[..dir_len].copy_from_slice(&dir[..dir_len]);
        pk.dir_len = dir_len;
        pk.field.text.clear();
        pk.field.rect = sr(PICKER_FIELD);
        if prefill_len != 0 {
            pk.field.text.set(&prefill[..prefill_len]);
        }
    }
    s.menu_open = MENU_NONE;
    set_status(if mode == PK_OPEN {
        b"Open file"
    } else {
        b"Save As"
    });
    log_begin();
    put(b"picker mode=");
    put(if mode == PK_OPEN { b"open" } else { b"save-as" });
    put(b" dir=");
    put_quoted(&dir[..dir_len]);
    put(b"\n");
    scan_picker_dir(&mut s.picker);
}

fn picker_cancel(s: &mut State) {
    let pk = &mut s.picker;
    let mode = pk.mode;
    pk.active = false;
    pk.selected = None;
    pk.scroll = 0;
    pk.hover_row = None;
    pk.field.text.clear();
    s.exit_after_save = false;
    log_begin();
    put(b"picker-cancel mode=");
    put(if mode == PK_OPEN { b"open" } else { b"save-as" });
    put(b"\n");
    clear_status();
}

fn picker_up(pk: &mut Picker) {
    let mut last = 0usize;
    let mut index = 0usize;
    while index < pk.dir_len {
        if pk.dir[index] == b'/' {
            last = index;
        }
        index += 1;
    }
    if last > 0 {
        pk.dir_len = last;
        log_begin();
        put(b"picker dir=");
        put_quoted(pk.dir_bytes());
        put(b"\n");
        scan_picker_dir(pk);
    }
}

fn picker_navigate(pk: &mut Picker, name: &[u8]) {
    let mut out = [0u8; PATH_MAX];
    let Some(len) = build_child(pk.dir_bytes(), name, &mut out) else {
        return;
    };
    pk.dir[..len].copy_from_slice(&out[..len]);
    pk.dir_len = len;
    log_begin();
    put(b"picker dir=");
    put_quoted(pk.dir_bytes());
    put(b"\n");
    scan_picker_dir(pk);
}

fn picker_select(pk: &mut Picker, index: usize) {
    if index >= pk.count {
        return;
    }
    pk.selected = Some(index);
    let entry = pk.entries[index];
    log_begin();
    put(b"picker-select name=");
    put_quoted(entry.name_bytes());
    put(b" kind=");
    put(if entry.is_dir { b"dir" } else { b"file" });
    put(b"\n");
}

fn picker_click_entry(s: &mut State, index: usize) -> bool {
    let pk = &mut s.picker;
    if index >= pk.count {
        return false;
    }
    let entry = pk.entries[index];
    if entry.name_bytes() == b".." {
        picker_up(pk);
        return true;
    }
    if entry.is_dir {
        let mut name = [0u8; NAME_MAX];
        let len = entry.name_len.min(NAME_MAX);
        name[..len].copy_from_slice(&entry.name[..len]);
        picker_navigate(pk, &name[..len]);
        return true;
    }
    picker_select(pk, index);
    if pk.mode == PK_SAVE_AS {
        pk.field.text.clear();
        pk.field.text.set(entry.name_bytes());
    }
    true
}

fn picker_submit(s: &mut State) -> bool {
    let mode = s.picker.mode;
    if mode == PK_OPEN {
        let selected = s.picker.selected;
        let Some(index) = selected else {
            set_status(b"Select a file first");
            log_begin();
            put(b"picker-open result=no-selection\n");
            return false;
        };
        if index >= s.picker.count || s.picker.entries[index].is_dir {
            set_status(b"Select a file first");
            log_begin();
            put(b"picker-open result=no-file\n");
            return false;
        }
        let mut path = [0u8; PATH_MAX];
        let entry = s.picker.entries[index];
        let Some(len) = build_child(s.picker.dir_bytes(), entry.name_bytes(), &mut path) else {
            set_status(b"Path is too long");
            return false;
        };
        log_begin();
        put(b"picker-open path=");
        put_quoted(&path[..len]);
        put(b"\n");
        s.picker.active = false;
        s.picker.selected = None;
        s.picker.scroll = 0;
        s.picker.field.text.clear();
        clear_status();
        open_path(s, &path[..len]);
        return true;
    }
    // Save As
    let mut name = [0u8; NAME_MAX];
    let field_bytes = s.picker.field.text.as_bytes();
    let name_len = field_bytes.len().min(NAME_MAX);
    if name_len == 0 {
        set_status(b"Enter a file name");
        log_begin();
        put(b"picker-save result=empty-name\n");
        return false;
    }
    name[..name_len].copy_from_slice(&field_bytes[..name_len]);
    let mut index = 0usize;
    while index < name_len {
        let byte = name[index];
        if byte == b'/' || byte == b'\\' || byte < 0x20 {
            set_status(b"Invalid file name");
            log_begin();
            put(b"picker-save result=invalid-name\n");
            return false;
        }
        index += 1;
    }
    let mut path = [0u8; PATH_MAX];
    let Some(len) = build_child(s.picker.dir_bytes(), &name[..name_len], &mut path) else {
        set_status(b"Path is too long");
        return false;
    };
    log_begin();
    put(b"picker-save path=");
    put_quoted(&path[..len]);
    put(b"\n");
    let saved = save_to_path(s, &path[..len], true);
    if saved {
        s.picker.active = false;
        s.picker.selected = None;
        s.picker.scroll = 0;
        s.picker.field.text.clear();
        clear_status();
    }
    saved
}

// ---------------------------------------------------------------------------
// Status helpers for the status bar
// ---------------------------------------------------------------------------

fn append_bytes(out: &mut [u8], len: &mut usize, bytes: &[u8]) {
    let mut index = 0usize;
    while index < bytes.len() && *len < out.len() {
        out[*len] = bytes[index];
        *len += 1;
        index += 1;
    }
}

fn append_u64(out: &mut [u8], len: &mut usize, mut value: u64) {
    if value == 0 {
        append_bytes(out, len, b"0");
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
        append_bytes(out, len, &[digits[count]]);
    }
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

// ---------------------------------------------------------------------------
// Mouse hit testing
// ---------------------------------------------------------------------------

fn offset_for_hit(x: i64, y: i64, clamp: bool) -> usize {
    let s = st();
    let total = total_rows(s);
    let rect = text_rect();
    let cw = cell_w().max(1);
    let ch = cell_h().max(1);
    let mut row_px = if clamp {
        ((y - rect.y) / ch).clamp(0, visible_rows() as i64 - 1)
    } else {
        (y - rect.y) / ch
    };
    if row_px < 0 {
        row_px = 0;
    }
    let mut col_px = ((x - rect.x) / cw).max(0);
    let mut row_index = (s.scroll_row as i64 + row_px).max(0) as usize;
    if row_index >= total {
        if clamp {
            row_index = total.saturating_sub(1);
        } else {
            return s.len;
        }
    }
    let row = row_at_index(s, row_index);
    if !s.wrap {
        col_px += s.h_scroll as i64;
    }
    let target = col_px.max(0) as usize;
    row_pos_for_col(s, &row, target)
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn move_cursor_to(s: &mut State, offset: usize, shift: bool) -> bool {
    let next = offset.min(s.len);
    if shift {
        if !s.sel_active {
            s.anchor = s.cursor;
        }
        s.sel_active = true;
        s.cursor = next;
        if s.anchor == s.cursor {
            s.sel_active = false;
        }
    } else {
        s.cursor = next;
        s.sel_active = false;
    }
    s.selecting = false;
    ensure_cursor_visible(s);
    true
}

fn move_row(s: &mut State, delta: i64, shift: bool) -> bool {
    let (index, row) = cursor_row(s);
    let col = row_col_at(s, &row, s.cursor);
    let target_index = index as i64 + delta;
    if target_index < 0 {
        let next = 0usize;
        if shift {
            if !s.sel_active {
                s.anchor = s.cursor;
            }
            s.cursor = next;
            s.sel_active = s.anchor != s.cursor;
        } else {
            s.cursor = next;
            s.sel_active = false;
        }
        ensure_cursor_visible(s);
        return true;
    }
    let total = total_rows(s);
    let clamped = (target_index as usize).min(total.saturating_sub(1));
    let target_row = row_at_index(s, clamped);
    let next = row_pos_for_col(s, &target_row, col);
    move_cursor_to(s, next, shift)
}

fn cursor_home_end(s: &mut State, end: bool, doc: bool, shift: bool) -> bool {
    let target = if doc {
        if end {
            s.len
        } else {
            0
        }
    } else {
        let (_, row) = cursor_row(s);
        if end {
            row.end
        } else {
            row.start
        }
    };
    move_cursor_to(s, target, shift)
}

fn handle_key(s: &mut State, event: &sys::InputEvent) -> bool {
    let mods = event.mods;
    let ctrl = mods & sys::MOD_CTRL != 0;
    let shift = mods & sys::MOD_SHIFT != 0;
    if ctrl {
        let mut handled = false;
        match event.code {
            0x2E => {
                copy_selection(s);
                handled = true;
            }
            0x2D => {
                cut_selection(s);
                handled = true;
            }
            0x2F => {
                paste_clipboard(s);
                handled = true;
            }
            0x2C => {
                undo(s);
                handled = true;
            }
            0x15 => {
                redo(s);
                handled = true;
            }
            0x1E => {
                select_all(s);
                handled = true;
            }
            0x1F => {
                if shift {
                    open_picker(s, PK_SAVE_AS);
                } else {
                    save_current(s);
                }
                handled = true;
            }
            0x31 => {
                new_document(s);
                handled = true;
            }
            0x18 => {
                open_picker(s, PK_OPEN);
                handled = true;
            }
            0x147 => {
                cursor_home_end(s, false, true, shift);
                handled = true;
            }
            0x14F => {
                cursor_home_end(s, true, true, shift);
                handled = true;
            }
            0x14B => {
                let next = prev_char_pos(&s.buf[..s.len], s.cursor);
                move_cursor_to(s, next, shift);
                handled = true;
            }
            0x14D => {
                let next = next_cursor_offset(&s.buf[..s.len], s.cursor);
                move_cursor_to(s, next, shift);
                handled = true;
            }
            _ => {}
        }
        if handled {
            return true;
        }
    }
    if mods & sys::MOD_ALT != 0 {
        return false;
    }
    match event.code {
        0x1C => {
            insert_newline(s);
            true
        }
        0x0E => {
            backspace(s);
            true
        }
        0x153 => {
            delete_forward(s);
            true
        }
        0x147 => {
            cursor_home_end(s, false, false, shift);
            true
        }
        0x14F => {
            cursor_home_end(s, true, false, shift);
            true
        }
        0x14B => {
            let next = prev_char_pos(&s.buf[..s.len], s.cursor);
            move_cursor_to(s, next, shift);
            true
        }
        0x14D => {
            let next = next_cursor_offset(&s.buf[..s.len], s.cursor);
            move_cursor_to(s, next, shift);
            true
        }
        0x148 => move_row(s, -1, shift),
        0x150 => move_row(s, 1, shift),
        0x149 => {
            let moved = move_row(s, -(visible_rows().saturating_sub(1).max(1) as i64), shift);
            let (line, col) = line_col(s, s.cursor);
            log_begin();
            put(b"page key=pgup line=");
            put_u64(line as u64);
            put(b" col=");
            put_u64(col as u64);
            put(b"\n");
            moved
        }
        0x151 => {
            let moved = move_row(s, visible_rows().saturating_sub(1).max(1) as i64, shift);
            let (line, col) = line_col(s, s.cursor);
            log_begin();
            put(b"page key=pgdn line=");
            put_u64(line as u64);
            put(b" col=");
            put_u64(col as u64);
            put(b"\n");
            moved
        }
        0x01 => {
            if s.menu_open != MENU_NONE {
                s.menu_open = MENU_NONE;
                true
            } else if s.sel_active {
                s.sel_active = false;
                true
            } else {
                false
            }
        }
        0x0F => false,
        code => {
            if let Some(character) = scancode_char(code, mods) {
                insert_char(s, character);
                true
            } else {
                false
            }
        }
    }
}

fn wrap_toggle(s: &mut State) -> bool {
    s.wrap = !s.wrap;
    s.scroll_row = 0;
    s.h_scroll = 0;
    ensure_cursor_visible(s);
    log_begin();
    put(b"wrap ");
    put(if s.wrap { b"on" } else { b"off" });
    put(b"\n");
    true
}

fn trigger_file_item(s: &mut State, item: usize) {
    s.menu_open = MENU_NONE;
    match item {
        0 => new_document(s),
        1 => open_picker(s, PK_OPEN),
        2 => {
            save_current(s);
        }
        3 => open_picker(s, PK_SAVE_AS),
        _ => {}
    }
}

fn trigger_edit_item(s: &mut State, item: usize) {
    s.menu_open = MENU_NONE;
    match item {
        0 => {
            undo(s);
        }
        1 => {
            redo(s);
        }
        2 => {
            cut_selection(s);
        }
        3 => {
            copy_selection(s);
        }
        4 => {
            paste_clipboard(s);
        }
        5 => {
            select_all(s);
        }
        _ => {}
    }
}

const CTX_WIDTH: i64 = 132;
const CTX_ROW_H: i64 = 24;
const CTX_PAD: i64 = 10;

fn open_context(s: &mut State, x: i64, y: i64) -> bool {
    s.context.set_items(&[
        (b"Cut", true),
        (b"Copy", true),
        (b"Paste", true),
        (b"Select All", s.len > 0),
    ]);
    let bounds = Rect::new(0, 0, win_w(), win_h());
    s.context
        .open_at(x, y, p(CTX_WIDTH), p(CTX_ROW_H), p(CTX_PAD), bounds);
    log_begin();
    put(b"menu open kind=context x=");
    put_u64(x as u64);
    put(b" y=");
    put_u64(y as u64);
    put(b" items=4\n");
    true
}

fn close_context(s: &mut State, reason: &[u8]) -> bool {
    if !s.context.open {
        return false;
    }
    s.context.close();
    log_begin();
    put(b"menu close reason=");
    put(reason);
    put(b"\n");
    true
}

fn trigger_context_item(s: &mut State, index: usize) -> bool {
    s.context.close();
    match index {
        0 => {
            log_begin();
            put(b"menu action=cut\n");
            cut_selection(s);
        }
        1 => {
            log_begin();
            put(b"menu action=copy\n");
            copy_selection(s);
        }
        2 => {
            log_begin();
            put(b"menu action=paste\n");
            paste_clipboard(s);
        }
        3 => {
            log_begin();
            put(b"menu action=select-all\n");
            select_all(s);
        }
        _ => {}
    }
    true
}

fn prompt_button_at(x: i64, y: i64) -> u8 {
    if sr(PROMPT_SAVE).contains(x, y) {
        1
    } else if sr(PROMPT_DISCARD).contains(x, y) {
        2
    } else if sr(PROMPT_CANCEL).contains(x, y) {
        3
    } else {
        0
    }
}

fn handle_prompt_click(s: &mut State, x: i64, y: i64) -> bool {
    let button = prompt_button_at(x, y);
    if button == 0 {
        return false;
    }
    match button {
        1 => {
            s.prompt = 0;
            log_begin();
            put(b"prompt-save\n");
            let saved = save_current(s);
            s.exit_after_save = saved || s.picker.active;
            true
        }
        2 => {
            s.prompt = 0;
            s.exit_after_save = false;
            log_begin();
            put(b"close-discard\n");
            s.exit_requested = true;
            true
        }
        3 => {
            s.prompt = 0;
            s.exit_after_save = false;
            log_begin();
            put(b"close-cancel\n");
            true
        }
        _ => false,
    }
}

fn picker_button_at(x: i64, y: i64) -> u8 {
    if sr(PICKER_PRIMARY).contains(x, y) {
        BTN_PRIMARY
    } else if sr(PICKER_CANCEL).contains(x, y) {
        BTN_CANCEL
    } else {
        BTN_NONE
    }
}

fn picker_row_at(pk: &Picker, x: i64, y: i64) -> Option<usize> {
    let list = sr(PICKER_LIST);
    if !list.contains(x, y) {
        return None;
    }
    let header = p(PICKER_HEADER_H);
    let pad = p(PICKER_PAD);
    let row_h = p(PICKER_ROW_H).max(1);
    let top = list.y + header + pad;
    if y < top {
        return None;
    }
    let row = ((y - top) / row_h) as usize;
    let visible = ((list.h - header - 2 * pad).max(row_h) / row_h).max(1) as usize;
    if row >= visible {
        return None;
    }
    let index = pk.scroll + row;
    if index < pk.count {
        Some(index)
    } else {
        None
    }
}

fn handle_picker_click(s: &mut State, x: i64, y: i64) -> bool {
    let button = picker_button_at(x, y);
    if button == BTN_PRIMARY {
        return picker_submit(s);
    }
    if button == BTN_CANCEL {
        picker_cancel(s);
        return true;
    }
    if s.picker.mode == PK_SAVE_AS && sr(PICKER_FIELD).contains(x, y) {
        return false;
    }
    if let Some(index) = picker_row_at(&s.picker, x, y) {
        return picker_click_entry(s, index);
    }
    false
}

fn handle_picker_key(s: &mut State, event: &sys::InputEvent) -> bool {
    let mods = event.mods;
    if event.code == 0x01 {
        picker_cancel(s);
        return true;
    }
    if s.picker.mode == PK_SAVE_AS {
        match event.code {
            0x1C => {
                picker_submit(s);
                return true;
            }
            0x0E => {
                s.picker.field.backspace();
                return true;
            }
            code => {
                if mods & sys::MOD_CTRL != 0 {
                    return false;
                }
                if let Some(character) = scancode_char(code, mods) {
                    if s.picker.field.push_char(character) {
                        return true;
                    }
                }
                return false;
            }
        }
    }
    // Open picker: Enter opens the selected file, Up/Down change selection.
    match event.code {
        0x1C => picker_submit(s),
        0x150 => {
            let pk = &mut s.picker;
            let next = pk.selected.map(|v| v + 1).unwrap_or(0).min(pk.count.saturating_sub(1));
            pk.selected = Some(next);
            true
        }
        0x148 => {
            let pk = &mut s.picker;
            let next = pk.selected.unwrap_or(0).saturating_sub(1);
            pk.selected = Some(next);
            true
        }
        _ => false,
    }
}

fn handle_right_click(s: &mut State, event: &sys::InputEvent) -> bool {
    if s.prompt != 0 || s.picker.active {
        return false;
    }
    let x = event.dx as i64;
    let y = event.dy as i64;
    if s.menu_open != MENU_NONE {
        s.menu_open = MENU_NONE;
    }
    if !text_rect().contains(x, y) {
        return close_context(s, b"outside-click");
    }
    if !s.sel_active {
        let offset = offset_for_hit(x, y, false);
        s.cursor = offset;
        s.anchor = offset;
        s.selecting = false;
        ensure_cursor_visible(s);
    }
    open_context(s, x, y)
}

fn handle_mouse_down(s: &mut State, event: &sys::InputEvent) -> bool {
    let x = event.dx as i64;
    let y = event.dy as i64;
    if s.prompt != 0 {
        return handle_prompt_click(s, x, y);
    }
    if s.picker.active {
        return handle_picker_click(s, x, y);
    }
    if s.context.open {
        if let Some(index) = s.context.row_at(x, y) {
            return trigger_context_item(s, index);
        }
        let _ = close_context(s, b"outside-click");
        return true;
    }
    if s.menu_open != MENU_NONE {
        let rect = sr(if s.menu_open == MENU_FILE {
            FILE_MENU
        } else {
            EDIT_MENU
        });
        if rect.contains(x, y) {
            let row = ((y - rect.y) / p(MENU_ROW_H).max(1)) as usize;
            if s.menu_open == MENU_FILE {
                if row < 4 {
                    trigger_file_item(s, row);
                    return true;
                }
            } else if row < 6 {
                trigger_edit_item(s, row);
                return true;
            }
        }
        s.menu_open = MENU_NONE;
        return true;
    }
    if sr(FILE_BTN).contains(x, y) {
        s.menu_open = if s.menu_open == MENU_FILE {
            MENU_NONE
        } else {
            MENU_FILE
        };
        return true;
    }
    if sr(EDIT_BTN).contains(x, y) {
        s.menu_open = if s.menu_open == MENU_EDIT {
            MENU_NONE
        } else {
            MENU_EDIT
        };
        return true;
    }
    if sr(WRAP_BTN).contains(x, y) {
        return wrap_toggle(s);
    }
    if text_rect().contains(x, y) {
        let offset = offset_for_hit(x, y, false);
        s.cursor = offset;
        s.anchor = offset;
        s.sel_active = false;
        s.selecting = true;
        ensure_cursor_visible(s);
        return true;
    }
    false
}

fn handle_mouse_move(s: &mut State, event: &sys::InputEvent) -> bool {
    let x = event.dx as i64;
    let y = event.dy as i64;
    if s.context.open {
        return s.context.hover_at(x, y);
    }
    if !s.selecting || s.prompt != 0 || s.picker.active {
        return false;
    }
    let offset = offset_for_hit(x, y, true);
    if offset != s.cursor {
        s.cursor = offset;
        s.sel_active = s.anchor != s.cursor;
        ensure_cursor_visible(s);
    }
    true
}

fn handle_mouse_up(s: &mut State, event: &sys::InputEvent) -> bool {
    if s.context.open || !s.selecting {
        return false;
    }
    let x = event.dx as i64;
    let y = event.dy as i64;
    let offset = offset_for_hit(x, y, true);
    s.cursor = offset;
    s.sel_active = s.anchor != s.cursor;
    s.selecting = false;
    ensure_cursor_visible(s);
    if let Some((start, end)) = selection_bounds(s) {
        log_begin();
        put(b"select start=");
        put_u64(start as u64);
        put(b" end=");
        put_u64(end as u64);
        put(b" bytes=");
        put_u64((end - start) as u64);
        put(b"\n");
        return true;
    }
    false
}

fn handle_wheel(s: &mut State, event: &sys::InputEvent) -> bool {
    let delta = (event.value as i64) * 3;
    if delta == 0 {
        return false;
    }
    if s.picker.active {
        let pk = &mut s.picker;
        let list_h = p(PICKER_LIST.h) - p(PICKER_HEADER_H) - 2 * p(PICKER_PAD);
        let row_h = p(PICKER_ROW_H).max(1);
        let visible = (list_h.max(row_h) / row_h).max(1) as usize;
        let max_scroll = pk.count.saturating_sub(visible);
        let next = (pk.scroll as i64 - delta).clamp(0, max_scroll as i64) as usize;
        if next != pk.scroll {
            pk.scroll = next;
            return true;
        }
        return false;
    }
    if s.prompt != 0 || s.menu_open != MENU_NONE {
        return false;
    }
    let total = total_rows(s);
    let max_scroll = total.saturating_sub(visible_rows());
    let next = (s.scroll_row as i64 - delta).clamp(0, max_scroll as i64) as usize;
    if next != s.scroll_row {
        s.scroll_row = next;
        return true;
    }
    false
}

fn handle_input(message: &sys::Message) -> bool {
    let event = decode_input(message);
    let s = st();
    match event.kind {
        sys::INPUT_KEY_DOWN => {
            if s.prompt != 0 {
                if event.code == 0x01 {
                    s.prompt = 0;
                    s.exit_after_save = false;
                    log_begin();
                    put(b"close-cancel\n");
                    return true;
                }
                return false;
            }
            if s.picker.active {
                return handle_picker_key(s, &event);
            }
            if s.context.open {
                let was_open = s.context.open;
                let result = s.context.handle_key(event.code);
                if result == MENU_KEY_ACTIVATE {
                    if let Some(index) = s.context.activation_index() {
                        return trigger_context_item(s, index);
                    }
                    return true;
                }
                if result == MENU_KEY_CONSUMED {
                    if was_open && !s.context.open {
                        log_begin();
                        put(b"menu close reason=escape\n");
                    }
                    return true;
                }
                if s.context.open {
                    let _ = close_context(s, b"key");
                }
            }
            if s.menu_open != MENU_NONE && event.code == 0x01 {
                s.menu_open = MENU_NONE;
                return true;
            }
            handle_key(s, &event)
        }
        sys::INPUT_MOUSE_DOWN => {
            if event.code == sys::MOUSE_RIGHT {
                return handle_right_click(s, &event);
            }
            if event.code != 0 {
                return false;
            }
            handle_mouse_down(s, &event)
        }
        sys::INPUT_MOUSE_MOVE => handle_mouse_move(s, &event),
        sys::INPUT_MOUSE_UP => {
            if event.code != 0 {
                return false;
            }
            handle_mouse_up(s, &event)
        }
        sys::INPUT_MOUSE_WHEEL => handle_wheel(s, &event),
        _ => false,
    }
}

fn handle_close(s: &mut State) -> bool {
    let _ = close_context(s, b"close");
    s.menu_open = MENU_NONE;
    if s.dirty {
        if s.prompt != 0 {
            return false;
        }
        s.picker.active = false;
        s.prompt = 1;
        s.exit_after_save = false;
        log_begin();
        put(b"close-request state=prompt dirty=yes\n");
        return true;
    }
    log_begin();
    put(b"close-request state=closing dirty=no\n");
    s.exit_requested = true;
    false
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

fn draw_button(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    rect: Rect,
    label: &[u8],
    active: bool,
) {
    let r = sr(rect);
    let fill = if active {
        theme.color_pressed
    } else {
        theme.color_button
    };
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_sm, fill);
    canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_sm, theme.color_border);
    let ty = r.y + (r.h - text::role_height(text::Role::Body)).max(0) / 2;
    text::draw_text_clipped(
        canvas,
        font,
        r.x + p(6),
        ty,
        label,
        font_scale(),
        theme.color_button_text,
        r,
    );
}

fn draw_text_area(canvas: &mut Canvas, font: &Font, theme: &Theme, s: &State) {
    let rect = text_rect();
    canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.color_field_bg);
    let old = canvas.clip();
    canvas.set_clip(rect);
    let cw = cell_w();
    let ch = cell_h();
    let fs = font_scale();
    let vis = visible_rows();
    let total = total_rows(s);
    let scroll = s.scroll_row.min(total.saturating_sub(1));
    let sel = selection_bounds(s);
    let mut row_index = scroll;
    let mut screen_row = 0usize;
    while screen_row < vis {
        let row = if row_index < total {
            row_at_index(s, row_index)
        } else {
            break;
        };
        let y = rect.y + screen_row as i64 * ch;
        let mut any_selected = false;
        if let Some((sel_start, sel_end)) = sel {
            let mut pos = row.start;
            while pos < row.end {
                let step = decode_len(&s.buf[..s.len], pos, row.end);
                if step == 0 {
                    break;
                }
                if pos < sel_end && pos + step > sel_start {
                    any_selected = true;
                    break;
                }
                pos += step;
            }
        }
        if any_selected {
            let mut pos = row.start;
            let mut col = 0usize;
            while pos < row.end {
                let step = decode_len(&s.buf[..s.len], pos, row.end);
                if step == 0 {
                    break;
                }
                if col >= s.h_scroll || s.wrap {
                    let cell_col = if s.wrap { col } else { col - s.h_scroll };
                    let x = rect.x + cell_col as i64 * cw;
                    let selected = match sel {
                        Some((sel_start, sel_end)) => pos < sel_end && pos + step > sel_start,
                        None => false,
                    };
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
                        &s.buf[pos..pos + step],
                        fs,
                        color,
                    );
                }
                pos += step;
                col += 1;
            }
        } else if row.end > row.start {
            let mut start_pos = row.start;
            let mut skip = if s.wrap { 0usize } else { s.h_scroll };
            while skip > 0 && start_pos < row.end {
                let step = decode_len(&s.buf[..s.len], start_pos, row.end);
                if step == 0 {
                    break;
                }
                start_pos += step;
                skip -= 1;
            }
            if start_pos < row.end {
                font::draw_text(
                    canvas,
                    font,
                    rect.x,
                    y,
                    &s.buf[start_pos..row.end],
                    fs,
                    theme.color_text,
                );
            }
        }
        if !row.has_next {
            break;
        }
        // Cursor on this row.
        if s.cursor >= row.start && s.cursor <= row.end {
            let at_wrap_boundary = s.cursor == row.end && row.has_next && row.next == row.end;
            if !at_wrap_boundary || s.cursor == row.start {
                let col = row_col_at(s, &row, s.cursor);
                let display_col = if s.wrap { col } else { col.saturating_sub(s.h_scroll) };
                if s.wrap || col >= s.h_scroll {
                    let x = rect.x + display_col as i64 * cw;
                    canvas.fill_rect(x, y, cw, ch, theme.color_cursor);
                    if s.cursor < row.end {
                        let step = decode_len(&s.buf[..s.len], s.cursor, row.end);
                        if step != 0 {
                            font::draw_text(
                                canvas,
                                font,
                                x,
                                y,
                                &s.buf[s.cursor..s.cursor + step],
                                fs,
                                theme.color_field_bg,
                            );
                        }
                    }
                }
            }
        }
        row_index += 1;
        screen_row += 1;
    }
    // Cursor on the final empty row (doc end / trailing newline).
    if screen_row < vis && s.cursor == s.len {
        let is_last_empty = total > 0 && {
            let last = row_at_index(s, total - 1);
            last.start == last.end && last.end == s.len
        };
        if is_last_empty && scroll + screen_row == total - 1 {
            let y = rect.y + screen_row as i64 * ch;
            canvas.fill_rect(rect.x, y, cw, ch, theme.color_cursor);
        }
    }
    canvas.set_clip(old);
}

fn draw_menus(canvas: &mut Canvas, font: &Font, theme: &Theme, s: &State) {
    // Menu bar background.
    let bar = Rect::new(0, 0, win_w(), p(MENU_H));
    canvas.fill_rect(bar.x, bar.y, bar.w, bar.h, theme.color_surface_alt);
    canvas.fill_rect(bar.x, bar.y + bar.h - 1, bar.w, 1, theme.color_border);
    draw_button(canvas, font, theme, FILE_BTN, b"File", s.menu_open == MENU_FILE);
    draw_button(canvas, font, theme, EDIT_BTN, b"Edit", s.menu_open == MENU_EDIT);
    let wrap_label: &[u8] = if s.wrap { b"Wrap: on" } else { b"Wrap: off" };
    draw_button(canvas, font, theme, WRAP_BTN, wrap_label, s.wrap);
    if s.menu_open == MENU_FILE {
        let r = sr(FILE_MENU);
        canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_sm, theme.color_surface);
        canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_sm, theme.color_border);
        let items: [&[u8]; 4] = [b"New", b"Open", b"Save", b"Save As"];
        let row_h = p(MENU_ROW_H);
        let mut index = 0usize;
        while index < items.len() {
            let y = r.y + index as i64 * row_h;
            text::draw_text_clipped(
                canvas,
                font,
                r.x + p(12),
                y + (row_h - text::role_height(text::Role::Body)).max(0) / 2,
                items[index],
                font_scale(),
                theme.color_text,
                r,
            );
            index += 1;
        }
    } else if s.menu_open == MENU_EDIT {
        let r = sr(EDIT_MENU);
        canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_sm, theme.color_surface);
        canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_sm, theme.color_border);
        let items: [&[u8]; 6] = [b"Undo", b"Redo", b"Cut", b"Copy", b"Paste", b"Select All"];
        let row_h = p(MENU_ROW_H);
        let mut index = 0usize;
        while index < items.len() {
            let y = r.y + index as i64 * row_h;
            text::draw_text_clipped(
                canvas,
                font,
                r.x + p(12),
                y + (row_h - text::role_height(text::Role::Body)).max(0) / 2,
                items[index],
                font_scale(),
                theme.color_text,
                r,
            );
            index += 1;
        }
    }
}

fn draw_status_bar(canvas: &mut Canvas, font: &Font, theme: &Theme, s: &State) {
    let bar = Rect::new(0, win_h() - p(STATUS_H), win_w(), p(STATUS_H));
    canvas.fill_rect(bar.x, bar.y, bar.w, bar.h, theme.color_surface_alt);
    canvas.fill_rect(bar.x, bar.y, bar.w, 1, theme.color_border);
    let (line, col) = line_col(s, s.cursor);
    let mut text = [0u8; 160];
    let mut len = 0usize;
    append_bytes(&mut text, &mut len, b"Ln ");
    append_u64(&mut text, &mut len, line as u64);
    append_bytes(&mut text, &mut len, b", Col ");
    append_u64(&mut text, &mut len, col as u64);
    append_bytes(&mut text, &mut len, b"   ");
    append_bytes(&mut text, &mut len, if s.crlf { b"CRLF" } else { b"LF" });
    append_bytes(&mut text, &mut len, b"   UTF-8   ");
    append_u64(&mut text, &mut len, s.len as u64);
    append_bytes(&mut text, &mut len, b" bytes");
    if s.readonly {
        append_bytes(&mut text, &mut len, b"   Read-only");
    }
    let ty = bar.y + (bar.h - text::role_height(text::Role::Body)).max(0) / 2;
    text::draw_text_clipped(
        canvas,
        font,
        bar.x + p(8),
        ty,
        &text[..len],
        font_scale(),
        if s.readonly {
            theme.color_text_muted
        } else {
            theme.color_text
        },
        bar,
    );
}

fn draw_picker(canvas: &mut Canvas, font: &Font, theme: &Theme, s: &State) {
    let r = sr(PICKER_RECT);
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_md, theme.color_surface);
    canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_md, theme.color_accent);
    let title: &[u8] = if s.picker.mode == PK_OPEN {
        b"Open file"
    } else {
        b"Save As"
    };
    text::draw_text_clipped(
        canvas,
        font,
        r.x + p(16),
        r.y + p(12),
        title,
        font_scale(),
        theme.color_text,
        r,
    );
    let list = sr(PICKER_LIST);
    canvas.fill_rounded_rect(list.x, list.y, list.w, list.h, theme.radius_sm, theme.color_list_bg);
    canvas.stroke_rounded_rect(list.x, list.y, list.w, list.h, theme.radius_sm, theme.color_border);
    let header_h = p(PICKER_HEADER_H);
    text::draw_text_clipped(
        canvas,
        font,
        list.x + p(12),
        list.y + (header_h - text::role_height(text::Role::Body)).max(0) / 2,
        b"Name",
        font_scale(),
        theme.color_text_muted,
        list,
    );
    canvas.fill_rect(list.x + p(8), list.y + header_h, list.w - 2 * p(8), 1, theme.color_border);
    let row_h = p(PICKER_ROW_H).max(1);
    let pad = p(PICKER_PAD);
    let top = list.y + header_h + pad;
    let visible = ((list.h - header_h - 2 * pad).max(row_h) / row_h).max(1) as usize;
    let pk = &s.picker;
    let old = canvas.clip();
    canvas.set_clip(list);
    let mut row = 0usize;
    while row < visible {
        let index = pk.scroll + row;
        if index >= pk.count {
            break;
        }
        let entry = pk.entries[index];
        let row_y = top + row as i64 * row_h;
        let selected = pk.selected == Some(index);
        if selected {
            canvas.fill_rect(list.x + pad, row_y, list.w - 2 * pad - p(8), row_h, theme.color_selection);
        }
        let color = if selected {
            theme.color_selection_text
        } else {
            theme.color_text
        };
        let ty = row_y + (row_h - text::role_height(text::Role::Body)).max(0) / 2;
        let name = entry.name_bytes();
        if entry.is_dir && name != b".." {
            let mut label = [0u8; NAME_MAX + 1];
            let count = name.len().min(NAME_MAX);
            label[..count].copy_from_slice(&name[..count]);
            label[count] = b'/';
            text::draw_text_clipped(
                canvas,
                font,
                list.x + pad + p(12),
                ty,
                &label[..count + 1],
                font_scale(),
                color,
                list,
            );
        } else {
            text::draw_text_clipped(
                canvas,
                font,
                list.x + pad + p(12),
                ty,
                name,
                font_scale(),
                color,
                list,
            );
        }
        row += 1;
    }
    canvas.set_clip(old);
    if pk.count > visible {
        let track_x = list.x + list.w - p(8);
        let track_y = list.y + header_h + pad;
        let track_h = (list.h - header_h - 2 * pad).max(1);
        canvas.fill_rect(track_x, track_y, p(4), track_h, theme.color_border);
        let thumb_h = ((track_h as usize * visible) / pk.count).max(p(8) as usize) as i64;
        let thumb_h = thumb_h.min(track_h);
        let max_scroll = pk.count.saturating_sub(visible).max(1);
        let travel = (track_h - thumb_h).max(0);
        let thumb_y = track_y + (travel * pk.scroll as i64) / max_scroll as i64;
        canvas.fill_rect(track_x, thumb_y, p(4), thumb_h, theme.color_accent);
    }
    if pk.mode == PK_SAVE_AS {
        let mut field = pk.field;
        field.rect = sr(PICKER_FIELD);
        field.draw(canvas, font, theme, true);
    }
    let primary_label: &[u8] = if pk.mode == PK_OPEN { b"Open" } else { b"Save" };
    draw_button(canvas, font, theme, PICKER_PRIMARY, primary_label, false);
    draw_button(canvas, font, theme, PICKER_CANCEL, b"Cancel", false);
}

fn draw_prompt(canvas: &mut Canvas, font: &Font, theme: &Theme, s: &State) {
    let r = sr(PROMPT_RECT);
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_md, theme.color_surface);
    canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, theme.radius_md, theme.color_accent);
    text::draw_text_clipped(
        canvas,
        font,
        r.x + p(20),
        r.y + p(18),
        b"Unsaved changes",
        font_scale(),
        theme.color_text,
        r,
    );
    let mut body = [0u8; 96];
    let mut len = 0usize;
    append_bytes(&mut body, &mut len, b"Save changes to ");
    append_bytes(&mut body, &mut len, s.filename_bytes());
    append_bytes(&mut body, &mut len, b"?");
    text::draw_text_clipped(
        canvas,
        font,
        r.x + p(20),
        r.y + p(56),
        &body[..len],
        font_scale(),
        theme.color_text,
        r,
    );
    text::draw_text_clipped(
        canvas,
        font,
        r.x + p(20),
        r.y + p(84),
        b"Save writes the current file.",
        font_scale(),
        theme.color_text_muted,
        r,
    );
    draw_button(canvas, font, theme, PROMPT_SAVE, b"Save", false);
    draw_button(canvas, font, theme, PROMPT_DISCARD, b"Don't save", false);
    draw_button(canvas, font, theme, PROMPT_CANCEL, b"Cancel", false);
}

fn draw_all(canvas: &mut Canvas, font: &Font, theme: &Theme) {
    canvas.clear(theme.color_surface);
    let s = st();
    draw_text_area(canvas, font, theme, s);
    draw_menus(canvas, font, theme, s);
    draw_status_bar(canvas, font, theme, s);
    // Small status message line above the status bar when set.
    if s.status_len != 0 {
        let mut msg = [0u8; 160];
        let count = s.status_len.min(msg.len());
        msg[..count].copy_from_slice(&s.status[..count]);
        let rect = Rect::new(0, win_h() - p(STATUS_H) - p(20), win_w(), p(20));
        canvas.fill_rect(rect.x, rect.y, rect.w, rect.h, theme.color_surface_alt);
        text::draw_text_clipped(
            canvas,
            font,
            rect.x + p(8),
            rect.y + (rect.h - text::role_height(text::Role::Body)).max(0) / 2,
            &msg[..count],
            font_scale(),
            theme.color_text,
            rect,
        );
    }
    if s.context.open {
        let ctx = s.context;
        ctx.draw(canvas, font, theme);
    }
    if s.picker.active {
        draw_picker(canvas, font, theme, s);
    }
    if s.prompt != 0 {
        draw_prompt(canvas, font, theme, s);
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

fn update_title(client: &WindowClient) {
    let s = st();
    let mut title = [0u8; 32];
    let name_len = s.filename_len.min(24);
    title[..name_len].copy_from_slice(&s.filename[..name_len]);
    let mut len = name_len;
    if s.dirty && len + 2 <= 32 {
        title[len] = b' ';
        title[len + 1] = b'*';
        len += 2;
    }
    let _ = client.set_title(&title[..len]);
    log_title(s);
    s.title_dirty = false;
}

fn log_layout(font: &Font) {
    log_begin();
    put(b"layout scale=");
    put_u64(scale::percent() as u64);
    put(b" window=");
    put_u64(win_w() as u64);
    put(b"x");
    put_u64(win_h() as u64);
    put(b" clipped=no font=");
    put(if font.is_valid() { b"yes" } else { b"no" });
    put(b"\n");
}

fn log_ready(font: &Font) {
    let _ = font;
    let s = st();
    log_begin();
    put(b"ready window=1 w=");
    put_u64(win_w() as u64);
    put(b" h=");
    put_u64(win_h() as u64);
    put(b" scale=");
    put_u64(scale::percent() as u64);
    put(b" font=");
    put(if font.is_valid() { b"yes" } else { b"no" });
    put(b" wrap=");
    put(if s.wrap { b"on" } else { b"off" });
    put(b" max-bytes=");
    put_u64(MAX_FILE as u64);
    put(b"\n");
}

fn close_now(client: &mut WindowClient) -> ! {
    let ret = client.destroy_and_release();
    log_begin();
    put(b"window-destroy ret=");
    put_i64(ret);
    put(b"\n");
    sys::exit(0);
}

fn run_editor(arg_path: &[u8]) -> ! {
    scale::set_percent(scale::from_sysinfo());
    // SAFETY: single-threaded process; first write to the uninitialised slot.
    unsafe {
        core::ptr::addr_of_mut!(STATE).write(core::mem::MaybeUninit::new(State::empty()));
    }
    {
        let s = st();
        s.filename[..8].copy_from_slice(b"Untitled");
        s.filename_len = 8;
        s.saved_hash = hash_bytes(&[]);
        s.wrap = true;
    }
    let mut client = match WindowClient::create_default(WINDOW_ID, TITLE, true) {
        Ok(client) => client,
        Err(code) => {
            log_begin();
            put(b"create-failed ret=");
            put_i64(code);
            put(b"\n");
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
    let mut theme = theme::DARK.scaled(scale::percent());
    let _ = clipboard::init();
    {
        let pk_field = &mut st().picker.field;
        pk_field.rect = sr(PICKER_FIELD);
    }
    log_layout(&font);
    if !arg_path.is_empty() {
        open_path(st(), arg_path);
    } else {
        log_begin();
        put(b"new title=Untitled\n");
        log_status(st());
    }
    update_title(&client);
    redraw(&mut client, &font, &theme);
    log_ready(&font);

    loop {
        // SAFETY: single-threaded user process.
        if st().title_dirty {
            update_title(&client);
        }
        if st().exit_requested {
            close_now(&mut client);
        }
        if st().exit_after_save && !st().picker.active && st().prompt == 0 {
            log_begin();
            put(b"close-save result=ok\n");
            close_now(&mut client);
        }
        let mut first = sys::Message::EMPTY;
        let mut fade_timeout = false;
        let result = if st().context.fade_active(&theme, sys::clock_ns()) {
            let deadline = sys::clock_ns().saturating_add(motion::FRAME_NS);
            let r = client.recv_until_ns(&mut first, deadline);
            if r == ui::app::RECV_TIMEOUT {
                fade_timeout = true;
                0
            } else {
                r
            }
        } else {
            client.recv(&mut first)
        };
        if result != 0 {
            log_begin();
            put(b"recv-error ret=");
            put_i64(result);
            put(b"\n");
            sys::exit(4);
        }
        if fade_timeout {
            redraw(&mut client, &font, &theme);
            continue;
        }
        // Drain every pending message first, then redraw once for the whole
        // burst and send a single merged damage rectangle.
        let mut dirty = false;
        client.drain_pending(Some(&first), &mut |message| {
            if message.kind == sys::MSG_PEER_GONE {
                log_begin();
                put(b"peer-gone\n");
                sys::exit(5);
            }
            if message.kind == sys::MSG_ACK {
                return false;
            }
            if message.kind == sys::MSG_WINDOW_CLOSE {
                // Acknowledge the close request so the compositor cancels its
                // timeout; the client owns the close and either exits now or
                // shows the Save / Don't save / Cancel prompt for as long as
                // the user needs. Cancel leaves the window open.
                let _ = client.ack_close();
                if handle_close(st()) {
                    dirty = true;
                }
            } else if message.kind == sys::MSG_INPUT {
                if handle_input(message) {
                    dirty = true;
                }
                // Stop applying the burst once the app asks to exit.
                if st().exit_requested
                    || (st().exit_after_save && !st().picker.active && st().prompt == 0)
                {
                    return true;
                }
            } else if message.kind == sys::MSG_POPUP_DISMISS {
                if close_context(st(), b"focus-lost") {
                    dirty = true;
                }
            } else if message.kind == sys::MSG_CLIPBOARD_DATA {
                if apply_clipboard_data(st(), message) {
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
                theme = theme::resolved(message.arg0, message.arg1 as usize).scaled(scale::percent());
                let token = theme::accent_token(message.arg1 as usize);
                log_begin();
                put(b"theme name=");
                put(theme.name.as_bytes());
                put(b" accent=");
                put(token.name.as_bytes());
                put(b"\n");
                dirty = true;
            }
            false
        });
        if dirty {
            redraw(&mut client, &font, &theme);
        }
    }
}

#[no_mangle]
pub extern "C" fn user_main(args_ptr: u64, argc_hint: u64) -> ! {
    let mut path = [0u8; PATH_MAX];
    let mut path_len = 0usize;
    // SAFETY: the kernel supplies the fixed read-only argument page and argc
    // when this ELF is spawned through SYS_SPAWN.
    unsafe {
        if let Ok(parsed) = args::Args::new(args_ptr, argc_hint) {
            if parsed.len() > 0 {
                if let Some(first) = parsed.get(0) {
                    let count = first.len().min(PATH_MAX - 1);
                    path[..count].copy_from_slice(&first[..count]);
                    path_len = count;
                }
            }
        }
    }
    run_editor(&path[..path_len])
}
