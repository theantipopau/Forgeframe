//! Forgeframe M4E Files app (`/disk/bin/files`).
//!
//! A toolkit file manager over the VFS: sidebar for `/disk` and `/ram`, a
//! breadcrumb path, a details list (name, type, size), a status bar with the
//! item count, and copy/rename/delete/new-folder actions on `/disk`.
//!
//! No threads or helper processes are used. Directory scanning, file-size
//! reads and copy chunks are bounded: each event-loop iteration reads at most
//! one directory entry, at most 64 KiB of size-probe data, or one 4 KiB copy
//! chunk (at most one copy chunk per timer tick). To keep the compositor's
//! 8-message channel far from full during continuous progress, the app sends
//! one combined bounding-rectangle buffer update per redraw, keeps at most one
//! update in flight, and consumes its ACK before sending the next; while work
//! remains it waits on channel messages or a wakeable tick so input stays
//! responsive. Partial files are unlinked on cancel or error.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;
#[path = "file_assoc.rs"]
mod file_assoc;
#[path = "ui/mod.rs"]
mod ui;

use core::arch::global_asm;
use ui::app::{DamageList, WindowClient};
use ui::draw::{Canvas, Rect};
use ui::font::{self, Font};
use ui::icons;
use ui::motion;
use ui::scale;
use ui::text;
use ui::ui_font_loader;
use ui::icon_loader;
use ui::theme::{self, Theme};
use ui::widgets::{
    Button, ButtonState, ContextMenu, TextField, MENU_KEY_ACTIVATE, MENU_KEY_CONSUMED,
};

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

const WIDTH: i64 = 512;
const HEIGHT: i64 = 384;
const WINDOW_ID: u64 = 1;
const WIN_X: i64 = 80;
const WIN_Y: i64 = 48;
const TITLE: &[u8] = b"Files";

const MAX_ENTRIES: usize = 64;
const MAX_NAME: usize = 96;
const PATH_MAX: usize = 128;
const HISTORY_MAX: usize = 12;
const NAME_UNIT_LIMIT: usize = 63;
const COPY_CHUNK: usize = 4096;
const COPY_DEPTH: usize = 6;
const COPY_TREE_ENTRIES: u32 = 128;

const LIST_X: i64 = 112;
const LIST_Y: i64 = 74;
const LIST_W: i64 = 392;
const LIST_H: i64 = 264;
const ROW_H: i64 = 24;
const HEADER_H: i64 = 24;
const VISIBLE_ROWS: usize = 10;

const BACK_RECT: Rect = Rect::new(8, 8, 28, 26);
const FORWARD_RECT: Rect = Rect::new(40, 8, 28, 26);
const UP_RECT: Rect = Rect::new(72, 8, 36, 26);
const CRUMB_RECT: Rect = Rect::new(116, 8, 236, 26);
const SEARCH_RECT: Rect = Rect::new(356, 8, 148, 26);
const NEW_RECT: Rect = Rect::new(8, 40, 52, 26);
const NEW_ARROW_RECT: Rect = Rect::new(60, 40, 16, 26);
const CUT_RECT: Rect = Rect::new(78, 40, 46, 26);
const COPY_RECT: Rect = Rect::new(126, 40, 54, 26);
const PASTE_RECT: Rect = Rect::new(182, 40, 62, 26);
const RENAME_RECT: Rect = Rect::new(246, 40, 70, 26);
const DELETE_RECT: Rect = Rect::new(318, 40, 70, 26);
const SORT_RECT: Rect = Rect::new(390, 40, 54, 26);
const VIEW_RECT: Rect = Rect::new(446, 40, 54, 26);
const RESTORE_RECT: Rect = Rect::new(8, 40, 80, 26);
const EMPTY_RECT: Rect = Rect::new(92, 40, 64, 26);
const RECYCLE_DELETE_RECT: Rect = Rect::new(160, 40, 70, 26);
const DISK_ITEM_RECT: Rect = Rect::new(12, 104, 88, 30);
const RAM_ITEM_RECT: Rect = Rect::new(12, 138, 88, 30);
const RECYCLE_ITEM_RECT: Rect = Rect::new(12, 172, 88, 30);
const STATUS_RECT: Rect = Rect::new(8, 344, 496, 32);
const MODAL_RECT: Rect = Rect::new(76, 106, 360, 172);
const MODAL_FIELD_RECT: Rect = Rect::new(96, 178, 320, 28);
const MODAL_CONFIRM_RECT: Rect = Rect::new(196, 226, 96, 28);
const MODAL_CANCEL_RECT: Rect = Rect::new(304, 226, 96, 28);
const PROPS_RECT: Rect = Rect::new(52, 58, 408, 228);

const RECYCLE_DIR: &[u8] = b"/disk/$RECYCLE.BIN";
const RECYCLE_INDEX: &[u8] = b"/disk/$RECYCLE.BIN/INDEX.TXT";
const RECYCLE_INDEX_NAME: &[u8] = b"INDEX.TXT";
const MAX_RECYCLE: usize = 32;

const ICON_CUT: usize = 18;
const ICON_COPY: usize = 19;
const ICON_PASTE: usize = 20;
const ICON_RENAME: usize = 21;
const ICON_DELETE: usize = 22;
const ICON_SORT: usize = 23;
const ICON_VIEW: usize = 24;
const ICON_RECYCLE: usize = 26;

/// Scale a logical 100 percent length to the active display scale.
fn p(value: i64) -> i64 {
    scale::px(value)
}

fn srect(rect: Rect) -> Rect {
    Rect::new(p(rect.x), p(rect.y), p(rect.w), p(rect.h))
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

fn list_x() -> i64 {
    p(LIST_X)
}
fn list_y() -> i64 {
    p(LIST_Y)
}
fn list_w() -> i64 {
    (win_w() - p(116)).max(p(LIST_W))
}
fn list_h() -> i64 {
    (win_h() - p(74) - p(46)).max(p(80))
}
fn visible_rows() -> usize {
    (((list_h() - header_h()).max(row_h())) / row_h().max(1)).clamp(1, 32) as usize
}
fn row_h() -> i64 {
    p(ROW_H)
}
fn header_h() -> i64 {
    p(HEADER_H)
}

fn back_rect() -> Rect {
    srect(BACK_RECT)
}
fn forward_rect() -> Rect {
    srect(FORWARD_RECT)
}
fn up_rect() -> Rect {
    srect(UP_RECT)
}
fn crumb_rect() -> Rect {
    srect(CRUMB_RECT)
}
fn search_rect() -> Rect {
    srect(SEARCH_RECT)
}
/// Stretch command-bar button geometry with the window width so labels have
/// room when the window is wide; at the base 512 logical width this is 1:1.
fn action_rect(base: Rect) -> Rect {
    let base_w = p(WIDTH).max(1);
    let extra = (win_w() - base_w).max(0);
    let x = base.x + (extra * base.x) / base_w;
    let w = base.w + (extra * base.w) / base_w;
    Rect::new(x, base.y, w.max(p(16)), base.h)
}

fn cmd_icon_only() -> bool {
    win_w() < p(620)
}

fn new_rect() -> Rect {
    action_rect(srect(NEW_RECT))
}
fn new_arrow_rect() -> Rect {
    action_rect(srect(NEW_ARROW_RECT))
}
fn cut_rect() -> Rect {
    action_rect(srect(CUT_RECT))
}
fn copy_rect() -> Rect {
    action_rect(srect(COPY_RECT))
}
fn paste_rect() -> Rect {
    action_rect(srect(PASTE_RECT))
}
fn rename_rect() -> Rect {
    action_rect(srect(RENAME_RECT))
}
fn delete_rect() -> Rect {
    action_rect(srect(DELETE_RECT))
}
fn sort_rect() -> Rect {
    action_rect(srect(SORT_RECT))
}
fn view_rect() -> Rect {
    action_rect(srect(VIEW_RECT))
}

fn restore_rect() -> Rect {
    action_rect(srect(RESTORE_RECT))
}

fn empty_rect() -> Rect {
    action_rect(srect(EMPTY_RECT))
}

fn recycle_delete_rect() -> Rect {
    action_rect(srect(RECYCLE_DELETE_RECT))
}
fn disk_item_rect() -> Rect {
    srect(DISK_ITEM_RECT)
}
fn ram_item_rect() -> Rect {
    srect(RAM_ITEM_RECT)
}
fn recycle_item_rect() -> Rect {
    srect(RECYCLE_ITEM_RECT)
}
fn props_rect() -> Rect {
    srect(PROPS_RECT)
}
fn status_rect() -> Rect {
    Rect::new(p(8), win_h() - p(40), win_w() - p(16), p(32))
}
fn modal_rect() -> Rect {
    srect(MODAL_RECT)
}
fn modal_field_rect() -> Rect {
    srect(MODAL_FIELD_RECT)
}
fn modal_confirm_rect() -> Rect {
    srect(MODAL_CONFIRM_RECT)
}
fn modal_cancel_rect() -> Rect {
    srect(MODAL_CANCEL_RECT)
}

const BTN_NONE: u8 = 0;
const BTN_BACK: u8 = 1;
const BTN_FORWARD: u8 = 2;
const BTN_UP: u8 = 3;
const BTN_NEW_FOLDER: u8 = 4;
const BTN_COPY: u8 = 5;
const BTN_RENAME: u8 = 6;
const BTN_DELETE: u8 = 7;
const BTN_CONFIRM: u8 = 8;
const BTN_CANCEL: u8 = 9;
const BTN_CUT: u8 = 10;
const BTN_PASTE: u8 = 11;
const BTN_SORT: u8 = 12;
const BTN_VIEW: u8 = 13;
const BTN_RESTORE: u8 = 14;
const BTN_EMPTY: u8 = 15;
const BTN_NEW_ARROW: u8 = 16;

const P_NONE: u8 = 0;
const P_NEW_FOLDER: u8 = 1;
const P_RENAME: u8 = 2;
const P_COPY: u8 = 3;
const P_DELETE: u8 = 4;
const P_CLOSE: u8 = 5;
const P_PROPERTIES: u8 = 6;
const P_NEW_FILE: u8 = 7;
const P_EMPTY: u8 = 8;

const MK_NONE: u8 = 0;
const MK_ITEM: u8 = 1;
const MK_EMPTY: u8 = 2;
const MK_NEW: u8 = 3;
const MK_SORT: u8 = 4;
const MK_VIEW: u8 = 5;
const MK_RECYCLE: u8 = 6;
const MK_EMPTY_RECYCLE: u8 = 7;

const CLIP_NONE: u8 = 0;
const CLIP_COPY: u8 = 1;
const CLIP_CUT: u8 = 2;

const D_TOOLBAR: u8 = 1;
const D_ACTIONS: u8 = 2;
const D_SIDEBAR: u8 = 4;
const D_LIST: u8 = 8;
const D_STATUS: u8 = 16;
const D_MODAL: u8 = 32;
const D_FULL: u8 = 64;
const D_ACK: u8 = 128;

const MAX_FIELD_CHARS: usize = 64;

#[derive(Clone, Copy)]
struct Path {
    bytes: [u8; PATH_MAX],
    len: usize,
}

impl Path {
    const EMPTY: Self = Self {
        bytes: [0; PATH_MAX],
        len: 0,
    };

    fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

const TYPE_FILE: u8 = 0;
const TYPE_TEXT: u8 = 1;
const TYPE_PROGRAM: u8 = 2;

#[derive(Clone, Copy)]
struct Entry {
    name: [u8; MAX_NAME],
    name_len: usize,
    size: u64,
    state: u8,
    is_dir: bool,
    type_kind: u8,
    modified_dos: u64,
    created_dos: u64,
    accessed_dos: u64,
    attributes: u64,
    stored: [u8; 24],
    stored_len: usize,
}

impl Entry {
    const EMPTY: Self = Self {
        name: [0; MAX_NAME],
        name_len: 0,
        size: 0,
        state: 0,
        is_dir: false,
        type_kind: TYPE_FILE,
        modified_dos: 0,
        created_dos: 0,
        accessed_dos: 0,
        attributes: 0,
        stored: [0; 24],
        stored_len: 0,
    };

    fn name_bytes(&self) -> &[u8] {
        &self.name[..self.name_len]
    }
}

#[derive(Clone, Copy)]
struct RecycleRec {
    stored: [u8; 24],
    stored_len: usize,
    is_dir: bool,
    orig: [u8; PATH_MAX],
    orig_len: usize,
    time: [u8; 24],
    time_len: usize,
}

impl RecycleRec {
    const EMPTY: Self = Self {
        stored: [0; 24],
        stored_len: 0,
        is_dir: false,
        orig: [0; PATH_MAX],
        orig_len: 0,
        time: [0; 24],
        time_len: 0,
    };
}

struct State {
    field: TextField,
    address_field: TextField,
    search_field: TextField,
    address_focused: bool,
    search_focused: bool,
    prompt_permanent: bool,
    new_file_prompt: bool,
    menu_kind: u8,
    view_mode: u8,
    sort_mode: u8,
    all_selected: bool,
    clip_mode: u8,
    clip_name: [u8; MAX_NAME],
    clip_name_len: usize,
    clip_path: [u8; PATH_MAX],
    clip_path_len: usize,
    clip_size: u64,
    clip_is_dir: bool,
    copy_src_name: [u8; MAX_NAME],
    copy_src_name_len: usize,
    copy_src_path: [u8; PATH_MAX],
    copy_src_path_len: usize,
    recycle_records: [RecycleRec; MAX_RECYCLE],
    recycle_count: usize,
    props_type: [u8; 48],
    props_type_len: usize,
    props_location: [u8; PATH_MAX],
    props_location_len: usize,
    props_created: [u8; 24],
    props_created_len: usize,
    props_modified: [u8; 24],
    props_modified_len: usize,
    props_accessed: [u8; 24],
    props_accessed_len: usize,
    path: Path,
    entries: [Entry; MAX_ENTRIES],
    entry_count: usize,
    selected: Option<usize>,
    scroll: usize,
    hover_row: Option<usize>,
    hover_btn: u8,
    prompt: u8,
    prompt_index: usize,
    copy_active: bool,
    copy_src_fd: u64,
    copy_dst_fd: u64,
    copy_total: u64,
    copy_bytes: u64,
    copy_chunks: u32,
    copy_start_tick: u64,
    copy_dest_name: [u8; MAX_NAME],
    copy_dest_name_len: usize,
    copy_dest_path: [u8; PATH_MAX],
    copy_dest_path_len: usize,
    copy_is_dir: bool,
    copy_dir_depth: usize,
    copy_dir_rel: [[u8; PATH_MAX]; COPY_DEPTH],
    copy_dir_rel_len: [usize; COPY_DEPTH],
    copy_dir_index: [u64; COPY_DEPTH],
    undo_available: bool,
    undo_name: [u8; MAX_NAME],
    undo_name_len: usize,
    undo_stored: [u8; 24],
    undo_stored_len: usize,
    undo_orig: [u8; PATH_MAX],
    undo_orig_len: usize,
    context: ContextMenu,
    props_name: [u8; MAX_NAME],
    props_name_len: usize,
    props_kind: u8,
    props_size: u64,
    list_fd: u64,
    scan_index: u64,
    scan_done: bool,
    stat_index: usize,
    stat_fd: u64,
    listing_active: bool,
    back: [Path; HISTORY_MAX],
    back_count: usize,
    forward: [Path; HISTORY_MAX],
    forward_count: usize,
    last_click_index: Option<usize>,
    last_click_ticks: u64,
    children: [u64; 2],
    status: [u8; 160],
    status_len: usize,
}

impl State {
    const fn empty() -> Self {
        Self {
            field: TextField::new(MODAL_FIELD_RECT, b"Name"),
            address_field: TextField::new(CRUMB_RECT, b"Type a path").with_max_chars(256),
            search_field: TextField::new(SEARCH_RECT, b"Search").with_max_chars(256),
            address_focused: false,
            search_focused: false,
            prompt_permanent: false,
            new_file_prompt: false,
            menu_kind: MK_NONE,
            view_mode: 0,
            sort_mode: 0,
            all_selected: false,
            clip_mode: CLIP_NONE,
            clip_name: [0; MAX_NAME],
            clip_name_len: 0,
            clip_path: [0; PATH_MAX],
            clip_path_len: 0,
            clip_size: 0,
            clip_is_dir: false,
            copy_src_name: [0; MAX_NAME],
            copy_src_name_len: 0,
            copy_src_path: [0; PATH_MAX],
            copy_src_path_len: 0,
            recycle_records: [RecycleRec::EMPTY; MAX_RECYCLE],
            recycle_count: 0,
            props_type: [0; 48],
            props_type_len: 0,
            props_location: [0; PATH_MAX],
            props_location_len: 0,
            props_created: [0; 24],
            props_created_len: 0,
            props_modified: [0; 24],
            props_modified_len: 0,
            props_accessed: [0; 24],
            props_accessed_len: 0,
            path: Path::EMPTY,
            entries: [Entry::EMPTY; MAX_ENTRIES],
            entry_count: 0,
            selected: None,
            scroll: 0,
            hover_row: None,
            hover_btn: BTN_NONE,
            prompt: P_NONE,
            prompt_index: 0,
            copy_active: false,
            copy_src_fd: 0,
            copy_dst_fd: 0,
            copy_total: 0,
            copy_bytes: 0,
            copy_chunks: 0,
            copy_start_tick: 0,
            copy_dest_name: [0; MAX_NAME],
            copy_dest_name_len: 0,
            copy_dest_path: [0; PATH_MAX],
            copy_dest_path_len: 0,
            copy_is_dir: false,
            copy_dir_depth: 0,
            copy_dir_rel: [[0; PATH_MAX]; COPY_DEPTH],
            copy_dir_rel_len: [0; COPY_DEPTH],
            copy_dir_index: [0; COPY_DEPTH],
            undo_available: false,
            undo_name: [0; MAX_NAME],
            undo_name_len: 0,
            undo_stored: [0; 24],
            undo_stored_len: 0,
            undo_orig: [0; PATH_MAX],
            undo_orig_len: 0,
            context: ContextMenu::new(),
            props_name: [0; MAX_NAME],
            props_name_len: 0,
            props_kind: 0,
            props_size: 0,
            list_fd: 0,
            scan_index: 0,
            scan_done: false,
            stat_index: 0,
            stat_fd: 0,
            listing_active: false,
            back: [Path::EMPTY; HISTORY_MAX],
            back_count: 0,
            forward: [Path::EMPTY; HISTORY_MAX],
            forward_count: 0,
            last_click_index: None,
            last_click_ticks: 0,
            children: [0; 2],
            status: [0; 160],
            status_len: 0,
        }
    }
}

static mut STATE: State = State::empty();
static mut IO_BUF: [u8; 4096] = [0; 4096];
static mut NAME_SCRATCH: [u8; 256] = [0; 256];
static mut INDEX_SCRATCH: [u8; 4096] = [0; 4096];
static mut CONFIRM_A: [u8; PATH_MAX] = [0; PATH_MAX];
static mut CONFIRM_B: [u8; PATH_MAX] = [0; PATH_MAX];
static mut CONFIRM_C: [u8; PATH_MAX] = [0; PATH_MAX];
static mut CONFIRM_NAME: [u8; MAX_NAME] = [0; MAX_NAME];
static mut CONFIRM_ENTRY: Entry = Entry::EMPTY;
static mut CONFIRM_REC: RecycleRec = RecycleRec::EMPTY;
static mut LOG_BUF: [u8; 512] = [0; 512];
static mut THEME: Theme = theme::DARK;

#[inline(never)]
fn init_theme() {
    let resolved = theme::DARK.scaled(scale::percent());
    // SAFETY: single-threaded user process; written once at startup.
    unsafe {
        *core::ptr::addr_of_mut!(THEME) = resolved;
    }
}

fn theme_ref() -> &'static Theme {
    // SAFETY: single-threaded user process; initialised before drawing.
    unsafe { &*core::ptr::addr_of!(THEME) }
}

fn theme_mut() -> &'static mut Theme {
    // SAFETY: single-threaded user process; only the app main loop mutates it.
    unsafe { &mut *core::ptr::addr_of_mut!(THEME) }
}

static mut LOG_LEN: usize = 0;
static mut CLOSE_REQUESTED: bool = false;
static mut SEARCH_LOG_PENDING: bool = false;

fn search_changed() {
    // SAFETY: single-threaded user process.
    unsafe {
        *core::ptr::addr_of_mut!(SEARCH_LOG_PENDING) = true;
    }
    clamp_filter_state();
}
static mut COPY_SCAN_DIR: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_SCAN_CHILD: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_ROOT_SRC: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_ROOT_DST: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_DIR_SRC: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_DIR_DST: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_CHILD_SRC: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_CHILD_DST: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_REL_TMP: [u8; PATH_MAX] = [0; PATH_MAX];
static mut COPY_NAME_TMP: [u8; MAX_NAME] = [0; MAX_NAME];

fn st() -> &'static mut State {
    // SAFETY: single-threaded user process; callers take short borrows.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

fn io_buf() -> &'static mut [u8; 4096] {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(IO_BUF) }
}

fn file_icons() -> &'static icons::IconAtlas {
    icons::active()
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
        put(&[digits[count]]);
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

fn put_quoted(bytes: &[u8]) {
    put(b"\"");
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte >= 0x20 && byte < 0x7f {
            put(&[byte]);
        } else {
            put(b"?");
        }
        index += 1;
    }
    put(b"\"");
}

fn log_begin() {
    put(b"FORGEFRAME: m4e files ");
}

fn log_ready() {
    log_begin();
    put(b"ready window=1 w=");
    put_u64(win_w() as u64);
    put(b" h=");
    put_u64(win_h() as u64);
    put(b" title=Files\r\n");
}

fn log_layout() {
    let w = win_w();
    let h = win_h();
    let mut clipped = false;
    let checks = [
        back_rect(),
        forward_rect(),
        up_rect(),
        crumb_rect(),
        search_rect(),
        new_rect(),
        new_arrow_rect(),
        cut_rect(),
        copy_rect(),
        paste_rect(),
        rename_rect(),
        delete_rect(),
        sort_rect(),
        view_rect(),
        disk_item_rect(),
        ram_item_rect(),
        recycle_item_rect(),
        status_rect(),
        modal_rect(),
        modal_field_rect(),
        modal_confirm_rect(),
        modal_cancel_rect(),
        props_rect(),
    ];
    let mut i = 0usize;
    while i < checks.len() {
        let r = checks[i];
        if r.x < 0 || r.y < 0 || r.x + r.w > w || r.y + r.h > h || r.w <= 0 || r.h <= 0 {
            clipped = true;
        }
        i += 1;
    }
    if list_x() < 0
        || list_y() < 0
        || list_x() + list_w() > w
        || list_y() + list_h() > h
        || list_y() + header_h() + row_h() > list_y() + list_h() + p(1)
    {
        clipped = true;
    }
    put(b"FORGEFRAME: m4f files layout scale=");
    put_u64(scale::percent() as u64);
    put(b" window=");
    put_u64(w as u64);
    put(b"x");
    put_u64(h as u64);
    put(b" at=");
    put_i64(unsafe { *core::ptr::addr_of!(WIN_X_PX) });
    put(b",");
    put_i64(unsafe { *core::ptr::addr_of!(WIN_Y_PX) });
    put(b" clipped=");
    put(if clipped { b"yes" } else { b"no" });
    put(b" cmd-mode=");
    put(if cmd_icon_only() { b"icons" } else { b"labels" });
    put(b"\r\n");
}

fn log_icons() {
    let set = file_icons();
    put(b"FORGEFRAME: icons result=");
    if set.is_valid() {
        put(b"ok icons=");
        put_u64(set.icon_count() as u64);
        put(b" glyphs=");
        put_u64(set.glyph_count() as u64);
        put(b" bytes=");
        put_u64(set.byte_len() as u64);
    } else {
        put(b"invalid reason=");
        put(set.reason().as_bytes());
    }
    put(b"\r\n");
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn starts_with(bytes: &[u8], prefix: &[u8]) -> bool {
    bytes.len() >= prefix.len() && &bytes[..prefix.len()] == prefix
}

fn eq_ignore_ascii(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0usize;
    while index < a.len() {
        if a[index].to_ascii_lowercase() != b[index].to_ascii_lowercase() {
            return false;
        }
        index += 1;
    }
    true
}

fn path_is_disk(path: &[u8]) -> bool {
    path == b"/disk" || starts_with(path, b"/disk/")
}

fn path_is_ram(path: &[u8]) -> bool {
    path == b"/ram" || starts_with(path, b"/ram/")
}

fn current_is_disk() -> bool {
    path_is_disk(st().path.as_slice())
}

fn make_child_path(parent: &[u8], name: &[u8], out: &mut [u8; PATH_MAX]) -> Option<usize> {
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

fn current_path_into(out: &mut [u8; PATH_MAX]) -> usize {
    let path = st().path;
    out[..path.len].copy_from_slice(path.as_slice());
    path.len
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

fn reason_text(reason: &str) -> &'static [u8] {
    match reason {
        "empty-name" => b"Name cannot be empty",
        "reserved-name" => b"Reserved device name",
        "name-too-long" => b"Name is too long",
        "path-too-long" => b"Path is too long",
        _ => b"Invalid name",
    }
}

fn set_invalid_status(reason: &str) {
    let prefix = b"Invalid name: ";
    let text = reason_text(reason);
    let s = st();
    let mut len = prefix.len();
    s.status[..len].copy_from_slice(prefix);
    let mut index = 0usize;
    while index < text.len() && len < s.status.len() {
        s.status[len] = text[index];
        len += 1;
        index += 1;
    }
    s.status_len = len;
}

fn log_invalid_name(name: &[u8], reason: &str) {
    log_begin();
    put(b"invalid-name name=");
    put_quoted(name);
    put(b" reason=");
    put(reason.as_bytes());
    put(b"\r\n");
}

fn validate_name(name: &[u8]) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("empty-name");
    }
    if core::str::from_utf8(name).is_err() {
        return Err("invalid-name");
    }
    let mut index = 0usize;
    while index < name.len() {
        let byte = name[index];
        if byte < 0x20
            || byte == b'"'
            || byte == b'*'
            || byte == b'/'
            || byte == b':'
            || byte == b'<'
            || byte == b'>'
            || byte == b'?'
            || byte == b'\\'
            || byte == b'|'
        {
            return Err("invalid-name");
        }
        index += 1;
    }
    if name == b"." || name == b".." {
        return Err("invalid-name");
    }
    if name[0] == b' ' || name[0] == b'.' || name[name.len() - 1] == b' ' || name[name.len() - 1] == b'.'
    {
        return Err("invalid-name");
    }
    let mut base_len = 0usize;
    while base_len < name.len() && name[base_len] != b'.' {
        base_len += 1;
    }
    while base_len > 0 && name[base_len - 1] == b' ' {
        base_len -= 1;
    }
    if is_reserved_base(&name[..base_len]) {
        return Err("reserved-name");
    }
    let mut units = 0usize;
    index = 0;
    while index < name.len() {
        let byte = name[index];
        if byte < 0x80 {
            units += 1;
            index += 1;
        } else if byte & 0xE0 == 0xC0 {
            units += 1;
            index += 2;
        } else if byte & 0xF0 == 0xE0 {
            units += 1;
            index += 3;
        } else if byte & 0xF8 == 0xF0 {
            units += 2;
            index += 4;
        } else {
            units += 1;
            index += 1;
        }
    }
    if units > NAME_UNIT_LIMIT {
        return Err("name-too-long");
    }
    Ok(())
}

const RESERVED_NAMES: [&[u8]; 22] = [
    b"CON", b"PRN", b"AUX", b"NUL", b"COM1", b"COM2", b"COM3", b"COM4", b"COM5", b"COM6", b"COM7",
    b"COM8", b"COM9", b"LPT1", b"LPT2", b"LPT3", b"LPT4", b"LPT5", b"LPT6", b"LPT7", b"LPT8",
    b"LPT9",
];

fn is_reserved_base(base: &[u8]) -> bool {
    if base.is_empty() || base.len() > 16 {
        return false;
    }
    let mut index = 0usize;
    while index < RESERVED_NAMES.len() {
        if eq_ignore_ascii(base, RESERVED_NAMES[index]) {
            return true;
        }
        index += 1;
    }
    false
}

fn validate_and_build(
    parent: &[u8],
    name: &[u8],
    out: &mut [u8; PATH_MAX],
) -> Result<usize, &'static str> {
    validate_name(name)?;
    make_child_path(parent, name, out).ok_or("path-too-long")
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

fn push_2(out: &mut [u8], pos: &mut usize, value: u64) {
    out[*pos] = b'0' + ((value / 10) % 10) as u8;
    out[*pos + 1] = b'0' + (value % 10) as u8;
    *pos += 2;
}

fn push_4(out: &mut [u8], pos: &mut usize, value: u64) {
    out[*pos] = b'0' + ((value / 1000) % 10) as u8;
    out[*pos + 1] = b'0' + ((value / 100) % 10) as u8;
    out[*pos + 2] = b'0' + ((value / 10) % 10) as u8;
    out[*pos + 3] = b'0' + (value % 10) as u8;
    *pos += 4;
}

fn format_dos_datetime(dos: u64, out: &mut [u8; 24]) -> usize {
    let date = (dos >> 16) & 0xffff;
    let time = dos & 0xffff;
    if date == 0 {
        out[0] = b'-';
        out[1] = b'-';
        return 2;
    }
    let year = 1980 + ((date >> 9) & 0x7f);
    let month = (date >> 5) & 0x0f;
    let day = date & 0x1f;
    let hour24 = (time >> 11) & 0x1f;
    let minute = (time >> 5) & 0x3f;
    let hour12 = if hour24 % 12 == 0 { 12 } else { hour24 % 12 };
    let mut pos = 0usize;
    push_2(out, &mut pos, day);
    out[pos] = b'/';
    pos += 1;
    push_2(out, &mut pos, month);
    out[pos] = b'/';
    pos += 1;
    push_4(out, &mut pos, year);
    out[pos] = b' ';
    pos += 1;
    if hour12 >= 10 {
        push_2(out, &mut pos, hour12);
    } else {
        out[pos] = b'0' + hour12 as u8;
        pos += 1;
    }
    out[pos] = b':';
    pos += 1;
    push_2(out, &mut pos, minute);
    out[pos] = b' ';
    pos += 1;
    if hour24 < 12 {
        out[pos] = b'a';
        out[pos + 1] = b'm';
    } else {
        out[pos] = b'p';
        out[pos + 1] = b'm';
    }
    pos += 2;
    pos
}

fn format_dos_date(dos: u64, out: &mut [u8; 24]) -> usize {
    let date = (dos >> 16) & 0xffff;
    if date == 0 {
        out[0] = b'-';
        out[1] = b'-';
        return 2;
    }
    let year = 1980 + ((date >> 9) & 0x7f);
    let month = (date >> 5) & 0x0f;
    let day = date & 0x1f;
    let mut pos = 0usize;
    push_2(out, &mut pos, day);
    out[pos] = b'/';
    pos += 1;
    push_2(out, &mut pos, month);
    out[pos] = b'/';
    pos += 1;
    push_4(out, &mut pos, year);
    pos
}

fn format_civil_datetime(seconds: u64, out: &mut [u8; 24]) -> usize {
    let days = (seconds / 86400) as i64;
    let rem = (seconds % 86400) as u64;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let z = days + 719468;
    let era = if z >= 0 { z / 146097 } else { (z - 146096) / 146097 };
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    let mut pos = 0usize;
    push_4(out, &mut pos, year as u64);
    out[pos] = b'-';
    pos += 1;
    push_2(out, &mut pos, month as u64);
    out[pos] = b'-';
    pos += 1;
    push_2(out, &mut pos, day as u64);
    out[pos] = b' ';
    pos += 1;
    push_2(out, &mut pos, hour);
    out[pos] = b':';
    pos += 1;
    push_2(out, &mut pos, minute);
    out[pos] = b':';
    pos += 1;
    push_2(out, &mut pos, second);
    pos
}

fn now_wall_seconds() -> u64 {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    if result <= 0 {
        return 0;
    }
    let adjusted = info.wall_time_seconds as i64 + info.timezone_offset_minutes * 60;
    if adjusted > 0 { adjusted as u64 } else { 0 }
}

fn is_recycle_path(path: &[u8]) -> bool {
    eq_ignore_ascii(path, RECYCLE_DIR)
}

fn basename_of(path: &[u8]) -> &[u8] {
    let mut start = path.len();
    while start > 0 && path[start - 1] != b'/' {
        start -= 1;
    }
    &path[start..]
}

fn read_recycle_index(buf: &mut [u8; 4096]) -> usize {
    let fd = sys::open_flags(RECYCLE_INDEX, sys::O_READ);
    if fd < 0 {
        return 0;
    }
    let mut total = 0usize;
    loop {
        if total >= buf.len() {
            break;
        }
        let n = sys::read(fd as u64, &mut buf[total..]);
        if n <= 0 {
            break;
        }
        total += n as usize;
    }
    let _ = sys::close(fd as u64);
    total
}

fn load_recycle_records() {
    let s = st();
    s.recycle_count = 0;
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(INDEX_SCRATCH) };
    let total = read_recycle_index(buf);
    let mut pos = 0usize;
    while pos < total && s.recycle_count < MAX_RECYCLE {
        let mut end = pos;
        while end < total && buf[end] != b'\n' && buf[end] != b'\r' {
            end += 1;
        }
        if end > pos {
            let line = &buf[pos..end];
            let mut fields = [0usize; 4];
            let mut field_lens = [0usize; 4];
            let mut field_count = 0usize;
            let mut start = 0usize;
            let mut i = 0usize;
            while i <= line.len() && field_count < 4 {
                if i == line.len() || line[i] == b'|' {
                    fields[field_count] = start;
                    field_lens[field_count] = i - start;
                    field_count += 1;
                    start = i + 1;
                }
                i += 1;
            }
            if field_count == 4
                && field_lens[0] > 0
                && field_lens[0] < 24
                && field_lens[2] > 0
                && field_lens[2] < PATH_MAX
                && field_lens[3] < 24
            {
                let rec = &mut s.recycle_records[s.recycle_count];
                let stored = &line[fields[0]..fields[0] + field_lens[0]];
                rec.stored[..stored.len()].copy_from_slice(stored);
                rec.stored_len = stored.len();
                rec.is_dir = line[fields[1]] == b'D';
                let orig = &line[fields[2]..fields[2] + field_lens[2]];
                rec.orig[..orig.len()].copy_from_slice(orig);
                rec.orig_len = orig.len();
                let time = &line[fields[3]..fields[3] + field_lens[3]];
                rec.time[..time.len()].copy_from_slice(time);
                rec.time_len = time.len();
                s.recycle_count += 1;
            }
        }
        pos = end;
        while pos < total && (buf[pos] == b'\r' || buf[pos] == b'\n') {
            pos += 1;
        }
    }
}

fn write_recycle_index() -> bool {
    let s = st();
    let fd = sys::open_flags(RECYCLE_INDEX, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd < 0 {
        return false;
    }
    let mut line = [0u8; PATH_MAX + 64];
    let mut index = 0usize;
    while index < s.recycle_count {
        let rec = s.recycle_records[index];
        let mut len = 0usize;
        line[len..len + rec.stored_len].copy_from_slice(&rec.stored[..rec.stored_len]);
        len += rec.stored_len;
        line[len] = b'|';
        len += 1;
        line[len] = if rec.is_dir { b'D' } else { b'F' };
        len += 1;
        line[len] = b'|';
        len += 1;
        line[len..len + rec.orig_len].copy_from_slice(&rec.orig[..rec.orig_len]);
        len += rec.orig_len;
        line[len] = b'|';
        len += 1;
        line[len..len + rec.time_len].copy_from_slice(&rec.time[..rec.time_len]);
        len += rec.time_len;
        line[len] = b'\n';
        len += 1;
        let mut offset = 0usize;
        while offset < len {
            let n = sys::write(fd as u64, &line[offset..len]);
            if n <= 0 {
                let _ = sys::close(fd as u64);
                return false;
            }
            offset += n as usize;
        }
        index += 1;
    }
    let _ = sys::fsync(fd as u64);
    let _ = sys::close(fd as u64);
    true
}

/// Read the FAT attributes of `/disk/$RECYCLE.BIN` through the readdir metadata
/// trailer so the Files log shows what readdir reports, not only stat.
fn recycle_readdir_attr() -> Option<u64> {
    let fd = sys::open_flags(b"/disk", sys::O_READ | sys::O_DIRECTORY);
    if fd < 0 {
        return None;
    }
    let buf = unsafe { &mut *core::ptr::addr_of_mut!(NAME_SCRATCH) };
    let mut index = 0u64;
    let mut found = None;
    loop {
        let len = sys::readdir_fd(fd as u64, index, &mut buf[..]);
        index += 1;
        if len <= 0 {
            break;
        }
        let name_len = len as usize;
        if name_len < buf.len() && eq_ignore_ascii(&buf[..name_len], b"$RECYCLE.BIN") {
            // Trailer layout: NUL, modified DOS u32 LE, attribute byte, 3 zero bytes.
            if name_len + 9 <= buf.len() {
                found = Some(buf[name_len + 5] as u64);
            }
            break;
        }
    }
    let _ = sys::close(fd as u64);
    found
}

fn ensure_recycle_dir() -> bool {
    let desired = sys::ATTR_HIDDEN | sys::ATTR_SYSTEM;
    let result = sys::mkdir(RECYCLE_DIR);
    if result != 0 && result != sys::E_EXISTS {
        return false;
    }
    let created = result == 0;
    let mut before_stat = sys::VfsStat::ZERO;
    let before = if sys::stat(RECYCLE_DIR, &mut before_stat) >= 0 {
        before_stat.attributes & 0xff
    } else {
        0
    };
    let lacks = (before & desired) != desired;
    let set_required = created || lacks;
    let mut set_ret = 0i64;
    if set_required {
        set_ret = sys::set_attr(RECYCLE_DIR, desired);
    }
    let mut after_stat = sys::VfsStat::ZERO;
    let stat_attr = if sys::stat(RECYCLE_DIR, &mut after_stat) >= 0 {
        after_stat.attributes & 0xff
    } else {
        0
    };
    let readdir_attr = recycle_readdir_attr();
    log_begin();
    put(b"recycle-bin action=");
    put(if created { b"created" } else { b"existing" });
    put(b" before=");
    put_u64(before);
    put(b" set-required=");
    put(if set_required { b"yes" } else { b"no" });
    put(b" set-ret=");
    if set_required {
        put_i64(set_ret);
    } else {
        put(b"none");
    }
    put(b" stat-attr=");
    put_u64(stat_attr);
    put(b" readdir-attr=");
    match readdir_attr {
        Some(attr) => put_u64(attr),
        None => put(b"missing"),
    }
    put(b"\r\n");
    let fd = sys::open_flags(RECYCLE_INDEX, sys::O_WRITE | sys::O_CREATE | sys::O_APPEND);
    if fd >= 0 {
        let _ = sys::close(fd as u64);
        return true;
    }
    false
}

fn find_recycle_record(stored: &[u8]) -> Option<usize> {
    let s = st();
    let mut index = 0usize;
    while index < s.recycle_count {
        if eq_ignore_ascii(&s.recycle_records[index].stored[..s.recycle_records[index].stored_len], stored) {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn append_recycle_record(rec: &RecycleRec) -> bool {
    if !ensure_recycle_dir() {
        return false;
    }
    let mut line = [0u8; PATH_MAX + 64];
    let mut len = 0usize;
    line[len..len + rec.stored_len].copy_from_slice(&rec.stored[..rec.stored_len]);
    len += rec.stored_len;
    line[len] = b'|';
    len += 1;
    line[len] = if rec.is_dir { b'D' } else { b'F' };
    len += 1;
    line[len] = b'|';
    len += 1;
    line[len..len + rec.orig_len].copy_from_slice(&rec.orig[..rec.orig_len]);
    len += rec.orig_len;
    line[len] = b'|';
    len += 1;
    line[len..len + rec.time_len].copy_from_slice(&rec.time[..rec.time_len]);
    len += rec.time_len;
    line[len] = b'\n';
    len += 1;
    let fd = sys::open_flags(RECYCLE_INDEX, sys::O_WRITE | sys::O_CREATE | sys::O_APPEND);
    if fd < 0 {
        return false;
    }
    let mut offset = 0usize;
    let mut ok = true;
    while offset < len {
        let n = sys::write(fd as u64, &line[offset..len]);
        if n <= 0 {
            ok = false;
            break;
        }
        offset += n as usize;
    }
    if ok {
        let _ = sys::fsync(fd as u64);
    }
    let _ = sys::close(fd as u64);
    if ok {
        let s = st();
        if s.recycle_count < MAX_RECYCLE {
            s.recycle_records[s.recycle_count] = *rec;
            s.recycle_count += 1;
        }
    }
    ok
}

fn next_recycle_stored_name(out: &mut [u8; 24]) -> usize {
    let mut n = 1u64;
    while n < 1000 {
        let mut len = 0usize;
        out[len] = b'$';
        len += 1;
        out[len] = b'R';
        len += 1;
        if n >= 100 {
            out[len] = b'0' + (n / 100) as u8;
            len += 1;
        }
        if n >= 10 {
            out[len] = b'0' + ((n / 10) % 10) as u8;
            len += 1;
        }
        out[len] = b'0' + (n % 10) as u8;
        len += 1;
        let mut child = [0u8; PATH_MAX];
        let Some(child_len) = make_child_path(RECYCLE_DIR, &out[..len], &mut child) else {
            return 0;
        };
        if !path_exists(&child[..child_len]) {
            return len;
        }
        n += 1;
    }
    0
}

// ---------------------------------------------------------------------------
// Filtering and sorting
// ---------------------------------------------------------------------------

fn contains_ascii(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    let mut start = 0usize;
    while start + needle.len() <= haystack.len() {
        let mut i = 0usize;
        let mut ok = true;
        while i < needle.len() {
            if haystack[start + i].to_ascii_lowercase() != needle[i].to_ascii_lowercase() {
                ok = false;
                break;
            }
            i += 1;
        }
        if ok {
            return true;
        }
        start += 1;
    }
    false
}

fn entry_matches(entry: &Entry, query: &[u8]) -> bool {
    query.is_empty() || contains_ascii(entry.name_bytes(), query)
}

fn visible_count() -> usize {
    let s = st();
    let query = s.search_field.text.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < s.entry_count {
        if entry_matches(&s.entries[i], query) {
            count += 1;
        }
        i += 1;
    }
    count
}

fn view_entry_at(pos: usize) -> Option<usize> {
    let s = st();
    let query = s.search_field.text.as_bytes();
    let mut seen = 0usize;
    let mut i = 0usize;
    while i < s.entry_count {
        if entry_matches(&s.entries[i], query) {
            if seen == pos {
                return Some(i);
            }
            seen += 1;
        }
        i += 1;
    }
    None
}

fn entry_less(a: &Entry, b: &Entry, mode: u8) -> bool {
    if mode == 1 {
        if a.modified_dos != b.modified_dos {
            return a.modified_dos < b.modified_dos;
        }
    }
    if a.is_dir != b.is_dir {
        return a.is_dir;
    }
    let an = a.name_bytes();
    let bn = b.name_bytes();
    let mut i = 0usize;
    while i < an.len() && i < bn.len() {
        let ac = an[i].to_ascii_lowercase();
        let bc = bn[i].to_ascii_lowercase();
        if ac != bc {
            return ac < bc;
        }
        i += 1;
    }
    if an.len() != bn.len() {
        return an.len() < bn.len();
    }
    let mut j = 0usize;
    while j < an.len() && j < bn.len() {
        if an[j] != bn[j] {
            return an[j] < bn[j];
        }
        j += 1;
    }
    false
}

fn sort_entries() {
    let s = st();
    let mode = s.sort_mode;
    let mut i = 1usize;
    while i < s.entry_count {
        let key = s.entries[i];
        let mut j = i;
        while j > 0 && entry_less(&key, &s.entries[j - 1], mode) {
            s.entries[j] = s.entries[j - 1];
            j -= 1;
        }
        s.entries[j] = key;
        i += 1;
    }
    s.selected = None;
    s.scroll = 0;
    s.all_selected = false;
}

fn log_sort_order() {
    let s = st();
    log_begin();
    put(b"sort mode=");
    put(if s.sort_mode == 1 { b"date-modified" } else { b"name" });
    put(b" order=");
    put_quoted(b"");
    let count = s.entry_count;
    let mut i = 0usize;
    while i < count {
        let entry = s.entries[i];
        put(if i == 0 { b"\"" } else { b"," });
        let name = entry.name_bytes();
        let mut j = 0usize;
        while j < name.len() {
            let byte = name[j];
            put(&[if byte >= 0x20 && byte < 0x7f { byte } else { b'?' }]);
            j += 1;
        }
        i += 1;
    }
    if count > 0 {
        put(b"\"");
    }
    put(b"\r\n");
}

fn clamp_filter_state() {
    let s = st();
    let count = visible_count();
    let max_scroll = count.saturating_sub(visible_rows());
    if s.scroll > max_scroll {
        s.scroll = max_scroll;
    }
    if let Some(sel) = s.selected {
        let query = s.search_field.text.as_bytes();
        if sel >= s.entry_count || !entry_matches(&s.entries[sel], query) {
            s.selected = None;
        }
    }
    s.all_selected = false;
}

fn log_search() {
    let s = st();
    let query = s.search_field.text.as_bytes();
    let matches = visible_count();
    log_begin();
    put(b"search query=");
    put_quoted(query);
    put(b" matches=");
    put_u64(matches as u64);
    put(b"\r\n");
}

// ---------------------------------------------------------------------------
// History and navigation
// ---------------------------------------------------------------------------

fn push_back_path(path: Path) {
    let s = st();
    if s.back_count >= HISTORY_MAX {
        let mut index = 1usize;
        while index < HISTORY_MAX {
            s.back[index - 1] = s.back[index];
            index += 1;
        }
        s.back_count = HISTORY_MAX - 1;
    }
    s.back[s.back_count] = path;
    s.back_count += 1;
}

fn push_forward_path(path: Path) {
    let s = st();
    if s.forward_count >= HISTORY_MAX {
        let mut index = 1usize;
        while index < HISTORY_MAX {
            s.forward[index - 1] = s.forward[index];
            index += 1;
        }
        s.forward_count = HISTORY_MAX - 1;
    }
    s.forward[s.forward_count] = path;
    s.forward_count += 1;
}

fn load_path(path: &[u8], source: &[u8]) {
    log_begin();
    put(b"nav path=");
    put_quoted(path);
    put(b" source=");
    put(source);
    put(b"\r\n");
    start_listing(path, source);
}

fn navigate_to(path: &[u8], record: bool, source: &[u8]) {
    let current = st().path;
    if record && current.len != 0 && current.as_slice() != path {
        push_back_path(current);
        st().forward_count = 0;
    }
    load_path(path, source);
}

fn go_back() -> bool {
    let s = st();
    if s.back_count == 0 {
        log_begin();
        put(b"nav-refused action=back reason=no-history\r\n");
        return false;
    }
    s.back_count -= 1;
    let target = s.back[s.back_count];
    let current = s.path;
    push_forward_path(current);
    load_path(target.as_slice(), b"back");
    true
}

fn go_forward() -> bool {
    let s = st();
    if s.forward_count == 0 {
        log_begin();
        put(b"nav-refused action=forward reason=no-history\r\n");
        return false;
    }
    s.forward_count -= 1;
    let target = s.forward[s.forward_count];
    let current = s.path;
    push_back_path(current);
    load_path(target.as_slice(), b"forward");
    true
}

fn go_parent() -> bool {
    let current = st().path;
    let path = current.as_slice();
    if path == b"/disk" || path == b"/ram" {
        log_begin();
        put(b"nav-refused action=parent reason=root path=");
        put_quoted(path);
        put(b"\r\n");
        return false;
    }
    let mut index = path.len();
    while index > 0 && path[index - 1] != b'/' {
        index -= 1;
    }
    if index <= 1 {
        return false;
    }
    let parent_len = index - 1;
    let mut parent = [0u8; PATH_MAX];
    parent[..parent_len].copy_from_slice(&path[..parent_len]);
    navigate_to(&parent[..parent_len], true, b"parent");
    true
}

// ---------------------------------------------------------------------------
// Directory listing and size probes (bounded per iteration)
// ---------------------------------------------------------------------------

fn reset_listing_state() {
    let s = st();
    if s.list_fd != 0 {
        let _ = sys::close(s.list_fd);
        s.list_fd = 0;
    }
    if s.stat_fd != 0 {
        let _ = sys::close(s.stat_fd);
        s.stat_fd = 0;
    }
    s.entries = [Entry::EMPTY; MAX_ENTRIES];
    s.entry_count = 0;
    s.selected = None;
    s.scroll = 0;
    s.hover_row = None;
    s.last_click_index = None;
    s.scan_index = 0;
    s.scan_done = false;
    s.stat_index = 0;
    s.all_selected = false;
}

fn start_listing(path: &[u8], source: &[u8]) {
    reset_listing_state();
    let s = st();
    let count = path.len().min(PATH_MAX - 1);
    s.path.bytes[..count].copy_from_slice(&path[..count]);
    s.path.len = count;
    if source != b"refresh" {
        s.search_field.text.clear();
        s.search_focused = false;
        s.address_focused = false;
    }
    if is_recycle_path(path) {
        load_recycle_records();
    }
    if path_is_ram(path) {
        set_status(b"Read-only: /ram actions disabled");
    } else if source != b"refresh" {
        clear_status();
    }
    let fd = sys::open_flags(path, sys::O_READ | sys::O_DIRECTORY);
    if fd < 0 {
        s.listing_active = false;
        set_status(b"Could not open folder");
        log_begin();
        put(b"listing-error path=");
        put_quoted(path);
        put(b" code=");
        put_i64(fd);
        put(b"\r\n");
        return;
    }
    s.list_fd = fd as u64;
    s.listing_active = true;
    log_begin();
    put(b"listing path=");
    put_quoted(path);
    put(b" source=");
    put(source);
    put(b"\r\n");
}

fn log_entry(idx: usize) {
    let s = st();
    if idx >= s.entry_count {
        return;
    }
    let entry = s.entries[idx];
    let mut child = [0u8; PATH_MAX];
    let child_len = make_child_path(s.path.as_slice(), entry.name_bytes(), &mut child).unwrap_or(0);
    log_begin();
    put(b"entry path=");
    put_quoted(&child[..child_len]);
    put(b" kind=");
    put(if entry.is_dir { b"dir" } else { b"file" });
    put(b" size=");
    put_u64(entry.size);
    if !entry.is_dir && entry.state == 3 {
        let mut human = [0u8; 32];
        let human_len = entry_size_text(&entry, &mut human);
        put(b" human=\"");
        put(&human[..human_len]);
        put(b"\"");
    }
    if !entry.is_dir {
        put(b" type=");
        put(match entry.type_kind {
            TYPE_TEXT => b"text",
            TYPE_PROGRAM => b"program",
            _ => b"file",
        });
    }
    if entry.state == 4 {
        put(b" stat=error");
    }
    let mut date_buf = [0u8; 24];
    let date_len = format_dos_datetime(entry.modified_dos, &mut date_buf);
    put(b" modified=");
    put_quoted(&date_buf[..date_len]);
    if entry.stored_len != 0 && is_recycle_path(s.path.as_slice()) {
        put(b" stored=");
        put_quoted(&entry.stored[..entry.stored_len]);
    }
    put(b"\r\n");
}

fn finish_listing() {
    let s = st();
    sort_entries();
    let count = s.entry_count;
    let mut i = 0usize;
    while i < count {
        log_entry(i);
        i += 1;
    }
    s.listing_active = false;
    if is_recycle_path(s.path.as_slice()) && s.recycle_count != 0 {
        let mut index = 0usize;
        while index < s.recycle_count {
            let rec = s.recycle_records[index];
            log_begin();
            put(b"recycle entry stored=\"");
            put(&rec.stored[..rec.stored_len]);
            put(b"\" original=");
            put_quoted(&rec.orig[..rec.orig_len]);
            put(b" time=");
            put_quoted(&rec.time[..rec.time_len]);
            put(b"\r\n");
            index += 1;
        }
    }
    log_begin();
    put(b"listing done path=");
    put_quoted(s.path.as_slice());
    put(b" count=");
    put_u64(count as u64);
    put(b"\r\n");
    clamp_filter_state();
}

fn listing_step() -> bool {
    let s = st();
    if !s.listing_active {
        return false;
    }
    if !s.scan_done {
        let scratch = unsafe { &mut *core::ptr::addr_of_mut!(NAME_SCRATCH) };
        let result = sys::readdir_fd(s.list_fd, s.scan_index, &mut scratch[..]);
        s.scan_index += 1;
        if result < 0 {
            let _ = sys::close(s.list_fd);
            s.list_fd = 0;
            s.listing_active = false;
            set_status(b"Could not read folder");
            log_begin();
            put(b"listing-error path=");
            put_quoted(s.path.as_slice());
            put(b" code=");
            put_i64(result);
            put(b"\r\n");
            return true;
        }
        if result == 0 {
            s.scan_done = true;
            let _ = sys::close(s.list_fd);
            s.list_fd = 0;
            s.stat_index = 0;
            if s.entry_count == 0 {
                finish_listing();
            }
            return true;
        }
        let name_len = result as usize;
        let name = &scratch[..name_len];
        if s.path.as_slice() == b"/disk" && eq_ignore_ascii(name, b"$RECYCLE.BIN") {
            return true;
        }
        if is_recycle_path(s.path.as_slice()) && eq_ignore_ascii(name, RECYCLE_INDEX_NAME) {
            return true;
        }
        if s.entry_count < MAX_ENTRIES {
            let copy_len = name_len.min(MAX_NAME - 1);
            let index = s.entry_count;
            let mut entry = Entry::EMPTY;
            entry.name[..copy_len].copy_from_slice(&name[..copy_len]);
            entry.name_len = copy_len;
            if is_recycle_path(s.path.as_slice()) {
                let stored_len = copy_len.min(entry.stored.len());
                entry.stored[..stored_len].copy_from_slice(&name[..stored_len]);
                entry.stored_len = stored_len;
            }
            entry.state = 0;
            s.entries[index] = entry;
            s.entry_count += 1;
        } else {
            log_begin();
            put(b"listing-truncated path=");
            put_quoted(s.path.as_slice());
            put(b" max=");
            put_u64(MAX_ENTRIES as u64);
            put(b"\r\n");
        }
        return true;
    }

    if s.stat_index >= s.entry_count {
        finish_listing();
        return true;
    }

    let idx = s.stat_index;
    let mut entry = s.entries[idx];
    if entry.state != 0 {
        s.stat_index += 1;
        return true;
    }
    let mut child = [0u8; PATH_MAX];
    let Some(child_len) = make_child_path(s.path.as_slice(), entry.name_bytes(), &mut child) else {
        s.entries[idx].state = 4;
        s.stat_index += 1;
        return true;
    };
    let mut info = sys::VfsStat::ZERO;
    let result = sys::stat(&child[..child_len], &mut info);
    if result < 0 {
        s.entries[idx].state = 4;
        s.stat_index += 1;
        return true;
    }
    let is_dir = info.kind == 2;
    let recycle = is_recycle_path(s.path.as_slice());
    let mut type_kind = TYPE_FILE;
    if !is_dir && !recycle {
        type_kind = classify_entry_type_path(&child[..child_len], entry.name_bytes());
    }
    entry.is_dir = is_dir;
    entry.size = if is_dir { 0 } else { info.size };
    entry.modified_dos = info.modified_dos;
    entry.created_dos = info.created_dos;
    entry.accessed_dos = info.accessed_dos;
    entry.attributes = info.attributes;
    entry.type_kind = type_kind;
    entry.state = 3;
    if recycle {
        if let Some(rec_idx) = find_recycle_record(&entry.stored[..entry.stored_len]) {
            let rec = s.recycle_records[rec_idx];
            let orig = &rec.orig[..rec.orig_len];
            let base = basename_of(orig);
            let copy_len = base.len().min(MAX_NAME - 1);
            entry.name[..copy_len].copy_from_slice(&base[..copy_len]);
            entry.name_len = copy_len;
            entry.is_dir = rec.is_dir;
            if rec.is_dir {
                entry.size = 0;
            }
        }
    }
    s.entries[idx] = entry;
    s.stat_index += 1;
    true
}

// ---------------------------------------------------------------------------
// Dialogs and actions
// ---------------------------------------------------------------------------

fn modal_active() -> bool {
    let s = st();
    s.prompt != P_NONE || s.copy_active
}

fn open_prompt(prompt: u8, initial: &[u8]) {
    let s = st();
    s.prompt = prompt;
    s.prompt_index = s.selected.unwrap_or(0);
    s.field.text.clear();
    let count = initial.len().min(MAX_FIELD_CHARS);
    if count != 0 {
        s.field.text.set(&initial[..count]);
    }
    s.prompt_permanent = false;
    s.new_file_prompt = false;
    s.field.placeholder = match prompt {
        P_NEW_FOLDER => b"Folder name",
        P_RENAME => b"New name",
        P_COPY => b"Destination name",
        P_NEW_FILE => b"File name",
        _ => b"Name",
    };
    s.hover_btn = BTN_NONE;
    s.hover_row = None;
    s.last_click_index = None;
    s.context.close();
}

fn close_prompt() {
    st().prompt = P_NONE;
}

fn cancel_prompt() -> u8 {
    let s = st();
    let prompt = s.prompt;
    if prompt == P_CLOSE {
        close_prompt();
        log_begin();
        put(b"close-cancel state=copy-resumed\r\n");
        return D_FULL;
    }
    if prompt == P_DELETE {
        let idx = s.prompt_index;
        if idx < s.entry_count {
            let entry = s.entries[idx];
            log_begin();
            put(b"delete-cancel name=");
            put_quoted(entry.name_bytes());
            put(b"\r\n");
        }
    }
    if prompt == P_EMPTY {
        log_begin();
        put(b"recycle empty-cancel\r\n");
    }
    close_prompt();
    D_FULL
}

fn action_refused(action: &[u8], reason: &[u8], status: &[u8]) {
    log_begin();
    put(b"action-refused action=");
    put(action);
    put(b" reason=");
    put(reason);
    put(b" path=");
    put_quoted(st().path.as_slice());
    put(b" status=");
    put_quoted(status);
    put(b"\r\n");
    set_status(status);
}

fn suggest_copy_name(source: &[u8], out: &mut [u8; MAX_NAME]) -> usize {
    let mut dot = None;
    let mut index = 1usize;
    while index < source.len() {
        if source[index] == b'.' {
            dot = Some(index);
            break;
        }
        index += 1;
    }
    let mut len = 0usize;
    let stem_end = dot.unwrap_or(source.len());
    let mut i = 0usize;
    while i < stem_end && len < out.len() {
        out[len] = source[i];
        len += 1;
        i += 1;
    }
    for &byte in b" copy" {
        if len < out.len() {
            out[len] = byte;
            len += 1;
        }
    }
    if let Some(pos) = dot {
        let mut j = pos;
        while j < source.len() && len < out.len() {
            out[len] = source[j];
            len += 1;
            j += 1;
        }
    }
    len
}

fn action_enabled(btn: u8) -> bool {
    let s = st();
    let recycle = is_recycle_path(s.path.as_slice());
    match btn {
        BTN_NEW_FOLDER => current_is_disk() && !recycle,
        BTN_CUT => {
            current_is_disk()
                && !recycle
                && match s.selected {
                    Some(idx) => idx < s.entry_count,
                    None => false,
                }
        }
        BTN_COPY => {
            current_is_disk()
                && !recycle
                && match s.selected {
                    Some(idx) => idx < s.entry_count,
                    None => false,
                }
        }
        BTN_PASTE => current_is_disk() && !recycle && s.clip_mode != CLIP_NONE,
        BTN_RENAME => {
            current_is_disk()
                && !recycle
                && match s.selected {
                    Some(idx) => idx < s.entry_count,
                    None => false,
                }
        }
        BTN_DELETE => match s.selected {
            Some(idx) if idx < s.entry_count => current_is_disk(),
            _ => false,
        },
        BTN_SORT | BTN_VIEW | BTN_NEW_ARROW => true,
        BTN_RESTORE | BTN_EMPTY => recycle,
        _ => false,
    }
}

fn open_new_menu(x: i64, y: i64) -> u8 {
    let s = st();
    s.menu_kind = MK_NEW;
    s.context.set_items(&[(b"New folder", true), (b"New text file", true)]);
    let bounds = Rect::new(0, 0, win_w(), win_h());
    s.context.open_at(x, y, p(140), p(24), p(12), bounds);
    log_begin();
    put(b"menu open kind=new x=");
    put_i64(x);
    put(b" y=");
    put_i64(y);
    put(b" items=2\r\n");
    D_FULL
}

fn open_sort_menu(x: i64, y: i64) -> u8 {
    let s = st();
    s.menu_kind = MK_SORT;
    s.context.set_items(&[(b"Name", true), (b"Date modified", true)]);
    let bounds = Rect::new(0, 0, win_w(), win_h());
    s.context.open_at(x, y, p(140), p(24), p(12), bounds);
    log_begin();
    put(b"menu open kind=sort x=");
    put_i64(x);
    put(b" y=");
    put_i64(y);
    put(b" items=2\r\n");
    D_FULL
}

fn open_view_menu(x: i64, y: i64) -> u8 {
    let s = st();
    s.menu_kind = MK_VIEW;
    s.context.set_items(&[(b"Details", true), (b"List", true)]);
    let bounds = Rect::new(0, 0, win_w(), win_h());
    s.context.open_at(x, y, p(140), p(24), p(12), bounds);
    log_begin();
    put(b"menu open kind=view x=");
    put_i64(x);
    put(b" y=");
    put_i64(y);
    put(b" items=2\r\n");
    D_FULL
}

fn recycle_selected_path(stored: &[u8], out: &mut [u8; PATH_MAX]) -> Option<usize> {
    make_child_path(RECYCLE_DIR, stored, out)
}

fn remove_tree(path: &[u8], is_dir: bool, depth: usize) -> i64 {
    if !is_dir {
        return sys::unlink(path);
    }
    if depth == 0 {
        return sys::E_NOT_EMPTY;
    }
    let first = sys::rmdir(path);
    if first != sys::E_NOT_EMPTY {
        return first;
    }
    let fd = sys::open_flags(path, sys::O_READ | sys::O_DIRECTORY);
    if fd < 0 {
        return fd;
    }
    let mut index = 0u64;
    while index < 128 {
        let mut scratch = [0u8; 128];
        let n = sys::readdir_fd(fd as u64, index, &mut scratch);
        index += 1;
        if n < 0 {
            let _ = sys::close(fd as u64);
            return n;
        }
        if n == 0 {
            break;
        }
        let name = &scratch[..n as usize];
        if name == b"." || name == b".." {
            continue;
        }
        let mut child = [0u8; PATH_MAX];
        let Some(len) = make_child_path(path, name, &mut child) else {
            continue;
        };
        let mut info = sys::VfsStat::ZERO;
        let child_is_dir = if sys::stat(&child[..len], &mut info) == 0 {
            info.kind == 2
        } else {
            let probe = sys::open_flags(&child[..len], sys::O_READ | sys::O_DIRECTORY);
            if probe >= 0 {
                let _ = sys::close(probe as u64);
                true
            } else {
                false
            }
        };
        let removed = remove_tree(&child[..len], child_is_dir, depth - 1);
        if removed < 0 {
            let _ = sys::close(fd as u64);
            return removed;
        }
    }
    let _ = sys::close(fd as u64);
    sys::rmdir(path)
}

fn remove_recycle_record_at(index: usize) {
    let s = st();
    if index >= s.recycle_count {
        return;
    }
    let mut i = index;
    while i + 1 < s.recycle_count {
        s.recycle_records[i] = s.recycle_records[i + 1];
        i += 1;
    }
    s.recycle_count -= 1;
    let _ = write_recycle_index();
}

fn clear_undo() {
    let s = st();
    s.undo_available = false;
    s.undo_name_len = 0;
    s.undo_stored_len = 0;
    s.undo_orig_len = 0;
}

fn clear_undo_for_stored(stored: &[u8]) {
    let s = st();
    let matched = s.undo_available
        && eq_ignore_ascii(&s.undo_stored[..s.undo_stored_len], stored);
    if matched {
        s.undo_available = false;
        s.undo_name_len = 0;
        s.undo_stored_len = 0;
        s.undo_orig_len = 0;
    }
}

#[inline(never)]
fn undo_last_delete() -> u8 {
    let s = st();
    if !s.undo_available {
        log_begin();
        put(b"undo result=noop reason=none\r\n");
        set_status(b"Nothing to undo");
        return D_STATUS;
    }
    let name_len = s.undo_name_len.min(MAX_NAME);
    let name_buf = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_NAME) };
    name_buf[..name_len].copy_from_slice(&s.undo_name[..name_len]);
    let stored_len = s.undo_stored_len.min(24);
    let mut stored = [0u8; 24];
    stored[..stored_len].copy_from_slice(&s.undo_stored[..stored_len]);
    let orig_len = s.undo_orig_len.min(PATH_MAX);
    let orig = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
    orig[..orig_len].copy_from_slice(&s.undo_orig[..orig_len]);
    let name = &name_buf[..name_len];
    let orig_path = &orig[..orig_len];
    load_recycle_records();
    let Some(rec_idx) = find_recycle_record(&stored[..stored_len]) else {
        clear_undo();
        log_begin();
        put(b"undo name=");
        put_quoted(name);
        put(b" result=error reason=missing\r\n");
        set_status(b"Nothing to undo");
        return D_STATUS;
    };
    let src = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
    let Some(src_len) = recycle_selected_path(&stored[..stored_len], &mut *src) else {
        return D_STATUS;
    };
    if path_exists(orig_path) {
        log_begin();
        put(b"undo name=");
        put_quoted(name);
        put(b" original=");
        put_quoted(orig_path);
        put(b" result=error reason=exists\r\n");
        set_status(b"Original location already has this item");
        return D_FULL;
    }
    let result = sys::rename(&src[..src_len], orig_path);
    if result != 0 {
        log_begin();
        put(b"undo name=");
        put_quoted(name);
        put(b" result=error reason=io code=");
        put_i64(result);
        put(b"\r\n");
        set_status(b"Undo failed");
        return D_FULL;
    }
    remove_recycle_record_at(rec_idx);
    clear_undo();
    log_begin();
    put(b"undo name=");
    put_quoted(name);
    put(b" stored=\"");
    put(&stored[..stored_len]);
    put(b"\" original=");
    put_quoted(orig_path);
    put(b" result=ok\r\n");
    let path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_C) };
    let len = current_path_into(&mut *path);
    start_listing(&path[..len], b"refresh");
    set_status(b"Delete undone");
    D_FULL
}

fn restore_selected() -> u8 {
    if !is_recycle_path(st().path.as_slice()) {
        return 0;
    }
    let s = st();
    let Some(idx) = s.selected else {
        set_status(b"Select an item to restore");
        return D_STATUS;
    };
    if idx >= s.entry_count {
        return 0;
    }
    let entry = s.entries[idx];
    let stored = &entry.stored[..entry.stored_len];
    let Some(rec_idx) = find_recycle_record(stored) else {
        set_status(b"Recycle Bin record not found");
        return D_STATUS;
    };
    let rec = s.recycle_records[rec_idx];
    let mut src = [0u8; PATH_MAX];
    let Some(src_len) = recycle_selected_path(stored, &mut src) else {
        return D_STATUS;
    };
    let orig = &rec.orig[..rec.orig_len];
    if path_exists(orig) {
        log_begin();
        put(b"restore-error stored=\"");
        put(stored);
        put(b"\" original=");
        put_quoted(orig);
        put(b" reason=exists\r\n");
        set_status(b"Original location already has this item");
        return D_FULL;
    }
    let result = sys::rename(&src[..src_len], orig);
    if result != 0 {
        log_begin();
        put(b"restore-error stored=\"");
        put(stored);
        put(b"\" original=");
        put_quoted(orig);
        put(b" code=");
        put_i64(result);
        put(b"\r\n");
        set_status(b"Restore failed");
        return D_FULL;
    }
    remove_recycle_record_at(rec_idx);
    clear_undo_for_stored(stored);
    let mut path = [0u8; PATH_MAX];
    let len = current_path_into(&mut path);
    log_begin();
    put(b"restore stored=\"");
    put(stored);
    put(b"\" original=");
    put_quoted(orig);
    put(b" result=ok\r\n");
    start_listing(&path[..len], b"refresh");
    set_status(b"Restored");
    D_FULL
}

fn empty_recycle() -> u8 {
    if !is_recycle_path(st().path.as_slice()) {
        return 0;
    }
    load_recycle_records();
    let s = st();
    let mut removed = 0usize;
    let mut index = 0usize;
    while index < s.recycle_count {
        let rec = s.recycle_records[index];
        let mut stored = [0u8; PATH_MAX];
        if let Some(len) = recycle_selected_path(&rec.stored[..rec.stored_len], &mut stored) {
            let code = remove_tree(&stored[..len], rec.is_dir, 8);
            if code == 0 {
                removed += 1;
            }
        }
        index += 1;
    }
    s.recycle_count = 0;
    let _ = write_recycle_index();
    clear_undo();
    let mut path = [0u8; PATH_MAX];
    let len = current_path_into(&mut path);
    log_begin();
    put(b"recycle empty removed=");
    put_u64(removed as u64);
    put(b" result=ok\r\n");
    start_listing(&path[..len], b"refresh");
    set_status(b"Recycle Bin emptied");
    D_FULL
}

fn trigger_action(btn: u8) -> u8 {
    let recycle = is_recycle_path(st().path.as_slice());
    if recycle && btn == BTN_RESTORE {
        return restore_selected();
    }
    if recycle && btn == BTN_EMPTY {
        open_prompt(P_EMPTY, b"");
        return D_MODAL;
    }
    if recycle && btn == BTN_DELETE {
        let selected = st().selected;
        let Some(idx) = selected else {
            action_refused(b"delete", b"no-selection", b"Select an item first");
            return D_STATUS;
        };
        if idx >= st().entry_count {
            return D_STATUS;
        }
        open_prompt(P_DELETE, b"");
        st().prompt_permanent = true;
        return D_MODAL;
    }
    match btn {
        BTN_NEW_FOLDER => {
            if !current_is_disk() || recycle {
                action_refused(
                    b"new-folder",
                    b"read-only",
                    b"Read-only: /ram actions disabled",
                );
                return D_STATUS;
            }
            open_prompt(P_NEW_FOLDER, b"");
            D_MODAL
        }
        BTN_NEW_ARROW => open_new_menu(new_rect().x, new_rect().y + new_rect().h),
        BTN_CUT => {
            if !current_is_disk() || recycle {
                action_refused(b"cut", b"read-only", b"Read-only: /ram actions disabled");
                return D_STATUS;
            }
            let selected = st().selected;
            let Some(idx) = selected else {
                action_refused(b"cut", b"no-selection", b"Select an item first");
                return D_STATUS;
            };
            let s = st();
            if idx >= s.entry_count {
                return D_STATUS;
            }
            let entry = s.entries[idx];
            let mut path = [0u8; PATH_MAX];
            let Some(path_len) = make_child_path(s.path.as_slice(), entry.name_bytes(), &mut path)
            else {
                return D_STATUS;
            };
            s.clip_mode = CLIP_CUT;
            let name_len = entry.name_len.min(MAX_NAME);
            s.clip_name[..name_len].copy_from_slice(&entry.name[..name_len]);
            s.clip_name_len = name_len;
            s.clip_path[..path_len].copy_from_slice(&path[..path_len]);
            s.clip_path_len = path_len;
            s.clip_size = entry.size;
            s.clip_is_dir = entry.is_dir;
            log_begin();
            put(b"clipboard action=cut name=");
            put_quoted(entry.name_bytes());
            put(b" path=");
            put_quoted(&path[..path_len]);
            put(b"\r\n");
            set_status(b"Cut to clipboard");
            D_ACTIONS | D_STATUS
        }
        BTN_COPY => {
            if !current_is_disk() || recycle {
                action_refused(b"copy", b"read-only", b"Read-only: /ram actions disabled");
                return D_STATUS;
            }
            let selected = st().selected;
            let Some(idx) = selected else {
                action_refused(b"copy", b"no-selection", b"Select a file or folder to copy");
                return D_STATUS;
            };
            let s = st();
            if idx >= s.entry_count {
                action_refused(b"copy", b"not-a-file", b"Select a file or folder to copy");
                return D_STATUS;
            }
            let entry = s.entries[idx];
            let mut path = [0u8; PATH_MAX];
            let Some(path_len) = make_child_path(s.path.as_slice(), entry.name_bytes(), &mut path)
            else {
                return D_STATUS;
            };
            s.clip_mode = CLIP_COPY;
            let name_len = entry.name_len.min(MAX_NAME);
            s.clip_name[..name_len].copy_from_slice(&entry.name[..name_len]);
            s.clip_name_len = name_len;
            s.clip_path[..path_len].copy_from_slice(&path[..path_len]);
            s.clip_path_len = path_len;
            s.clip_size = entry.size;
            s.clip_is_dir = entry.is_dir;
            log_begin();
            put(b"clipboard action=copy name=");
            put_quoted(entry.name_bytes());
            put(b" path=");
            put_quoted(&path[..path_len]);
            put(b"\r\n");
            set_status(b"Copied to clipboard");
            D_ACTIONS | D_STATUS
        }
        BTN_PASTE => {
            if !current_is_disk() || recycle {
                action_refused(b"paste", b"read-only", b"Read-only: /ram actions disabled");
                return D_STATUS;
            }
            let s = st();
            if s.clip_mode == CLIP_NONE {
                action_refused(b"paste", b"empty-clipboard", b"Nothing to paste");
                return D_STATUS;
            }
            if s.clip_mode == CLIP_CUT {
                let clip_name_len = s.clip_name_len;
                let mut name = [0u8; MAX_NAME];
                name[..clip_name_len].copy_from_slice(&s.clip_name[..clip_name_len]);
                let mut src = [0u8; PATH_MAX];
                let src_len = s.clip_path_len;
                src[..src_len].copy_from_slice(&s.clip_path[..src_len]);
                let mut dest = [0u8; PATH_MAX];
                let Some(dest_len) = make_child_path(s.path.as_slice(), &name[..clip_name_len], &mut dest)
                else {
                    set_status(b"Path is too long");
                    return D_STATUS;
                };
                if eq_ignore_ascii(&src[..src_len], &dest[..dest_len]) {
                    log_begin();
                    put(b"paste mode=move src=");
                    put_quoted(&src[..src_len]);
                    put(b" dest=");
                    put_quoted(&dest[..dest_len]);
                    put(b" reason=same result=error\r\n");
                    set_status(b"Source and destination are the same");
                    return D_STATUS;
                }
                if path_exists(&dest[..dest_len]) {
                    log_begin();
                    put(b"paste mode=move src=");
                    put_quoted(&src[..src_len]);
                    put(b" dest=");
                    put_quoted(&dest[..dest_len]);
                    put(b" reason=exists result=error\r\n");
                    set_status(b"Name already exists");
                    return D_STATUS;
                }
                let result = sys::rename(&src[..src_len], &dest[..dest_len]);
                if result == 0 {
                    s.clip_mode = CLIP_NONE;
                    let mut path = [0u8; PATH_MAX];
                    let len = current_path_into(&mut path);
                    log_begin();
                    put(b"paste mode=move src=");
                    put_quoted(&src[..src_len]);
                    put(b" dest=");
                    put_quoted(&dest[..dest_len]);
                    put(b" result=ok\r\n");
                    start_listing(&path[..len], b"refresh");
                    set_status(b"Moved");
                    return D_FULL;
                }
                log_begin();
                put(b"paste mode=move src=");
                put_quoted(&src[..src_len]);
                put(b" dest=");
                put_quoted(&dest[..dest_len]);
                put(b" reason=io code=");
                put_i64(result);
                put(b" result=error\r\n");
                set_status(b"Could not move item");
                return D_STATUS;
            }
            let name_len = s.clip_name_len.min(MAX_NAME);
            s.copy_src_name[..name_len].copy_from_slice(&s.clip_name[..name_len]);
            s.copy_src_name_len = name_len;
            let path_len = s.clip_path_len.min(PATH_MAX);
            s.copy_src_path[..path_len].copy_from_slice(&s.clip_path[..path_len]);
            s.copy_src_path_len = path_len;
            let size = s.clip_size;
            let mut suggested = [0u8; MAX_NAME];
            let suggested_len = suggest_copy_name(&s.copy_src_name[..name_len], &mut suggested);
            let _ = size;
            open_prompt(P_COPY, &suggested[..suggested_len]);
            D_MODAL
        }
        BTN_RENAME => {
            if !current_is_disk() || recycle {
                action_refused(b"rename", b"read-only", b"Read-only: /ram actions disabled");
                return D_STATUS;
            }
            let selected = st().selected;
            let Some(idx) = selected else {
                action_refused(b"rename", b"no-selection", b"Select an item first");
                return D_STATUS;
            };
            let s = st();
            if idx >= s.entry_count {
                return D_STATUS;
            }
            let entry = s.entries[idx];
            let mut initial = [0u8; MAX_NAME];
            let count = entry.name_len.min(initial.len());
            initial[..count].copy_from_slice(entry.name_bytes());
            open_prompt(P_RENAME, &initial[..count]);
            D_MODAL
        }
        BTN_DELETE => {
            if !current_is_disk() {
                action_refused(b"delete", b"read-only", b"Read-only: /ram actions disabled");
                return D_STATUS;
            }
            let selected = st().selected;
            let Some(idx) = selected else {
                action_refused(b"delete", b"no-selection", b"Select an item first");
                return D_STATUS;
            };
            let s = st();
            if idx >= s.entry_count {
                return D_STATUS;
            }
            open_prompt(P_DELETE, b"");
            confirm_prompt()
        }
        BTN_SORT => open_sort_menu(sort_rect().x, sort_rect().y + sort_rect().h),
        BTN_VIEW => open_view_menu(view_rect().x, view_rect().y + view_rect().h),
        _ => 0,
    }
}

fn open_delete_prompt(permanent: bool) -> u8 {
    let selected = st().selected;
    let Some(idx) = selected else {
        set_status(b"Select an item first");
        return D_STATUS;
    };
    if idx >= st().entry_count {
        return 0;
    }
    if !permanent && !is_recycle_path(st().path.as_slice()) {
        open_prompt(P_DELETE, b"");
        return confirm_prompt();
    }
    open_prompt(P_DELETE, b"");
    st().prompt_permanent = permanent;
    D_MODAL
}

fn log_delete_result(name: &[u8], is_dir: bool, permanent: bool) {
    log_begin();
    put(b"delete name=");
    put_quoted(name);
    put(b" kind=");
    put(if is_dir { b"dir" } else { b"file" });
    if permanent {
        put(b" permanent=yes");
    }
    put(b" result=ok\r\n");
}

fn confirm_prompt() -> u8 {
    let s = st();
    let prompt = s.prompt;
    if prompt == P_NONE {
        return 0;
    }
    if prompt == P_CLOSE {
        let bytes = s.copy_bytes;
        let dest_len = s.copy_dest_path_len;
        let dest = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
        dest[..dest_len].copy_from_slice(&s.copy_dest_path[..dest_len]);
        let is_dir = s.copy_is_dir;
        close_copy_handles(s);
        s.copy_active = false;
        s.copy_is_dir = false;
        s.copy_dir_depth = 0;
        s.copy_chunks = 0;
        s.prompt = P_NONE;
        log_begin();
        put(b"copy-cancel dest=");
        put_quoted(&dest[..dest_len]);
        put(b" bytes=");
        put_u64(bytes);
        put(b" result=cancelled\r\n");
        let removed = if is_dir {
            remove_tree(&dest[..dest_len], true, 8)
        } else {
            sys::unlink(&dest[..dest_len])
        };
        log_begin();
        put(b"copy-cleanup dest=");
        put_quoted(&dest[..dest_len]);
        put(b" removed=");
        put(if removed == 0 { b"yes" } else { b"no" });
        put(b" code=");
        put_i64(removed);
        put(b"\r\n");
        log_begin();
        put(b"close-confirm removed=");
        put(if removed == 0 { b"yes" } else { b"no" });
        put(b"\r\n");
        // SAFETY: single-threaded user process; the main loop consumes this.
        unsafe {
            *core::ptr::addr_of_mut!(CLOSE_REQUESTED) = true;
        }
        return D_FULL;
    }
    if prompt == P_PROPERTIES {
        close_prompt();
        log_begin();
        put(b"properties-close\r\n");
        return D_FULL;
    }
    if prompt == P_EMPTY {
        close_prompt();
        return empty_recycle();
    }
    let idx = s.prompt_index;
    let mut name_buf = [0u8; 64];
    let name_len = s.field.text.as_bytes().len().min(name_buf.len());
    name_buf[..name_len].copy_from_slice(&s.field.text.as_bytes()[..name_len]);
    let name = &name_buf[..name_len];
    let current = s.path;
    let current_path = current.as_slice();
    let permanent = s.prompt_permanent;
    let recycle_view = is_recycle_path(current_path);

    match prompt {
        P_NEW_FOLDER => {
            if !path_is_disk(current_path) || recycle_view {
                action_refused(
                    b"new-folder",
                    b"read-only",
                    b"Read-only: /ram actions disabled",
                );
                close_prompt();
                return D_FULL;
            }
            let child = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
            let child_len = match validate_and_build(current_path, name, &mut *child) {
                Ok(len) => len,
                Err(reason) => {
                    log_invalid_name(name, reason);
                    set_invalid_status(reason);
                    return D_STATUS | D_MODAL;
                }
            };
            let result = sys::mkdir(&child[..child_len]);
            if result == 0 {
                let parent = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
                let parent_len = current_path_into(&mut *parent);
                close_prompt();
                log_begin();
                put(b"new-folder name=");
                put_quoted(name);
                put(b" path=");
                put_quoted(&child[..child_len]);
                put(b" result=ok\r\n");
                start_listing(&parent[..parent_len], b"refresh");
                set_status(b"Folder created");
                return D_FULL;
            }
            close_prompt();
            log_begin();
            put(b"new-folder name=");
            put_quoted(name);
            put(b" result=error code=");
            put_i64(result);
            put(b"\r\n");
            if result == sys::E_EXISTS {
                set_status(b"Name already exists");
            } else if result == sys::E_NOT_PERMITTED {
                set_status(b"Read-only location");
            } else {
                set_status(b"Could not create folder");
            }
            D_FULL
        }
        P_NEW_FILE => {
            if !path_is_disk(current_path) || recycle_view {
                action_refused(b"new-file", b"read-only", b"Read-only: /ram actions disabled");
                close_prompt();
                return D_FULL;
            }
            let child = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
            let child_len = match validate_and_build(current_path, name, &mut *child) {
                Ok(len) => len,
                Err(reason) => {
                    log_invalid_name(name, reason);
                    set_invalid_status(reason);
                    return D_STATUS | D_MODAL;
                }
            };
            if path_exists(&child[..child_len]) {
                close_prompt();
                log_begin();
                put(b"new-file name=");
                put_quoted(name);
                put(b" result=error reason=exists code=");
                put_i64(sys::E_EXISTS);
                put(b"\r\n");
                set_status(b"Name already exists");
                return D_FULL;
            }
            let fd = sys::open_flags(&child[..child_len], sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
            if fd >= 0 {
                let _ = sys::fsync(fd as u64);
                let _ = sys::close(fd as u64);
                let parent = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
                let parent_len = current_path_into(&mut *parent);
                close_prompt();
                log_begin();
                put(b"new-file name=");
                put_quoted(name);
                put(b" path=");
                put_quoted(&child[..child_len]);
                put(b" result=ok\r\n");
                start_listing(&parent[..parent_len], b"refresh");
                set_status(b"File created");
                return D_FULL;
            }
            close_prompt();
            log_begin();
            put(b"new-file name=");
            put_quoted(name);
            put(b" result=error code=");
            put_i64(fd);
            put(b"\r\n");
            set_status(b"Could not create file");
            D_FULL
        }
        P_RENAME => {
            if !path_is_disk(current_path) || recycle_view {
                action_refused(b"rename", b"read-only", b"Read-only: /ram actions disabled");
                close_prompt();
                return D_FULL;
            }
            if idx >= st().entry_count {
                close_prompt();
                return D_FULL;
            }
            let old_entry = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_ENTRY) };
            *old_entry = st().entries[idx];
            let new_path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
            let new_len = match validate_and_build(current_path, name, &mut *new_path) {
                Ok(len) => len,
                Err(reason) => {
                    log_invalid_name(name, reason);
                    set_invalid_status(reason);
                    return D_STATUS | D_MODAL;
                }
            };
            let old_path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
            let Some(old_len) =
                make_child_path(current_path, old_entry.name_bytes(), &mut *old_path)
            else {
                close_prompt();
                return D_FULL;
            };
            if old_entry.name_bytes() == name {
                close_prompt();
                log_begin();
                put(b"rename result=unchanged\r\n");
                return D_FULL;
            }
            let result = sys::rename(&old_path[..old_len], &new_path[..new_len]);
            if result == 0 {
                let parent = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
                let parent_len = current_path_into(&mut *parent);
                close_prompt();
                log_begin();
                put(b"rename old=");
                put_quoted(old_entry.name_bytes());
                put(b" new=");
                put_quoted(name);
                put(b" result=ok\r\n");
                start_listing(&parent[..parent_len], b"refresh");
                set_status(b"Renamed");
                return D_FULL;
            }
            close_prompt();
            log_begin();
            put(b"rename-error old=");
            put_quoted(old_entry.name_bytes());
            put(b" new=");
            put_quoted(name);
            put(b" reason=");
            if result == sys::E_EXISTS {
                put(b"exists");
            } else {
                put(b"io");
            }
            put(b" code=");
            put_i64(result);
            put(b"\r\n");
            if result == sys::E_EXISTS {
                set_status(b"Name already exists");
            } else {
                set_status(b"Rename failed");
            }
            D_FULL
        }
        P_COPY => {
            if !path_is_disk(current_path) || recycle_view {
                action_refused(b"copy", b"read-only", b"Read-only: /ram actions disabled");
                close_prompt();
                return D_FULL;
            }
            let dest_path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
            let dest_len = match validate_and_build(current_path, name, &mut *dest_path) {
                Ok(len) => len,
                Err(reason) => {
                    log_invalid_name(name, reason);
                    set_invalid_status(reason);
                    return D_STATUS | D_MODAL;
                }
            };
            let src_name_len = st().copy_src_name_len;
            let src_name = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_NAME) };
            src_name[..src_name_len].copy_from_slice(&st().copy_src_name[..src_name_len]);
            let src_path_len = st().copy_src_path_len;
            let src_path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
            src_path[..src_path_len].copy_from_slice(&st().copy_src_path[..src_path_len]);
            let total = st().clip_size;
            let is_dir = st().clip_is_dir;
            close_prompt();
            start_copy(
                &src_name[..src_name_len],
                &src_path[..src_path_len],
                name,
                &dest_path[..dest_len],
                total,
                is_dir,
            );
            D_FULL
        }
        P_DELETE => {
            if !path_is_disk(current_path) {
                action_refused(b"delete", b"read-only", b"Read-only: /ram actions disabled");
                close_prompt();
                return D_FULL;
            }
            if idx >= st().entry_count {
                close_prompt();
                return D_FULL;
            }
            let entry = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_ENTRY) };
            *entry = st().entries[idx];
            let child = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
            let Some(child_len) = make_child_path(current_path, entry.name_bytes(), &mut *child)
            else {
                close_prompt();
                return D_FULL;
            };
            if recycle_view {
                let stored = &entry.stored[..entry.stored_len];
                let stored_path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
                let code = match recycle_selected_path(stored, &mut *stored_path) {
                    Some(len) => remove_tree(&stored_path[..len], entry.is_dir, 8),
                    None => sys::E_INVALID_ARGUMENT,
                };
                if code == 0 {
                    if let Some(rec_idx) = find_recycle_record(stored) {
                        remove_recycle_record_at(rec_idx);
                    }
                    clear_undo_for_stored(stored);
                    let path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_C) };
                    let len = current_path_into(&mut *path);
                    close_prompt();
                    log_delete_result(entry.name_bytes(), entry.is_dir, true);
                    log_begin();
                    put(b"recycle delete-permanent stored=\"");
                    put(stored);
                    put(b"\" result=ok\r\n");
                    start_listing(&path[..len], b"refresh");
                    set_status(b"Permanently deleted");
                    return D_FULL;
                }
                close_prompt();
                log_begin();
                put(b"delete-error name=");
                put_quoted(entry.name_bytes());
                put(b" reason=io code=");
                put_i64(code);
                put(b"\r\n");
                set_status(b"Delete failed");
                return D_FULL;
            }
            if permanent {
                let code = remove_tree(&child[..child_len], entry.is_dir, 8);
                if code == 0 {
                    let path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_C) };
                    let len = current_path_into(&mut *path);
                    close_prompt();
                    log_delete_result(entry.name_bytes(), entry.is_dir, true);
                    start_listing(&path[..len], b"refresh");
                    set_status(if permanent { b"Permanently deleted" } else { b"Deleted" });
                    return D_FULL;
                }
                close_prompt();
                log_begin();
                put(b"delete-error name=");
                put_quoted(entry.name_bytes());
                put(b" reason=");
                if code == sys::E_NOT_EMPTY {
                    put(b"not-empty");
                } else {
                    put(b"io");
                }
                put(b" code=");
                put_i64(code);
                put(b"\r\n");
                set_status(if code == sys::E_NOT_EMPTY {
                    b"Folder is not empty"
                } else {
                    b"Delete failed"
                });
                return D_FULL;
            }
            if !ensure_recycle_dir() {
                close_prompt();
                log_begin();
                put(b"delete-error name=");
                put_quoted(entry.name_bytes());
                put(b" reason=recycle-dir\r\n");
                set_status(b"Delete failed");
                return D_FULL;
            }
            let mut stored_name = [0u8; 24];
            let stored_len = next_recycle_stored_name(&mut stored_name);
            if stored_len == 0 {
                close_prompt();
                log_begin();
                put(b"delete-error name=");
                put_quoted(entry.name_bytes());
                put(b" reason=recycle-full\r\n");
                set_status(b"Delete failed");
                return D_FULL;
            }
            let dest = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_B) };
            let Some(dest_len) = recycle_selected_path(&stored_name[..stored_len], &mut *dest) else {
                close_prompt();
                return D_FULL;
            };
            let result = sys::rename(&child[..child_len], &dest[..dest_len]);
            if result == 0 {
                let rec = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_REC) };
                *rec = RecycleRec::EMPTY;
                rec.stored[..stored_len].copy_from_slice(&stored_name[..stored_len]);
                rec.stored_len = stored_len;
                rec.is_dir = entry.is_dir;
                rec.orig[..child_len].copy_from_slice(&child[..child_len]);
                rec.orig_len = child_len;
                let mut time_buf = [0u8; 24];
                let time_len = format_civil_datetime(now_wall_seconds(), &mut time_buf);
                rec.time[..time_len].copy_from_slice(&time_buf[..time_len]);
                rec.time_len = time_len;
                let indexed = append_recycle_record(rec);
                let undo_name_len = entry.name_len.min(MAX_NAME);
                s.undo_available = true;
                s.undo_name[..undo_name_len].copy_from_slice(&entry.name[..undo_name_len]);
                s.undo_name_len = undo_name_len;
                s.undo_stored[..stored_len].copy_from_slice(&stored_name[..stored_len]);
                s.undo_stored_len = stored_len;
                s.undo_orig[..child_len].copy_from_slice(&child[..child_len]);
                s.undo_orig_len = child_len;
                let path = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_C) };
                let len = current_path_into(&mut *path);
                close_prompt();
                log_delete_result(entry.name_bytes(), entry.is_dir, false);
                log_begin();
                put(b"recycle delete name=");
                put_quoted(entry.name_bytes());
                put(b" stored=\"");
                put(&stored_name[..stored_len]);
                put(b"\" original=");
                put_quoted(&child[..child_len]);
                put(b" time=");
                put_quoted(&time_buf[..time_len]);
                put(b" index=");
                put(if indexed { b"ok" } else { b"error" });
                put(b" result=ok\r\n");
                start_listing(&path[..len], b"refresh");
                set_status(b"Moved to Recycle Bin");
                return D_FULL;
            }
            close_prompt();
            log_begin();
            put(b"delete-error name=");
            put_quoted(entry.name_bytes());
            put(b" reason=io code=");
            put_i64(result);
            put(b"\r\n");
            set_status(b"Delete failed");
            D_FULL
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Copy engine (bounded chunks, cancel removes the partial file)
// ---------------------------------------------------------------------------

fn path_exists(path: &[u8]) -> bool {
    let fd = sys::open(path);
    if fd >= 0 {
        let _ = sys::close(fd as u64);
        return true;
    }
    if fd == sys::E_IS_DIR {
        return true;
    }
    let dir_fd = sys::open_flags(path, sys::O_READ | sys::O_DIRECTORY);
    if dir_fd >= 0 {
        let _ = sys::close(dir_fd as u64);
        return true;
    }
    false
}

fn log_copy_error(dest: &[u8], reason: &[u8], code: i64, status: &[u8]) {
    log_begin();
    put(b"copy-error dest=");
    put_quoted(dest);
    put(b" reason=");
    put(reason);
    put(b" code=");
    put_i64(code);
    put(b" status=");
    put_quoted(status);
    put(b"\r\n");
    set_status(status);
}

fn build_tree_path(root: &[u8], rel: &[u8], out: &mut [u8; PATH_MAX]) -> Option<usize> {
    if rel.is_empty() {
        if root.len() >= PATH_MAX {
            return None;
        }
        out[..root.len()].copy_from_slice(root);
        Some(root.len())
    } else {
        make_child_path(root, rel, out)
    }
}

#[inline(never)]
fn scan_tree_sizes(root: &[u8], bytes: &mut u64, entries: &mut u32) -> bool {
    let s = st();
    s.copy_dir_depth = 0;
    s.copy_dir_rel_len[0] = 0;
    s.copy_dir_index[0] = 0;
    let scratch = unsafe { &mut *core::ptr::addr_of_mut!(NAME_SCRATCH) };
    let dir_path = unsafe { &mut *core::ptr::addr_of_mut!(COPY_SCAN_DIR) };
    let child = unsafe { &mut *core::ptr::addr_of_mut!(COPY_SCAN_CHILD) };
    let parent_rel = unsafe { &mut *core::ptr::addr_of_mut!(COPY_REL_TMP) };
    loop {
        let depth = s.copy_dir_depth;
        let rel_len = s.copy_dir_rel_len[depth];
        let dir_len = if rel_len == 0 {
            if root.len() >= PATH_MAX {
                return false;
            }
            dir_path[..root.len()].copy_from_slice(root);
            root.len()
        } else {
            parent_rel[..rel_len].copy_from_slice(&s.copy_dir_rel[depth][..rel_len]);
            match make_child_path(root, &parent_rel[..rel_len], &mut *dir_path) {
                Some(len) => len,
                None => return false,
            }
        };
        let fd = sys::open_flags(&dir_path[..dir_len], sys::O_READ | sys::O_DIRECTORY);
        if fd < 0 {
            return false;
        }
        let idx = s.copy_dir_index[depth];
        let n = sys::readdir_fd(fd as u64, idx, &mut scratch[..]);
        let _ = sys::close(fd as u64);
        if n < 0 {
            return false;
        }
        if n == 0 {
            if depth == 0 {
                return true;
            }
            s.copy_dir_depth = depth - 1;
            continue;
        }
        s.copy_dir_index[depth] = idx + 1;
        let name_len = n as usize;
        if name_len == 0 || name_len >= PATH_MAX || name_len > scratch.len() {
            return false;
        }
        {
            let name = &scratch[..name_len];
            if name == b"." || name == b".." {
                continue;
            }
            let Some(child_len) = make_child_path(&dir_path[..dir_len], name, &mut *child) else {
                return false;
            };
            if *entries >= COPY_TREE_ENTRIES {
                return false;
            }
            *entries += 1;
            let mut info = sys::VfsStat::ZERO;
            if sys::stat(&child[..child_len], &mut info) < 0 {
                return false;
            }
            if info.kind != 2 {
                *bytes = bytes.saturating_add(info.size);
                continue;
            }
            if depth + 1 >= COPY_DEPTH {
                return false;
            }
            let old_len = rel_len;
            let new_len = if old_len == 0 { name_len } else { old_len + 1 + name_len };
            if new_len >= PATH_MAX {
                return false;
            }
            if old_len != 0 {
                parent_rel[..old_len].copy_from_slice(&s.copy_dir_rel[depth][..old_len]);
            }
            if depth + 1 < COPY_DEPTH {
                let dest_rel = &mut s.copy_dir_rel[depth + 1];
                if old_len == 0 {
                    dest_rel[..name_len].copy_from_slice(name);
                } else {
                    dest_rel[..old_len].copy_from_slice(&parent_rel[..old_len]);
                    dest_rel[old_len] = b'/';
                    dest_rel[old_len + 1..new_len].copy_from_slice(name);
                }
                s.copy_dir_rel_len[depth + 1] = new_len;
                s.copy_dir_index[depth + 1] = 0;
                s.copy_dir_depth = depth + 1;
            }
        }
    }
}

#[inline(never)]
fn start_copy(
    source_name: &[u8],
    source_path: &[u8],
    dest_name: &[u8],
    dest_path: &[u8],
    total: u64,
    is_dir: bool,
) {
    let source_len = source_path.len();
    if source_len == 0 || source_len >= PATH_MAX {
        set_status(b"Invalid name");
        return;
    }
    if path_exists(dest_path) {
        log_copy_error(dest_path, b"exists", sys::E_EXISTS, b"Name already exists");
        return;
    }
    let mut copy_total = total;
    if is_dir {
        let mut scanned = 0u64;
        let mut entries = 0u32;
        if !scan_tree_sizes(source_path, &mut scanned, &mut entries) {
            log_copy_error(dest_path, b"scan", sys::E_IO, b"Could not read folder");
            return;
        }
        let made = sys::mkdir(dest_path);
        if made != 0 {
            let (reason, status): (&[u8], &[u8]) = if made == sys::E_EXISTS {
                (b"exists", b"Name already exists")
            } else if made == sys::E_NOT_PERMITTED {
                (b"read-only", b"Read-only location")
            } else if made == sys::E_NO_SPACE {
                (b"disk-full", b"Disk full")
            } else {
                (b"create", b"Could not create folder")
            };
            log_copy_error(dest_path, reason, made, status);
            return;
        }
        copy_total = scanned;
    }
    let mut src_fd = 0i64;
    let mut dst_fd = 0i64;
    if !is_dir {
        src_fd = sys::open_flags(source_path, sys::O_READ);
        if src_fd < 0 {
            log_copy_error(dest_path, b"open-source", src_fd, b"Could not open file");
            return;
        }
        dst_fd = sys::open_flags(dest_path, sys::O_WRITE | sys::O_CREATE);
        if dst_fd < 0 {
            let _ = sys::close(src_fd as u64);
            let (reason, status): (&[u8], &[u8]) = if dst_fd == sys::E_EXISTS {
                (b"exists", b"Name already exists")
            } else if dst_fd == sys::E_NOT_PERMITTED {
                (b"read-only", b"Read-only location")
            } else if dst_fd == sys::E_NO_SPACE {
                (b"disk-full", b"Disk full")
            } else {
                (b"create", b"Could not create file")
            };
            log_copy_error(dest_path, reason, dst_fd, status);
            return;
        }
    }
    let s = st();
    let name_count = dest_name.len().min(MAX_NAME - 1);
    s.copy_dest_name[..name_count].copy_from_slice(&dest_name[..name_count]);
    s.copy_dest_name_len = name_count;
    let path_count = dest_path.len().min(PATH_MAX - 1);
    s.copy_dest_path[..path_count].copy_from_slice(&dest_path[..path_count]);
    s.copy_dest_path_len = path_count;
    s.copy_src_fd = if src_fd > 0 { src_fd as u64 } else { 0 };
    s.copy_dst_fd = if dst_fd > 0 { dst_fd as u64 } else { 0 };
    s.copy_total = copy_total;
    s.copy_bytes = 0;
    s.copy_chunks = 0;
    s.copy_is_dir = is_dir;
    s.copy_dir_depth = 0;
    s.copy_dir_rel_len[0] = 0;
    s.copy_dir_index[0] = 0;
    s.copy_start_tick = current_ticks();
    s.copy_active = true;
    s.hover_btn = BTN_NONE;
    s.last_click_index = None;
    clear_status();
    log_begin();
    put(b"copy-start src=");
    put_quoted(source_name);
    put(b" dest=");
    put_quoted(dest_path);
    put(b" size=");
    put_u64(copy_total);
    put(b" tick=");
    put_u64(s.copy_start_tick);
    if is_dir {
        put(b" kind=dir");
    }
    put(b"\r\n");
}

fn close_copy_handles(s: &mut State) {
    if s.copy_src_fd != 0 {
        let _ = sys::close(s.copy_src_fd);
        s.copy_src_fd = 0;
    }
    if s.copy_dst_fd != 0 {
        let _ = sys::close(s.copy_dst_fd);
        s.copy_dst_fd = 0;
    }
}

fn log_copy_progress(dest: &[u8], bytes: u64, start_tick: u64) {
    log_begin();
    put(b"copy-progress dest=");
    put_quoted(dest);
    put(b" bytes=");
    put_u64(bytes);
    put(b" tick=");
    let now = current_ticks();
    put_u64(now);
    put(b" elapsed-ticks=");
    put_u64(now.saturating_sub(start_tick));
    put(b"\r\n");
}

fn refresh_after_copy(status: &[u8]) {
    let mut path = [0u8; PATH_MAX];
    let len = current_path_into(&mut path);
    start_listing(&path[..len], b"refresh");
    set_status(status);
}

#[inline(never)]
fn cancel_copy_ui() -> u8 {
    let s = st();
    if !s.copy_active {
        return 0;
    }
    let bytes = s.copy_bytes;
    let start_tick = s.copy_start_tick;
    let dest_len = s.copy_dest_path_len;
    let dest_buf = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
    dest_buf[..dest_len].copy_from_slice(&s.copy_dest_path[..dest_len]);
    let dest = &dest_buf[..dest_len];
    let is_dir = s.copy_is_dir;
    close_copy_handles(s);
    s.copy_active = false;
    s.copy_is_dir = false;
    s.copy_dir_depth = 0;
    s.copy_chunks = 0;
    log_begin();
    put(b"copy-cancel dest=");
    put_quoted(&dest[..dest_len]);
    put(b" bytes=");
    put_u64(bytes);
    put(b" result=cancelled tick=");
    let now = current_ticks();
    put_u64(now);
    put(b" elapsed-ticks=");
    put_u64(now.saturating_sub(start_tick));
    put(b"\r\n");
    let removed = if is_dir {
        remove_tree(&dest[..dest_len], true, 8)
    } else {
        sys::unlink(&dest[..dest_len])
    };
    log_begin();
    put(b"copy-cleanup dest=");
    put_quoted(&dest[..dest_len]);
    put(b" removed=");
    put(if removed == 0 { b"yes" } else { b"no" });
    put(b" code=");
    put_i64(removed);
    put(b"\r\n");
    refresh_after_copy(if removed == 0 {
        b"Copy cancelled"
    } else {
        b"Copy cancelled; cleanup failed"
    });
    D_FULL
}

#[inline(never)]
fn fail_copy(reason: &[u8], code: i64, status: &[u8]) -> u8 {
    let s = st();
    let bytes = s.copy_bytes;
    let start_tick = s.copy_start_tick;
    let dest_len = s.copy_dest_path_len;
    let dest_buf = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
    dest_buf[..dest_len].copy_from_slice(&s.copy_dest_path[..dest_len]);
    let dest = &dest_buf[..dest_len];
    let is_dir = s.copy_is_dir;
    close_copy_handles(s);
    s.copy_active = false;
    s.copy_is_dir = false;
    s.copy_dir_depth = 0;
    s.copy_chunks = 0;
    log_begin();
    put(b"copy-cancel dest=");
    put_quoted(&dest[..dest_len]);
    put(b" bytes=");
    put_u64(bytes);
    put(b" result=error tick=");
    let now = current_ticks();
    put_u64(now);
    put(b" elapsed-ticks=");
    put_u64(now.saturating_sub(start_tick));
    put(b"\r\n");
    log_copy_error(&dest[..dest_len], reason, code, status);
    let removed = if is_dir {
        remove_tree(&dest[..dest_len], true, 8)
    } else {
        sys::unlink(&dest[..dest_len])
    };
    log_begin();
    put(b"copy-cleanup dest=");
    put_quoted(&dest[..dest_len]);
    put(b" removed=");
    put(if removed == 0 { b"yes" } else { b"no" });
    put(b" code=");
    put_i64(removed);
    put(b"\r\n");
    refresh_after_copy(if removed == 0 {
        status
    } else {
        b"Copy failed; cleanup failed"
    });
    D_FULL
}

#[inline(never)]
fn copy_step() -> u8 {
    let s = st();
    if !s.copy_active {
        return 0;
    }
    let src_fd = s.copy_src_fd;
    let dst_fd = s.copy_dst_fd;
    if src_fd == 0 || dst_fd == 0 {
        if s.copy_is_dir {
            return copy_tree_step();
        }
        return 0;
    }
    let buf = io_buf();
    let n = sys::read(src_fd, &mut buf[..COPY_CHUNK]);
    if n == 0 {
        let sync = sys::fsync(dst_fd);
        if sync != 0 {
            return fail_copy(b"fsync", sync, b"Write error");
        }
        let _ = sys::close(dst_fd);
        s.copy_dst_fd = 0;
        let _ = sys::close(src_fd);
        s.copy_src_fd = 0;
        if s.copy_is_dir {
            return D_MODAL;
        }
        let bytes = s.copy_bytes;
        let start_tick = s.copy_start_tick;
        s.copy_active = false;
        s.copy_chunks = 0;
        let dest_len = s.copy_dest_path_len;
        let dest = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
        dest[..dest_len].copy_from_slice(&s.copy_dest_path[..dest_len]);
        log_begin();
        put(b"copy-result dest=");
        put_quoted(&dest[..dest_len]);
        put(b" bytes=");
        put_u64(bytes);
        put(b" fsync=");
        put_i64(sync);
        put(b" result=ok tick=");
        let now = current_ticks();
        put_u64(now);
        put(b" elapsed-ticks=");
        put_u64(now.saturating_sub(start_tick));
        put(b"\r\n");
        refresh_after_copy(b"Copy complete");
        return D_FULL;
    }
    if n < 0 {
        return fail_copy(b"read-error", n, b"Read error");
    }
    let count = n as usize;
    let mut offset = 0usize;
    while offset < count {
        let written = sys::write(dst_fd, &buf[offset..count]);
        if written <= 0 {
            let code = if written == 0 { sys::E_IO } else { written };
            let (reason, status): (&[u8], &[u8]) = if code == sys::E_NO_SPACE {
                (b"disk-full", b"Disk full")
            } else {
                (b"write-error", b"Write error")
            };
            return fail_copy(reason, code, status);
        }
        offset += written as usize;
    }
    let s = st();
    s.copy_bytes = s.copy_bytes.saturating_add(count as u64);
    s.copy_chunks = s.copy_chunks.saturating_add(1);
    let done = s.copy_total != 0 && s.copy_bytes >= s.copy_total;
    if s.copy_chunks % 4 == 0 || done || s.copy_is_dir {
        let dest_len = s.copy_dest_path_len;
        let bytes = s.copy_bytes;
        let start_tick = s.copy_start_tick;
        let dest = unsafe { &mut *core::ptr::addr_of_mut!(CONFIRM_A) };
        dest[..dest_len].copy_from_slice(&s.copy_dest_path[..dest_len]);
        log_copy_progress(&dest[..dest_len], bytes, start_tick);
    }
    D_MODAL
}

#[inline(never)]
fn copy_tree_step() -> u8 {
    let s = st();
    let src_len = s.copy_src_path_len.min(PATH_MAX);
    let dst_len = s.copy_dest_path_len.min(PATH_MAX);
    let src_root = unsafe { &mut *core::ptr::addr_of_mut!(COPY_ROOT_SRC) };
    let dst_root = unsafe { &mut *core::ptr::addr_of_mut!(COPY_ROOT_DST) };
    let dir_src = unsafe { &mut *core::ptr::addr_of_mut!(COPY_DIR_SRC) };
    let dir_dst = unsafe { &mut *core::ptr::addr_of_mut!(COPY_DIR_DST) };
    let child_src = unsafe { &mut *core::ptr::addr_of_mut!(COPY_CHILD_SRC) };
    let child_dst = unsafe { &mut *core::ptr::addr_of_mut!(COPY_CHILD_DST) };
    let name_buf = unsafe { &mut *core::ptr::addr_of_mut!(COPY_NAME_TMP) };
    let parent_rel = unsafe { &mut *core::ptr::addr_of_mut!(COPY_REL_TMP) };
    src_root[..src_len].copy_from_slice(&s.copy_src_path[..src_len]);
    dst_root[..dst_len].copy_from_slice(&s.copy_dest_path[..dst_len]);
    loop {
        let depth = s.copy_dir_depth;
        let rel_len = s.copy_dir_rel_len[depth];
        let dir_src_len = match build_tree_path(
            &src_root[..src_len],
            &s.copy_dir_rel[depth][..rel_len],
            &mut *dir_src,
        ) {
            Some(len) => len,
            None => {
                return fail_copy(
                    b"path-too-long",
                    sys::E_INVALID_ARGUMENT,
                    b"Folder path is too long",
                );
            }
        };
        let dir_dst_len = match build_tree_path(
            &dst_root[..dst_len],
            &s.copy_dir_rel[depth][..rel_len],
            &mut *dir_dst,
        ) {
            Some(len) => len,
            None => {
                return fail_copy(
                    b"path-too-long",
                    sys::E_INVALID_ARGUMENT,
                    b"Folder path is too long",
                );
            }
        };
        let fd = sys::open_flags(&dir_src[..dir_src_len], sys::O_READ | sys::O_DIRECTORY);
        if fd < 0 {
            return fail_copy(b"open-source", fd, b"Could not read folder");
        }
        let idx = s.copy_dir_index[depth];
        let scratch = unsafe { &mut *core::ptr::addr_of_mut!(NAME_SCRATCH) };
        let n = sys::readdir_fd(fd as u64, idx, &mut scratch[..]);
        let _ = sys::close(fd as u64);
        if n < 0 {
            return fail_copy(b"read-error", n, b"Could not read folder");
        }
        if n == 0 {
            if depth == 0 {
                let bytes = s.copy_bytes;
                let start_tick = s.copy_start_tick;
                let dest_name_len = dst_len;
                s.copy_active = false;
                s.copy_is_dir = false;
                s.copy_chunks = 0;
                s.copy_dir_depth = 0;
                log_begin();
                put(b"copy-result dest=");
                put_quoted(&dst_root[..dest_name_len]);
                put(b" bytes=");
                put_u64(bytes);
                put(b" fsync=0 result=ok tick=");
                let now = current_ticks();
                put_u64(now);
                put(b" elapsed-ticks=");
                put_u64(now.saturating_sub(start_tick));
                put(b"\r\n");
                refresh_after_copy(b"Copy complete");
                return D_FULL;
            }
            s.copy_dir_depth = depth - 1;
            continue;
        }
        s.copy_dir_index[depth] = idx + 1;
        let name_len = n as usize;
        if name_len == 0 || name_len >= MAX_NAME || name_len > scratch.len() {
            return fail_copy(b"name-too-long", sys::E_INVALID_ARGUMENT, b"Name is too long");
        }
        name_buf[..name_len].copy_from_slice(&scratch[..name_len]);
        let name = &name_buf[..name_len];
        if name == b"." || name == b".." {
            continue;
        }
        let Some(child_src_len) = make_child_path(&dir_src[..dir_src_len], name, &mut *child_src)
        else {
            return fail_copy(
                b"path-too-long",
                sys::E_INVALID_ARGUMENT,
                b"Folder path is too long",
            );
        };
        let Some(child_dst_len) = make_child_path(&dir_dst[..dir_dst_len], name, &mut *child_dst)
        else {
            return fail_copy(
                b"path-too-long",
                sys::E_INVALID_ARGUMENT,
                b"Folder path is too long",
            );
        };
        let mut info = sys::VfsStat::ZERO;
        if sys::stat(&child_src[..child_src_len], &mut info) < 0 {
            return fail_copy(b"stat", sys::E_IO, b"Could not read folder");
        }
        if info.kind == 2 {
            if depth + 1 >= COPY_DEPTH {
                return fail_copy(b"too-deep", sys::E_INVALID_ARGUMENT, b"Folder is too deep");
            }
            let made = sys::mkdir(&child_dst[..child_dst_len]);
            if made != 0 {
                let (reason, status): (&[u8], &[u8]) = if made == sys::E_EXISTS {
                    (b"exists", b"Name already exists")
                } else if made == sys::E_NOT_PERMITTED {
                    (b"read-only", b"Read-only location")
                } else if made == sys::E_NO_SPACE {
                    (b"disk-full", b"Disk full")
                } else {
                    (b"create", b"Could not create folder")
                };
                return fail_copy(reason, made, status);
            }
            if rel_len != 0 {
                parent_rel[..rel_len].copy_from_slice(&s.copy_dir_rel[depth][..rel_len]);
            }
            let new_len = if rel_len == 0 {
                name_len
            } else {
                rel_len + 1 + name_len
            };
            if new_len >= PATH_MAX {
                return fail_copy(
                    b"path-too-long",
                    sys::E_INVALID_ARGUMENT,
                    b"Folder path is too long",
                );
            }
            let dest_rel = &mut s.copy_dir_rel[depth + 1];
            if rel_len == 0 {
                dest_rel[..name_len].copy_from_slice(name);
            } else {
                dest_rel[..rel_len].copy_from_slice(&parent_rel[..rel_len]);
                dest_rel[rel_len] = b'/';
                dest_rel[rel_len + 1..new_len].copy_from_slice(name);
            }
            s.copy_dir_rel_len[depth + 1] = new_len;
            s.copy_dir_index[depth + 1] = 0;
            s.copy_dir_depth = depth + 1;
            return D_MODAL;
        }
        let src_fd = sys::open_flags(&child_src[..child_src_len], sys::O_READ);
        if src_fd < 0 {
            return fail_copy(b"open-source", src_fd, b"Could not open file");
        }
        let dst_fd = sys::open_flags(&child_dst[..child_dst_len], sys::O_WRITE | sys::O_CREATE);
        if dst_fd < 0 {
            let _ = sys::close(src_fd as u64);
            let (reason, status): (&[u8], &[u8]) = if dst_fd == sys::E_EXISTS {
                (b"exists", b"Name already exists")
            } else if dst_fd == sys::E_NOT_PERMITTED {
                (b"read-only", b"Read-only location")
            } else if dst_fd == sys::E_NO_SPACE {
                (b"disk-full", b"Disk full")
            } else {
                (b"create", b"Could not create file")
            };
            return fail_copy(reason, dst_fd, status);
        }
        s.copy_src_fd = src_fd as u64;
        s.copy_dst_fd = dst_fd as u64;
        return D_MODAL;
    }
}

// ---------------------------------------------------------------------------
// Opening entries and child reaping
// ---------------------------------------------------------------------------

fn launch_editor(path: &[u8]) -> u8 {
    let _ = poll_children();
    let mut free_slot = 2usize;
    let mut slot = 0usize;
    while slot < 2 {
        if st().children[slot] == 0 {
            free_slot = slot;
            break;
        }
        slot += 1;
    }
    if free_slot == 2 {
        log_begin();
        put(b"open path=");
        put_quoted(path);
        put(b" result=too-many-children\r\n");
        set_status(b"A program is already running");
        return D_STATUS;
    }
    let mut arg = [0u8; PATH_MAX + 1];
    let count = path.len().min(PATH_MAX);
    arg[..count].copy_from_slice(&path[..count]);
    arg[count] = 0;
    let argv = [arg.as_ptr() as u64];
    let result = sys::spawn(b"/disk/bin/editor", &argv);
    if result >= 0 {
        let pid = result as u64;
        st().children[free_slot] = pid;
        log_begin();
        put(b"open path=");
        put_quoted(path);
        put(b" result=launched-editor name=Editor child=");
        put_u64(pid);
        put(b"\r\n");
        set_status(b"Opened in Editor");
        return D_STATUS;
    }
    log_begin();
    put(b"open path=");
    put_quoted(path);
    put(b" result=editor-error code=");
    put_i64(result);
    put(b" status=");
    put_quoted(b"Could not start Editor");
    put(b"\r\n");
    set_status(b"Could not start Editor");
    D_STATUS
}

fn launch_program(path: &[u8]) -> u8 {
    let _ = poll_children();
    let mut free_slot = 2usize;
    let mut slot = 0usize;
    while slot < 2 {
        if st().children[slot] == 0 {
            free_slot = slot;
            break;
        }
        slot += 1;
    }
    if free_slot == 2 {
        log_begin();
        put(b"open path=");
        put_quoted(path);
        put(b" result=too-many-children\r\n");
        set_status(b"A program is already running");
        return D_STATUS;
    }
    let argv: [u64; 0] = [];
    let result = sys::spawn(path, &argv);
    if result >= 0 {
        let pid = result as u64;
        st().children[free_slot] = pid;
        log_begin();
        put(b"open path=");
        put_quoted(path);
        put(b" result=spawned child=");
        put_u64(pid);
        put(b"\r\n");
        set_status(b"Program started");
        return D_STATUS;
    }
    log_begin();
    put(b"open path=");
    put_quoted(path);
    put(b" result=error code=");
    put_i64(result);
    put(b"\r\n");
    set_status(b"Could not start program");
    D_STATUS
}

fn poll_children() -> bool {
    let mut reaped = false;
    let mut slot = 0usize;
    while slot < 2 {
        let pid = st().children[slot];
        if pid != 0 {
            let mut status = 0u64;
            let result = sys::wait_nohang(pid, &mut status as *mut u64 as u64);
            if result == 0 || result == sys::E_NOT_PERMITTED {
                st().children[slot] = 0;
                log_begin();
                put(b"reap child=");
                put_u64(pid);
                put(b" status=");
                put_u64(status);
                put(b" result=ok\r\n");
                reaped = true;
            }
        }
        slot += 1;
    }
    reaped
}

fn open_selected() -> u8 {
    if is_recycle_path(st().path.as_slice()) {
        set_status(b"Use Restore to return this item");
        return D_STATUS;
    }
    let selected = st().selected;
    let Some(idx) = selected else {
        set_status(b"Select a folder or file first");
        return D_STATUS;
    };
    let s = st();
    if idx >= s.entry_count {
        return 0;
    }
    let entry = s.entries[idx];
    let current = s.path;
    let mut child = [0u8; PATH_MAX];
    let Some(child_len) = make_child_path(current.as_slice(), entry.name_bytes(), &mut child)
    else {
        return 0;
    };
    if entry.is_dir {
        navigate_to(&child[..child_len], true, b"open");
        return D_FULL;
    }
    match file_assoc::classify(&child[..child_len]) {
        file_assoc::EDITOR => launch_editor(&child[..child_len]),
        file_assoc::PROGRAM => launch_program(&child[..child_len]),
        _ => {
            log_begin();
            put(b"open path=");
            put_quoted(&child[..child_len]);
            put(b" result=no-app status=");
            put_quoted(file_assoc::UNSUPPORTED_STATUS);
            put(b"\r\n");
            set_status(file_assoc::UNSUPPORTED_STATUS);
            D_STATUS
        }
    }
}

// ---------------------------------------------------------------------------
// Input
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
            _ => Some(lower),
        }
    } else {
        Some(lower)
    }
}

fn focus_address(mode: &[u8]) {
    let s = st();
    s.address_focused = true;
    s.search_focused = false;
    s.address_field.text.clear();
    s.address_field.placeholder = b"Type a path";
    log_begin();
    put(b"address focus mode=");
    put(mode);
    put(b"\r\n");
}

fn focus_search() {
    let s = st();
    s.search_focused = true;
    s.address_focused = false;
    log_begin();
    put(b"search focus\r\n");
}

fn commit_address() -> u8 {
    let s = st();
    let raw = s.address_field.text.as_bytes();
    let mut path_buf = [0u8; PATH_MAX];
    let mut start = 0usize;
    while start < raw.len() && raw[start] == b' ' {
        start += 1;
    }
    let mut end = raw.len();
    while end > start && raw[end - 1] == b' ' {
        end -= 1;
    }
    while end > start + 1 && raw[end - 1] == b'/' {
        end -= 1;
    }
    let len = end.saturating_sub(start);
    if len == 0 || len >= PATH_MAX {
        log_begin();
        put(b"address error path=");
        put_quoted(&raw[start..end]);
        put(b" code=");
        put_i64(sys::E_INVALID_ARGUMENT);
        put(b"\r\n");
        set_status(b"Path not found");
        return D_TOOLBAR | D_STATUS;
    }
    path_buf[..len].copy_from_slice(&raw[start..end]);
    let path = &path_buf[..len];
    if !path_is_disk(path) && !path_is_ram(path) {
        log_begin();
        put(b"address error path=");
        put_quoted(path);
        put(b" code=");
        put_i64(sys::E_NOT_FOUND);
        put(b"\r\n");
        set_status(b"Path not found");
        return D_TOOLBAR | D_STATUS;
    }
    let fd = sys::open_flags(path, sys::O_READ | sys::O_DIRECTORY);
    if fd < 0 {
        log_begin();
        put(b"address error path=");
        put_quoted(path);
        put(b" code=");
        put_i64(fd);
        put(b"\r\n");
        set_status(b"Path not found");
        return D_TOOLBAR | D_STATUS;
    }
    let _ = sys::close(fd as u64);
    s.address_focused = false;
    log_begin();
    put(b"address commit path=");
    put_quoted(path);
    put(b" result=ok\r\n");
    navigate_to(path, true, b"address");
    D_FULL
}

fn row_at(y: i64, scroll: usize, _count: usize) -> Option<usize> {
    if y < list_y() + header_h() || y >= list_y() + list_h() {
        return None;
    }
    let row = (y - (list_y() + header_h())) / row_h();
    if row < 0 || row as usize >= visible_rows() {
        return None;
    }
    let pos = scroll + row as usize;
    if pos < visible_count() {
        view_entry_at(pos)
    } else {
        None
    }
}

fn button_region(btn: u8) -> u8 {
    match btn {
        BTN_BACK | BTN_FORWARD | BTN_UP => D_TOOLBAR,
        BTN_NEW_FOLDER | BTN_NEW_ARROW | BTN_CUT | BTN_COPY | BTN_PASTE | BTN_RENAME
        | BTN_DELETE | BTN_SORT | BTN_VIEW | BTN_RESTORE | BTN_EMPTY => D_ACTIONS,
        BTN_CONFIRM | BTN_CANCEL => D_MODAL,
        _ => 0,
    }
}

fn button_from_point(x: i64, y: i64) -> u8 {
    if back_rect().contains(x, y) {
        BTN_BACK
    } else if forward_rect().contains(x, y) {
        BTN_FORWARD
    } else if up_rect().contains(x, y) {
        BTN_UP
    } else if is_recycle_path(st().path.as_slice()) {
        if restore_rect().contains(x, y) {
            BTN_RESTORE
        } else if empty_rect().contains(x, y) {
            BTN_EMPTY
        } else if recycle_delete_rect().contains(x, y) {
            BTN_DELETE
        } else if sort_rect().contains(x, y) {
            BTN_SORT
        } else if view_rect().contains(x, y) {
            BTN_VIEW
        } else {
            BTN_NONE
        }
    } else if new_rect().contains(x, y) {
        BTN_NEW_FOLDER
    } else if new_arrow_rect().contains(x, y) {
        BTN_NEW_ARROW
    } else if cut_rect().contains(x, y) {
        BTN_CUT
    } else if copy_rect().contains(x, y) {
        BTN_COPY
    } else if paste_rect().contains(x, y) {
        BTN_PASTE
    } else if rename_rect().contains(x, y) {
        BTN_RENAME
    } else if delete_rect().contains(x, y) {
        BTN_DELETE
    } else if sort_rect().contains(x, y) {
        BTN_SORT
    } else if view_rect().contains(x, y) {
        BTN_VIEW
    } else {
        BTN_NONE
    }
}

fn modal_button_from_point(x: i64, y: i64) -> u8 {
    if modal_cancel_rect().contains(x, y) {
        BTN_CANCEL
    } else if (!st().copy_active || st().prompt == P_CLOSE)
        && modal_confirm_rect().contains(x, y)
    {
        BTN_CONFIRM
    } else {
        BTN_NONE
    }
}

fn handle_mouse_down(x: i64, y: i64) -> u8 {
    let s = st();
    if s.prompt != P_NONE {
        if modal_confirm_rect().contains(x, y) {
            return confirm_prompt();
        }
        if modal_cancel_rect().contains(x, y) {
            return cancel_prompt();
        }
        return 0;
    }
    if s.copy_active {
        if modal_cancel_rect().contains(x, y) {
            return cancel_copy_ui();
        }
        return 0;
    }
    if crumb_rect().contains(x, y) {
        focus_address(b"click");
        return D_TOOLBAR;
    }
    if search_rect().contains(x, y) {
        focus_search();
        return D_TOOLBAR;
    }
    let had_focus = s.address_focused || s.search_focused;
    s.address_focused = false;
    s.search_focused = false;
    let focus_dirty = if had_focus { D_TOOLBAR } else { 0 };
    if back_rect().contains(x, y) {
        if go_back() {
            return D_FULL;
        }
        return D_STATUS | focus_dirty;
    }
    if forward_rect().contains(x, y) {
        if go_forward() {
            return D_FULL;
        }
        return D_STATUS | focus_dirty;
    }
    if up_rect().contains(x, y) {
        if go_parent() {
            return D_FULL;
        }
        return D_STATUS | focus_dirty;
    }
    let btn = button_from_point(x, y);
    if btn != BTN_NONE {
        return trigger_action(btn) | focus_dirty;
    }
    if disk_item_rect().contains(x, y) {
        if st().path.as_slice() == b"/disk" {
            load_path(b"/disk", b"sidebar");
            return D_FULL;
        }
        navigate_to(b"/disk", true, b"sidebar");
        return D_FULL;
    }
    if ram_item_rect().contains(x, y) {
        if st().path.as_slice() == b"/ram" {
            load_path(b"/ram", b"sidebar");
            return D_FULL;
        }
        navigate_to(b"/ram", true, b"sidebar");
        return D_FULL;
    }
    if recycle_item_rect().contains(x, y) {
        let _ = ensure_recycle_dir();
        if is_recycle_path(st().path.as_slice()) {
            load_path(RECYCLE_DIR, b"sidebar");
            return D_FULL;
        }
        navigate_to(RECYCLE_DIR, true, b"sidebar");
        return D_FULL;
    }
    let scroll = s.scroll;
    let count = s.entry_count;
    if let Some(index) = row_at(y, scroll, count) {
        let entry = s.entries[index];
        s.selected = Some(index);
        s.all_selected = false;
        log_begin();
        put(b"select name=");
        put_quoted(entry.name_bytes());
        put(b" index=");
        put_u64(index as u64);
        put(b"\r\n");
        let now = current_ticks();
        let double = s.last_click_index == Some(index)
            && now.saturating_sub(s.last_click_ticks) <= 80;
        if double {
            s.last_click_index = None;
            return open_selected();
        }
        s.last_click_index = Some(index);
        s.last_click_ticks = now;
        return D_LIST | focus_dirty;
    }
    if x >= list_x() && x < list_x() + list_w() && y >= list_y() && y < list_y() + list_h() {
        s.selected = None;
        s.all_selected = false;
        return D_LIST | focus_dirty;
    }
    focus_dirty
}

fn handle_key_down(event: &sys::InputEvent) -> u8 {
    let s = st();
    if s.prompt != P_NONE {
        if event.code == 0x01 {
            return cancel_prompt();
        }
        if event.code == 0x1C {
            return confirm_prompt();
        }
        if s.prompt == P_CLOSE || s.prompt == P_PROPERTIES || s.prompt == P_EMPTY {
            return 0;
        }
        if s.prompt == P_DELETE {
            return 0;
        }
        if event.code == 0x0E {
            if s.field.backspace() {
                return D_MODAL;
            }
            return 0;
        }
        if let Some(character) = scancode_char(event.code, event.mods) {
            if s.field.push_char(character) {
                return D_MODAL;
            }
        }
        return 0;
    }
    if s.copy_active {
        if event.code == 0x01 {
            return cancel_copy_ui();
        }
        return 0;
    }
    if st().context.open {
        let mut menu = st().context;
        let was_open = menu.open;
        let result = menu.handle_key(event.code);
        let now_open = menu.open;
        st().context = menu;
        if result == MENU_KEY_ACTIVATE {
            if let Some(index) = st().context.activation_index() {
                return trigger_context_item(index);
            }
            return 0;
        }
        if result == MENU_KEY_CONSUMED {
            if was_open && !now_open {
                log_begin();
                put(b"menu close reason=escape\r\n");
                st().menu_kind = MK_NONE;
            }
            return D_FULL;
        }
        if now_open {
            return close_context(b"key");
        }
    }

    let ctrl = event.mods & sys::MOD_CTRL != 0;
    let alt = event.mods & sys::MOD_ALT != 0;
    let shift = event.mods & sys::MOD_SHIFT != 0;
    if ctrl && !alt && event.code == 0x2C {
        return undo_last_delete();
    }
    if ctrl && !alt && event.code == 0x26 {
        focus_address(b"shortcut");
        return D_TOOLBAR;
    }
    if ctrl && !alt && event.code == 0x21 {
        focus_search();
        return D_TOOLBAR;
    }
    if s.address_focused {
        if event.code == 0x01 {
            s.address_focused = false;
            return D_TOOLBAR;
        }
        if event.code == 0x1C {
            return commit_address();
        }
        if event.code == 0x0E {
            if s.address_field.backspace() {
                return D_TOOLBAR;
            }
            return 0;
        }
        if !ctrl && !alt {
            if let Some(character) = scancode_char(event.code, event.mods) {
                if s.address_field.push_char(character) {
                    return D_TOOLBAR;
                }
            }
        }
        return 0;
    }
    if s.search_focused {
        if event.code == 0x01 {
            s.search_field.text.clear();
            s.search_focused = false;
            search_changed();
            return D_TOOLBAR | D_LIST;
        }
        if event.code == 0x1C {
            s.search_focused = false;
            return D_TOOLBAR;
        }
        if event.code == 0x0E {
            s.search_field.backspace();
            search_changed();
            return D_TOOLBAR | D_LIST;
        }
        if !ctrl && !alt {
            if let Some(character) = scancode_char(event.code, event.mods) {
                if s.search_field.push_char(character) {
                    search_changed();
                    return D_TOOLBAR | D_LIST;
                }
            }
        }
        return 0;
    }

    if event.code == 0x10 && event.mods & (sys::MOD_CTRL | sys::MOD_ALT) == 0 {
        log_begin();
        put(b"exit reason=q\r\n");
        sys::exit(0);
    }
    if ctrl && !alt {
        match event.code {
            0x2E => return trigger_action(BTN_COPY),
            0x2D => return trigger_action(BTN_CUT),
            0x2F => return trigger_action(BTN_PASTE),
            0x1E => {
                let count = visible_count();
                if count == 0 {
                    return 0;
                }
                if let Some(first) = view_entry_at(0) {
                    s.selected = Some(first);
                    s.all_selected = true;
                    log_begin();
                    put(b"select-all count=");
                    put_u64(count as u64);
                    put(b"\r\n");
                    return D_LIST | D_STATUS;
                }
                return 0;
            }
            0x31 if shift => return trigger_action(BTN_NEW_FOLDER),
            _ => {}
        }
    }
    if alt && !ctrl {
        match event.code {
            0x14B => {
                if go_back() {
                    return D_FULL;
                }
                return D_STATUS;
            }
            0x14D => {
                if go_forward() {
                    return D_FULL;
                }
                return D_STATUS;
            }
            0x148 => {
                if go_parent() {
                    return D_FULL;
                }
                return D_STATUS;
            }
            _ => {}
        }
    }
    if event.code == 0x1C {
        return open_selected();
    }
    if event.code == 0x0E {
        if go_parent() {
            return D_FULL;
        }
        return 0;
    }
    if event.code == 0x3F {
        let mut path = [0u8; PATH_MAX];
        let len = current_path_into(&mut path);
        log_begin();
        put(b"refresh path=");
        put_quoted(&path[..len]);
        put(b"\r\n");
        start_listing(&path[..len], b"refresh");
        return D_FULL;
    }
    if event.code == 0x3C {
        if !current_is_disk() || is_recycle_path(s.path.as_slice()) {
            set_status(b"Rename is not available here");
            return D_STATUS;
        }
        return trigger_action(BTN_RENAME);
    }
    if event.code == 0x153 || event.code == 0x53 {
        if !current_is_disk() {
            action_refused(b"delete", b"read-only", b"Read-only: /ram actions disabled");
            return D_STATUS;
        }
        return open_delete_prompt(shift || is_recycle_path(s.path.as_slice()));
    }
    if event.code == 0x148 || event.code == 0x150 {
        let count = visible_count();
        if count == 0 {
            return 0;
        }
        let delta: i64 = if event.code == 0x148 { -1 } else { 1 };
        let mut current_pos: i64 = -1;
        if let Some(selected) = s.selected {
            let mut pos = 0usize;
            while pos < count {
                if view_entry_at(pos) == Some(selected) {
                    current_pos = pos as i64;
                    break;
                }
                pos += 1;
            }
        }
        let next_pos = if current_pos < 0 {
            if delta > 0 { 0 } else { count as i64 - 1 }
        } else {
            (current_pos + delta).clamp(0, count as i64 - 1)
        };
        let pos = next_pos as usize;
        let Some(next_index) = view_entry_at(pos) else {
            return 0;
        };
        s.selected = Some(next_index);
        s.all_selected = false;
        if pos < s.scroll {
            s.scroll = pos;
        } else if pos >= s.scroll + visible_rows() {
            s.scroll = pos + 1 - visible_rows();
        }
        let entry = s.entries[next_index];
        log_begin();
        put(b"select name=");
        put_quoted(entry.name_bytes());
        put(b" index=");
        put_u64(next_index as u64);
        put(b"\r\n");
        return D_LIST;
    }
    0
}

fn open_context(index: usize, x: i64, y: i64) -> u8 {
    let s = st();
    if index >= s.entry_count {
        return 0;
    }
    let entry = s.entries[index];
    s.selected = Some(index);
    s.all_selected = false;
    let disk = current_is_disk();
    let recycle = is_recycle_path(s.path.as_slice());
    if recycle {
        return open_recycle_item_menu(index, x, y);
    }
    s.menu_kind = MK_ITEM;
    s.context.set_items(&[
        (b"Cut", disk),
        (b"Copy", disk),
        (b"Rename", disk),
        (b"Delete", disk),
        (b"Open", true),
        (b"Properties", true),
    ]);
    let bounds = Rect::new(0, 0, win_w(), win_h());
    s.context.open_at(x, y, p(140), p(24), p(12), bounds);
    log_begin();
    put(b"menu open kind=context name=");
    put_quoted(entry.name_bytes());
    put(b" index=");
    put_u64(index as u64);
    put(b" x=");
    put_i64(x);
    put(b" y=");
    put_i64(y);
    put(b" items=6\r\n");
    D_FULL
}

fn open_recycle_item_menu(index: usize, x: i64, y: i64) -> u8 {
    let s = st();
    if index >= s.entry_count {
        return 0;
    }
    let entry = s.entries[index];
    s.selected = Some(index);
    s.all_selected = false;
    s.menu_kind = MK_RECYCLE;
    s.context.set_items(&[
        (b"Restore", true),
        (b"Delete permanently", true),
        (b"Properties", true),
    ]);
    let bounds = Rect::new(0, 0, win_w(), win_h());
    s.context.open_at(x, y, p(140), p(24), p(12), bounds);
    log_begin();
    put(b"menu open kind=recycle name=");
    put_quoted(entry.name_bytes());
    put(b" index=");
    put_u64(index as u64);
    put(b" x=");
    put_i64(x);
    put(b" y=");
    put_i64(y);
    put(b" items=3\r\n");
    D_FULL
}

fn open_empty_menu(x: i64, y: i64) -> u8 {
    let s = st();
    let recycle = is_recycle_path(s.path.as_slice());
    let bounds = Rect::new(0, 0, win_w(), win_h());
    if recycle {
        s.menu_kind = MK_EMPTY_RECYCLE;
        s.context.set_items(&[
            (b"View", true),
            (b"Sort by", true),
            (b"Empty Recycle Bin", true),
            (b"Properties", true),
        ]);
        s.context.open_at(x, y, p(140), p(24), p(12), bounds);
        log_begin();
        put(b"menu open kind=empty x=");
        put_i64(x);
        put(b" y=");
        put_i64(y);
        put(b" items=4\r\n");
    } else {
        let paste_enabled = current_is_disk() && s.clip_mode != CLIP_NONE;
        s.menu_kind = MK_EMPTY;
        s.context.set_items(&[
            (b"View", true),
            (b"Sort by", true),
            (b"New", true),
            (b"Paste", paste_enabled),
            (b"Properties", true),
        ]);
        s.context.open_at(x, y, p(140), p(24), p(12), bounds);
        log_begin();
        put(b"menu open kind=empty x=");
        put_i64(x);
        put(b" y=");
        put_i64(y);
        put(b" items=5\r\n");
    }
    D_FULL
}

fn close_context(reason: &[u8]) -> u8 {
    if !st().context.open {
        return 0;
    }
    st().context.close();
    st().menu_kind = MK_NONE;
    log_begin();
    put(b"menu close reason=");
    put(reason);
    put(b"\r\n");
    D_FULL
}

fn parent_of(path: &[u8], out: &mut [u8; PATH_MAX]) -> usize {
    let mut end = path.len();
    while end > 1 && path[end - 1] == b'/' {
        end -= 1;
    }
    let mut slash = end;
    while slash > 0 && path[slash - 1] != b'/' {
        slash -= 1;
    }
    let len = if slash == 0 { 1 } else { slash - 1 };
    if len == 0 {
        out[0] = b'/';
        return 1;
    }
    let copy = len.min(PATH_MAX - 1);
    out[..copy].copy_from_slice(&path[..copy]);
    copy
}

fn open_properties_for(selected_index: Option<usize>) -> u8 {
    let s = st();
    let current = s.path;
    let current_path = current.as_slice();
    let mut child = [0u8; PATH_MAX];
    let child_len: usize;
    let mut name_buf = [0u8; MAX_NAME];
    let name_len: usize;
    let is_dir: bool;
    let size: u64;
    let type_text: &'static [u8];
    let mut location = [0u8; PATH_MAX];
    let location_len: usize;
    let mut info = sys::VfsStat::ZERO;
    let mut have_stat = false;
    if let Some(idx) = selected_index {
        if idx >= s.entry_count {
            return 0;
        }
        let entry = s.entries[idx];
        let Some(len) = make_child_path(current_path, entry.name_bytes(), &mut child) else {
            return 0;
        };
        child_len = len;
        name_len = entry.name_len.min(MAX_NAME);
        name_buf[..name_len].copy_from_slice(&entry.name[..name_len]);
        is_dir = entry.is_dir;
        size = entry.size;
        type_text = entry_type_text(&entry);
        location_len = current_path.len().min(PATH_MAX);
        location[..location_len].copy_from_slice(current_path);
        if sys::stat(&child[..child_len], &mut info) == 0 {
            have_stat = true;
        } else {
            info.created_dos = entry.created_dos;
            info.modified_dos = entry.modified_dos;
            info.accessed_dos = entry.accessed_dos;
        }
    } else {
        child_len = current_path.len().min(PATH_MAX);
        child[..child_len].copy_from_slice(current_path);
        let base = basename_of(current_path);
        name_len = base.len().min(MAX_NAME);
        name_buf[..name_len].copy_from_slice(&base[..name_len]);
        is_dir = true;
        size = 0;
        type_text = b"Folder";
        location_len = parent_of(current_path, &mut location);
        if sys::stat(&child[..child_len], &mut info) == 0 {
            have_stat = true;
        }
    }
    let _ = have_stat;
    s.props_name_len = name_len;
    s.props_name[..name_len].copy_from_slice(&name_buf[..name_len]);
    s.props_kind = if is_dir { 1 } else { 0 };
    s.props_size = size;
    let type_len = type_text.len().min(s.props_type.len());
    s.props_type[..type_len].copy_from_slice(&type_text[..type_len]);
    s.props_type_len = type_len;
    s.props_location_len = location_len;
    s.props_location[..location_len].copy_from_slice(&location[..location_len]);
    let mut created = [0u8; 24];
    let created_len = format_dos_datetime(info.created_dos, &mut created);
    s.props_created[..created_len].copy_from_slice(&created[..created_len]);
    s.props_created_len = created_len;
    let mut modified = [0u8; 24];
    let modified_len = format_dos_datetime(info.modified_dos, &mut modified);
    s.props_modified[..modified_len].copy_from_slice(&modified[..modified_len]);
    s.props_modified_len = modified_len;
    let mut accessed = [0u8; 24];
    let accessed_len = format_dos_date(info.accessed_dos, &mut accessed);
    s.props_accessed[..accessed_len].copy_from_slice(&accessed[..accessed_len]);
    s.props_accessed_len = accessed_len;

    open_prompt(P_PROPERTIES, b"");
    log_begin();
    put(b"properties name=");
    put_quoted(&name_buf[..name_len]);
    put(b" kind=");
    put(if is_dir { b"dir" } else { b"file" });
    put(b" size=");
    put_u64(size);
    put(b" type=");
    put_quoted(type_text);
    put(b" location=");
    put_quoted(&location[..location_len]);
    put(b" created=");
    put_quoted(&created[..created_len]);
    put(b" modified=");
    put_quoted(&modified[..modified_len]);
    put(b" accessed=");
    put_quoted(&accessed[..accessed_len]);
    put(b"\r\n");
    D_FULL
}

fn open_properties() -> u8 {
    open_properties_for(st().selected)
}

fn toggle_view() -> u8 {
    let s = st();
    s.view_mode = if s.view_mode == 0 { 1 } else { 0 };
    log_begin();
    put(b"view mode=");
    put(if s.view_mode == 1 { b"list" } else { b"details" });
    put(b"\r\n");
    D_FULL
}

fn trigger_context_item(index: usize) -> u8 {
    let kind = st().menu_kind;
    st().context.close();
    st().menu_kind = MK_NONE;
    match kind {
        MK_ITEM => match index {
            0 => {
                log_begin();
                put(b"menu action=cut\r\n");
                trigger_action(BTN_CUT)
            }
            1 => {
                log_begin();
                put(b"menu action=copy\r\n");
                trigger_action(BTN_COPY)
            }
            2 => {
                log_begin();
                put(b"menu action=rename\r\n");
                trigger_action(BTN_RENAME)
            }
            3 => {
                log_begin();
                put(b"menu action=delete\r\n");
                open_delete_prompt(false)
            }
            4 => {
                log_begin();
                put(b"menu action=open\r\n");
                open_selected()
            }
            5 => {
                log_begin();
                put(b"menu action=properties\r\n");
                open_properties()
            }
            _ => 0,
        },
        MK_RECYCLE => match index {
            0 => {
                log_begin();
                put(b"menu action=restore\r\n");
                restore_selected()
            }
            1 => {
                log_begin();
                put(b"menu action=delete\r\n");
                trigger_action(BTN_DELETE)
            }
            2 => {
                log_begin();
                put(b"menu action=properties\r\n");
                open_properties()
            }
            _ => 0,
        },
        MK_EMPTY => match index {
            0 => {
                log_begin();
                put(b"menu action=view\r\n");
                toggle_view()
            }
            1 => {
                log_begin();
                put(b"menu action=sort\r\n");
                open_sort_menu(sort_rect().x, sort_rect().y + sort_rect().h)
            }
            2 => {
                log_begin();
                put(b"menu action=new\r\n");
                open_new_menu(new_rect().x, new_rect().y + new_rect().h)
            }
            3 => {
                log_begin();
                put(b"menu action=paste\r\n");
                trigger_action(BTN_PASTE)
            }
            4 => {
                log_begin();
                put(b"menu action=properties\r\n");
                open_properties_for(None)
            }
            _ => 0,
        },
        MK_EMPTY_RECYCLE => match index {
            0 => {
                log_begin();
                put(b"menu action=view\r\n");
                toggle_view()
            }
            1 => {
                log_begin();
                put(b"menu action=sort\r\n");
                open_sort_menu(sort_rect().x, sort_rect().y + sort_rect().h)
            }
            2 => {
                log_begin();
                put(b"menu action=empty-recycle\r\n");
                open_prompt(P_EMPTY, b"");
                D_MODAL
            }
            3 => {
                log_begin();
                put(b"menu action=properties\r\n");
                open_properties_for(None)
            }
            _ => 0,
        },
        MK_NEW => match index {
            0 => {
                log_begin();
                put(b"menu action=new-folder\r\n");
                trigger_action(BTN_NEW_FOLDER)
            }
            1 => {
                log_begin();
                put(b"menu action=new-file\r\n");
                if !current_is_disk() || is_recycle_path(st().path.as_slice()) {
                    action_refused(
                        b"new-file",
                        b"read-only",
                        b"Read-only: /ram actions disabled",
                    );
                    return D_STATUS;
                }
                open_prompt(P_NEW_FILE, b"");
                D_MODAL
            }
            _ => 0,
        },
        MK_SORT => {
            let s = st();
            if index == 0 {
                log_begin();
                put(b"menu action=sort-name\r\n");
                s.sort_mode = 0;
                sort_entries();
                log_sort_order();
            } else if index == 1 {
                log_begin();
                put(b"menu action=sort-date\r\n");
                s.sort_mode = 1;
                sort_entries();
                log_sort_order();
            }
            clamp_filter_state();
            D_FULL
        }
        MK_VIEW => {
            let s = st();
            if index == 0 {
                log_begin();
                put(b"menu action=view-details\r\n");
                s.view_mode = 0;
            } else if index == 1 {
                log_begin();
                put(b"menu action=view-list\r\n");
                s.view_mode = 1;
            } else {
                return 0;
            }
            log_begin();
            put(b"view mode=");
            put(if s.view_mode == 1 { b"list" } else { b"details" });
            put(b"\r\n");
            D_FULL
        }
        _ => 0,
    }
}

fn handle_right_click(x: i64, y: i64) -> u8 {
    if modal_active() {
        return 0;
    }
    if st().context.open {
        let _ = close_context(b"outside-click");
    }
    if x < list_x() || x >= list_x() + list_w() {
        return 0;
    }
    if y < list_y() || y >= list_y() + list_h() {
        return 0;
    }
    let s = st();
    if let Some(index) = row_at(y, s.scroll, s.entry_count) {
        if is_recycle_path(s.path.as_slice()) {
            return open_recycle_item_menu(index, x, y);
        }
        open_context(index, x, y)
    } else {
        open_empty_menu(x, y)
    }
}

fn handle_input(message: &sys::Message) -> u8 {
    let event = decode_input(message);
    match event.kind {
        sys::INPUT_MOUSE_MOVE => {
            let x = event.dx as i64;
            let y = event.dy as i64;
            if st().context.open {
                let mut menu = st().context;
                let changed = menu.hover_at(x, y);
                st().context = menu;
                return if changed { D_FULL } else { 0 };
            }
            let s = st();
            let old_btn = s.hover_btn;
            let old_row = s.hover_row;
            let new_btn = if s.copy_active || s.prompt != P_NONE {
                modal_button_from_point(x, y)
            } else {
                button_from_point(x, y)
            };
            let new_row = if s.copy_active || s.prompt != P_NONE {
                None
            } else {
                row_at(y, s.scroll, s.entry_count)
            };
            let mut dirty = 0u8;
            if new_btn != old_btn {
                s.hover_btn = new_btn;
                dirty |= button_region(old_btn) | button_region(new_btn);
                if cmd_icon_only() {
                    dirty |= D_LIST;
                }
            }
            if new_row != old_row {
                s.hover_row = new_row;
                dirty |= D_LIST;
            }
            dirty
        }
        sys::INPUT_MOUSE_DOWN => {
            let x = event.dx as i64;
            let y = event.dy as i64;
            if event.code == sys::MOUSE_RIGHT {
                return handle_right_click(x, y);
            }
            if event.code != 0 {
                return 0;
            }
            if st().context.open {
                let menu = st().context;
                let row = menu.row_at(x, y);
                if let Some(index) = row {
                    return trigger_context_item(index);
                }
                return close_context(b"outside-click");
            }
            handle_mouse_down(x, y)
        }
        sys::INPUT_MOUSE_WHEEL => {
            if modal_active() {
                return 0;
            }
            let delta = event.value as i64;
            let count = visible_count();
            let s = st();
            if count <= visible_rows() {
                return 0;
            }
            let max_scroll = (count - visible_rows()) as i64;
            let next = (s.scroll as i64 - delta).clamp(0, max_scroll) as usize;
            if next != s.scroll {
                s.scroll = next;
                s.hover_row = None;
                D_LIST
            } else {
                0
            }
        }
        sys::INPUT_KEY_DOWN => handle_key_down(&event),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Drawing
// ---------------------------------------------------------------------------

fn text_y(rect: Rect, scale: i64) -> i64 {
    rect.y + (rect.h - text::line_height(scale)) / 2
}

fn draw_button(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    state: &State,
    id: u8,
    rect: Rect,
    label: &[u8],
    enabled: bool,
) {
    let button = Button::new(rect, label, enabled);
    let button_state = if !enabled {
        ButtonState::Disabled
    } else if state.hover_btn == id {
        ButtonState::Hover
    } else {
        ButtonState::Normal
    };
    button.draw(canvas, font, theme, button_state, false);
}

fn back_enabled() -> bool {
    st().back_count > 0
}

fn forward_enabled() -> bool {
    st().forward_count > 0
}

fn up_enabled() -> bool {
    let path = st().path;
    let bytes = path.as_slice();
    bytes != b"/disk" && bytes != b"/ram"
}

fn draw_cmd_icon(
    canvas: &mut Canvas,
    theme: &Theme,
    x: i64,
    y: i64,
    icon_id: usize,
    color: u32,
) {
    let _ = file_icons().draw_box(canvas, x, y, 16, scale::percent(), icon_id, theme, color);
}

fn draw_cmd_button(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    state: &State,
    id: u8,
    rect: Rect,
    label: &[u8],
    icon_id: usize,
    enabled: bool,
) {
    let fill = if !enabled {
        theme.color_disabled
    } else if state.hover_btn == id {
        theme.color_hover
    } else {
        theme.color_button
    };
    let color = if enabled {
        theme.color_button_text
    } else {
        theme.color_text_muted
    };
    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, theme.radius_md, fill);
    canvas.stroke_rounded_rect_alpha(
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        theme.radius_md,
        theme.stroke_subtle.rgb,
        theme.stroke_subtle.alpha,
        theme.stroke_width.max(1),
    );
    let body_scale = theme.font_scale_body;
    let icon_px = p(16);
    if cmd_icon_only() {
        let start_x = rect.x + (rect.w - icon_px) / 2;
        let icon_y = rect.y + (rect.h - icon_px) / 2;
        draw_cmd_icon(canvas, theme, start_x, icon_y, icon_id, color);
        return;
    }
    let gap = p(4);
    let text_w = text::text_width(font, label, body_scale);
    let total = icon_px + gap + text_w;
    let start_x = rect.x + ((rect.w - total) / 2).max(p(2));
    let icon_y = rect.y + (rect.h - icon_px) / 2;
    draw_cmd_icon(canvas, theme, start_x, icon_y, icon_id, color);
    let ty = rect.y + (rect.h - text::line_height(body_scale)) / 2;
    text::draw_text(
        canvas,
        font,
        start_x + icon_px + gap,
        ty,
        label,
        body_scale,
        color,
    );
}

fn draw_toolbar(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &State) {
    canvas.fill_rect(0, 0, win_w(), p(38), theme.surface_layer);
    let body_scale = theme.font_scale_body;
    draw_button(canvas, font, theme, state, BTN_BACK, back_rect(), b"<", back_enabled());
    draw_button(
        canvas,
        font,
        theme,
        state,
        BTN_FORWARD,
        forward_rect(),
        b">",
        forward_enabled(),
    );
    draw_button(canvas, font, theme, state, BTN_UP, up_rect(), b"Up", up_enabled());
    if state.address_focused {
        state.address_field.draw(canvas, font, theme, true);
    } else {
        let crumb = crumb_rect();
        canvas.fill_rounded_rect(
            crumb.x,
            crumb.y,
            crumb.w,
            crumb.h,
            theme.radius_sm,
            theme.surface_card,
        );
        canvas.stroke_rounded_rect_alpha(
            crumb.x,
            crumb.y,
            crumb.w,
            crumb.h,
            theme.radius_sm,
            theme.stroke_subtle.rgb,
            theme.stroke_subtle.alpha,
            theme.stroke_width.max(1),
        );
        let clip = Rect::new(crumb.x + p(6), crumb.y, crumb.w - p(12), crumb.h);
        text::draw_text_clipped(
            canvas,
            font,
            crumb.x + p(8),
            text_y(crumb, body_scale),
            state.path.as_slice(),
            body_scale,
            theme.color_text,
            clip,
        );
    }
    state.search_field.draw(canvas, font, theme, state.search_focused);
}

fn draw_actions(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &State) {
    canvas.fill_rect(0, p(38), win_w(), p(36), theme.surface_layer);
    let recycle = is_recycle_path(state.path.as_slice());
    if recycle {
        draw_cmd_button(
            canvas, font, theme, state, BTN_RESTORE, restore_rect(), b"Restore", ICON_RECYCLE,
            action_enabled(BTN_RESTORE),
        );
        draw_cmd_button(
            canvas, font, theme, state, BTN_EMPTY, empty_rect(), b"Empty", ICON_DELETE, true,
        );
        draw_cmd_button(
            canvas, font, theme, state, BTN_DELETE, recycle_delete_rect(), b"Delete", ICON_DELETE,
            action_enabled(BTN_DELETE),
        );
    } else {
        draw_cmd_button(
            canvas, font, theme, state, BTN_NEW_FOLDER, new_rect(), b"New", 11,
            action_enabled(BTN_NEW_FOLDER),
        );
        draw_button(
            canvas, font, theme, state, BTN_NEW_ARROW, new_arrow_rect(), b"v", true,
        );
        draw_cmd_button(
            canvas, font, theme, state, BTN_CUT, cut_rect(), b"Cut", ICON_CUT,
            action_enabled(BTN_CUT),
        );
        draw_cmd_button(
            canvas, font, theme, state, BTN_COPY, copy_rect(), b"Copy", ICON_COPY,
            action_enabled(BTN_COPY),
        );
        draw_cmd_button(
            canvas, font, theme, state, BTN_PASTE, paste_rect(), b"Paste", ICON_PASTE,
            action_enabled(BTN_PASTE),
        );
        draw_cmd_button(
            canvas, font, theme, state, BTN_RENAME, rename_rect(), b"Rename", ICON_RENAME,
            action_enabled(BTN_RENAME),
        );
        draw_cmd_button(
            canvas, font, theme, state, BTN_DELETE, delete_rect(), b"Delete", ICON_DELETE,
            action_enabled(BTN_DELETE),
        );
    }
    draw_cmd_button(
        canvas, font, theme, state, BTN_SORT, sort_rect(), b"Sort", ICON_SORT, true,
    );
    draw_cmd_button(
        canvas, font, theme, state, BTN_VIEW, view_rect(), b"View", ICON_VIEW, true,
    );
    if cmd_icon_only() && state.hover_btn != BTN_NONE {
        let (tip, anchor): (&[u8], Rect) = match state.hover_btn {
            BTN_NEW_FOLDER => (b"New", new_rect()),
            BTN_NEW_ARROW => (b"New", new_arrow_rect()),
            BTN_CUT => (b"Cut", cut_rect()),
            BTN_COPY => (b"Copy", copy_rect()),
            BTN_PASTE => (b"Paste", paste_rect()),
            BTN_RENAME => (b"Rename", rename_rect()),
            BTN_DELETE => (b"Delete", delete_rect()),
            BTN_SORT => (b"Sort", sort_rect()),
            BTN_VIEW => (b"View", view_rect()),
            BTN_RESTORE => (b"Restore", restore_rect()),
            BTN_EMPTY => (b"Empty", empty_rect()),
            _ => (b"", Rect::EMPTY),
        };
        if !tip.is_empty() {
            let body_scale = theme.font_scale_body;
            let tw = text::text_width(font, tip, body_scale);
            let th = text::line_height(body_scale);
            let bw = tw + p(14);
            let bh = th + p(8);
            let bx = anchor.x + (anchor.w - bw) / 2;
            let by = p(76);
            canvas.fill_rounded_rect(bx, by, bw, bh, theme.radius_sm, theme.surface_flyout);
            canvas.stroke_rounded_rect_alpha(
                bx,
                by,
                bw,
                bh,
                theme.radius_sm,
                theme.stroke_strong.rgb,
                theme.stroke_strong.alpha,
                theme.stroke_width.max(1),
            );
            text::draw_text(canvas, font, bx + p(7), by + p(4), tip, body_scale, theme.color_text);
        }
    }
}

fn draw_folder_shape(canvas: &mut Canvas, x: i64, y: i64, size: i64, color: u32) {
    let unit = (size / 16).max(1);
    canvas.stroke_rounded_rect(
        x + unit,
        y + 3 * unit,
        14 * unit,
        10 * unit,
        2 * unit,
        color,
    );
    canvas.fill_rect(x + 2 * unit, y + 2 * unit, 6 * unit, 2 * unit, color);
}

fn draw_document_shape(canvas: &mut Canvas, x: i64, y: i64, size: i64, color: u32) {
    let unit = (size / 16).max(1);
    canvas.stroke_rect(x + 3 * unit, y + unit, 10 * unit, 14 * unit, color);
    canvas.fill_rect(x + 5 * unit, y + 4 * unit, 6 * unit, unit, color);
    canvas.fill_rect(x + 5 * unit, y + 7 * unit, 6 * unit, unit, color);
}

fn draw_file_icon(
    canvas: &mut Canvas,
    theme: &Theme,
    x: i64,
    y: i64,
    size: i64,
    color: u32,
    is_dir: bool,
) {
    let icon_id = if is_dir { 11 } else { 10 };
    let drawn = file_icons().draw_box(
        canvas,
        x,
        y,
        size,
        scale::percent(),
        icon_id,
        theme,
        color,
    );
    let box_px = p(size);
    if !drawn {
        if is_dir {
            draw_folder_shape(canvas, x, y, box_px, color);
        } else {
            draw_document_shape(canvas, x, y, box_px, color);
        }
    }
}

fn draw_side_item(
    canvas: &mut Canvas,
    font: &Font,
    theme: &Theme,
    rect: Rect,
    label: &[u8],
    icon_id: usize,
    selected: bool,
) {
    if selected {
        canvas.fill_rounded_rect(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            theme.radius_sm,
            theme.color_selection,
        );
    } else {
        canvas.stroke_rounded_rect_alpha(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            theme.radius_sm,
            theme.stroke_subtle.rgb,
            theme.stroke_subtle.alpha,
            theme.stroke_width.max(1),
        );
    }
    let color = if selected {
        theme.color_selection_text
    } else {
        theme.color_text
    };
    let icon_size = 16i64;
    let gap = p(6);
    let body_scale = theme.font_scale_body;
    let width = text::text_width(font, label, body_scale);
    let icon_px = p(icon_size);
    let total = icon_px + gap + width;
    let start_x = rect.x + (rect.w - total) / 2;
    let icon_y = rect.y + (rect.h - icon_px) / 2;
    let drawn = file_icons().draw_box(
        canvas,
        start_x,
        icon_y,
        icon_size,
        scale::percent(),
        icon_id,
        theme,
        color,
    );
    if !drawn {
        if icon_id == ICON_RECYCLE {
            canvas.stroke_rounded_rect(start_x + p(2), icon_y + p(2), p(12), p(12), p(2), color);
        } else {
            draw_folder_shape(canvas, start_x, icon_y, p(icon_size), color);
        }
    }
    text::draw_text(
        canvas,
        font,
        start_x + icon_px + gap,
        text_y(rect, body_scale),
        label,
        body_scale,
        color,
    );
}

fn draw_sidebar(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &State) {
    canvas.fill_rect(p(4), p(70), p(108), p(272), theme.surface_layer);
    let panel = Rect::new(p(8), p(74), p(96), p(264));
    ui::surface::draw_surface(
        canvas,
        theme,
        panel,
        theme.radius_md,
        theme.surface_card,
        theme.stroke_subtle,
        1,
        false,
    );
    text::draw_text(
        canvas,
        font,
        p(18),
        p(84),
        b"Places",
        theme.font_scale_body,
        theme.color_text_muted,
    );
    let recycle_selected = is_recycle_path(state.path.as_slice());
    let disk_selected = path_is_disk(state.path.as_slice()) && !recycle_selected;
    let ram_selected = path_is_ram(state.path.as_slice());
    draw_side_item(canvas, font, theme, disk_item_rect(), b"/disk", 11, disk_selected);
    draw_side_item(canvas, font, theme, ram_item_rect(), b"/ram", 11, ram_selected);
    draw_side_item(
        canvas,
        font,
        theme,
        recycle_item_rect(),
        b"Recycle",
        ICON_RECYCLE,
        recycle_selected,
    );
}

fn classify_entry_type_path(path: &[u8], name: &[u8]) -> u8 {
    match file_assoc::classify(path) {
        file_assoc::PROGRAM => TYPE_PROGRAM,
        file_assoc::EDITOR => {
            let mut index = name.len();
            while index > 0 && name[index - 1] != b'.' {
                index -= 1;
            }
            let ext = &name[index..];
            if eq_ignore_ascii(ext, b"txt") {
                TYPE_TEXT
            } else {
                TYPE_FILE
            }
        }
        _ => TYPE_FILE,
    }
}

fn entry_type_text(entry: &Entry) -> &'static [u8] {
    if entry.is_dir {
        return b"Folder";
    }
    match entry.type_kind {
        TYPE_TEXT => b"TXT file",
        TYPE_PROGRAM => b"Program",
        _ => b"File",
    }
}

fn entry_type_list_text(entry: &Entry) -> &'static [u8] {
    if entry.is_dir {
        return b"Folder";
    }
    match entry.type_kind {
        TYPE_TEXT => b"Text",
        TYPE_PROGRAM => b"Program",
        _ => b"File",
    }
}

fn write_u64_dec(out: &mut [u8], mut value: u64) -> usize {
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

fn entry_size_text(entry: &Entry, out: &mut [u8; 32]) -> usize {
    if entry.is_dir {
        out[0] = b'-';
        return 1;
    }
    if entry.state == 2 {
        out[0] = b'.';
        out[1] = b'.';
        out[2] = b'.';
        return 3;
    }
    if entry.state == 4 {
        out[0] = b'?';
        return 1;
    }
    if entry.state != 3 {
        out[0] = b'-';
        return 1;
    }
    size_text(entry.size, out)
}

/// Human-readable size: B under 1 KiB, then KB/MB/GB with one decimal.
fn size_text(size: u64, out: &mut [u8]) -> usize {
    if size < 1024 {
        let len = write_u64_dec(out, size);
        out[len] = b' ';
        out[len + 1] = b'B';
        return len + 2;
    }
    let (unit, suffix): (u64, &[u8]) = if size < 1024 * 1024 {
        (1024, b"KB")
    } else if size < 1024 * 1024 * 1024 {
        (1024 * 1024, b"MB")
    } else {
        (1024 * 1024 * 1024, b"GB")
    };
    let tenths = size.saturating_mul(10).saturating_add(unit / 2) / unit;
    let whole = tenths / 10;
    let frac = (tenths % 10) as u8;
    let len = write_u64_dec(out, whole);
    out[len] = b'.';
    out[len + 1] = b'0' + frac;
    out[len + 2] = b' ';
    let mut index = 0usize;
    while index < suffix.len() {
        out[len + 3 + index] = suffix[index];
        index += 1;
    }
    len + 3 + suffix.len()
}

fn draw_list(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &State) {
    let body_scale = theme.font_scale_body;
    canvas.fill_rect(p(108), p(70), (win_w() - p(112)).max(p(400)), (win_h() - p(74)).max(p(272)), theme.surface_layer);
    let list = Rect::new(list_x(), list_y(), list_w(), list_h());
    let name_x = list.x + p(24);
    let name_w = (((list.w - p(24)) * 25) / 100).max(p(96));
    let type_x = name_x + name_w + p(16);
    let type_w = (((list.w - p(184)) * 16) / 100).max(p(56));
    let date_x = type_x + type_w + p(12);
    let date_w = (list.x + list.w - p(48) - date_x).max(p(96));
    let size_right = list.x + list.w - p(12);
    ui::surface::draw_shadow(canvas, theme, list, theme.radius_sm, 1);
    canvas.fill_rounded_rect_aa(
        list.x,
        list.y,
        list.w,
        list.h,
        theme.radius_sm,
        theme.surface_card,
        255,
    );
    canvas.fill_rect(
        list_x() + p(2),
        list_y() + p(2),
        list_w() - p(4),
        (header_h() - p(2)).max(1),
        theme.surface_layer,
    );
    let header_y = list_y() + (header_h() - text::line_height(body_scale)) / 2;
    if state.view_mode == 0 {
        text::draw_text(canvas, font, name_x, header_y, b"Name", body_scale, theme.color_text_muted);
        text::draw_text(canvas, font, type_x, header_y, b"Type", body_scale, theme.color_text_muted);
        text::draw_text(canvas, font, date_x, header_y, b"Date modified", body_scale, theme.color_text_muted);
        let size_w = text::text_width(font, b"Size", body_scale);
        text::draw_text(canvas, font, size_right - size_w, header_y, b"Size", body_scale, theme.color_text_muted);
    } else {
        text::draw_text(canvas, font, name_x, header_y, b"Name", body_scale, theme.color_text_muted);
    }
    canvas.fill_rect_alpha(
        list_x() + p(2),
        list_y() + header_h(),
        list_w() - p(4),
        p(1),
        theme.stroke_subtle.rgb,
        theme.stroke_subtle.alpha,
    );
    canvas.stroke_rounded_rect_alpha(
        list.x,
        list.y,
        list.w,
        list.h,
        theme.radius_sm,
        theme.stroke_subtle.rgb,
        theme.stroke_subtle.alpha,
        theme.stroke_width.max(1),
    );

    let query = state.search_field.text.as_bytes();
    let mut row = 0usize;
    while row < visible_rows() {
        let pos = state.scroll + row;
        let Some(index) = view_entry_at(pos) else {
            break;
        };
        let entry = state.entries[index];
        let y = list_y() + header_h() + (row as i64) * row_h();
        let selected = state.selected == Some(index)
            || (state.all_selected && entry_matches(&entry, query));
        let hovered = state.hover_row == Some(index);
        if selected {
            canvas.fill_rect(list_x() + p(1), y + p(1), list_w() - p(2), row_h() - p(1), theme.color_selection);
        } else if hovered {
            canvas.fill_rect(list_x() + p(1), y + p(1), list_w() - p(2), row_h() - p(1), theme.color_hover);
        }
        let text_color = if selected {
            theme.color_selection_text
        } else {
            theme.color_text
        };
        let ty = y + (row_h() - text::line_height(body_scale)) / 2;
        draw_file_icon(
            canvas,
            theme,
            list_x() + p(4),
            y + (row_h() - p(16)) / 2,
            16,
            text_color,
            entry.is_dir,
        );
        if state.view_mode == 0 {
            text::draw_text_clipped(
                canvas,
                font,
                name_x,
                ty,
                entry.name_bytes(),
                body_scale,
                text_color,
                Rect::new(name_x, y, name_w, row_h()),
            );
            text::draw_text_clipped(
                canvas,
                font,
                type_x,
                ty,
                entry_type_list_text(&entry),
                body_scale,
                text_color,
                Rect::new(type_x, y, type_w, row_h()),
            );
            let mut date_buf = [0u8; 24];
            let date_len = format_dos_datetime(entry.modified_dos, &mut date_buf);
            text::draw_text_clipped(
                canvas,
                font,
                date_x,
                ty,
                &date_buf[..date_len],
                body_scale,
                text_color,
                Rect::new(date_x, y, date_w, row_h()),
            );
            let mut size_buf = [0u8; 32];
            let size_len = entry_size_text(&entry, &mut size_buf);
            let width = text::text_width(font, &size_buf[..size_len], body_scale);
            let sx = size_right - width;
            text::draw_text_clipped(
                canvas,
                font,
                sx,
                ty,
                &size_buf[..size_len],
                body_scale,
                text_color,
                Rect::new(size_right - p(72), y, p(72), row_h()),
            );
        } else {
            text::draw_text_clipped(
                canvas,
                font,
                name_x,
                ty,
                entry.name_bytes(),
                body_scale,
                text_color,
                Rect::new(name_x, y, (list.x + list.w - p(8) - name_x).max(p(96)), row_h()),
            );
        }
        row += 1;
    }
}

fn draw_status(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &State) {
    canvas.fill_rect(p(4), win_h() - p(44), (win_w() - p(8)).max(p(504)), p(44), theme.surface_layer);
    let status = status_rect();
    canvas.fill_rounded_rect(
        status.x,
        status.y,
        status.w,
        status.h,
        theme.radius_sm,
        theme.surface_card,
    );
    canvas.stroke_rounded_rect_alpha(
        status.x,
        status.y,
        status.w,
        status.h,
        theme.radius_sm,
        theme.stroke_subtle.rgb,
        theme.stroke_subtle.alpha,
        theme.stroke_width.max(1),
    );
    let body_scale = theme.font_scale_body;
    let ty = text_y(status, body_scale);
    let shown = visible_count();
    let mut count_buf = [0u8; 32];
    let count_len = write_u64_dec(&mut count_buf, shown as u64);
    let suffix: &[u8] = if shown == 1 {
        b" item"
    } else {
        b" items"
    };
    let mut len = count_len;
    let mut index = 0usize;
    while index < suffix.len() && len < count_buf.len() {
        count_buf[len] = suffix[index];
        len += 1;
        index += 1;
    }
    text::draw_text(canvas, font, p(18), ty, &count_buf[..len], body_scale, theme.color_text);
    if state.status_len != 0 {
        text::draw_text_clipped(
            canvas,
            font,
            p(98),
            ty,
            &state.status[..state.status_len],
            body_scale,
            theme.color_text,
            Rect::new(p(96), status.y, (status.w - p(96)).max(p(80)), status.h),
        );
    }
}

fn modal_title(prompt: u8) -> &'static [u8] {
    match prompt {
        P_NEW_FOLDER => b"New Folder",
        P_NEW_FILE => b"New Text File",
        P_RENAME => b"Rename",
        P_COPY => b"Copy File",
        P_DELETE => b"Delete",
        P_CLOSE => b"Close Files",
        P_PROPERTIES => b"Properties",
        P_EMPTY => b"Empty Recycle Bin",
        _ => b"",
    }
}

fn modal_prompt(prompt: u8) -> &'static [u8] {
    match prompt {
        P_NEW_FOLDER => b"Folder name",
        P_NEW_FILE => b"File name",
        P_RENAME => b"New name",
        P_COPY => b"Destination name",
        _ => b"",
    }
}

fn props_line(prefix: &[u8], value: &[u8], out: &mut [u8; 320]) -> usize {
    let mut len = 0usize;
    let mut i = 0usize;
    while i < prefix.len() && len < out.len() {
        out[len] = prefix[i];
        len += 1;
        i += 1;
    }
    i = 0;
    while i < value.len() && len < out.len() {
        out[len] = value[i];
        len += 1;
        i += 1;
    }
    len
}

fn draw_modal(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &State) {
    let prompt = state.prompt;
    let modal = if prompt == P_PROPERTIES { props_rect() } else { modal_rect() };
    canvas.fill_rounded_rect(
        modal.x,
        modal.y,
        modal.w,
        modal.h,
        theme.radius_lg,
        theme.color_surface_alt,
    );
    canvas.stroke_rounded_rect(
        modal.x,
        modal.y,
        modal.w,
        modal.h,
        theme.radius_lg,
        theme.color_focus,
    );
    let heading_scale = theme.font_scale_heading;
    let body_scale = theme.font_scale_body;
    if state.copy_active && state.prompt == P_NONE {
        text::draw_text(canvas, font, p(96), p(122), b"Copying", heading_scale, theme.color_text);
        let dest = &state.copy_dest_name[..state.copy_dest_name_len];
        text::draw_text_clipped(
            canvas,
            font,
            p(96),
            p(158),
            dest,
            body_scale,
            theme.color_text_muted,
            Rect::new(p(96), p(154), p(320), p(20)),
        );
        canvas.fill_rect(p(96), p(180), p(320), p(16), theme.color_field_bg);
        canvas.stroke_rect(p(96), p(180), p(320), p(16), theme.color_border);
        let inner_w = p(316);
        let filled = if state.copy_total > 0 {
            let ratio = state.copy_bytes.min(state.copy_total);
            ((ratio as u128 * inner_w as u128) / state.copy_total as u128) as i64
        } else {
            0
        };
        if filled > 0 {
            canvas.fill_rect(p(98), p(182), filled, p(12), theme.color_accent);
        }
        let mut info = [0u8; 64];
        let mut len = size_text(state.copy_bytes, &mut info);
        if state.copy_total > 0 {
            for &byte in b" of " {
                if len < info.len() {
                    info[len] = byte;
                    len += 1;
                }
            }
            len += size_text(state.copy_total, &mut info[len..]);
        }
        text::draw_text(canvas, font, p(96), p(202), &info[..len], body_scale, theme.color_text);
        draw_button(
            canvas, font, theme, state, BTN_CANCEL, modal_cancel_rect(), b"Cancel", true,
        );
        return;
    }

    if prompt == P_PROPERTIES {
        let props = props_rect();
        text::draw_text(canvas, font, props.x + p(24), props.y + p(16), b"Properties", heading_scale, theme.color_text);
        let lx = props.x + p(24);
        let clip = Rect::new(lx, props.y + p(40), props.w - p(48), p(16));
        let mut line = [0u8; 320];
        let mut len = props_line(b"Name: ", &state.props_name[..state.props_name_len], &mut line);
        text::draw_text_clipped(canvas, font, lx, props.y + p(48), &line[..len], body_scale, theme.color_text, clip);
        len = props_line(b"Type: ", &state.props_type[..state.props_type_len], &mut line);
        text::draw_text_clipped(canvas, font, lx, props.y + p(64), &line[..len], body_scale, theme.color_text, clip);
        let mut size_buf = [0u8; 32];
        let mut size_text_buf = [0u8; 64];
        let size_len = size_text(state.props_size, &mut size_buf[..]);
        let mut s_len = 0usize;
        for &byte in b"Size: " {
            size_text_buf[s_len] = byte;
            s_len += 1;
        }
        let mut digit_buf = [0u8; 32];
        let digit_len = write_u64_dec(&mut digit_buf, state.props_size);
        for &byte in &digit_buf[..digit_len] {
            if s_len < size_text_buf.len() {
                size_text_buf[s_len] = byte;
                s_len += 1;
            }
        }
        for &byte in b" bytes (" {
            if s_len < size_text_buf.len() {
                size_text_buf[s_len] = byte;
                s_len += 1;
            }
        }
        for &byte in &size_buf[..size_len] {
            if s_len < size_text_buf.len() {
                size_text_buf[s_len] = byte;
                s_len += 1;
            }
        }
        if s_len < size_text_buf.len() {
            size_text_buf[s_len] = b')';
            s_len += 1;
        }
        text::draw_text_clipped(canvas, font, lx, props.y + p(80), &size_text_buf[..s_len], body_scale, theme.color_text, clip);
        len = props_line(b"Location: ", &state.props_location[..state.props_location_len], &mut line);
        text::draw_text_clipped(canvas, font, lx, props.y + p(96), &line[..len], body_scale, theme.color_text, clip);
        len = props_line(b"Created: ", &state.props_created[..state.props_created_len], &mut line);
        text::draw_text_clipped(canvas, font, lx, props.y + p(112), &line[..len], body_scale, theme.color_text, clip);
        len = props_line(b"Modified: ", &state.props_modified[..state.props_modified_len], &mut line);
        text::draw_text_clipped(canvas, font, lx, props.y + p(128), &line[..len], body_scale, theme.color_text, clip);
        len = props_line(b"Accessed: ", &state.props_accessed[..state.props_accessed_len], &mut line);
        text::draw_text_clipped(canvas, font, lx, props.y + p(144), &line[..len], body_scale, theme.color_text, clip);
        draw_button(
            canvas, font, theme, state, BTN_CONFIRM, modal_confirm_rect(), b"OK", true,
        );
        draw_button(
            canvas, font, theme, state, BTN_CANCEL, modal_cancel_rect(), b"Cancel", true,
        );
        return;
    }

    text::draw_text(canvas, font, p(96), p(122), modal_title(prompt), heading_scale, theme.color_text);
    if prompt == P_CLOSE {
        text::draw_text_clipped(
            canvas,
            font,
            p(96),
            p(162),
            b"A copy is running. Stop it and close?",
            body_scale,
            theme.color_text,
            Rect::new(p(96), p(158), p(320), p(22)),
        );
        text::draw_text(
            canvas,
            font,
            p(96),
            p(190),
            b"The partial copy will be deleted.",
            body_scale,
            theme.color_text_muted,
        );
    } else if prompt == P_DELETE {
        let mut line = [0u8; 160];
        let mut len = 0usize;
        let prefix: &[u8] = if state.prompt_permanent || is_recycle_path(state.path.as_slice()) {
            b"Permanently delete \""
        } else {
            b"Move \""
        };
        for &byte in prefix {
            line[len] = byte;
            len += 1;
        }
        if state.prompt_index < state.entry_count {
            let entry = state.entries[state.prompt_index];
            let name = entry.name_bytes();
            let mut index = 0usize;
            while index < name.len() && len + 32 < line.len() {
                line[len] = name[index];
                len += 1;
                index += 1;
            }
        }
        let suffix: &[u8] = if state.prompt_permanent || is_recycle_path(state.path.as_slice()) {
            b"\"?"
        } else {
            b"\" to the Recycle Bin?"
        };
        for &byte in suffix {
            if len < line.len() {
                line[len] = byte;
                len += 1;
            }
        }
        text::draw_text_clipped(
            canvas,
            font,
            p(96),
            p(166),
            &line[..len],
            body_scale,
            theme.color_text,
            Rect::new(p(96), p(162), p(320), p(22)),
        );
        text::draw_text(
            canvas,
            font,
            p(96),
            p(190),
            if state.prompt_permanent || is_recycle_path(state.path.as_slice()) {
                b"This cannot be undone."
            } else {
                b"You can restore it from the Recycle Bin."
            },
            body_scale,
            theme.color_text_muted,
        );
    } else if prompt == P_EMPTY {
        text::draw_text_clipped(
            canvas,
            font,
            p(96),
            p(162),
            b"Permanently delete all Recycle Bin items?",
            body_scale,
            theme.color_text,
            Rect::new(p(96), p(158), p(320), p(22)),
        );
        text::draw_text(
            canvas,
            font,
            p(96),
            p(190),
            b"This cannot be undone.",
            body_scale,
            theme.color_text_muted,
        );
    } else {
        text::draw_text(
            canvas,
            font,
            p(96),
            p(158),
            modal_prompt(prompt),
            body_scale,
            theme.color_text_muted,
        );
        state.field.draw(canvas, font, theme, true);
    }
    draw_button(
        canvas,
        font,
        theme,
        state,
        BTN_CONFIRM,
        modal_confirm_rect(),
        if prompt == P_CLOSE {
            b"Close"
        } else {
            b"Confirm"
        },
        true,
    );
    draw_button(
        canvas,
        font,
        theme,
        state,
        BTN_CANCEL,
        modal_cancel_rect(),
        b"Cancel",
        true,
    );
}

fn draw_all(canvas: &mut Canvas, font: &Font, theme: &Theme, state: &State) {
    canvas.clear(theme.surface_layer);
    draw_toolbar(canvas, font, theme, state);
    draw_actions(canvas, font, theme, state);
    draw_sidebar(canvas, font, theme, state);
    draw_list(canvas, font, theme, state);
    draw_status(canvas, font, theme, state);
    if state.prompt != P_NONE || state.copy_active {
        draw_modal(canvas, font, theme, state);
    }
    if state.context.open {
        let ctx = state.context;
        ctx.draw(canvas, font, theme);
    }
}

fn redraw(client: &mut WindowClient, font: &Font, theme: &Theme, bits: u8) {
    let mut damage = DamageList::new();
    {
        let state = st();
        let active = state.prompt != P_NONE || state.copy_active;
        let mut canvas = client.canvas();
        if bits & D_FULL != 0 || (active && bits & !D_MODAL != 0) {
            draw_all(&mut canvas, font, theme, state);
            damage.add(Rect::new(0, 0, win_w(), win_h()));
        } else {
            if bits & D_TOOLBAR != 0 {
                draw_toolbar(&mut canvas, font, theme, state);
                damage.add(Rect::new(0, 0, win_w(), p(38)));
            }
            if bits & D_ACTIONS != 0 {
                draw_actions(&mut canvas, font, theme, state);
                damage.add(Rect::new(0, p(38), win_w(), p(36)));
            }
            if bits & D_SIDEBAR != 0 {
                draw_sidebar(&mut canvas, font, theme, state);
                damage.add(Rect::new(p(4), p(70), p(112), p(272)));
            }
            if bits & D_LIST != 0 {
                draw_list(&mut canvas, font, theme, state);
                damage.add(Rect::new(p(116), p(70), list_w(), list_h()));
            }
            if bits & D_STATUS != 0 {
                draw_status(&mut canvas, font, theme, state);
                damage.add(Rect::new(p(4), win_h() - p(44), win_w() - p(8), p(44)));
            }
            if bits & D_MODAL != 0 && active {
                draw_modal(&mut canvas, font, theme, state);
                damage.add(Rect::new(0, 0, win_w(), win_h()));
            }
        }
    }
    // Send one merged bounding-rectangle update per redraw. The compositor
    // acknowledges each update; the event loop keeps at most one update in
    // flight and consumes its ACK before sending the next, so the bounded
    // 8-message channel can never fill from continuous listing or copy work.
    let result = client.flush_merged(&damage);
    if result != 0 {
        log_begin();
        put(b"flush-error ret=");
        put_i64(result);
        put(b"\r\n");
        sys::exit(6);
    }
}

fn dispatch_message(client: &WindowClient, theme: &mut Theme, message: &sys::Message) -> u8 {
    if message.kind == sys::MSG_ACK {
        return D_ACK;
    }
    if message.kind == sys::MSG_FONT {
        if let Some(info) = ui_font_loader::on_message(message) {
            log_ui_font(info);
            return D_FULL;
        }
        return 0;
    }
    if message.kind == sys::MSG_ICONS {
        if let Some(info) = icon_loader::on_message(message) {
            icon_loader::log(info, put);
            return D_FULL;
        }
        return 0;
    }
    if message.kind == sys::MSG_THEME {
        *theme = theme::resolved(message.arg0, message.arg1 as usize).scaled(scale::percent());
        let token = theme::accent_token(message.arg1 as usize);
        log_begin();
        put(b"theme name=");
        put(theme.name.as_bytes());
        put(b" accent=");
        put(token.name.as_bytes());
        put(b"\r\n");
        return D_FULL;
    }
    if message.kind == sys::MSG_PEER_GONE {
        log_begin();
        put(b"peer-gone\r\n");
        sys::exit(5);
    }
    if message.kind == sys::MSG_WINDOW_CLOSE {
        let _ = close_context(b"close");
        let s = st();
        if s.copy_active {
            // The close needs a user decision: acknowledge it so the
            // compositor cancels its timeout and lets this client own the
            // close. Cancel keeps the window and resumes the copy; Close
            // destroys the window and exits.
            let _ = client.ack_close();
            s.prompt = P_CLOSE;
            s.hover_btn = BTN_NONE;
            s.hover_row = None;
            log_begin();
            put(b"close-request state=confirm-copy\r\n");
            return D_FULL;
        }
        log_begin();
        put(b"close-request state=closing\r\n");
        // SAFETY: single-threaded user process; the main loop consumes this.
        unsafe {
            *core::ptr::addr_of_mut!(CLOSE_REQUESTED) = true;
        }
        return 0;
    }
    if message.kind == sys::MSG_POPUP_DISMISS {
        return close_context(b"focus-lost");
    }
    if message.kind == sys::MSG_INPUT {
        let _ = poll_children();
        return handle_input(message);
    }
    0
}

fn close_now(client: &mut WindowClient) -> ! {
    log_begin();
    put(b"close-now\r\n");
    let ret = client.destroy_and_release();
    log_begin();
    put(b"window-destroy ret=");
    put_i64(ret);
    put(b"\r\n");
    sys::exit(0);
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
    put(&[13u8, 10u8]);
}

fn run_files() -> ! {
    scale::set_percent(scale::from_sysinfo());
    let mut client = match WindowClient::create_default(WINDOW_ID, TITLE, true) {
        Ok(client) => client,
        Err(code) => {
            log_begin();
            put(b"create-failed ret=");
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
    icons::reset_embedded();
    log_icons();
    init_theme();
    {
        let s = st();
        s.path.bytes[..5].copy_from_slice(b"/disk");
        s.path.len = 5;
        s.field.placeholder = b"Name";
        s.field.rect = modal_field_rect();
        s.address_field.rect = crumb_rect();
        s.address_field.placeholder = b"Type a path";
        s.search_field.rect = search_rect();
        s.search_field.placeholder = b"Search";
        set_status(b"Loading...");
    }
    {
        let state = st();
        let mut canvas = client.canvas();
        draw_all(&mut canvas, &font, theme_ref(), state);
    }
    let mut damage = DamageList::new();
    damage.add(Rect::new(0, 0, win_w(), win_h()));
    if client.flush_merged(&damage) != 0 {
        sys::exit(3);
    }
    log_layout();
    log_ready();
    start_listing(b"/disk", b"startup");

    // At most one buffer update is in flight: the compositor ACKs every update
    // and the ACK must be consumed before the next update is sent. Each loop
    // drains every pending message first, applies the whole burst, and then
    // redraws once with one merged damage rectangle.
    let mut dirty = 0u8;
    let mut awaiting_ack = false;
    let mut last_copy_tick = current_ticks();
    loop {
        if st().listing_active && listing_step() {
            dirty |= D_LIST | D_STATUS;
        }
        let now = current_ticks();
        if st().copy_active && st().prompt == P_NONE && now != last_copy_tick {
            last_copy_tick = now;
            let step_dirty = copy_step();
            if step_dirty == D_FULL {
                dirty |= D_FULL;
            } else if step_dirty != 0 {
                dirty |= D_MODAL;
            }
        }
        let _ = poll_children();
        // A copy paused by the close-confirmation modal blocks on channel
        // messages like an idle app, so it does not tick-spin while asking.
        let busy = st().listing_active || (st().copy_active && st().prompt == P_NONE);
        let fade_active = st().context.fade_active(theme_ref(), sys::clock_ns());
        let active = busy || fade_active;
        let mut first = sys::Message::EMPTY;
        let mut got_message = false;
        if active {
            if fade_active && !busy {
                let deadline = sys::clock_ns().saturating_add(motion::FRAME_NS);
                let result = client.recv_until_ns(&mut first, deadline);
                if result == 0 {
                    got_message = true;
                } else if result == ui::app::RECV_TIMEOUT {
                    dirty |= D_FULL;
                } else {
                    log_begin();
                    put(b"recv-error\r\n");
                    sys::exit(4);
                }
            } else {
                let woke = sys::sleep_wakeable(1);
                if woke < 0 {
                    sys::exit(4);
                }
                if woke == 1 {
                    if client.recv(&mut first) != 0 {
                        log_begin();
                        put(b"recv-error\r\n");
                        sys::exit(4);
                    }
                    got_message = true;
                }
            }
        } else {
            if client.recv(&mut first) != 0 {
                log_begin();
                put(b"recv-error\r\n");
                sys::exit(4);
            }
            got_message = true;
        }
        if got_message {
            client.drain_pending(Some(&first), &mut |message| {
                let bits = dispatch_message(&client, theme_mut(), message);
                if bits & D_ACK != 0 {
                    awaiting_ack = false;
                } else {
                    dirty |= bits;
                }
                // Stop the burst after a close request.
                // SAFETY: single-threaded user process.
                unsafe { *core::ptr::addr_of!(CLOSE_REQUESTED) }
            });
            // SAFETY: single-threaded user process.
            if unsafe { *core::ptr::addr_of!(CLOSE_REQUESTED) } {
                close_now(&mut client);
            }
        }
        // Emit one search log for the whole drained burst instead of one per
        // key, so a fast typist does not spend the burst writing serial lines.
        // SAFETY: single-threaded user process.
        if unsafe { *core::ptr::addr_of!(SEARCH_LOG_PENDING) } {
            unsafe {
                *core::ptr::addr_of_mut!(SEARCH_LOG_PENDING) = false;
            }
            log_search();
        }
        if dirty != 0 && !awaiting_ack {
            redraw(&mut client, &font, theme_ref(), dirty);
            dirty = 0;
            awaiting_ack = true;
        }
    }
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    run_files()
}
