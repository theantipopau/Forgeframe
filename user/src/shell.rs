//! Forgeframe M4C desktop shell.
//!
//! The shell owns the taskbar, Start menu, Quick Settings and notification
//! flyout. It draws only into its own shared-memory buffers with the shared
//! toolkit renderer, font and tokens, and all state is static and bounded.
//!
//! The taskbar clock uses the kernel wall clock (CMOS RTC plus elapsed ticks)
//! with the boot-configured fixed time-zone offset. It logs `clock source=rtc`
//! when the kernel reports a valid RTC and `clock source=none` on fallback.

#![no_std]
#![no_main]
#![allow(dead_code)]

#[path = "sys.rs"]
mod sys;
#[path = "ui/mod.rs"]
mod ui;
#[path = "settings_core.rs"]
mod settings_core;

use core::arch::global_asm;
use ui::draw::{Canvas, Rect};
use ui::font::{self, Font};
use ui::icons;
use ui::motion;
use ui::scale;
use ui::text;
use ui::theme::{self, Theme};
use ui::ui_font_loader;
use ui::icon_loader;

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

const BASE_THEME: Theme = theme::DARK;

static mut SCALED_THEME: Theme = theme::DARK;
static mut SHELL_THEME_INDEX: u64 = 0;

fn shell_theme_index() -> u64 {
    // SAFETY: single-threaded shell process.
    unsafe { *core::ptr::addr_of!(SHELL_THEME_INDEX) }
}

const SURF_TASKBAR: u8 = 1;
const SURF_START: u8 = 2;
const SURF_QS: u8 = 3;
const SURF_NOTIF: u8 = 4;
const SURF_TOOLTIP: u8 = 5;
const SURF_COUNT: usize = 5;

// M4L-3 network display states (display-only, no Wi-Fi).
const NET_UNKNOWN: u8 = 0;
const NET_CONNECTED: u8 = 1;
const NET_NOLINK: u8 = 2;
const NET_NOIP: u8 = 3;
const NET_NAME: &[u8] = b"Ethernet";
const NET_RETRY_LIMIT: u8 = 20;
const NET_RETRY_TICKS: u64 = 25;

const OPEN_CLOSED: u8 = 0;
const OPEN_START: u8 = 1;
const OPEN_QS: u8 = 2;
const OPEN_NOTIF: u8 = 3;

const FOCUS_SEARCH: i32 = 0;
const CTRL_SEARCH_FIELD: i32 = 100;
const CTRL_PINNED_BASE: i32 = 10;
const CTRL_RECENT_BASE: i32 = 30;
const CTRL_RESULT_BASE: i32 = 50;
const CTRL_TASKBAR_START: i32 = 200;
const CTRL_TASKBAR_SEARCH: i32 = 201;
const CTRL_TASKBAR_PINNED0: i32 = 202;
const CTRL_TASKBAR_PINNED1: i32 = 203;
const CTRL_TASKBAR_PINNED2: i32 = 204;
/// M4K: three pinned taskbar buttons (Files, Terminal, Settings).
const TASKBAR_PINNED_COUNT: usize = 3;
const CTRL_TASKBAR_RUN_BASE: i32 = 210;
const CTRL_TASKBAR_QS: i32 = 230;
const CTRL_TASKBAR_NOTIF: i32 = 231;
const CTRL_TASKBAR_CLOCK: i32 = 232;
const CTRL_QS_DND: i32 = 303;
const CTRL_QS_SETTINGS: i32 = 304;
const CTRL_START_POWER: i32 = 36;
const CTRL_START_SHUTDOWN: i32 = 37;
const CTRL_START_RESTART: i32 = 38;
const CTRL_NOTIF_CLEAR: i32 = 320;
const CTRL_NOTIF_ROW_BASE: i32 = 340;

const START_W: i64 = 640;
const START_H: i64 = 480;
const PIN_COUNT: usize = 6;

#[derive(Clone, Copy)]
struct DiskRecent {
    name: [u8; 32],
    name_len: u8,
    modified: u32,
}

impl DiskRecent {
    const EMPTY: Self = Self { name: [0; 32], name_len: 0, modified: 0 };
}
const PINNED: [AppDef; 6] = [
    AppDef { label: b"Files", path: b"/disk/bin/files", icon: 0 },
    AppDef { label: b"Terminal", path: b"/disk/bin/terminal", icon: 1 },
    AppDef { label: b"Editor", path: b"/disk/bin/editor", icon: 2 },
    AppDef { label: b"Browser", path: b"/disk/bin/browser", icon: 3 },
    AppDef { label: b"Photos", path: b"/disk/bin/photos", icon: 4 },
    AppDef { label: b"Settings", path: b"/disk/bin/settings", icon: 5 },
];

// Fixed clock start time: 2026-12-17 00:00:00 UTC (20804 days after 1970-01-01).
const EPOCH_DAYS_2026_12_17: i64 = 20804;

#[derive(Clone, Copy)]
struct AppDef {
    label: &'static [u8],
    path: &'static [u8],
    icon: u8,
}

#[derive(Clone, Copy)]
struct Surface {
    id: u64,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    ptr: u64,
    size: u64,
    handle: u64,
}

impl Surface {
    const EMPTY: Self = Self {
        id: 0,
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        ptr: 0,
        size: 0,
        handle: 0,
    };
}

#[derive(Clone, Copy)]
struct Notif {
    title: [u8; 32],
    title_len: u8,
    body: [u8; 80],
    body_len: u8,
}

impl Notif {
    const EMPTY: Self = Self {
        title: [0; 32],
        title_len: 0,
        body: [0; 80],
        body_len: 0,
    };
}

#[derive(Clone, Copy)]
struct MetaEntry {
    owner: u64,
    id: u64,
    flags: u8,
    title_len: u8,
    title: [u8; 32],
}

impl MetaEntry {
    const EMPTY: Self = Self {
        owner: 0,
        id: 0,
        flags: 0,
        title_len: 0,
        title: [0; 32],
    };
}

#[derive(Clone, Copy)]
struct Group {
    owner: u64,
    name_len: u8,
    name: [u8; 32],
    focused: bool,
}

impl Group {
    const EMPTY: Self = Self {
        owner: 0,
        name_len: 0,
        name: [0; 32],
        focused: false,
    };
}

#[derive(Clone, Copy)]
struct LastRun {
    owner: u64,
    name_len: u8,
    name: [u8; 32],
    state: u8,
}

impl LastRun {
    const EMPTY: Self = Self {
        owner: 0,
        name_len: 0,
        name: [0; 32],
        state: 0,
    };
}

#[derive(Clone, Copy)]
struct Clock {
    hour: u32,
    minute: u32,
    year: i32,
    month: u32,
    day: u32,
    weekday: u32,
}

struct State {
    surfaces: [Surface; SURF_COUNT],
    open: u8,
    query: [u8; 32],
    query_len: u8,
    start_focus: i32,
    start_scroll: u8,
    recent: [u8; 3],
    recent_count: u8,
    disk_recent: [DiskRecent; 3],
    disk_recent_count: u8,
    power_menu: bool,
    results: [u8; 9],
    result_count: u8,
    qs_focus: i32,
    dnd_on: bool,
    notifs: [Notif; 8],
    notif_count: u8,
    notif_scroll: u8,
    notif_focus: i32,
    hover_id: i32,
    hover_surf: u8,
    pressed_id: i32,
    pressed_surf: u8,
    meta_count: u8,
    meta_received: u8,
    meta: [MetaEntry; 8],
    groups: [Group; 8],
    group_count: u8,
    order: [u64; 8],
    order_count: u8,
    last: [LastRun; 8],
    last_count: u8,
    children: [u64; 8],
    child_count: u8,
    idle_logged: bool,
    clock_key: u64,
    net_state: u8,
    net_link: u64,
    net_config: u64,
    net_ipv4: u64,
    net_netmask: u64,
    net_gateway: u64,
    net_dns: u64,
    net_known: bool,
    net_watch: bool,
    net_retry_left: u8,
    tooltip_visible: bool,
}

impl State {
    const EMPTY: Self = Self {
        surfaces: [Surface::EMPTY; SURF_COUNT],
        open: OPEN_CLOSED,
        query: [0; 32],
        query_len: 0,
        start_focus: FOCUS_SEARCH,
        start_scroll: 0,
        recent: [0; 3],
        recent_count: 0,
        disk_recent: [DiskRecent::EMPTY; 3],
        disk_recent_count: 0,
        power_menu: false,
        results: [0; 9],
        result_count: 0,
        qs_focus: CTRL_QS_DND,
        dnd_on: false,
        notifs: [Notif::EMPTY; 8],
        notif_count: 0,
        notif_scroll: 0,
        notif_focus: -1,
        hover_id: -1,
        hover_surf: 0,
        pressed_id: -1,
        pressed_surf: 0,
        meta_count: 0,
        meta_received: 0,
        meta: [MetaEntry::EMPTY; 8],
        groups: [Group::EMPTY; 8],
        group_count: 0,
        order: [0; 8],
        order_count: 0,
        last: [LastRun::EMPTY; 8],
        last_count: 0,
        children: [0; 8],
        child_count: 0,
        idle_logged: false,
        clock_key: 0,
        net_state: NET_UNKNOWN,
        net_link: 0,
        net_config: 0,
        net_ipv4: 0,
        net_netmask: 0,
        net_gateway: 0,
        net_dns: 0,
        net_known: false,
        net_watch: false,
        net_retry_left: 0,
        tooltip_visible: false,
    };
}

static mut STATE: State = State::EMPTY;
static mut FONT: Font<'static> = Font::fallback("uninit");
static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;
// Messages that arrive while `wait_ack` waits for a reply (font/icon/state
// snapshots and early input during boot) are kept here. The M4V boot sends
// 10 font/icon messages plus state snapshots before the main loop drains
// them, so 16 slots dropped input events; 64 holds the whole boot burst.
const PENDING_CAP: usize = 64;
static mut PENDING: [sys::Message; PENDING_CAP] = [sys::Message::EMPTY; PENDING_CAP];
static mut PENDING_HEAD: usize = 0;
static mut PENDING_LEN: usize = 0;

fn th() -> &'static Theme {
    // SAFETY: initialised once in user_main before any drawing.
    unsafe { &*core::ptr::addr_of!(SCALED_THEME) }
}

fn th_mut() -> &'static mut Theme {
    // SAFETY: initialised once in user_main before any drawing.
    unsafe { &mut *core::ptr::addr_of_mut!(SCALED_THEME) }
}

/// Scale a logical 100 percent pixel length to the active display scale.
fn p(value: i64) -> i64 {
    scale::px(value)
}

fn st() -> &'static mut State {
    // SAFETY: single-threaded shell process.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

fn font() -> &'static Font<'static> {
    // SAFETY: written once in user_main before any drawing.
    unsafe { &*core::ptr::addr_of!(FONT) }
}

fn font_mut() -> &'static mut Font<'static> {
    // SAFETY: written once in user_main.
    unsafe { &mut *core::ptr::addr_of_mut!(FONT) }
}

fn shell_icons() -> &'static icons::IconAtlas {
    icons::active()
}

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

fn log_begin() {
    put(b"FORGEFRAME: m4c shell ");
}

fn log_shell_ui_font(info: text::LoadInfo) {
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
    put(b"\r\n");
}

fn redraw_all_surfaces() {
    let mut i = 0usize;
    while i < SURF_COUNT {
        let id = (i + 1) as u8;
        redraw_surface(id);
        let surface = st().surfaces[i];
        if surface.w > 0 && surface.h > 0 {
            let _ = send_update_rect(id, Rect::new(0, 0, surface.w, surface.h));
        }
        i += 1;
    }
}

fn log_ready(pid: u64) {
    log_begin();
    put(b"ready pid=");
    put_u64(pid);
    put(b"\r\n");
}

fn log_taskbar_shown(width: i64) {
    log_begin();
    put(b"taskbar shown w=");
    put_u64(width.max(0) as u64);
    put(b" h=");
    put_u64(p(48) as u64);
    put(b"\r\n");
}

fn log_layout(screen_w: i64, screen_h: i64) {
    let taskbar = taskbar_surface();
    let start = start_surface();
    let qs = qs_surface();
    let notif = notif_surface();
    let tooltip = tooltip_surface();
    let s = st();
    let mut clipped = false;
    if tooltip.x < 0
        || tooltip.y < 0
        || tooltip.x + tooltip.w > screen_w
        || tooltip.y + tooltip.h > screen_h
    {
        clipped = true;
    }
    if start.x < 0
        || start.y < 0
        || start.x + start.w > screen_w
        || start.y + start.h > screen_h
        || qs.x < 0
        || qs.y < 0
        || qs.x + qs.w > screen_w
        || qs.y + qs.h > screen_h
        || notif.x < 0
        || notif.y < 0
        || notif.x + notif.w > screen_w
        || notif.y + notif.h > screen_h
        || taskbar.y + taskbar.h > screen_h
    {
        clipped = true;
    }
    let checks = [
        start_search_rect(),
        start_pinned_rect(0),
        start_pinned_rect(5),
        start_pinned_rect(PIN_COUNT - 1),
        start_recent_rect(2),
        start_result_rect(4),
        qs_tile_rect(3),
        notif_clear_rect(),
        notif_row_rect(3),
    ];
    let mut i = 0usize;
    while i < checks.len() {
        let r = checks[i];
        if r.is_empty() || r.x < 0 || r.y < 0 || r.x + r.w > screen_w || r.y + r.h > screen_h {
            clipped = true;
        }
        i += 1;
    }
    let _ = s;
    // Controls must also stay inside their own surface bounds.
    if let Some(r) = checks.get(0) {
        if r.x + r.w > start.w || r.y + r.h > start.h {
            clipped = true;
        }
    }
    if start_pinned_rect(PIN_COUNT - 1).x + p(80) > start.w
        || start_pinned_rect(PIN_COUNT - 1).y + p(76) > start.h
        || start_recent_rect(2).y + p(40) > start.h
        || start_result_rect(4).y + p(40) > start.h
        || qs_tile_rect(3).x + p(172) > qs.w
        || qs_tile_rect(3).y + p(64) > qs.h
        || notif_clear_rect().x + p(88) > notif.w
        || notif_clear_rect().y + p(24) > notif.h
        || notif_row_rect(3).y + p(40) > notif.h
    {
        clipped = true;
    }
    put(b"FORGEFRAME: m4f shell layout scale=");
    put_u64(scale::percent() as u64);
    put(b" screen=");
    put_u64(screen_w.max(0) as u64);
    put(b"x");
    put_u64(screen_h.max(0) as u64);
    put(b" taskbar-h=");
    put_u64(taskbar.h.max(0) as u64);
    put(b" label-cap=");
    put_u64(text::role_cap_height(text::Role::Body).max(0) as u64);
    put(b" start=");
    put_u64(start.w.max(0) as u64);
    put(b"x");
    put_u64(start.h.max(0) as u64);
    put(b"@");
    put_u64(start.x.max(0) as u64);
    put(b",");
    put_u64(start.y.max(0) as u64);
    put(b" qs=");
    put_u64(qs.w.max(0) as u64);
    put(b"x");
    put_u64(qs.h.max(0) as u64);
    put(b" notif=");
    put_u64(notif.w.max(0) as u64);
    put(b"x");
    put_u64(notif.h.max(0) as u64);
    put(b" clipped=");
    put(if clipped { b"yes" } else { b"no" });
    put(b"\r\n");
}

fn log_metrics() {
    let start = start_surface();
    let taskbar = taskbar_surface();
    if start.w <= 0 || taskbar.h <= 0 {
        return;
    }
    log_begin();
    put(b"metrics scale=");
    put_u64(scale::percent() as u64);
    put(b" taskbar-h=");
    put_u64(taskbar.h as u64);
    put(b" start-w=");
    put_u64(start.w as u64);
    put(b" label-cap=");
    put_u64(text::role_cap_height(text::Role::Body).max(0) as u64);
    put(b"\r\n");
}

fn log_start_recent() {
    log_begin();
    put(b"start-recent count=");
    put_u64(st().disk_recent_count as u64);
    put(b" source=/disk\r\n");
}

fn log_clock_source(clock: &Clock, valid: bool, offset_minutes: i64) {
    log_begin();
    if valid {
        put(b"clock source=rtc time=");
        let mut time = [0u8; 5];
        fmt_time(clock, &mut time);
        put(&time);
        put(b" date=");
        let mut date_text = [0u8; 10];
        let mut len = 0usize;
        push_u32(&mut date_text, &mut len, clock.year as u32, 4);
        date_text[len] = b'-';
        len += 1;
        push_u32(&mut date_text, &mut len, clock.month, 2);
        date_text[len] = b'-';
        len += 1;
        push_u32(&mut date_text, &mut len, clock.day, 2);
        put(&date_text[..len]);
        put(b" tz=");
        if offset_minutes < 0 {
            put(b"-");
        } else {
            put(b"+");
        }
        let abs_minutes = offset_minutes.unsigned_abs();
        let mut tz = [0u8; 5];
        let mut tz_len = 0usize;
        push_u32(&mut tz, &mut tz_len, (abs_minutes / 60) as u32, 2);
        tz[tz_len] = b':';
        tz_len += 1;
        push_u32(&mut tz, &mut tz_len, (abs_minutes % 60) as u32, 2);
        put(&tz[..tz_len]);
        put(b"\r\n");
    } else {
        put(b"clock source=none\r\n");
    }
}

fn log_icons() {
    let set = shell_icons();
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

fn log_idle() {
    log_begin();
    put(b"idle action=input-read\r\n");
}

// ---------------------------------------------------------------------------
// Network state, tray tooltip and Quick Settings tile (M4L-3)
// ---------------------------------------------------------------------------

static mut NET_TEXT: [u8; 16] = [0; 16];

fn push_dec(out: &mut [u8], len: &mut usize, mut value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if value == 0 {
        digits[0] = b'0';
        count = 1;
    } else {
        while value != 0 && count < 20 {
            digits[count] = b'0' + (value % 10) as u8;
            value /= 10;
            count += 1;
        }
    }
    while count != 0 {
        count -= 1;
        if *len < out.len() {
            out[*len] = digits[count];
            *len += 1;
        }
    }
}

fn format_ip(packed: u64) -> &'static [u8] {
    // SAFETY: single-threaded shell process; the text is consumed at once.
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(NET_TEXT);
        let mut len = 0usize;
        push_dec(buf, &mut len, (packed >> 24) & 0xff);
        buf[len] = b'.';
        len += 1;
        push_dec(buf, &mut len, (packed >> 16) & 0xff);
        buf[len] = b'.';
        len += 1;
        push_dec(buf, &mut len, (packed >> 8) & 0xff);
        buf[len] = b'.';
        len += 1;
        push_dec(buf, &mut len, packed & 0xff);
        core::slice::from_raw_parts(buf.as_ptr(), len)
    }
}

fn net_state_name(state: u8) -> &'static [u8] {
    match state {
        NET_CONNECTED => b"connected",
        NET_NOLINK => b"no-link",
        NET_NOIP => b"no-ip",
        _ => b"unknown",
    }
}

fn net_config_name(config: u64) -> &'static [u8] {
    match config {
        0 => b"unconfigured",
        1 => b"discovering",
        2 => b"requesting",
        3 => b"bound",
        4 => b"renewing",
        5 => b"rebinding",
        6 => b"fallback",
        _ => b"unknown",
    }
}

fn network_icon_kind() -> u8 {
    match st().net_state {
        NET_CONNECTED => 9,
        NET_NOIP => 15,
        _ => 14,
    }
}

fn network_status_text() -> &'static [u8] {
    let s = st();
    match s.net_state {
        NET_CONNECTED => format_ip(s.net_ipv4),
        NET_NOIP => b"No IP",
        _ => b"No link",
    }
}

fn log_network(sysinfo_ret: i64, net_ret: i64) {
    let s = st();
    log_begin();
    put(b"network state=");
    put(net_state_name(s.net_state));
    put(b" link=");
    put_u64(s.net_link);
    put(b" config=");
    put(net_config_name(s.net_config));
    put(b" ip=");
    if s.net_ipv4 != 0 {
        put(format_ip(s.net_ipv4));
    } else {
        put(b"none");
    }
    put(b" netmask=");
    put(format_ip(s.net_netmask));
    put(b" gateway=");
    put(format_ip(s.net_gateway));
    put(b" dns=");
    put(format_ip(s.net_dns));
    put(b" name=");
    put(NET_NAME);
    put(b" sysinfo=");
    put_i64(sysinfo_ret);
    put(b" net-info=");
    put_i64(net_ret);
    put(b"\r\n");
}

fn log_network_tile() {
    let s = st();
    log_begin();
    put(b"network-tile name=");
    put(NET_NAME);
    put(b" state=");
    put(net_state_name(s.net_state));
    put(b" address=");
    if s.net_state == NET_CONNECTED && s.net_ipv4 != 0 {
        put(format_ip(s.net_ipv4));
    } else {
        put(b"none");
    }
    put(b"\r\n");
}

fn log_network_tooltip(show: bool, reason: &[u8]) {
    let s = st();
    log_begin();
    put(b"network-tooltip ");
    if show {
        put(b"show state=");
        put(net_state_name(s.net_state));
        put(b" name=");
        put(NET_NAME);
        put(b" address=");
        if s.net_state == NET_CONNECTED && s.net_ipv4 != 0 {
            put(format_ip(s.net_ipv4));
        } else {
            put(b"none");
        }
    } else {
        put(b"hide reason=");
        put(reason);
    }
    put(b"\r\n");
}

fn refresh_network(force_log: bool, redraw: bool) {
    let mut info = sys::SysInfo::ZERO;
    let sysinfo_ret = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    let mut net = sys::NetInfo::ZERO;
    let net_ret = sys::net_info(&mut net);
    let mut link = 0u64;
    let mut config = 0u64;
    let mut ip = 0u64;
    let mut mask = 0u64;
    let mut gateway = 0u64;
    let mut dns = 0u64;
    if sysinfo_ret > 0 {
        // Sysinfo fields 30..39 carry the network configuration snapshot.
        link = info.net_link_up;
        config = info.net_config_state;
        ip = info.net_ipv4;
        mask = info.net_netmask;
        gateway = info.net_gateway;
        dns = info.net_dns;
    }
    if net_ret == 0 && (net.link != 0 || net.ipv4 != 0) {
        link = net.link;
        config = net.state;
        ip = net.ipv4;
        mask = net.netmask;
        gateway = net.gateway;
        dns = net.dns;
    }
    let state = if link == 0 {
        NET_NOLINK
    } else if ip == 0 {
        NET_NOIP
    } else {
        NET_CONNECTED
    };
    let s = st();
    let changed = !s.net_known
        || s.net_state != state
        || s.net_ipv4 != ip
        || s.net_link != link
        || s.net_config != config;
    s.net_known = true;
    s.net_state = state;
    s.net_link = link;
    s.net_config = config;
    s.net_ipv4 = ip;
    s.net_netmask = mask;
    s.net_gateway = gateway;
    s.net_dns = dns;
    if state == NET_NOIP {
        if changed {
            s.net_retry_left = NET_RETRY_LIMIT;
            s.net_watch = true;
        }
    } else {
        s.net_watch = false;
        s.net_retry_left = 0;
    }
    if changed || force_log {
        log_network(sysinfo_ret, net_ret);
    }
    if redraw && (changed || force_log) {
        let taskbar = taskbar_surface();
        if taskbar.ptr != 0 {
            let rect = taskbar_qs_rect();
            with_canvas(SURF_TASKBAR, |canvas| {
                canvas.set_clip(rect);
                draw_taskbar(canvas);
            });
            let _ = send_update_rect(SURF_TASKBAR, rect);
        }
        if st().open == OPEN_QS {
            redraw_surface(SURF_QS);
            let surf = qs_surface();
            let _ = send_update_rect(SURF_QS, Rect::new(0, 0, surf.w, surf.h));
        }
        if st().tooltip_visible {
            redraw_surface(SURF_TOOLTIP);
            let surf = tooltip_surface();
            let _ = send_update_rect(SURF_TOOLTIP, Rect::new(0, 0, surf.w, surf.h));
        }
    }
}

fn tooltip_surface() -> Surface {
    st().surfaces[(SURF_TOOLTIP - 1) as usize]
}

fn draw_tooltip(canvas: &mut Canvas) {
    // Transparent sentinel: the compositor draws the acrylic backdrop, rounded
    // corners, edge stroke and flyout shadow behind this content.
    canvas.clear(0xFF00_0000);
    draw_text_at(canvas, p(10), p(7), NET_NAME, th().font_scale_body, th().color_text);
    draw_text_at(
        canvas,
        p(10),
        p(24),
        network_status_text(),
        th().font_scale_body,
        th().color_text_muted,
    );
}

fn show_tooltip() {
    if st().tooltip_visible || st().open != OPEN_CLOSED {
        return;
    }
    let surf = tooltip_surface();
    if surf.handle == 0 {
        return;
    }
    redraw_surface(SURF_TOOLTIP);
    let _ = send_show(SURF_TOOLTIP, true);
    let _ = send_update_rect(SURF_TOOLTIP, Rect::new(0, 0, surf.w, surf.h));
    st().tooltip_visible = true;
    log_network_tooltip(true, b"hover");
}

fn hide_tooltip(reason: &[u8]) {
    if !st().tooltip_visible {
        return;
    }
    st().tooltip_visible = false;
    let _ = send_show(SURF_TOOLTIP, false);
    log_network_tooltip(false, reason);
}

fn draw_qs_network(canvas: &mut Canvas) {
    let rect = qs_tile_rect(0);
    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_md, th().surface_card);
    stroke_subtle_rounded(canvas, rect, th().radius_md);
    draw_icon(canvas, network_icon_kind(), rect.x + p(12), rect.y + p(12), 24, th().color_button_text, false);
    draw_text_at(canvas, rect.x + p(44), rect.y + p(12), NET_NAME, th().font_scale_body, th().color_button_text);
    draw_text_at(
        canvas,
        rect.x + p(44),
        rect.y + p(32),
        network_status_text(),
        th().font_scale_body,
        th().color_text_muted,
    );
}

fn log_taskbar_run(state: &[u8], name: &[u8]) {
    log_begin();
    put(b"taskbar-run state=");
    put(state);
    put(b" name=");
    put(name);
    put(b"\r\n");
}

fn log_start_open(trigger: &[u8]) {
    log_begin();
    put(b"start-open trigger=");
    put(trigger);
    put(b"\r\n");
}

fn log_start_close(reason: &[u8]) {
    log_begin();
    put(b"start-close reason=");
    put(reason);
    put(b"\r\n");
}

fn log_panel_open(name: &[u8], trigger: &[u8]) {
    log_begin();
    put(b"panel-open name=");
    put(name);
    put(b" trigger=");
    put(trigger);
    put(b"\r\n");
}

fn log_panel_close(name: &[u8], reason: &[u8]) {
    log_begin();
    put(b"panel-close name=");
    put(name);
    put(b" reason=");
    put(reason);
    put(b"\r\n");
}

fn log_win_e(action: &[u8], owner: u64) {
    log_begin();
    put(b"shortcut-action name=win-e action=");
    put(action);
    put(b" owner=");
    put_u64(owner);
    put(b"\r\n");
}

fn log_app_launch(name: &[u8], result: i64) {
    log_begin();
    put(b"app-launch name=");
    put(name);
    put(b" result=");
    if result >= 0 {
        put(b"ok");
    } else {
        put_i64(result);
    }
    put(b"\r\n");
}

fn log_quick_toggle(on: bool) {
    log_begin();
    put(b"quick-toggle name=dnd on=");
    put(if on { b"1" } else { b"0" });
    put(b"\r\n");
}

fn log_notification_add(count: u8) {
    log_begin();
    put(b"notification-add count=");
    put_u64(count as u64);
    put(b"\r\n");
}

fn log_notification_dismiss(count: u8) {
    log_begin();
    put(b"notification-dismiss count=");
    put_u64(count as u64);
    put(b"\r\n");
}

fn log_notifications_clear() {
    log_begin();
    put(b"notifications-clear count=0\r\n");
}

// ---------------------------------------------------------------------------
// Clock and calendar
// ---------------------------------------------------------------------------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    (
        (y + if m <= 2 { 1 } else { 0 }) as i32,
        m as u32,
        d as u32,
    )
}

fn clock_from_sysinfo(info: &sys::SysInfo) -> Clock {
    let local = (info.wall_time_seconds as i64)
        .saturating_add(info.timezone_offset_minutes.saturating_mul(60));
    let days = local.div_euclid(86400);
    let secs = local.rem_euclid(86400) as u64;
    let (year, month, day) = civil_from_days(days);
    Clock {
        hour: (secs / 3600) as u32,
        minute: ((secs % 3600) / 60) as u32,
        year,
        month,
        day,
        weekday: (days + 3).rem_euclid(7) as u32,
    }
}

fn clock_now() -> Clock {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    if result > 0 {
        return clock_from_sysinfo(&info);
    }
    let z = EPOCH_DAYS_2026_12_17;
    let (year, month, day) = civil_from_days(z);
    Clock {
        hour: 0,
        minute: 0,
        year,
        month,
        day,
        weekday: 3,
    }
}

fn clock_is_valid() -> bool {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    result > 0 && info.wall_time_rtc_valid != 0
}

fn clock_offset_minutes() -> i64 {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    if result > 0 {
        info.timezone_offset_minutes
    } else {
        0
    }
}

fn clock_key(clock: &Clock) -> u64 {
    ((clock.year as u32 as u64) << 32)
        | ((clock.month as u64) << 24)
        | ((clock.day as u64) << 16)
        | ((clock.hour as u64) << 8)
        | (clock.minute as u64)
}

fn log_clock_update(clock: &Clock) {
    log_begin();
    put(b"clock-update time=");
    let mut time = [0u8; 5];
    fmt_time(clock, &mut time);
    put(&time);
    put(b"\r\n");
}

fn ticks_until_next_minute() -> u64 {
    let mut info = sys::SysInfo::ZERO;
    let result = sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64);
    if result <= 0 || info.tick_hz == 0 {
        return 0;
    }
    let hz = info.tick_hz;
    let local = (info.wall_time_seconds as i64)
        .saturating_add(info.timezone_offset_minutes.saturating_mul(60));
    let sec_in_min = local.rem_euclid(60) as u64;
    let rem = info.wall_time_fraction_ticks % hz;
    let wait = (60 - sec_in_min) * hz - rem;
    if wait == 0 {
        hz
    } else {
        wait
    }
}

fn update_clock_if_needed() {
    let clock = clock_now();
    let key = clock_key(&clock);
    let old = st().clock_key;
    if key == old {
        return;
    }
    st().clock_key = key;
    if old != 0 {
        log_clock_update(&clock);
    }
    let rect = taskbar_clock_rect();
    with_canvas(SURF_TASKBAR, |canvas| {
        canvas.set_clip(rect);
        draw_taskbar(canvas);
    });
    let _ = send_update_rect(SURF_TASKBAR, rect);
    if st().open == OPEN_NOTIF {
        if old != 0 && (old >> 16) == (key >> 16) {
            let r = Rect::new(p(16), p(16), p(300), p(48));
            with_canvas(SURF_NOTIF, |canvas| {
                canvas.set_clip(r);
                draw_notif(canvas);
            });
            let _ = send_update_rect(SURF_NOTIF, r);
        } else {
            let surf = notif_surface();
            redraw_surface(SURF_NOTIF);
            let _ = send_update_rect(SURF_NOTIF, Rect::new(0, 0, surf.w, surf.h));
        }
    }
}

fn fmt_two(value: u32, out: &mut [u8; 2]) {
    out[0] = b'0' + ((value / 10) % 10) as u8;
    out[1] = b'0' + (value % 10) as u8;
}

fn fmt_time(clock: &Clock, out: &mut [u8; 5]) {
    let mut hh = [0u8; 2];
    let mut mm = [0u8; 2];
    fmt_two(clock.hour, &mut hh);
    fmt_two(clock.minute, &mut mm);
    out[0] = hh[0];
    out[1] = hh[1];
    out[2] = b':';
    out[3] = mm[0];
    out[4] = mm[1];
}

fn push_u32(out: &mut [u8], len: &mut usize, mut value: u32, mut min_digits: usize) {
    let mut tmp = [0u8; 10];
    let mut count = 0usize;
    if value == 0 {
        tmp[0] = b'0';
        count = 1;
    } else {
        while value != 0 && count < 10 {
            tmp[count] = b'0' + (value % 10) as u8;
            value /= 10;
            count += 1;
        }
    }
    while count < min_digits && *len < out.len() {
        out[*len] = b'0';
        *len += 1;
        min_digits -= 1;
    }
    while count != 0 && *len < out.len() {
        count -= 1;
        out[*len] = tmp[count];
        *len += 1;
    }
}

fn push_bytes(out: &mut [u8], len: &mut usize, bytes: &[u8]) {
    let mut i = 0usize;
    while i < bytes.len() && *len < out.len() {
        out[*len] = bytes[i];
        *len += 1;
        i += 1;
    }
}

fn weekday_short(weekday: u32) -> &'static [u8] {
    match weekday {
        0 => b"Mon",
        1 => b"Tue",
        2 => b"Wed",
        3 => b"Thu",
        4 => b"Fri",
        5 => b"Sat",
        _ => b"Sun",
    }
}

fn weekday_two(weekday: u32) -> &'static [u8] {
    match weekday {
        0 => b"Mo",
        1 => b"Tu",
        2 => b"We",
        3 => b"Th",
        4 => b"Fr",
        5 => b"Sa",
        _ => b"Su",
    }
}

fn month_name(month: u32) -> &'static [u8] {
    match month {
        1 => b"January",
        2 => b"February",
        3 => b"March",
        4 => b"April",
        5 => b"May",
        6 => b"June",
        7 => b"July",
        8 => b"August",
        9 => b"September",
        10 => b"October",
        11 => b"November",
        _ => b"December",
    }
}

fn month_short(month: u32) -> &'static [u8] {
    match month {
        1 => b"Jan",
        2 => b"Feb",
        3 => b"Mar",
        4 => b"Apr",
        5 => b"May",
        6 => b"Jun",
        7 => b"Jul",
        8 => b"Aug",
        9 => b"Sep",
        10 => b"Oct",
        11 => b"Nov",
        _ => b"Dec",
    }
}

fn fmt_date(clock: &Clock, out: &mut [u8; 20]) -> usize {
    let mut len = 0usize;
    push_bytes(out, &mut len, weekday_short(clock.weekday));
    push_bytes(out, &mut len, b" ");
    push_u32(out, &mut len, clock.day, 1);
    push_bytes(out, &mut len, b" ");
    push_bytes(out, &mut len, month_short(clock.month));
    push_bytes(out, &mut len, b" ");
    push_u32(out, &mut len, clock.year.max(0) as u32, 4);
    len
}

fn fmt_month_year(clock: &Clock, out: &mut [u8; 24]) -> usize {
    let mut len = 0usize;
    push_bytes(out, &mut len, month_name(clock.month));
    push_bytes(out, &mut len, b" ");
    push_u32(out, &mut len, clock.year.max(0) as u32, 4);
    len
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
            if leap {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

// ---------------------------------------------------------------------------
// Channel helpers
// ---------------------------------------------------------------------------

fn push_pending(message: sys::Message) {
    // SAFETY: single-threaded shell process.
    unsafe {
        let len = *core::ptr::addr_of!(PENDING_LEN);
        if len < PENDING_CAP {
            let head = *core::ptr::addr_of!(PENDING_HEAD);
            let slot = (head + len) % PENDING_CAP;
            let queue = &mut *core::ptr::addr_of_mut!(PENDING);
            queue[slot] = message;
            *core::ptr::addr_of_mut!(PENDING_LEN) = len + 1;
        }
    }
}

fn pop_pending() -> Option<sys::Message> {
    // SAFETY: single-threaded shell process.
    unsafe {
        let len = *core::ptr::addr_of!(PENDING_LEN);
        if len == 0 {
            return None;
        }
        let head = *core::ptr::addr_of!(PENDING_HEAD);
        let queue = &*core::ptr::addr_of!(PENDING);
        let message = queue[head];
        *core::ptr::addr_of_mut!(PENDING_HEAD) = (head + 1) % PENDING_CAP;
        *core::ptr::addr_of_mut!(PENDING_LEN) = len - 1;
        Some(message)
    }
}

fn recv_one() -> Result<sys::Message, i64> {
    let mut message = sys::Message::EMPTY;
    let result = sys::channel_recv(&mut message);
    if result != 0 {
        return Err(result);
    }
    Ok(message)
}

fn wait_ack() -> i64 {
    loop {
        match recv_one() {
            Ok(message) => {
                if message.kind == sys::MSG_ACK {
                    return message.arg1 as i64;
                }
                if message.kind == sys::MSG_PEER_GONE {
                    return -5;
                }
                push_pending(message);
            }
            Err(code) => return code,
        }
    }
}

fn send_msg(kind: u32, flags: u32, arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> i64 {
    let message = sys::Message {
        kind,
        flags,
        sender_pid: 0,
        arg0,
        arg1,
        arg2,
        arg3,
        arg4,
        handle: 0,
    };
    sys::channel_send(0, &message)
}

fn send_and_ack(kind: u32, flags: u32, arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> i64 {
    if send_msg(kind, flags, arg0, arg1, arg2, arg3, arg4) != 0 {
        return -4;
    }
    wait_ack()
}

fn send_update_rect(surface_id: u8, rect: Rect) -> i64 {
    if rect.is_empty() {
        return 0;
    }
    send_and_ack(
        sys::MSG_BUFFER_UPDATE,
        0,
        surface_id as u64,
        rect.x as u64,
        rect.y as u64,
        rect.w as u64,
        rect.h as u64,
    )
}

fn send_show(surface_id: u8, visible: bool) -> i64 {
    send_and_ack(
        sys::MSG_WINDOW_SHOW,
        0,
        surface_id as u64,
        if visible { 1 } else { 0 },
        0,
        0,
        0,
    )
}

fn with_canvas<F: FnOnce(&mut Canvas)>(surface_id: u8, func: F) {
    if surface_id < 1 || surface_id > SURF_COUNT as u8 {
        return;
    }
    let s = st().surfaces[(surface_id - 1) as usize];
    if s.ptr == 0 || s.w <= 0 || s.h <= 0 {
        return;
    }
    let count = ((s.w as usize).saturating_mul(s.h as usize)).min((s.size / 4) as usize);
    // SAFETY: the kernel mapped the shared buffer read/write for `size` bytes.
    let pixels = unsafe { core::slice::from_raw_parts_mut(s.ptr as *mut u32, count) };
    let mut canvas = Canvas::new(pixels, s.w, s.h);
    func(&mut canvas);
}

// ---------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------

/// Draw a 1 px theme stroke token over an already filled opaque surface.
fn stroke_subtle_rounded(canvas: &mut Canvas, rect: Rect, radius: i64) {
    let stroke = th().stroke_subtle;
    canvas.stroke_rounded_rect_alpha(
        rect.x,
        rect.y,
        rect.w,
        rect.h,
        radius,
        stroke.rgb,
        stroke.alpha,
        th().stroke_width.max(1),
    );
}

fn draw_focus_ring(canvas: &mut Canvas, rect: Rect, radius: i64) {
    let width = th().focus_width.max(1);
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
            th().color_focus,
        );
        inset += 1;
    }
}

fn icon_rect(
    canvas: &mut Canvas,
    x: i64,
    y: i64,
    unit: i64,
    off: i64,
    rx: i64,
    ry: i64,
    rw: i64,
    rh: i64,
    color: u32,
) {
    canvas.fill_rect(
        x + off + rx * unit,
        y + off + ry * unit,
        rw * unit,
        rh * unit,
        color,
    );
}

fn draw_slash(canvas: &mut Canvas, x: i64, y: i64, size: i64, color: u32) {
    let mut i = 2i64;
    while i < 14 {
        let px = x + (i * size) / 16;
        let py = y + ((14 - i) * size) / 16;
        canvas.fill_rect(px, py, (size / 16).max(1), (size / 16).max(1), color);
        i += 1;
    }
}

fn draw_placeholder(canvas: &mut Canvas, kind: u8, x: i64, y: i64, size: i64, color: u32) {
    let unit = (size / 16).max(1);
    let off = (size - 16 * unit) / 2;
    match kind {
        0 => {
            // Folder.
            canvas.stroke_rounded_rect(x + off + unit, y + off + 3 * unit, 14 * unit, 10 * unit, 2 * unit, color);
            icon_rect(canvas, x, y, unit, off, 2, 2, 6, 2, color);
        }
        1 => {
            // Terminal prompt.
            canvas.stroke_rect(x + off + unit, y + off + 2 * unit, 14 * unit, 12 * unit, color);
            icon_rect(canvas, x, y, unit, off, 3, 5, 1, 1, color);
            icon_rect(canvas, x, y, unit, off, 4, 6, 1, 1, color);
            icon_rect(canvas, x, y, unit, off, 5, 7, 1, 1, color);
            icon_rect(canvas, x, y, unit, off, 4, 8, 1, 1, color);
            icon_rect(canvas, x, y, unit, off, 3, 9, 1, 1, color);
            icon_rect(canvas, x, y, unit, off, 7, 9, 5, 1, color);
        }
        2 => {
            // Editor page.
            canvas.stroke_rect(x + off + 3 * unit, y + off + unit, 10 * unit, 14 * unit, color);
            icon_rect(canvas, x, y, unit, off, 5, 4, 6, 1, color);
            icon_rect(canvas, x, y, unit, off, 5, 7, 6, 1, color);
            icon_rect(canvas, x, y, unit, off, 5, 10, 4, 1, color);
        }
        3 => {
            // Browser globe ring.
            canvas.stroke_rounded_rect(x + off + unit, y + off + unit, 14 * unit, 14 * unit, 7 * unit, color);
            icon_rect(canvas, x, y, unit, off, 2, 7, 12, 1, color);
            icon_rect(canvas, x, y, unit, off, 7, 2, 1, 12, color);
        }
        4 => {
            // Photos framed picture.
            canvas.stroke_rect(x + off + unit, y + off + 2 * unit, 14 * unit, 12 * unit, color);
            icon_rect(canvas, x, y, unit, off, 4, 9, 4, 3, color);
            icon_rect(canvas, x, y, unit, off, 5, 8, 2, 1, color);
            icon_rect(canvas, x, y, unit, off, 9, 6, 3, 3, color);
        }
        5 => {
            // Settings squares/sliders.
            icon_rect(canvas, x, y, unit, off, 2, 2, 4, 4, color);
            icon_rect(canvas, x, y, unit, off, 10, 2, 4, 4, color);
            icon_rect(canvas, x, y, unit, off, 2, 10, 4, 4, color);
            icon_rect(canvas, x, y, unit, off, 10, 10, 4, 4, color);
        }
        6 => {
            // Generic running window.
            canvas.stroke_rounded_rect(x + off + unit, y + off + 2 * unit, 14 * unit, 12 * unit, 2 * unit, color);
            icon_rect(canvas, x, y, unit, off, 2, 3, 12, 3, color);
            icon_rect(canvas, x, y, unit, off, 4, 4, 2, 1, th().color_surface);
        }
        7 => {
            // Start mark: four panes.
            icon_rect(canvas, x, y, unit, off, 1, 1, 6, 6, color);
            icon_rect(canvas, x, y, unit, off, 9, 1, 6, 6, color);
            icon_rect(canvas, x, y, unit, off, 1, 9, 6, 6, color);
            icon_rect(canvas, x, y, unit, off, 9, 9, 6, 6, color);
        }
        8 => {
            // Search magnifier.
            canvas.stroke_rounded_rect(x + off + 2 * unit, y + off + 2 * unit, 9 * unit, 9 * unit, 4 * unit, color);
            icon_rect(canvas, x, y, unit, off, 10, 10, 3, 1, color);
            icon_rect(canvas, x, y, unit, off, 11, 11, 2, 1, color);
            icon_rect(canvas, x, y, unit, off, 12, 12, 1, 2, color);
        }
        9 | 10 | 11 | 14 | 15 => {
            // Network, sound, power placeholder glyphs.
            if kind == 9 || kind == 14 || kind == 15 {
                canvas.fill_rounded_rect(x + off + 2 * unit, y + off + 10 * unit, 3 * unit, 4 * unit, unit, color);
                canvas.fill_rounded_rect(x + off + 6 * unit, y + off + 6 * unit, 3 * unit, 8 * unit, unit, color);
                canvas.fill_rounded_rect(x + off + 10 * unit, y + off + 2 * unit, 3 * unit, 12 * unit, unit, color);
                if kind == 14 {
                    icon_rect(canvas, x, y, unit, off, 2, 8, 12, 2, color);
                } else if kind == 15 {
                    icon_rect(canvas, x, y, unit, off, 7, 11, 2, 4, color);
                }
            } else if kind == 10 {
                icon_rect(canvas, x, y, unit, off, 2, 6, 3, 4, color);
                icon_rect(canvas, x, y, unit, off, 5, 4, 2, 8, color);
                icon_rect(canvas, x, y, unit, off, 7, 2, 2, 12, color);
                icon_rect(canvas, x, y, unit, off, 10, 5, 1, 6, color);
                icon_rect(canvas, x, y, unit, off, 12, 3, 1, 10, color);
            } else {
                canvas.stroke_rounded_rect(x + off + unit, y + off + 4 * unit, 12 * unit, 8 * unit, 2 * unit, color);
                icon_rect(canvas, x, y, unit, off, 13, 6, 2, 4, color);
            }
        }
        12 => {
            // Bell.
            canvas.fill_rounded_rect(x + off + 3 * unit, y + off + 3 * unit, 10 * unit, 8 * unit, 4 * unit, color);
            icon_rect(canvas, x, y, unit, off, 2, 10, 12, 2, color);
            icon_rect(canvas, x, y, unit, off, 7, 13, 2, 2, color);
        }
        13 => {
            // Do Not Disturb: circle with minus.
            canvas.stroke_rounded_rect(x + off + unit, y + off + unit, 14 * unit, 14 * unit, 7 * unit, color);
            icon_rect(canvas, x, y, unit, off, 4, 7, 8, 2, color);
        }
        _ => {
            icon_rect(canvas, x, y, unit, off, 3, 3, 10, 10, color);
        }
    }
}

fn shell_icon_id(kind: u8) -> usize {
    match kind {
        16 => 10, // Generic file
        0 => 1,  // Files
        1 => 2,  // Terminal
        2 => 3,  // Editor
        3 => 4,  // Browser
        4 => 5,  // Photos
        5 => 6,  // Settings
        6 => 9,  // Running app
        7 => 0,  // Start
        8 => 12, // Search
        9 => 13, // Network
        10 => 14, // Volume
        11 => 15, // Battery
        12 => 16, // Notifications
        13 => 17, // Do Not Disturb
        14 => 27, // Network no link
        15 => 28, // Network no IP
        _ => 9,  // Unknown fallback
    }
}

fn draw_icon(canvas: &mut Canvas, kind: u8, x: i64, y: i64, size: i64, color: u32, disabled: bool) {
    // `size` is the logical box (16/24/32 at 100 percent). The icon set picks
    // the stored size nearest logical*scale and centres it in the scaled box.
    let drawn = shell_icons().draw_box(
        canvas,
        x,
        y,
        size,
        scale::percent(),
        shell_icon_id(kind),
        th(),
        color,
    );
    let box_px = p(size);
    if !drawn {
        draw_placeholder(canvas, kind, x, y, box_px, color);
    }
    if disabled && (kind == 9 || kind == 10 || kind == 11) {
        draw_slash(canvas, x, y, box_px, color);
    }
}

fn shell_role(scale: i64) -> text::Role {
    if scale >= th().font_scale_heading {
        text::Role::Subtitle
    } else {
        text::Role::Body
    }
}

fn draw_role_at(canvas: &mut Canvas, x: i64, y: i64, text: &[u8], role: text::Role, color: u32) {
    text::draw_role(canvas, font(), x, y, text, role, color);
}

fn draw_text_at(canvas: &mut Canvas, x: i64, y: i64, text: &[u8], scale: i64, color: u32) {
    draw_role_at(canvas, x, y, text, shell_role(scale), color);
}

fn draw_text_centered(canvas: &mut Canvas, rect: Rect, text: &[u8], y_offset: i64, color: u32) {
    let role = text::Role::Body;
    let w = text::role_width(font(), text, role);
    let tx = rect.x + (rect.w - w) / 2;
    let ty = rect.y + y_offset;
    let old = canvas.clip();
    canvas.set_clip(rect);
    text::draw_role(canvas, font(), tx, ty, text, role, color);
    canvas.set_clip(old);
}

fn draw_text_clipped(canvas: &mut Canvas, x: i64, y: i64, text: &[u8], color: u32, clip: Rect) {
    let role = text::Role::Body;
    let old = canvas.clip();
    canvas.set_clip(clip);
    text::draw_role(canvas, font(), x, y, text, role, color);
    canvas.set_clip(old);
}

fn contains_ci(label: &[u8], query: &[u8]) -> bool {
    if query.is_empty() || label.len() < query.len() {
        return false;
    }
    let mut start = 0usize;
    while start + query.len() <= label.len() {
        let mut ok = true;
        let mut i = 0usize;
        while i < query.len() {
            let a = label[start + i].to_ascii_lowercase();
            let b = query[i].to_ascii_lowercase();
            if a != b {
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

fn starts_ci(label: &[u8], query: &[u8]) -> bool {
    if query.is_empty() || label.len() < query.len() {
        return false;
    }
    let mut i = 0usize;
    while i < query.len() {
        if label[i].to_ascii_lowercase() != query[i].to_ascii_lowercase() {
            return false;
        }
        i += 1;
    }
    true
}

fn label_eq_ci(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0usize;
    while i < a.len() {
        if a[i].to_ascii_lowercase() != b[i].to_ascii_lowercase() {
            return false;
        }
        i += 1;
    }
    true
}

// ---------------------------------------------------------------------------
// Layout: taskbar
// ---------------------------------------------------------------------------

fn taskbar_surface() -> Surface {
    st().surfaces[(SURF_TASKBAR - 1) as usize]
}

fn taskbar_pinned_width() -> i64 {
    p(40) * TASKBAR_PINNED_COUNT as i64 + p(4) * (TASKBAR_PINNED_COUNT as i64 - 1)
}

fn taskbar_center_total(run_n: i64) -> i64 {
    let mut total = p(40) + p(8) + p(96) + p(8) + taskbar_pinned_width();
    if run_n > 0 {
        total += p(8) + run_n * p(40) + (run_n - 1) * p(4);
    }
    total
}

/// Left edge of the centred taskbar group. It is clamped so the group keeps an
/// 8 px gap before the tray even at 800x600 with four running app buttons.
fn taskbar_center_start(w: i64, total: i64) -> i64 {
    let centered = (w - total) / 2;
    let limit = w - p(184) - p(8) - total;
    if centered > limit {
        limit
    } else {
        centered
    }
}

fn pinned_button_rect(index: usize) -> Rect {
    let s = taskbar_surface();
    let run_n = unpinned_run_count();
    let total = taskbar_center_total(run_n as i64);
    let start_x = taskbar_center_start(s.w, total);
    let pinned_x = start_x + p(40) + p(8) + p(96) + p(8);
    Rect::new(pinned_x + (index as i64) * p(44), p(4), p(40), p(40))
}

fn taskbar_start_rect() -> Rect {
    let s = taskbar_surface();
    let run_n = unpinned_run_count();
    let total = taskbar_center_total(run_n as i64);
    let start_x = taskbar_center_start(s.w, total);
    Rect::new(start_x, p(4), p(40), p(40))
}

fn taskbar_search_rect() -> Rect {
    let start = taskbar_start_rect();
    Rect::new(start.x + p(48), p(8), p(96), p(32))
}

fn taskbar_run_rect(index: usize) -> Rect {
    let s = taskbar_surface();
    let run_n = unpinned_run_count();
    let total = taskbar_center_total(run_n as i64);
    let start_x = taskbar_center_start(s.w, total);
    let x = start_x + p(40) + p(8) + p(96) + p(8) + taskbar_pinned_width() + p(8);
    let _ = s;
    Rect::new(x + (index as i64) * p(44), p(4), p(40), p(40))
}

fn taskbar_clock_rect() -> Rect {
    let s = taskbar_surface();
    Rect::new(s.w - p(8) - p(64), p(4), p(64), p(40))
}

fn taskbar_notif_rect() -> Rect {
    let clock = taskbar_clock_rect();
    Rect::new(clock.x - p(4) - p(40), p(4), p(40), p(40))
}

fn taskbar_qs_rect() -> Rect {
    let notif = taskbar_notif_rect();
    Rect::new(notif.x - p(4) - p(64), p(4), p(64), p(40))
}

/// Map a taskbar pinned slot (0..3) to its Start pinned app index. M4K adds
/// Settings (PINNED index 5) as the third taskbar button.
fn taskbar_pinned_app(slot: usize) -> usize {
    match slot {
        0 => 0,
        1 => 1,
        _ => 5,
    }
}

fn pinned_index_for_name(name: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i < TASKBAR_PINNED_COUNT {
        if label_eq_ci(name, PINNED[taskbar_pinned_app(i)].label) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn pinned_running_group(index: usize) -> Option<usize> {
    let s = st();
    let label = PINNED[taskbar_pinned_app(index)].label;
    let mut i = 0usize;
    while i < s.group_count as usize {
        let g = s.groups[i];
        if label_eq_ci(&g.name[..g.name_len as usize], label) {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn is_builtin_pinned_group(group: &Group) -> bool {
    pinned_index_for_name(&group.name[..group.name_len as usize]).is_some()
}

fn unpinned_run_count() -> usize {
    let s = st();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < s.group_count as usize {
        if !is_builtin_pinned_group(&s.groups[i]) {
            count += 1;
        }
        i += 1;
    }
    count.min(4)
}

fn unpinned_run_owner(position: usize) -> Option<u64> {
    let s = st();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < s.group_count as usize {
        let g = s.groups[i];
        if !is_builtin_pinned_group(&g) {
            if count == position {
                return Some(g.owner);
            }
            count += 1;
        }
        i += 1;
    }
    None
}

fn taskbar_control_rect(ctrl: i32) -> Rect {
    if ctrl == CTRL_TASKBAR_START {
        taskbar_start_rect()
    } else if ctrl == CTRL_TASKBAR_SEARCH {
        taskbar_search_rect()
    } else if ctrl == CTRL_TASKBAR_PINNED0 {
        pinned_button_rect(0)
    } else if ctrl == CTRL_TASKBAR_PINNED1 {
        pinned_button_rect(1)
    } else if ctrl == CTRL_TASKBAR_PINNED2 {
        pinned_button_rect(2)
    } else if ctrl == CTRL_TASKBAR_QS {
        taskbar_qs_rect()
    } else if ctrl == CTRL_TASKBAR_NOTIF {
        taskbar_notif_rect()
    } else if ctrl == CTRL_TASKBAR_CLOCK {
        taskbar_clock_rect()
    } else if ctrl >= CTRL_TASKBAR_RUN_BASE && ctrl < CTRL_TASKBAR_RUN_BASE + 4 {
        taskbar_run_rect((ctrl - CTRL_TASKBAR_RUN_BASE) as usize)
    } else {
        Rect::EMPTY
    }
}

fn draw_accent_bar(canvas: &mut Canvas, rect: Rect) {
    canvas.fill_rect(
        rect.x + (rect.w - p(12)) / 2,
        rect.y + p(34),
        p(12),
        p(2),
        th().color_accent,
    );
}

static mut HOVER_START_NS: u64 = 0;
static mut REDUCED_MOTION: bool = false;

fn mark_hover_motion() {
    // SAFETY: single-threaded shell process.
    unsafe {
        *core::ptr::addr_of_mut!(HOVER_START_NS) = sys::clock_ns();
    }
}

fn hover_motion_amount() -> u32 {
    // SAFETY: single-threaded shell process.
    let start = unsafe { *core::ptr::addr_of!(HOVER_START_NS) };
    let duration = th().motion_ms(th().motion_fast_ms);
    if start == 0 || duration == 0 {
        return 1000;
    }
    motion::progress(start, sys::clock_ns(), duration, th().motion_enter)
}

fn hover_motion_active() -> bool {
    // SAFETY: single-threaded shell process.
    let start = unsafe { *core::ptr::addr_of!(HOVER_START_NS) };
    let duration = th().motion_ms(th().motion_fast_ms);
    if start == 0 || duration == 0 {
        return false;
    }
    motion::active(start, sys::clock_ns(), duration)
}

fn button_fill(hovered: bool, pressed: bool, open: bool) -> u32 {
    let target = if pressed {
        th().color_pressed
    } else if hovered || open {
        th().color_hover
    } else {
        th().surface_card
    };
    if !(pressed || hovered || open) {
        return target;
    }
    motion::mix(th().surface_card, target, hover_motion_amount())
}

fn is_hover(surface_id: u8, ctrl: i32) -> bool {
    let s = st();
    ctrl >= 0 && s.hover_id == ctrl && s.hover_surf == surface_id
}

fn is_pressed(surface_id: u8, ctrl: i32) -> bool {
    let s = st();
    ctrl >= 0
        && s.pressed_id == ctrl
        && s.pressed_surf == surface_id
        && s.hover_id == ctrl
        && s.hover_surf == surface_id
}

fn draw_taskbar(canvas: &mut Canvas) {
    let s = taskbar_surface();
    canvas.fill_rect(0, 0, s.w, s.h, th().surface_layer);
    let hairline = th().stroke_subtle;
    canvas.fill_rect_alpha(0, 0, s.w, p(1), hairline.rgb, hairline.alpha);
    let open = st().open;

    // Start button.
    let start = taskbar_start_rect();
    let start_hover = is_hover(SURF_TASKBAR, CTRL_TASKBAR_START);
    let start_pressed = is_pressed(SURF_TASKBAR, CTRL_TASKBAR_START);
    let start_open = open == OPEN_START;
    if start_hover || start_pressed || start_open {
        canvas.fill_rounded_rect(
            start.x,
            start.y,
            start.w,
            start.h,
            th().radius_md,
            button_fill(start_hover, start_pressed, start_open),
        );
    }
    let start_tint = if shell_theme_index() == 2 {
        th().color_text
    } else {
        th().color_accent
    };
    draw_icon(canvas, 7, start.x + p(12), start.y + p(12), 16, start_tint, false);
    if start_open {
        draw_accent_bar(canvas, start);
    }

    // Search button.
    let search = taskbar_search_rect();
    let search_hover = is_hover(SURF_TASKBAR, CTRL_TASKBAR_SEARCH);
    let search_pressed = is_pressed(SURF_TASKBAR, CTRL_TASKBAR_SEARCH);
    let search_fill = button_fill(search_hover, search_pressed, false);
    let search_text = if search_hover || search_pressed {
        th().color_text
    } else {
        th().color_text_muted
    };
    canvas.fill_rounded_rect(search.x, search.y, search.w, search.h, th().radius_lg, search_fill);
    stroke_subtle_rounded(canvas, search, th().radius_lg);
    draw_icon(canvas, 8, search.x + p(8), search.y + p(8), 16, search_text, false);
    draw_text_at(canvas, search.x + p(32), search.y + p(8), b"Search", th().font_scale_body, search_text);

    // Pinned buttons.
    let mut pi = 0usize;
    while pi < TASKBAR_PINNED_COUNT {
        let ctrl = CTRL_TASKBAR_PINNED0 + pi as i32;
        let rect = pinned_button_rect(pi);
        let hovered = is_hover(SURF_TASKBAR, ctrl);
        let pressed = is_pressed(SURF_TASKBAR, ctrl);
        if hovered || pressed {
            canvas.fill_rounded_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                th().radius_md,
                button_fill(hovered, pressed, false),
            );
        }
        draw_icon(canvas, PINNED[taskbar_pinned_app(pi)].icon, rect.x + p(8), rect.y + p(8), 24, th().color_text, false);
        if let Some(gi) = pinned_running_group(pi) {
            let focused = st().groups[gi].focused;
            if focused {
                canvas.fill_rect(rect.x + p(12), rect.y + p(34), p(16), p(2), th().color_accent);
            } else {
                canvas.fill_rect(rect.x + p(17), rect.y + p(34), p(6), p(2), th().color_accent);
            }
        }
        pi += 1;
    }

    // Running app buttons (one per unpinned app process, launch order).
    let run_n = unpinned_run_count();
    let mut r = 0usize;
    while r < run_n {
        let ctrl = CTRL_TASKBAR_RUN_BASE + r as i32;
        let rect = taskbar_run_rect(r);
        let hovered = is_hover(SURF_TASKBAR, ctrl);
        let pressed = is_pressed(SURF_TASKBAR, ctrl);
        if hovered || pressed {
            canvas.fill_rounded_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                th().radius_md,
                button_fill(hovered, pressed, false),
            );
        }
        draw_icon(canvas, 6, rect.x + p(8), rect.y + p(8), 24, th().color_text, false);
        let focused = if let Some(owner) = unpinned_run_owner(r) {
            let mut i = 0usize;
            let s2 = st();
            let mut found = false;
            while i < s2.group_count as usize {
                if s2.groups[i].owner == owner && s2.groups[i].focused {
                    found = true;
                    break;
                }
                i += 1;
            }
            let _ = owner;
            found
        } else {
            false
        };
        if focused {
            canvas.fill_rect(rect.x + p(12), rect.y + p(34), p(16), p(2), th().color_accent);
        } else {
            canvas.fill_rect(rect.x + p(17), rect.y + p(34), p(6), p(2), th().color_accent);
        }
        r += 1;
    }

    // Tray: Quick Settings, Notifications, Clock.
    let qs = taskbar_qs_rect();
    let qs_hover = is_hover(SURF_TASKBAR, CTRL_TASKBAR_QS);
    let qs_pressed = is_pressed(SURF_TASKBAR, CTRL_TASKBAR_QS);
    let qs_open = open == OPEN_QS;
    if qs_hover || qs_pressed || qs_open {
        canvas.fill_rounded_rect(
            qs.x,
            qs.y,
            qs.w,
            qs.h,
            th().radius_md,
            button_fill(qs_hover, qs_pressed, qs_open),
        );
    }
    draw_icon(canvas, network_icon_kind(), qs.x + p(4), qs.y + p(12), 16, th().color_text, false);
    draw_icon(canvas, 10, qs.x + p(24), qs.y + p(12), 16, th().color_text, true);
    draw_icon(canvas, 11, qs.x + p(44), qs.y + p(12), 16, th().color_text, true);
    if qs_open {
        draw_accent_bar(canvas, qs);
    }

    let nb = taskbar_notif_rect();
    let nb_hover = is_hover(SURF_TASKBAR, CTRL_TASKBAR_NOTIF);
    let nb_pressed = is_pressed(SURF_TASKBAR, CTRL_TASKBAR_NOTIF);
    let nb_open = open == OPEN_NOTIF;
    if nb_hover || nb_pressed || nb_open {
        canvas.fill_rounded_rect(
            nb.x,
            nb.y,
            nb.w,
            nb.h,
            th().radius_md,
            button_fill(nb_hover, nb_pressed, nb_open),
        );
    }
    draw_icon(canvas, 12, nb.x + p(12), nb.y + p(12), 16, th().color_text, false);
    if nb_open {
        draw_accent_bar(canvas, nb);
    }

    let cb = taskbar_clock_rect();
    let cb_hover = is_hover(SURF_TASKBAR, CTRL_TASKBAR_CLOCK);
    let cb_pressed = is_pressed(SURF_TASKBAR, CTRL_TASKBAR_CLOCK);
    if cb_hover || cb_pressed || nb_open {
        canvas.fill_rounded_rect(
            cb.x,
            cb.y,
            cb.w,
            cb.h,
            th().radius_md,
            button_fill(cb_hover, cb_pressed, nb_open),
        );
    }
    let clock = clock_now();
    let mut time = [0u8; 5];
    fmt_time(&clock, &mut time);
    draw_text_at(canvas, cb.x + p(12), cb.y + p(12), &time, th().font_scale_body, th().color_text);
    if nb_open {
        draw_accent_bar(canvas, cb);
    }
}

// ---------------------------------------------------------------------------
// Layout: Start menu
// ---------------------------------------------------------------------------

fn start_surface() -> Surface {
    st().surfaces[(SURF_START - 1) as usize]
}

fn start_search_rect() -> Rect {
    let s = start_surface();
    Rect::new(p(16), p(16), s.w - p(32), p(34))
}

fn start_pinned_rect(index: usize) -> Rect {
    let col = (index % 3) as i64;
    let row = (index / 3) as i64;
    Rect::new(p(20) + col * p(200), p(88) + row * p(84), p(192), p(80))
}

fn start_recent_rect(index: usize) -> Rect {
    Rect::new(p(20), p(288) + (index as i64) * p(40), p(600), p(36))
}

fn start_power_rect() -> Rect {
    let s = start_surface();
    Rect::new(s.w - p(136), s.h - p(52), p(116), p(36))
}

fn start_power_item_rect(index: usize) -> Rect {
    let s = start_surface();
    Rect::new(s.w - p(136), s.h - p(132) + (index as i64) * p(40), p(116), p(38))
}

fn start_result_rect(index: usize) -> Rect {
    let s = st();
    if index < s.start_scroll as usize {
        return Rect::EMPTY;
    }
    let visible = index - s.start_scroll as usize;
    if visible >= 5 {
        return Rect::EMPTY;
    }
    Rect::new(p(20), p(68) + (visible as i64) * p(42), p(600), p(38))
}

fn compute_results() {
    let s = st();
    let mut count = 0usize;
    let qlen = s.query_len as usize;
    if qlen == 0 {
        s.result_count = 0;
        return;
    }
    let mut q = [0u8; 32];
    let mut i = 0usize;
    while i < qlen && i < 32 {
        q[i] = s.query[i];
        i += 1;
    }
    let query = &q[..qlen];
    // Prefix matches in pinned order.
    i = 0;
    while i < PIN_COUNT && count < 9 {
        let label = PINNED[i].label;
        if starts_ci(label, query) {
            let mut dup = false;
            let mut j = 0usize;
            while j < count {
                if label_eq_ci(PINNED[s.results[j] as usize].label, label) {
                    dup = true;
                    break;
                }
                j += 1;
            }
            if !dup {
                s.results[count] = i as u8;
                count += 1;
            }
        }
        i += 1;
    }
    // Other substring matches: pinned order then recent order.
    i = 0;
    while i < PIN_COUNT + s.recent_count as usize && count < 9 {
        let idx = if i < PIN_COUNT {
            i
        } else {
            s.recent[i - PIN_COUNT] as usize
        };
        let label = PINNED[idx].label;
        if contains_ci(label, query) && !starts_ci(label, query) {
            let mut dup = false;
            let mut j = 0usize;
            while j < count {
                if label_eq_ci(PINNED[s.results[j] as usize].label, label) {
                    dup = true;
                    break;
                }
                j += 1;
            }
            if !dup {
                s.results[count] = idx as u8;
                count += 1;
            }
        }
        i += 1;
    }
    s.result_count = count as u8;
}

fn start_control_rect(ctrl: i32) -> Rect {
    if ctrl == CTRL_SEARCH_FIELD || ctrl == FOCUS_SEARCH {
        start_search_rect()
    } else if ctrl >= CTRL_PINNED_BASE && ctrl < CTRL_PINNED_BASE + PIN_COUNT as i32 {
        start_pinned_rect((ctrl - CTRL_PINNED_BASE) as usize)
    } else if ctrl >= CTRL_RECENT_BASE && ctrl < CTRL_RECENT_BASE + 3 {
        let idx = (ctrl - CTRL_RECENT_BASE) as usize;
        if idx < st().disk_recent_count as usize {
            start_recent_rect(idx)
        } else {
            Rect::EMPTY
        }
    } else if ctrl == CTRL_START_POWER {
        start_power_rect()
    } else if ctrl == CTRL_START_SHUTDOWN {
        start_power_item_rect(0)
    } else if ctrl == CTRL_START_RESTART {
        start_power_item_rect(1)
    } else if ctrl >= CTRL_RESULT_BASE && ctrl < CTRL_RESULT_BASE + 9 {
        let idx = (ctrl - CTRL_RESULT_BASE) as usize;
        if idx < st().result_count as usize {
            start_result_rect(idx)
        } else {
            Rect::EMPTY
        }
    } else {
        Rect::EMPTY
    }
}

fn start_focus_list(out: &mut [i32; 16]) -> usize {
    let s = st();
    let mut count = 0usize;
    out[count] = FOCUS_SEARCH;
    count += 1;
    if s.query_len == 0 {
        let mut i = 0usize;
        while i < PIN_COUNT {
            out[count] = CTRL_PINNED_BASE + i as i32;
            count += 1;
            i += 1;
        }
        i = 0;
        while i < s.disk_recent_count as usize {
            out[count] = CTRL_RECENT_BASE + i as i32;
            count += 1;
            i += 1;
        }
    } else {
        let mut i = 0usize;
        while i < s.result_count as usize {
            out[count] = CTRL_RESULT_BASE + i as i32;
            count += 1;
            i += 1;
        }
    }
    count
}

fn start_focus_index(focus: i32) -> usize {
    let mut list = [0i32; 16];
    let count = start_focus_list(&mut list);
    let mut i = 0usize;
    while i < count {
        if list[i] == focus {
            return i;
        }
        i += 1;
    }
    0
}

fn start_focus_at(index: usize) -> i32 {
    let mut list = [0i32; 16];
    let count = start_focus_list(&mut list);
    if count == 0 {
        FOCUS_SEARCH
    } else {
        list[index % count]
    }
}

fn start_focus_visible_rows() {
    let s = st();
    if s.result_count as usize > 5 {
        let focus_idx = start_focus_index(s.start_focus);
        let mut list = [0i32; 16];
        let count = start_focus_list(&mut list);
        let _ = count;
        let focus = s.start_focus;
        if focus >= CTRL_RESULT_BASE && focus < CTRL_RESULT_BASE + 9 {
            let idx = (focus - CTRL_RESULT_BASE) as usize;
            let scroll = s.start_scroll as usize;
            if idx < scroll {
                s.start_scroll = idx as u8;
            } else if idx >= scroll + 5 {
                s.start_scroll = (idx - 4) as u8;
            }
        }
        let _ = focus_idx;
        let max_scroll = (s.result_count as usize).saturating_sub(5);
        if s.start_scroll as usize > max_scroll {
            s.start_scroll = max_scroll as u8;
        }
    } else {
        s.start_scroll = 0;
    }
}

fn draw_start(canvas: &mut Canvas) {
    // Transparent sentinel: the compositor draws the acrylic backdrop, rounded
    // corners, edge stroke and flyout shadow behind this content.
    canvas.clear(0xFF00_0000);
    let state = st();
    let query_len = state.query_len as usize;
    let start_focus = state.start_focus;

    // Search field.
    let field = start_search_rect();
    canvas.fill_rounded_rect(field.x, field.y, field.w, field.h, th().radius_sm, th().surface_card);
    if start_focus == FOCUS_SEARCH {
        draw_focus_ring(canvas, field, th().radius_sm);
    } else {
        stroke_subtle_rounded(canvas, field, th().radius_sm);
    }
    let body = text::Role::Body;
    let cap = text::Role::Caption;
    let strong = text::Role::BodyStrong;
    let body_y = field.y + (field.h - text::role_height(body)) / 2;
    if query_len == 0 {
        let old = canvas.clip();
        canvas.set_clip(field);
        draw_role_at(canvas, field.x + p(10), body_y, b"Search apps", body, th().color_text_muted);
        canvas.set_clip(old);
    } else {
        let mut q = [0u8; 32];
        let mut i = 0usize;
        while i < query_len && i < 32 {
            q[i] = state.query[i];
            i += 1;
        }
        let old = canvas.clip();
        canvas.set_clip(field);
        draw_role_at(canvas, field.x + p(10), body_y, &q[..query_len], body, th().color_text);
        canvas.set_clip(old);
    }
    if start_focus == FOCUS_SEARCH {
        let mut qbuf = [0u8; 32];
        let mut qi = 0usize;
        while qi < query_len && qi < 32 {
            qbuf[qi] = state.query[qi];
            qi += 1;
        }
        let caret_x = field.x + p(10) + text::role_width(font(), &qbuf[..query_len], body);
        canvas.fill_rect(
            caret_x,
            body_y + p(1),
            p(2),
            text::role_height(body) - p(2),
            th().color_cursor,
        );
    }

    if query_len == 0 {
        draw_role_at(canvas, p(20), p(62), b"Pinned", strong, th().color_text_muted);
        let mut i = 0usize;
        while i < PIN_COUNT {
            let rect = start_pinned_rect(i);
            let ctrl = CTRL_PINNED_BASE + i as i32;
            let hovered = is_hover(SURF_START, ctrl);
            let pressed = is_pressed(SURF_START, ctrl);
            let fill = button_fill(hovered, pressed, false);
            canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_md, fill);
            stroke_subtle_rounded(canvas, rect, th().radius_md);
            let icon_px = p(32);
            draw_icon(
                canvas,
                PINNED[i].icon,
                rect.x + (rect.w - icon_px) / 2,
                rect.y + p(10),
                32,
                th().color_text,
                false,
            );
            draw_text_centered(canvas, rect, PINNED[i].label, p(52), th().color_text);
            if start_focus == ctrl {
                draw_focus_ring(canvas, rect, th().radius_md);
            }
            i += 1;
        }
        draw_role_at(canvas, p(20), p(264), b"Recommended", strong, th().color_text_muted);
        if state.disk_recent_count == 0 {
            draw_role_at(canvas, p(24), p(296), b"No recent files yet", body, th().color_text_muted);
            draw_role_at(canvas, p(24), p(320), b"Open Files to browse /disk", cap, th().color_text_muted);
        } else {
            let mut r = 0usize;
            while r < state.disk_recent_count as usize && r < 3 {
                let rect = start_recent_rect(r);
                let ctrl = CTRL_RECENT_BASE + r as i32;
                let hovered = is_hover(SURF_START, ctrl);
                let pressed = is_pressed(SURF_START, ctrl);
                let fill = button_fill(hovered, pressed, false);
                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_sm, fill);
                stroke_subtle_rounded(canvas, rect, th().radius_sm);
                let item = state.disk_recent[r];
                let n = item.name_len as usize;
                let icon_y = rect.y + (rect.h - p(16)) / 2;
                draw_icon(canvas, 16, rect.x + p(10), icon_y, 16, th().color_text, false);
                let ty = rect.y + (rect.h - text::role_height(body)) / 2;
                let clip = Rect::new(rect.x + p(34), rect.y, rect.w - p(44), rect.h);
                text::draw_role_clipped(
                    canvas,
                    font(),
                    rect.x + p(34),
                    ty,
                    &item.name[..n],
                    body,
                    th().color_text,
                    clip,
                );
                let kind: &[u8] = b"File";
                let kw = text::role_width(font(), kind, cap);
                text::draw_role(
                    canvas,
                    font(),
                    rect.x + rect.w - p(12) - kw,
                    rect.y + (rect.h - text::role_height(cap)) / 2,
                    kind,
                    cap,
                    th().color_text_muted,
                );
                if start_focus == ctrl {
                    draw_focus_ring(canvas, rect, th().radius_sm);
                }
                r += 1;
            }
        }
        // Bottom user area and power button.
        let bar_y = state_bar_y();
        canvas.fill_rect_alpha(p(16), bar_y, canvas.width() - p(32), p(1), th().stroke_subtle.rgb, th().stroke_subtle.alpha);
        let avatar = p(28);
        let ax = p(20);
        let ay = start_surface().h - p(44);
        canvas.fill_rounded_rect(ax, ay, avatar, avatar, avatar / 2, th().color_accent);
        let fw = text::role_width(font(), b"F", strong);
        draw_role_at(
            canvas,
            ax + (avatar - fw) / 2,
            ay + (avatar - text::role_height(strong)) / 2,
            b"F",
            strong,
            th().color_accent_text,
        );
        draw_role_at(canvas, p(56), start_surface().h - p(43), b"Forgeframe User", strong, th().color_text);
        draw_role_at(canvas, p(56), start_surface().h - p(27), b"Local account", cap, th().color_text_muted);
        let power = start_power_rect();
        let phover = is_hover(SURF_START, CTRL_START_POWER);
        let ppress = is_pressed(SURF_START, CTRL_START_POWER);
        let pfill = button_fill(phover, ppress, state.power_menu);
        canvas.fill_rounded_rect(power.x, power.y, power.w, power.h, th().radius_md, pfill);
        stroke_subtle_rounded(canvas, power, th().radius_md);
        let pw_label = b"Power";
        let pw = text::role_width(font(), pw_label, body);
        draw_role_at(
            canvas,
            power.x + (power.w - pw) / 2,
            power.y + (power.h - text::role_height(body)) / 2,
            pw_label,
            body,
            th().color_button_text,
        );
        if start_focus == CTRL_START_POWER {
            draw_focus_ring(canvas, power, th().radius_md);
        }
        if state.power_menu {
            let menu = Rect::new(power.x - p(8), start_surface().h - p(138), power.w + p(8), p(84));
            canvas.fill_rounded_rect(menu.x, menu.y, menu.w, menu.h, th().radius_md, th().surface_card);
            stroke_subtle_rounded(canvas, menu, th().radius_md);
            let items: [(&[u8], i32); 2] = [(b"Shut down", CTRL_START_SHUTDOWN), (b"Restart", CTRL_START_RESTART)];
            let mut k = 0usize;
            while k < 2 {
                let row = start_power_item_rect(k);
                let hovered = is_hover(SURF_START, items[k].1);
                let pressed = is_pressed(SURF_START, items[k].1);
                if hovered || pressed {
                    canvas.fill_rounded_rect(row.x, row.y, row.w, row.h, th().radius_sm, button_fill(hovered, pressed, false));
                }
                draw_role_at(
                    canvas,
                    row.x + p(12),
                    row.y + (row.h - text::role_height(body)) / 2,
                    items[k].0,
                    body,
                    th().color_text,
                );
                k += 1;
            }
        }
    } else if state.result_count == 0 {
        draw_role_at(canvas, p(24), p(76), b"No results", body, th().color_text_muted);
    } else {
        let mut i = 0usize;
        while i < state.result_count as usize && i < 9 {
            let rect = start_result_rect(i);
            if !rect.is_empty() {
                let ctrl = CTRL_RESULT_BASE + i as i32;
                let hovered = is_hover(SURF_START, ctrl);
                let pressed = is_pressed(SURF_START, ctrl);
                let fill = button_fill(hovered, pressed, false);
                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_sm, fill);
                stroke_subtle_rounded(canvas, rect, th().radius_sm);
                let app_idx = state.results[i] as usize;
                let icon_y = rect.y + (rect.h - p(24)) / 2;
                draw_icon(canvas, PINNED[app_idx].icon, rect.x + p(10), icon_y, 24, th().color_text, false);
                let ty = rect.y + (rect.h - text::role_height(body)) / 2;
                let clip = Rect::new(rect.x + p(44), rect.y, rect.w - p(54), rect.h);
                text::draw_role_clipped(
                    canvas,
                    font(),
                    rect.x + p(44),
                    ty,
                    PINNED[app_idx].label,
                    body,
                    th().color_text,
                    clip,
                );
                if start_focus == ctrl {
                    draw_focus_ring(canvas, rect, th().radius_sm);
                }
            }
            i += 1;
        }
    }
}

fn state_bar_y() -> i64 {
    start_surface().h - p(56)
}

// ---------------------------------------------------------------------------
// Layout: Quick Settings
// ---------------------------------------------------------------------------

fn qs_surface() -> Surface {
    st().surfaces[(SURF_QS - 1) as usize]
}

fn qs_tile_rect(index: usize) -> Rect {
    let col = if index % 2 == 0 { p(16) } else { p(196) };
    let row = if index < 2 { p(44) } else { p(116) };
    Rect::new(col, row, p(172), p(64))
}

fn qs_settings_rect() -> Rect {
    Rect::new(p(280), p(8), p(88), p(24))
}

fn qs_control_rect(ctrl: i32) -> Rect {
    if ctrl == CTRL_QS_DND {
        qs_tile_rect(3)
    } else if ctrl == CTRL_QS_SETTINGS {
        qs_settings_rect()
    } else {
        Rect::EMPTY
    }
}

fn draw_qs(canvas: &mut Canvas) {
    // Transparent sentinel: the compositor draws the acrylic backdrop, rounded
    // corners, edge stroke and flyout shadow behind this content.
    canvas.clear(0xFF00_0000);
    draw_text_at(canvas, p(16), p(16), b"Quick Settings", th().font_scale_body, th().color_text);
    let s = st();
    // M4K: Settings link in the header.
    {
        let rect = qs_settings_rect();
        let hovered = is_hover(SURF_QS, CTRL_QS_SETTINGS);
        let pressed = is_pressed(SURF_QS, CTRL_QS_SETTINGS);
        let fill = button_fill(hovered, pressed, false);
        canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_md, fill);
        stroke_subtle_rounded(canvas, rect, th().radius_md);
        let text_color = if pressed { th().color_button_text } else { th().color_button_text };
        let label = b"Settings";
        let role = text::Role::Body;
        let text_w = text::role_width(font(), label, role);
        let tx = rect.x + (rect.w - text_w) / 2;
        let ty = rect.y + (rect.h - text::role_height(role)) / 2;
        let old = canvas.clip();
        canvas.set_clip(rect);
        text::draw_role(canvas, font(), tx, ty, label, role, text_color);
        canvas.set_clip(old);
        if s.qs_focus == CTRL_QS_SETTINGS {
            draw_focus_ring(canvas, rect, th().radius_md);
        }
    }

    // Network status tile (display-only: connection name and IPv4 address).
    draw_qs_network(canvas);
    // Sound (disabled).
    draw_qs_tile(canvas, 1, b"Sound", b"Unavailable", false, false, true, 10);
    // Power (status tile).
    draw_qs_status(canvas, 2, b"Power", b"Unavailable", 11);
    // Do Not Disturb (functional).
    let on = s.dnd_on;
    let hovered = is_hover(SURF_QS, CTRL_QS_DND);
    let pressed = is_pressed(SURF_QS, CTRL_QS_DND);
    let focused = s.qs_focus == CTRL_QS_DND;
    draw_qs_tile(canvas, 3, b"Do Not Disturb", if on { b"On" } else { b"Off" }, on, hovered, false, 13);
    let rect = qs_tile_rect(3);
    if pressed {
        canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_md, th().color_pressed);
    }
    if hovered && !pressed {
        draw_inset_border(canvas, rect, th().radius_md, p(2).max(1), th().color_text);
    }
    if focused {
        draw_focus_ring(canvas, rect, th().radius_md);
    }
}

fn draw_inset_border(canvas: &mut Canvas, rect: Rect, radius: i64, width: i64, color: u32) {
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
            color,
        );
        inset += 1;
    }
}

fn draw_qs_tile(
    canvas: &mut Canvas,
    index: usize,
    label: &[u8],
    status: &[u8],
    on: bool,
    hovered: bool,
    disabled: bool,
    icon: u8,
) {
    let rect = qs_tile_rect(index);
    let pressed = is_pressed(SURF_QS, CTRL_QS_DND) && index == 3;
    let fill = if disabled {
        th().color_disabled
    } else if pressed {
        th().color_pressed
    } else if on {
        th().color_accent
    } else {
        th().surface_card
    };
    let fg = if disabled {
        th().color_text_muted
    } else if pressed {
        th().color_button_text
    } else if on {
        th().color_accent_text
    } else {
        th().color_button_text
    };
    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_md, fill);
    if hovered && !disabled {
        let strong = th().stroke_strong;
        canvas.stroke_rounded_rect_alpha(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            th().radius_md,
            strong.rgb,
            strong.alpha,
            th().stroke_width.max(1),
        );
    } else {
        stroke_subtle_rounded(canvas, rect, th().radius_md);
    }
    draw_icon(canvas, icon, rect.x + p(12), rect.y + p(12), 24, fg, disabled);
    draw_text_at(canvas, rect.x + p(44), rect.y + p(12), label, th().font_scale_body, fg);
    draw_text_at(canvas, rect.x + p(44), rect.y + p(32), status, th().font_scale_body, fg);
}

fn draw_qs_status(canvas: &mut Canvas, index: usize, label: &[u8], status: &[u8], icon: u8) {
    let rect = qs_tile_rect(index);
    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_md, th().surface_card);
    stroke_subtle_rounded(canvas, rect, th().radius_md);
    draw_icon(canvas, icon, rect.x + p(12), rect.y + p(12), 24, th().color_button_text, false);
    draw_text_at(canvas, rect.x + p(44), rect.y + p(12), label, th().font_scale_body, th().color_button_text);
    draw_text_at(canvas, rect.x + p(44), rect.y + p(32), status, th().font_scale_body, th().color_text_muted);
}

// ---------------------------------------------------------------------------
// Layout: Notifications
// ---------------------------------------------------------------------------

fn notif_surface() -> Surface {
    st().surfaces[(SURF_NOTIF - 1) as usize]
}

fn notif_clear_rect() -> Rect {
    Rect::new(p(280), p(260), p(88), p(24))
}

fn notif_row_rect(visible_index: usize) -> Rect {
    Rect::new(p(16), p(292) + (visible_index as i64) * p(44), p(352), p(40))
}

fn notif_control_rect(ctrl: i32) -> Rect {
    if ctrl == CTRL_NOTIF_CLEAR {
        notif_clear_rect()
    } else if ctrl >= CTRL_NOTIF_ROW_BASE && ctrl < CTRL_NOTIF_ROW_BASE + 8 {
        let idx = (ctrl - CTRL_NOTIF_ROW_BASE) as usize;
        let s = st();
        if idx >= s.notif_count as usize {
            return Rect::EMPTY;
        }
        if idx < s.notif_scroll as usize {
            return Rect::EMPTY;
        }
        let visible = idx - s.notif_scroll as usize;
        if visible >= 4 {
            return Rect::EMPTY;
        }
        notif_row_rect(visible)
    } else {
        Rect::EMPTY
    }
}

fn draw_notif(canvas: &mut Canvas) {
    // Transparent sentinel: the compositor draws the acrylic backdrop, rounded
    // corners, edge stroke and flyout shadow behind this content.
    canvas.clear(0xFF00_0000);
    let clock = clock_now();
    let mut time = [0u8; 5];
    fmt_time(&clock, &mut time);
    draw_text_at(canvas, p(16), p(16), &time, th().font_scale_heading, th().color_text);
    let mut date = [0u8; 20];
    let date_len = fmt_date(&clock, &mut date);
    draw_text_at(canvas, p(16), p(56), &date[..date_len], th().font_scale_body, th().color_text_muted);
    canvas.fill_rect(p(16), p(80), p(352), p(1), th().color_border);

    let mut month = [0u8; 24];
    let month_len = fmt_month_year(&clock, &mut month);
    draw_text_at(canvas, p(16), p(92), &month[..month_len], th().font_scale_body, th().color_text);
    // Weekday header.
    let mut wd = 0u32;
    while wd < 7 {
        let rect = Rect::new(p(24) + (wd as i64) * p(48), p(112), p(48), p(16));
        draw_text_centered(canvas, rect, weekday_two(wd), 0, th().color_text_muted);
        wd += 1;
    }
    let first_days = days_from_civil(clock.year as i64, clock.month as i64, 1);
    let first_weekday = (first_days + 3).rem_euclid(7) as u32;
    let total_days = days_in_month(clock.year, clock.month);
    let mut cell = 0u32;
    let mut row = 0i64;
    while row < 6 {
        let mut col = 0u32;
        while col < 7 {
            let day = cell as i64 - first_weekday as i64 + 1;
            if day >= 1 && day <= total_days as i64 {
                let col_x = p(24) + (col as i64) * p(48);
                let row_y = p(132) + row * p(18);
                let num = [b'0' + ((day / 10) % 10) as u8, b'0' + (day % 10) as u8];
                let len = if day >= 10 { 2usize } else { 1usize };
                let num = [num[0], num[1]];
                let use_slice = if len == 2 { 0 } else { 1 };
                let text_w = (len as i64) * font::CELL_WIDTH * th().font_scale_body;
                let tx = col_x + (p(48) - text_w) / 2;
                if day as u32 == clock.day {
                    canvas.fill_rect(col_x + p(14), row_y + p(2), p(20), p(16), th().color_selection);
                    draw_text_at(canvas, tx, row_y + p(2), &num[use_slice..use_slice + len], th().font_scale_body, th().color_selection_text);
                } else {
                    draw_text_at(canvas, tx, row_y + p(2), &num[use_slice..use_slice + len], th().font_scale_body, th().color_text);
                }
            }
            cell += 1;
            col += 1;
        }
        row += 1;
    }
    canvas.fill_rect(p(16), p(252), p(352), p(1), th().color_border);
    draw_text_at(canvas, p(16), p(264), b"Notifications", th().font_scale_body, th().color_text);

    let s = st();
    let count = s.notif_count as usize;
    if count > 0 {
        let clear = notif_clear_rect();
        let hovered = is_hover(SURF_NOTIF, CTRL_NOTIF_CLEAR);
        let pressed = is_pressed(SURF_NOTIF, CTRL_NOTIF_CLEAR);
        let fill = button_fill(hovered, pressed, false);
        canvas.fill_rounded_rect(clear.x, clear.y, clear.w, clear.h, th().radius_sm, fill);
        if !hovered && !pressed {
            stroke_subtle_rounded(canvas, clear, th().radius_sm);
        }
        draw_text_at(canvas, clear.x + p(8), clear.y + p(4), b"Clear all", th().font_scale_body, th().color_button_text);
        if s.notif_focus == CTRL_NOTIF_CLEAR {
            draw_focus_ring(canvas, clear, th().radius_sm);
        }
        let mut v = 0usize;
        while v < 4 {
            let idx = s.notif_scroll as usize + v;
            if idx >= count {
                break;
            }
            let rect = notif_row_rect(v);
            let ctrl = CTRL_NOTIF_ROW_BASE + idx as i32;
            let hovered = is_hover(SURF_NOTIF, ctrl);
            let pressed = is_pressed(SURF_NOTIF, ctrl);
            let fill = button_fill(hovered, pressed, false);
            canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, th().radius_sm, fill);
            if !hovered && !pressed {
                stroke_subtle_rounded(canvas, rect, th().radius_sm);
            }
            let n = s.notifs[idx];
            draw_text_clipped(canvas, rect.x + p(8), rect.y + p(4), &n.title[..n.title_len as usize], th().color_text, rect);
            draw_text_clipped(canvas, rect.x + p(8), rect.y + p(20), &n.body[..n.body_len as usize], th().color_text_muted, rect);
            if s.notif_focus == ctrl {
                draw_focus_ring(canvas, rect, th().radius_sm);
            }
            v += 1;
        }
    } else {
        draw_text_at(canvas, p(24), p(296), b"No notifications", th().font_scale_body, th().color_text_muted);
    }
}

fn redraw_surface(surface_id: u8) {
    match surface_id {
        SURF_TASKBAR => with_canvas(SURF_TASKBAR, draw_taskbar),
        SURF_START => with_canvas(SURF_START, draw_start),
        SURF_QS => with_canvas(SURF_QS, draw_qs),
        SURF_NOTIF => with_canvas(SURF_NOTIF, draw_notif),
        SURF_TOOLTIP => with_canvas(SURF_TOOLTIP, draw_tooltip),
        _ => {}
    }
}

fn surface_control_rect(surface_id: u8, ctrl: i32) -> Rect {
    match surface_id {
        SURF_TASKBAR => taskbar_control_rect(ctrl),
        SURF_START => start_control_rect(ctrl),
        SURF_QS => qs_control_rect(ctrl),
        SURF_NOTIF => notif_control_rect(ctrl),
        _ => Rect::EMPTY,
    }
}

fn redraw_and_update_control(surface_id: u8, ctrl: i32) {
    let rect = surface_control_rect(surface_id, ctrl);
    if rect.is_empty() {
        return;
    }
    redraw_surface(surface_id);
    let _ = send_update_rect(surface_id, rect);
}

// ---------------------------------------------------------------------------
// Hover and pointer input
// ---------------------------------------------------------------------------

fn taskbar_hit(lx: i64, ly: i64) -> i32 {
    if taskbar_start_rect().contains(lx, ly) {
        return CTRL_TASKBAR_START;
    }
    if taskbar_search_rect().contains(lx, ly) {
        return CTRL_TASKBAR_SEARCH;
    }
    if pinned_button_rect(0).contains(lx, ly) {
        return CTRL_TASKBAR_PINNED0;
    }
    if pinned_button_rect(1).contains(lx, ly) {
        return CTRL_TASKBAR_PINNED1;
    }
    if pinned_button_rect(2).contains(lx, ly) {
        return CTRL_TASKBAR_PINNED2;
    }
    let run_n = unpinned_run_count();
    let mut i = 0usize;
    while i < run_n {
        if taskbar_run_rect(i).contains(lx, ly) {
            return CTRL_TASKBAR_RUN_BASE + i as i32;
        }
        i += 1;
    }
    if taskbar_qs_rect().contains(lx, ly) {
        return CTRL_TASKBAR_QS;
    }
    if taskbar_notif_rect().contains(lx, ly) {
        return CTRL_TASKBAR_NOTIF;
    }
    if taskbar_clock_rect().contains(lx, ly) {
        return CTRL_TASKBAR_CLOCK;
    }
    -1
}

fn start_hit(lx: i64, ly: i64) -> i32 {
    let s = st();
    if s.power_menu {
        if start_power_item_rect(0).contains(lx, ly) {
            return CTRL_START_SHUTDOWN;
        }
        if start_power_item_rect(1).contains(lx, ly) {
            return CTRL_START_RESTART;
        }
        if !start_power_rect().contains(lx, ly) {
            return -1;
        }
    }
    if s.query_len > 0 {
        if lx >= p(20) && lx < p(620) && ly >= p(68) && ly < p(68) + 5 * p(42) {
            let v = ((ly - p(68)) / p(42)) as usize;
            if (ly - p(68)) % p(42) < p(38) {
                let idx = s.start_scroll as usize + v;
                if idx < s.result_count as usize {
                    return CTRL_RESULT_BASE + idx as i32;
                }
            }
        }
        return -1;
    }
    let mut i = 0usize;
    while i < PIN_COUNT {
        if start_pinned_rect(i).contains(lx, ly) {
            return CTRL_PINNED_BASE + i as i32;
        }
        i += 1;
    }
    i = 0;
    while i < s.disk_recent_count as usize && i < 3 {
        if start_recent_rect(i).contains(lx, ly) {
            return CTRL_RECENT_BASE + i as i32;
        }
        i += 1;
    }
    if start_power_rect().contains(lx, ly) {
        return CTRL_START_POWER;
    }
    -1
}

fn qs_hit(lx: i64, ly: i64) -> i32 {
    if qs_tile_rect(3).contains(lx, ly) {
        CTRL_QS_DND
    } else if qs_settings_rect().contains(lx, ly) {
        CTRL_QS_SETTINGS
    } else {
        -1
    }
}

fn notif_hit(lx: i64, ly: i64) -> i32 {
    let s = st();
    let count = s.notif_count as usize;
    if count == 0 {
        return -1;
    }
    if notif_clear_rect().contains(lx, ly) {
        return CTRL_NOTIF_CLEAR;
    }
    if lx >= p(16) && lx < p(368) && ly >= p(292) && ly < p(292) + 4 * p(44) {
        let v = ((ly - p(292)) / p(44)) as usize;
        if (ly - p(292)) % p(44) < p(40) {
            let idx = s.notif_scroll as usize + v;
            if idx < count {
                return CTRL_NOTIF_ROW_BASE + idx as i32;
            }
        }
    }
    -1
}

fn hit_control(surface_id: u8, lx: i64, ly: i64) -> i32 {
    match surface_id {
        SURF_TASKBAR => taskbar_hit(lx, ly),
        SURF_START => {
            if st().open == OPEN_START {
                if start_search_rect().contains(lx, ly) {
                    CTRL_SEARCH_FIELD
                } else {
                    start_hit(lx, ly)
                }
            } else {
                -1
            }
        }
        SURF_QS => {
            if st().open == OPEN_QS {
                qs_hit(lx, ly)
            } else {
                -1
            }
        }
        SURF_NOTIF => {
            if st().open == OPEN_NOTIF {
                notif_hit(lx, ly)
            } else {
                -1
            }
        }
        _ => -1,
    }
}

fn change_hover(surface_id: u8, ctrl: i32) {
    let (old_id, old_surf) = {
        let s = st();
        (s.hover_id, s.hover_surf)
    };
    if old_id == ctrl && (ctrl < 0 || old_surf == surface_id) {
        if ctrl >= 0 {
            st().hover_surf = surface_id;
        }
        return;
    }
    {
        let s = st();
        s.hover_id = ctrl;
        s.hover_surf = if ctrl >= 0 { surface_id } else { 0 };
    }
    mark_hover_motion();
    let old_valid = old_id >= 0;
    let new_valid = ctrl >= 0;
    if old_valid && new_valid && old_surf == surface_id {
        let old_rect = surface_control_rect(old_surf, old_id);
        let new_rect = surface_control_rect(surface_id, ctrl);
        redraw_surface(surface_id);
        let _ = send_update_rect(old_surf, old_rect);
        if new_rect.x != old_rect.x || new_rect.y != old_rect.y {
            let _ = send_update_rect(surface_id, new_rect);
        }
    } else {
        if old_valid {
            let old_rect = surface_control_rect(old_surf, old_id);
            redraw_surface(old_surf);
            let _ = send_update_rect(old_surf, old_rect);
        }
        if new_valid {
            let new_rect = surface_control_rect(surface_id, ctrl);
            redraw_surface(surface_id);
            let _ = send_update_rect(surface_id, new_rect);
        }
    }
}

fn on_pointer_move(surface_id: u8, lx: i64, ly: i64) {
    if surface_id == SURF_TOOLTIP {
        hide_tooltip(b"leave");
        return;
    }
    let ctrl = hit_control(surface_id, lx, ly);
    change_hover(surface_id, ctrl);
    if surface_id == SURF_TASKBAR && ctrl == CTRL_TASKBAR_QS {
        show_tooltip();
    } else {
        hide_tooltip(b"leave");
    }
}

fn on_pointer_down(surface_id: u8, lx: i64, ly: i64) {
    let ctrl = hit_control(surface_id, lx, ly);
    if ctrl < 0 {
        return;
    }
    if surface_id == SURF_START && ctrl == CTRL_SEARCH_FIELD {
        set_start_focus(FOCUS_SEARCH);
        return;
    }
    if surface_id == SURF_QS && ctrl != CTRL_QS_DND && ctrl != CTRL_QS_SETTINGS {
        return;
    }
    if surface_id == SURF_NOTIF && ctrl < 0 {
        return;
    }
    {
        let s = st();
        if s.hover_surf != surface_id || s.hover_id != ctrl {
            s.hover_surf = surface_id;
            s.hover_id = ctrl;
        }
        s.pressed_id = ctrl;
        s.pressed_surf = surface_id;
    }
    mark_hover_motion();
    redraw_and_update_control(surface_id, ctrl);
}

fn on_pointer_up(surface_id: u8, lx: i64, ly: i64) {
    let (pressed_id, pressed_surf) = {
        let s = st();
        (s.pressed_id, s.pressed_surf)
    };
    if pressed_id < 0 {
        return;
    }
    {
        let s = st();
        s.pressed_id = -1;
        s.pressed_surf = 0;
    }
    mark_hover_motion();
    let released = hit_control(surface_id, lx, ly);
    redraw_surface(pressed_surf);
    let _ = send_update_rect(pressed_surf, surface_control_rect(pressed_surf, pressed_id));
    if released == pressed_id && pressed_surf == surface_id {
        activate_control(pressed_surf, pressed_id);
    }
}

fn on_pointer_wheel(surface_id: u8, _lx: i64, _ly: i64, value: i32) {
    let s = st();
    if surface_id == SURF_NOTIF && s.open == OPEN_NOTIF {
        let count = s.notif_count as usize;
        if count > 4 {
            let max_scroll = count - 4;
            let mut scroll = s.notif_scroll as usize;
            if value > 0 {
                if scroll > 0 {
                    scroll -= 1;
                }
            } else if value < 0 && scroll < max_scroll {
                scroll += 1;
            }
            if scroll != s.notif_scroll as usize {
                s.notif_scroll = scroll as u8;
                redraw_surface(SURF_NOTIF);
                let _ = send_update_rect(SURF_NOTIF, Rect::new(p(16), p(292), p(352), p(172)));
            }
        }
    } else if surface_id == SURF_START && s.open == OPEN_START && s.query_len > 0 {
        let count = s.result_count as usize;
        if count > 5 {
            let max_scroll = count - 5;
            let mut scroll = s.start_scroll as usize;
            if value > 0 {
                if scroll > 0 {
                    scroll -= 1;
                }
            } else if value < 0 && scroll < max_scroll {
                scroll += 1;
            }
            if scroll != s.start_scroll as usize {
                s.start_scroll = scroll as u8;
                redraw_surface(SURF_START);
                let _ = send_update_rect(SURF_START, Rect::new(p(20), p(64), p(520), p(216)));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Focus and activation helpers
// ---------------------------------------------------------------------------

fn refresh_notif_list() {
    redraw_surface(SURF_NOTIF);
    let _ = send_update_rect(SURF_NOTIF, Rect::new(p(16), p(260), p(352), p(204)));
}

fn ensure_notif_focus_visible() {
    let s = st();
    let count = s.notif_count as usize;
    if count == 0 {
        return;
    }
    let focus = s.notif_focus;
    let scroll = |idx: usize, cur: usize| -> usize {
        if idx < cur {
            idx
        } else if idx >= cur + 4 {
            idx - 3
        } else {
            cur
        }
    };
    if focus >= CTRL_NOTIF_ROW_BASE && focus < CTRL_NOTIF_ROW_BASE + 8 {
        let idx = (focus - CTRL_NOTIF_ROW_BASE) as usize;
        if idx < count {
            let new_scroll = scroll(idx, s.notif_scroll as usize);
            s.notif_scroll = new_scroll as u8;
        }
    }
    let max_scroll = count.saturating_sub(4);
    if s.notif_scroll as usize > max_scroll {
        s.notif_scroll = max_scroll as u8;
    }
}

fn set_notif_focus(new_focus: i32) {
    let (old_focus, old_scroll) = {
        let s = st();
        (s.notif_focus, s.notif_scroll)
    };
    if old_focus == new_focus {
        return;
    }
    let old_rect = notif_control_rect(old_focus);
    {
        let s = st();
        s.notif_focus = new_focus;
    }
    ensure_notif_focus_visible();
    let new_rect = notif_control_rect(new_focus);
    let new_scroll = st().notif_scroll;
    redraw_surface(SURF_NOTIF);
    if new_scroll != old_scroll {
        let _ = send_update_rect(SURF_NOTIF, Rect::new(p(16), p(292), p(352), p(172)));
        if old_focus == CTRL_NOTIF_CLEAR || new_focus == CTRL_NOTIF_CLEAR {
            let _ = send_update_rect(SURF_NOTIF, notif_clear_rect());
        }
    } else {
        let _ = send_update_rect(SURF_NOTIF, old_rect);
        if new_rect.x != old_rect.x || new_rect.y != old_rect.y {
            let _ = send_update_rect(SURF_NOTIF, new_rect);
        } else if old_focus < 0 {
            let _ = send_update_rect(SURF_NOTIF, new_rect);
        }
    }
}

fn set_start_focus(new_focus: i32) {
    let old_focus = st().start_focus;
    if old_focus == new_focus {
        return;
    }
    let old_rect = start_control_rect(old_focus);
    let old_scroll = st().start_scroll;
    st().start_focus = new_focus;
    start_focus_visible_rows();
    let new_scroll = st().start_scroll;
    let new_rect = start_control_rect(new_focus);
    redraw_surface(SURF_START);
    if new_scroll != old_scroll {
        let _ = send_update_rect(SURF_START, Rect::new(p(20), p(64), p(520), p(216)));
    } else {
        let _ = send_update_rect(SURF_START, old_rect);
        if new_rect.x != old_rect.x || new_rect.y != old_rect.y {
            let _ = send_update_rect(SURF_START, new_rect);
        }
    }
}

fn add_recent(pin_index: usize) {
    let s = st();
    let mut existing = None;
    let mut i = 0usize;
    while i < s.recent_count as usize {
        if s.recent[i] as usize == pin_index {
            existing = Some(i);
            break;
        }
        i += 1;
    }
    let count = s.recent_count as usize;
    if let Some(pos) = existing {
        let mut j = pos;
        while j > 0 {
            s.recent[j] = s.recent[j - 1];
            j -= 1;
        }
        s.recent[0] = pin_index as u8;
    } else {
        let new_count = (count + 1).min(3);
        let mut j = new_count;
        while j > 1 {
            s.recent[j - 1] = s.recent[j - 2];
            j -= 1;
        }
        s.recent[0] = pin_index as u8;
        s.recent_count = new_count as u8;
    }
}

fn add_notif(title: &[u8], body: &[u8]) {
    let s = st();
    let count = s.notif_count as usize;
    let title_len = title.len().min(32);
    let body_len = body.len().min(80);
    let mut i = if count >= 8 { 7usize } else { count };
    while i > 0 {
        s.notifs[i] = s.notifs[i - 1];
        i -= 1;
    }
    let mut n = Notif::EMPTY;
    let mut j = 0usize;
    while j < title_len {
        n.title[j] = title[j];
        j += 1;
    }
    j = 0;
    while j < body_len {
        n.body[j] = body[j];
        j += 1;
    }
    n.title_len = title_len as u8;
    n.body_len = body_len as u8;
    s.notifs[0] = n;
    let new_count = (count + 1).min(8);
    s.notif_count = new_count as u8;
    log_notification_add(new_count as u8);
    if s.open == OPEN_NOTIF {
        s.notif_scroll = 0;
        ensure_notif_focus_visible();
        refresh_notif_list();
    }
}

fn add_shell_child(pid: u64) {
    let s = st();
    if s.child_count < 8 {
        s.children[s.child_count as usize] = pid;
        s.child_count += 1;
    }
}

#[inline(never)]
fn handle_reap(pid: u64) {
    let s = st();
    let mut index = None;
    let mut i = 0usize;
    while i < s.child_count as usize {
        if s.children[i] == pid {
            index = Some(i);
            break;
        }
        i += 1;
    }
    let Some(idx) = index else {
        return;
    };
    let mut status = 0u64;
    let result = sys::wait_nohang(pid, &mut status as *mut u64 as u64);
    if result == 0 || result == -3 {
        let count = st().child_count as usize;
        let mut j = idx;
        while j + 1 < count {
            st().children[j] = st().children[j + 1];
            j += 1;
        }
        st().child_count -= 1;
    }
}

fn launch_pinned(pin_index: usize, from_start: bool) {
    if pin_index >= PIN_COUNT {
        return;
    }
    let app = PINNED[pin_index];
    let argv: [u64; 0] = [];
    let result = sys::spawn(app.path, &argv);
    if result >= 0 {
        add_shell_child(result as u64);
        log_app_launch(app.label, result);
        if from_start {
            add_recent(pin_index);
        }
    } else {
        log_app_launch(app.label, result);
        if result == -5 {
            add_notif(app.label, b"Not installed yet");
        } else {
            // Bounded body: "Could not start (code -N)".
            let mut body = [0u8; 80];
            let prefix = b"Could not start (code ";
            let mut len = 0usize;
            let mut i = 0usize;
            while i < prefix.len() && len < 80 {
                body[len] = prefix[i];
                len += 1;
                i += 1;
            }
            let mut digits = [0u8; 20];
            let mut n = (-result) as u64;
            let mut dc = 0usize;
            if n == 0 {
                digits[0] = b'0';
                dc = 1;
            } else {
                while n != 0 && dc < 20 {
                    digits[dc] = b'0' + (n % 10) as u8;
                    n /= 10;
                    dc += 1;
                }
            }
            if len < 78 {
                body[len] = b'-';
                len += 1;
            }
            while dc != 0 && len < 78 {
                dc -= 1;
                body[len] = digits[dc];
                len += 1;
            }
            if len < 80 {
                body[len] = b')';
                len += 1;
            }
            add_notif(app.label, &body[..len]);
        }
    }
}

fn dismiss_notification(index: usize) {
    let s = st();
    let count = s.notif_count as usize;
    if index >= count {
        return;
    }
    let mut i = index;
    while i + 1 < count {
        s.notifs[i] = s.notifs[i + 1];
        i += 1;
    }
    s.notif_count -= 1;
    let new_count = s.notif_count as usize;
    if new_count == 0 {
        s.notif_focus = -1;
        s.notif_scroll = 0;
    } else {
        let mut new_idx = index;
        if new_idx >= new_count {
            new_idx = new_count - 1;
        }
        s.notif_focus = CTRL_NOTIF_ROW_BASE + new_idx as i32;
        let max_scroll = new_count.saturating_sub(4);
        if s.notif_scroll as usize > max_scroll {
            s.notif_scroll = max_scroll as u8;
        }
        ensure_notif_focus_visible();
    }
    let new_count_u8 = s.notif_count;
    refresh_notif_list();
    log_notification_dismiss(new_count_u8);
}

fn clear_notifications() {
    let s = st();
    s.notif_count = 0;
    s.notif_focus = -1;
    s.notif_scroll = 0;
    refresh_notif_list();
    log_notifications_clear();
}

fn toggle_dnd() {
    let now_on = {
        let s = st();
        s.dnd_on = !s.dnd_on;
        s.dnd_on
    };
    redraw_surface(SURF_QS);
    let _ = send_update_rect(SURF_QS, qs_tile_rect(3));
    log_quick_toggle(now_on);
}

fn minimize_group_windows(owner: u64) {
    let s = st();
    let mut ids = [0u64; 16];
    let mut count = 0usize;
    let mut i = 0usize;
    while i < s.meta_count as usize && count < 16 {
        if s.meta[i].owner == owner && s.meta[i].id != 0 {
            ids[count] = s.meta[i].id;
            count += 1;
        }
        i += 1;
    }
    let mut j = 0usize;
    while j < count {
        let _ = send_and_ack(sys::MSG_WINDOW_MINIMIZE, 0, owner, ids[j], 0, 0, 0);
        j += 1;
    }
}

fn most_recent_window(owner: u64) -> Option<u64> {
    let s = st();
    let mut found = None;
    let mut i = 0usize;
    while i < s.meta_count as usize {
        if s.meta[i].owner == owner && s.meta[i].id != 0 {
            found = Some(s.meta[i].id);
        }
        i += 1;
    }
    found
}

fn activate_group(owner: u64) {
    if let Some(id) = most_recent_window(owner) {
        let _ = send_and_ack(sys::MSG_WINDOW_ACTIVATE, 0, owner, id, 0, 0, 0);
    }
}

fn group_is_focused(owner: u64) -> bool {
    let s = st();
    let mut i = 0usize;
    while i < s.group_count as usize {
        if s.groups[i].owner == owner && s.groups[i].focused {
            return true;
        }
        i += 1;
    }
    false
}

fn toggle_group(owner: u64) {
    if group_is_focused(owner) {
        minimize_group_windows(owner);
    } else {
        activate_group(owner);
    }
}

// ---------------------------------------------------------------------------
// State transitions and logs
// ---------------------------------------------------------------------------

#[inline(never)]
fn close_current(reason: &[u8]) {
    hide_tooltip(b"panel");
    let open = st().open;
    if open == OPEN_CLOSED {
        return;
    }
    {
        let s = st();
        s.hover_id = -1;
        s.hover_surf = 0;
        s.pressed_id = -1;
        s.pressed_surf = 0;
    }
    if open == OPEN_START {
        let _ = send_show(SURF_START, false);
        st().open = OPEN_CLOSED;
        // Taskbar open-state bar on Start button.
        redraw_surface(SURF_TASKBAR);
        let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_START));
        log_start_close(reason);
    } else if open == OPEN_QS {
        let _ = send_show(SURF_QS, false);
        st().open = OPEN_CLOSED;
        redraw_surface(SURF_TASKBAR);
        let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_QS));
        log_panel_close(b"quick-settings", reason);
    } else if open == OPEN_NOTIF {
        let _ = send_show(SURF_NOTIF, false);
        st().open = OPEN_CLOSED;
        redraw_surface(SURF_TASKBAR);
        let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_NOTIF));
        let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_CLOCK));
        log_panel_close(b"notifications", reason);
    }
}

fn open_start(trigger: &[u8]) {
    hide_tooltip(b"panel");
    let open = st().open;
    if open == OPEN_QS {
        close_current(b"switch");
    } else if open == OPEN_NOTIF {
        close_current(b"switch");
    }
    let s = st();
    s.open = OPEN_START;
    s.query = [0; 32];
    s.query_len = 0;
    s.start_focus = FOCUS_SEARCH;
    s.start_scroll = 0;
    s.hover_id = -1;
    s.hover_surf = 0;
    s.pressed_id = -1;
    s.pressed_surf = 0;
    s.power_menu = false;
    scan_disk_recent();
    compute_results();
    mark_hover_motion();
    redraw_surface(SURF_START);
    let _ = send_show(SURF_START, true);
    let surf = start_surface();
    let _ = send_update_rect(SURF_START, Rect::new(0, 0, surf.w, surf.h));
    redraw_surface(SURF_TASKBAR);
    let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_START));
    log_start_open(trigger);
    log_start_recent();
}

fn open_panel(which: u8, trigger: &[u8]) {
    hide_tooltip(b"panel");
    let open = st().open;
    if open == OPEN_START || (open != OPEN_CLOSED && open != which) {
        close_current(b"switch");
    }
    let s = st();
    s.open = which;
    s.hover_id = -1;
    s.hover_surf = 0;
    s.pressed_id = -1;
    s.pressed_surf = 0;
    if which == OPEN_QS {
        s.qs_focus = CTRL_QS_DND;
        mark_hover_motion();
        redraw_surface(SURF_QS);
        let _ = send_show(SURF_QS, true);
        let surf = qs_surface();
        let _ = send_update_rect(SURF_QS, Rect::new(0, 0, surf.w, surf.h));
        redraw_surface(SURF_TASKBAR);
        let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_QS));
        log_panel_open(b"quick-settings", trigger);
        log_network_tile();
    } else {
        s.notif_scroll = 0;
        s.notif_focus = if s.notif_count > 0 { CTRL_NOTIF_ROW_BASE } else { -1 };
        redraw_surface(SURF_NOTIF);
        let _ = send_show(SURF_NOTIF, true);
        let surf = notif_surface();
        let _ = send_update_rect(SURF_NOTIF, Rect::new(0, 0, surf.w, surf.h));
        redraw_surface(SURF_TASKBAR);
        let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_NOTIF));
        let _ = send_update_rect(SURF_TASKBAR, taskbar_control_rect(CTRL_TASKBAR_CLOCK));
        log_panel_open(b"notifications", trigger);
    }
}

fn activate_start_control(ctrl: i32) {
    let s = st();
    if ctrl == CTRL_SEARCH_FIELD || ctrl == FOCUS_SEARCH {
        set_start_focus(FOCUS_SEARCH);
        return;
    }
    if ctrl == CTRL_START_POWER {
        s.power_menu = !s.power_menu;
        redraw_surface(SURF_START);
        let surf = start_surface();
        let _ = send_update_rect(SURF_START, Rect::new(0, p(300), surf.w, surf.h - p(300)));
        return;
    }
    if ctrl == CTRL_START_SHUTDOWN || ctrl == CTRL_START_RESTART {
        log_begin();
        put(b"power action=");
        put(if ctrl == CTRL_START_SHUTDOWN { b"shutdown" } else { b"restart" });
        put(b" via=syscall-35\r\n");
        let mode = if ctrl == CTRL_START_SHUTDOWN { 1 } else { 2 };
        let _ = sys::shutdown(mode);
        return;
    }
    if ctrl >= CTRL_RECENT_BASE && ctrl < CTRL_RECENT_BASE + 3 {
        let idx = (ctrl - CTRL_RECENT_BASE) as usize;
        if idx >= s.disk_recent_count as usize {
            return;
        }
        if st().open != OPEN_START {
            return;
        }
        close_current(b"launch");
        launch_pinned(0, false);
        return;
    }
    let pin_index = if ctrl >= CTRL_PINNED_BASE && ctrl < CTRL_PINNED_BASE + PIN_COUNT as i32 {
        Some((ctrl - CTRL_PINNED_BASE) as usize)
    } else if ctrl >= CTRL_RESULT_BASE && ctrl < CTRL_RESULT_BASE + 9 {
        let idx = (ctrl - CTRL_RESULT_BASE) as usize;
        if idx < s.result_count as usize {
            Some(s.results[idx] as usize)
        } else {
            None
        }
    } else {
        None
    };
    let Some(pin) = pin_index else {
        return;
    };
    if st().open != OPEN_START {
        return;
    }
    close_current(b"launch");
    launch_pinned(pin, true);
}

fn scan_disk_recent() {
    let s = st();
    s.disk_recent = [DiskRecent::EMPTY; 3];
    s.disk_recent_count = 0;
    let dirs: [&[u8]; 2] = [b"/disk", b"/disk/docs"];
    let mut d = 0usize;
    while d < 2 && (s.disk_recent_count as usize) < 3 {
        let fd = sys::open_flags(dirs[d], sys::O_READ | sys::O_DIRECTORY);
        if fd >= 0 {
            let mut idx = 0u64;
            while idx < 32 && (s.disk_recent_count as usize) < 3 {
                let mut buf = [0u8; 64];
                let n = sys::readdir_fd(fd as u64, idx, &mut buf);
                idx += 1;
                if n <= 0 {
                    break;
                }
                let name = &buf[..n as usize];
                if name == b"." || name == b".." || name[0] == b'$' {
                    continue;
                }
                let mut path = [0u8; 96];
                let dn = dirs[d].len();
                if dn + 1 + name.len() >= 96 {
                    continue;
                }
                path[..dn].copy_from_slice(dirs[d]);
                path[dn] = b'/';
                path[dn + 1..dn + 1 + name.len()].copy_from_slice(name);
                let mut stat = sys::VfsStat::ZERO;
                if sys::stat(&path[..dn + 1 + name.len()], &mut stat) != 0 || stat.kind == 2 {
                    continue;
                }
                let count = s.disk_recent_count as usize;
                let mut item = DiskRecent::EMPTY;
                let copy = name.len().min(32);
                item.name[..copy].copy_from_slice(&name[..copy]);
                item.name_len = copy as u8;
                item.modified = stat.modified_dos as u32;
                s.disk_recent[count] = item;
                s.disk_recent_count = (count + 1) as u8;
            }
            let _ = sys::close(fd as u64);
        }
        d += 1;
    }
}

fn activate_control(surface_id: u8, ctrl: i32) {
    if surface_id == SURF_TASKBAR {
        if ctrl == CTRL_TASKBAR_START {
            if st().open == OPEN_START {
                close_current(b"button");
            } else {
                open_start(b"button");
            }
        } else if ctrl == CTRL_TASKBAR_SEARCH {
            if st().open == OPEN_START {
                close_current(b"button");
            } else {
                open_start(b"search");
            }
        } else if ctrl == CTRL_TASKBAR_PINNED0 || ctrl == CTRL_TASKBAR_PINNED1 || ctrl == CTRL_TASKBAR_PINNED2 {
            let pin = (ctrl - CTRL_TASKBAR_PINNED0) as usize;
            let open = st().open;
            if let Some(gi) = pinned_running_group(pin) {
                let owner = st().groups[gi].owner;
                if open == OPEN_START {
                    close_current(b"launch");
                } else if open != OPEN_CLOSED {
                    let name: &[u8] = if open == OPEN_QS { b"quick-settings" } else { b"notifications" };
                    let _ = name;
                    close_current(b"taskbar");
                }
                toggle_group(owner);
            } else {
                if open == OPEN_START {
                    close_current(b"launch");
                } else if open != OPEN_CLOSED {
                    close_current(b"taskbar");
                }
                launch_pinned(taskbar_pinned_app(pin), false);
            }
        } else if ctrl >= CTRL_TASKBAR_RUN_BASE && ctrl < CTRL_TASKBAR_RUN_BASE + 4 {
            let pos = (ctrl - CTRL_TASKBAR_RUN_BASE) as usize;
            if let Some(owner) = unpinned_run_owner(pos) {
                let open = st().open;
                if open == OPEN_START {
                    close_current(b"launch");
                } else if open != OPEN_CLOSED {
                    close_current(b"taskbar");
                }
                toggle_group(owner);
            }
        } else if ctrl == CTRL_TASKBAR_QS {
            hide_tooltip(b"button");
            if st().open == OPEN_QS {
                close_current(b"button");
            } else {
                open_panel(OPEN_QS, b"tray");
            }
        } else if ctrl == CTRL_TASKBAR_NOTIF {
            if st().open == OPEN_NOTIF {
                close_current(b"button");
            } else {
                open_panel(OPEN_NOTIF, b"tray");
            }
        } else if ctrl == CTRL_TASKBAR_CLOCK {
            if st().open == OPEN_NOTIF {
                close_current(b"button");
            } else {
                open_panel(OPEN_NOTIF, b"clock");
            }
        }
    } else if surface_id == SURF_START {
        activate_start_control(ctrl);
    } else if surface_id == SURF_QS {
        if ctrl == CTRL_QS_DND {
            toggle_dnd();
        } else if ctrl == CTRL_QS_SETTINGS {
            close_current(b"link");
            launch_pinned(5, false);
        }
    } else if surface_id == SURF_NOTIF {
        if ctrl == CTRL_NOTIF_CLEAR {
            clear_notifications();
        } else if ctrl >= CTRL_NOTIF_ROW_BASE && ctrl < CTRL_NOTIF_ROW_BASE + 8 {
            let idx = (ctrl - CTRL_NOTIF_ROW_BASE) as usize;
            dismiss_notification(idx);
        }
    }
}

#[inline(never)]
fn handle_shell_command(command: u64) {
    let open = st().open;
    if command == 1 {
        // Win tap toggles Start.
        if open == OPEN_START {
            close_current(b"shortcut");
        } else {
            open_start(b"win");
        }
    } else if command == 2 {
        if open == OPEN_QS {
            close_current(b"shortcut");
        } else {
            open_panel(OPEN_QS, b"key");
        }
    } else if command == 3 {
        if open == OPEN_NOTIF {
            close_current(b"shortcut");
        } else {
            open_panel(OPEN_NOTIF, b"key");
        }
    } else if command == 4 {
        if open != OPEN_CLOSED {
            close_current(b"shortcut");
        }
    } else if command == 5 {
        if open != OPEN_CLOSED {
            close_current(b"shortcut");
        }
        if let Some(gi) = pinned_running_group(0) {
            let owner = st().groups[gi].owner;
            activate_group(owner);
            log_win_e(b"focus", owner);
        } else {
            launch_pinned(0, false);
            log_win_e(b"launch", 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Keyboard handling
// ---------------------------------------------------------------------------

fn key_char(code: u32, mods: u32) -> Option<u8> {
    let shift = mods & sys::MOD_SHIFT != 0;
    let letter = |lower: u8| -> Option<u8> {
        if shift {
            Some(lower - 32)
        } else {
            Some(lower)
        }
    };
    match code {
        0x02 => Some(if shift { b'!' } else { b'1' }),
        0x03 => Some(if shift { b'@' } else { b'2' }),
        0x04 => Some(if shift { b'#' } else { b'3' }),
        0x05 => Some(if shift { b'$' } else { b'4' }),
        0x06 => Some(if shift { b'%' } else { b'5' }),
        0x07 => Some(if shift { b'^' } else { b'6' }),
        0x08 => Some(if shift { b'&' } else { b'7' }),
        0x09 => Some(if shift { b'*' } else { b'8' }),
        0x0A => Some(if shift { b'(' } else { b'9' }),
        0x0B => Some(if shift { b')' } else { b'0' }),
        0x0C => Some(if shift { b'_' } else { b'-' }),
        0x0D => Some(if shift { b'+' } else { b'=' }),
        0x10 => letter(b'q'),
        0x11 => letter(b'w'),
        0x12 => letter(b'e'),
        0x13 => letter(b'r'),
        0x14 => letter(b't'),
        0x15 => letter(b'y'),
        0x16 => letter(b'u'),
        0x17 => letter(b'i'),
        0x18 => letter(b'o'),
        0x19 => letter(b'p'),
        0x1A => Some(if shift { b'{' } else { b'[' }),
        0x1B => Some(if shift { b'}' } else { b']' }),
        0x1E => letter(b'a'),
        0x1F => letter(b's'),
        0x20 => letter(b'd'),
        0x21 => letter(b'f'),
        0x22 => letter(b'g'),
        0x23 => letter(b'h'),
        0x24 => letter(b'j'),
        0x25 => letter(b'k'),
        0x26 => letter(b'l'),
        0x27 => Some(if shift { b':' } else { b';' }),
        0x28 => Some(if shift { b'"' } else { b'\'' }),
        0x29 => Some(if shift { b'~' } else { b'`' }),
        0x2B => Some(if shift { b'|' } else { b'\\' }),
        0x2C => letter(b'z'),
        0x2D => letter(b'x'),
        0x2E => letter(b'c'),
        0x2F => letter(b'v'),
        0x30 => letter(b'b'),
        0x31 => letter(b'n'),
        0x32 => letter(b'm'),
        0x33 => Some(if shift { b'<' } else { b',' }),
        0x34 => Some(if shift { b'>' } else { b'.' }),
        0x35 => Some(if shift { b'?' } else { b'/' }),
        0x39 => Some(b' '),
        _ => None,
    }
}

fn start_activate_focus() {
    let focus = st().start_focus;
    if focus == FOCUS_SEARCH {
        let s = st();
        if s.query_len > 0 && s.result_count > 0 {
            let app_idx = s.results[0] as usize;
            close_current(b"launch");
            launch_pinned(app_idx, true);
        }
    } else {
        activate_start_control(focus);
    }
}

fn start_move_tab(back: bool) {
    let focus = st().start_focus;
    let mut list = [0i32; 16];
    let count = start_focus_list(&mut list);
    let mut pos = 0usize;
    let mut i = 0usize;
    while i < count {
        if list[i] == focus {
            pos = i;
            break;
        }
        i += 1;
    }
    let next = if back {
        if pos == 0 { count - 1 } else { pos - 1 }
    } else if pos + 1 >= count {
        0
    } else {
        pos + 1
    };
    set_start_focus(list[next]);
}

fn start_move_arrow(code: u32) {
    let s = st();
    let focus = s.start_focus;
    if focus == FOCUS_SEARCH {
        if code == 0x150 {
            // Down.
            let mut list = [0i32; 16];
            let count = start_focus_list(&mut list);
            if count > 1 {
                set_start_focus(list[1]);
            }
        } else if code == 0x148 {
            // Up wraps to the last focusable control.
            let mut list = [0i32; 16];
            let count = start_focus_list(&mut list);
            if count > 1 {
                set_start_focus(list[count - 1]);
            }
        }
        return;
    }
    if focus >= CTRL_PINNED_BASE && focus < CTRL_PINNED_BASE + PIN_COUNT as i32 {
        let idx = (focus - CTRL_PINNED_BASE) as usize;
        let new_idx = if code == 0x14B {
            let col = idx % 6;
            let new_col = if col == 0 { 5 } else { col - 1 };
            new_col.min(PIN_COUNT - 1)
        } else if code == 0x14D {
            let col = idx % 6;
            let new_col = if col + 1 >= 6 { 0 } else { col + 1 };
            new_col.min(PIN_COUNT - 1)
        } else if code == 0x148 {
            idx.saturating_sub(6)
        } else if code == 0x150 {
            (idx + 6).min(PIN_COUNT - 1)
        } else {
            idx
        };
        set_start_focus(CTRL_PINNED_BASE + new_idx as i32);
        return;
    }
    let is_list_row = (focus >= CTRL_RECENT_BASE && focus < CTRL_RECENT_BASE + 3)
        || (focus >= CTRL_RESULT_BASE && focus < CTRL_RESULT_BASE + 9);
    if is_list_row && (code == 0x148 || code == 0x150) {
        let recent_base = CTRL_RECENT_BASE;
        let recent_n = s.recent_count as usize;
        let result_base = CTRL_RESULT_BASE;
        let result_n = s.result_count as usize;
        if s.query_len == 0 {
            let idx = (focus - recent_base) as usize;
            if code == 0x148 {
                if idx == 0 {
                    set_start_focus(FOCUS_SEARCH);
                } else {
                    set_start_focus(recent_base + (idx - 1) as i32);
                }
            } else if idx + 1 >= recent_n {
                set_start_focus(FOCUS_SEARCH);
            } else {
                set_start_focus(recent_base + (idx + 1) as i32);
            }
        } else {
            let idx = (focus - result_base) as usize;
            if code == 0x148 {
                if idx == 0 {
                    set_start_focus(FOCUS_SEARCH);
                } else {
                    set_start_focus(result_base + (idx - 1) as i32);
                }
            } else if idx + 1 >= result_n {
                set_start_focus(FOCUS_SEARCH);
            } else {
                set_start_focus(result_base + (idx + 1) as i32);
            }
        }
    }
}

fn start_key(code: u32, mods: u32) {
    let focus = st().start_focus;
    if code == 0x0F {
        start_move_tab(mods & sys::MOD_SHIFT != 0);
        return;
    }
    if code == 0x1C {
        start_activate_focus();
        return;
    }
    if code == 0x0E {
        if focus == FOCUS_SEARCH {
            let s = st();
            if s.query_len > 0 {
                s.query_len -= 1;
                s.start_scroll = 0;
                compute_results();
                s.start_focus = FOCUS_SEARCH;
                redraw_surface(SURF_START);
                let surf = start_surface();
                let _ = send_update_rect(SURF_START, Rect::new(0, 0, surf.w, surf.h));
            }
        }
        return;
    }
    if code == 0x148 || code == 0x150 || code == 0x14B || code == 0x14D {
        start_move_arrow(code);
        return;
    }
    if let Some(ch) = key_char(code, mods) {
        if focus == FOCUS_SEARCH {
            let s = st();
            if ch >= 0x20 && ch < 0x7F && (s.query_len as usize) < 32 {
                s.query[s.query_len as usize] = ch;
                s.query_len += 1;
                s.start_scroll = 0;
                compute_results();
                s.start_focus = FOCUS_SEARCH;
                redraw_surface(SURF_START);
                let surf = start_surface();
                let _ = send_update_rect(SURF_START, Rect::new(0, 0, surf.w, surf.h));
            }
        } else if ch == b' ' {
            start_activate_focus();
        }
    }
}

fn qs_key(code: u32, mods: u32) {
    let s = st();
    if code == 0x0F || code == 0x14B || code == 0x14D || code == 0x148 || code == 0x150 {
        let back = code == 0x148 || code == 0x14B || mods & sys::MOD_SHIFT != 0;
        let next = if s.qs_focus == CTRL_QS_DND {
            CTRL_QS_SETTINGS
        } else {
            CTRL_QS_DND
        };
        let _ = back;
        let old = s.qs_focus;
        s.qs_focus = next;
        redraw_surface(SURF_QS);
        let _ = send_update_rect(SURF_QS, qs_control_rect(old));
        let _ = send_update_rect(SURF_QS, qs_control_rect(next));
        return;
    }
    if code == 0x1C || code == 0x39 {
        if s.qs_focus == CTRL_QS_SETTINGS {
            close_current(b"link");
            launch_pinned(5, false);
        } else {
            toggle_dnd();
        }
    }
}

fn notif_focus_list(out: &mut [i32; 10]) -> usize {
    let s = st();
    let mut count = 0usize;
    let mut i = 0usize;
    while i < s.notif_count as usize && count < 9 {
        out[count] = CTRL_NOTIF_ROW_BASE + i as i32;
        count += 1;
        i += 1;
    }
    if s.notif_count > 0 {
        out[count] = CTRL_NOTIF_CLEAR;
        count += 1;
    }
    count
}

fn notif_move_focus(back: bool) {
    let s = st();
    let focus = s.notif_focus;
    let count = s.notif_count as usize;
    if count == 0 || focus < 0 {
        return;
    }
    if s.notif_focus == CTRL_NOTIF_CLEAR {
        let new_focus = if back {
            CTRL_NOTIF_ROW_BASE + (count - 1) as i32
        } else {
            CTRL_NOTIF_ROW_BASE
        };
        set_notif_focus(new_focus);
        return;
    }
    let idx = (focus - CTRL_NOTIF_ROW_BASE) as usize;
    if back {
        if idx == 0 {
            set_notif_focus(CTRL_NOTIF_CLEAR);
        } else {
            set_notif_focus(CTRL_NOTIF_ROW_BASE + (idx - 1) as i32);
        }
    } else if idx + 1 >= count {
        set_notif_focus(CTRL_NOTIF_CLEAR);
    } else {
        set_notif_focus(CTRL_NOTIF_ROW_BASE + (idx + 1) as i32);
    }
}

fn notif_key(code: u32, mods: u32) {
    let s = st();
    if s.notif_focus < 0 {
        return;
    }
    if code == 0x0F {
        let back = mods & sys::MOD_SHIFT != 0;
        if back {
            notif_move_focus(true);
        } else {
            notif_move_focus(false);
        }
        return;
    }
    if code == 0x148 {
        notif_move_focus(true);
        return;
    }
    if code == 0x150 {
        notif_move_focus(false);
        return;
    }
    if code == 0x1C || code == 0x39 {
        let focus = st().notif_focus;
        if focus == CTRL_NOTIF_CLEAR {
            clear_notifications();
        } else if focus >= CTRL_NOTIF_ROW_BASE && focus < CTRL_NOTIF_ROW_BASE + 8 {
            let idx = (focus - CTRL_NOTIF_ROW_BASE) as usize;
            dismiss_notification(idx);
        }
    }
}

fn handle_key(code: u32, mods: u32) {
    if code == 0x01 {
        hide_tooltip(b"escape");
        if st().open != OPEN_CLOSED {
            close_current(b"escape");
        }
        return;
    }
    let open = st().open;
    if open == OPEN_START {
        start_key(code, mods);
    } else if open == OPEN_QS {
        qs_key(code, mods);
    } else if open == OPEN_NOTIF {
        notif_key(code, mods);
    }
}

#[inline(never)]
fn handle_input(message: &sys::Message) {
    let kind = (message.arg0 & 0xffff_ffff) as u32;
    let mods = (message.arg0 >> 32) as u32;
    let code = (message.arg1 & 0xffff_ffff) as u32;
    let surf = message.arg3 as u8;
    let lx = (message.arg2 & 0xffff_ffff) as u32 as i32 as i64;
    let ly = (message.arg2 >> 32) as u32 as i32 as i64;
    match kind {
        sys::INPUT_MOUSE_MOVE => {
            if surf >= 1 && surf <= SURF_COUNT as u8 && surf != SURF_TOOLTIP {
                on_pointer_move(surf, lx, ly);
            } else if surf == SURF_TOOLTIP {
                hide_tooltip(b"leave");
            }
        }
        sys::INPUT_MOUSE_DOWN => {
            if code == 0 && surf >= 1 && surf <= 4 {
                on_pointer_down(surf, lx, ly);
            }
        }
        sys::INPUT_MOUSE_UP => {
            if code == 0 && surf >= 1 && surf <= 4 {
                on_pointer_up(surf, lx, ly);
            }
        }
        sys::INPUT_MOUSE_WHEEL => {
            let value = (message.arg1 >> 32) as u32 as i32;
            if surf >= 1 && surf <= 4 {
                on_pointer_wheel(surf, lx, ly, value);
            }
        }
        sys::INPUT_KEY_DOWN => {
            let open = st().open;
            let expect = match open {
                OPEN_START => SURF_START,
                OPEN_QS => SURF_QS,
                OPEN_NOTIF => SURF_NOTIF,
                _ => 0,
            };
            if expect != 0 && surf == expect {
                handle_key(code, mods);
            }
        }
        sys::INPUT_KEY_UP => {}
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Window metadata
// ---------------------------------------------------------------------------

#[inline(never)]
fn install_theme(index: u64, accent: usize) {
    let mut resolved = theme::resolved(index, accent);
    resolved = resolved.scaled(scale::percent());
    // SAFETY: single-threaded shell process.
    let reduced = unsafe { *core::ptr::addr_of!(REDUCED_MOTION) };
    *th_mut() = resolved.with_reduced_motion(reduced);
}

fn apply_meta_snapshot() {
    let s = st();
    let count = s.meta_count as usize;
    // Update launch order: preserve existing owners that remain, append new.
    let mut new_order = [0u64; 8];
    let mut new_count = 0usize;
    let mut i = 0usize;
    while i < s.order_count as usize && new_count < 8 {
        let owner = s.order[i];
        let mut present = false;
        let mut j = 0usize;
        while j < count {
            if s.meta[j].owner == owner {
                present = true;
                break;
            }
            j += 1;
        }
        if present {
            new_order[new_count] = owner;
            new_count += 1;
        }
        i += 1;
    }
    i = 0;
    while i < count && new_count < 8 {
        let owner = s.meta[i].owner;
        let mut exists = false;
        let mut j = 0usize;
        while j < new_count {
            if new_order[j] == owner {
                exists = true;
                break;
            }
            j += 1;
        }
        if !exists {
            new_order[new_count] = owner;
            new_count += 1;
        }
        i += 1;
    }
    s.order = new_order;
    s.order_count = new_count as u8;

    // Build groups in launch order.
    let mut groups = [Group::EMPTY; 8];
    let mut gcount = 0usize;
    i = 0;
    while i < new_count {
        let owner = new_order[i];
        let mut name = [0u8; 32];
        let mut name_len = 0usize;
        let mut focused = false;
        let mut j = 0usize;
        while j < count {
            let e = s.meta[j];
            if e.owner == owner {
                if e.title_len > 0 {
                    let len = (e.title_len as usize).min(32);
                    name = e.title;
                    name_len = len;
                }
                if e.flags & 1 != 0 {
                    focused = true;
                }
            }
            j += 1;
        }
        groups[gcount] = Group { owner, name_len: name_len as u8, name, focused };
        gcount += 1;
        i += 1;
    }
    s.groups = groups;
    s.group_count = gcount as u8;

    // Log taskbar-run changes against the previous snapshot.
    i = 0;
    while i < s.last_count as usize {
        let old = s.last[i];
        let mut still = false;
        let mut j = 0usize;
        while j < gcount {
            if groups[j].owner == old.owner {
                still = true;
                break;
            }
            j += 1;
        }
        if !still {
            log_taskbar_run(b"none", &old.name[..old.name_len as usize]);
        }
        i += 1;
    }
    i = 0;
    while i < gcount {
        let g = groups[i];
        let state: u8 = if g.focused { 2 } else { 1 };
        let mut old_state = 0u8;
        let mut old_len = 0usize;
        let mut old_name = [0u8; 32];
        let mut found = false;
        let mut j = 0usize;
        while j < s.last_count as usize {
            if s.last[j].owner == g.owner {
                found = true;
                old_state = s.last[j].state;
                old_len = s.last[j].name_len as usize;
                old_name = s.last[j].name;
                break;
            }
            j += 1;
        }
        let name_changed = found && old_len != g.name_len as usize;
        let cur_len = (g.name_len as usize).min(32);
        if !found
            || old_state != state
            || name_changed
            || (found && old_name[..old_len.min(32)] != g.name[..cur_len])
        {
            log_taskbar_run(if g.focused { b"focused" } else { b"running" }, &g.name[..g.name_len as usize]);
        }
        i += 1;
    }
    let mut last = [LastRun::EMPTY; 8];
    i = 0;
    while i < gcount && i < 8 {
        let g = groups[i];
        last[i] = LastRun {
            owner: g.owner,
            name_len: g.name_len,
            name: g.name,
            state: if g.focused { 2 } else { 1 },
        };
        i += 1;
    }
    s.last = last;
    s.last_count = gcount as u8;

    // Redraw the taskbar for the new running set.
    redraw_surface(SURF_TASKBAR);
    let surf = taskbar_surface();
    let _ = send_update_rect(SURF_TASKBAR, Rect::new(0, 0, surf.w, surf.h));
}

#[inline(never)]
fn handle_state_message(message: &sys::Message) {
    let arg0 = message.arg0;
    let count = ((arg0 >> 48) & 0xff) as u8;
    let s = st();
    if count == 0 {
        s.meta_count = 0;
        s.meta_received = 0;
        let _ = send_msg(sys::MSG_SHELL_STATE_ACK, 0, 0, 0, 0, 0, 0);
        apply_meta_snapshot();
        return;
    }
    let index = ((arg0 >> 40) & 0xff) as usize;
    if index < 8 {
        let owner = arg0 & 0xffff;
        let id = (arg0 >> 16) & 0xffff;
        let flags = ((arg0 >> 32) & 0xff) as u8;
        if index == 0 || count != s.meta_count {
            s.meta_count = count;
            s.meta_received = 0;
        }
        let mut title = [0u8; 32];
        let words = [message.arg1, message.arg2, message.arg3, message.arg4];
        let mut w = 0usize;
        while w < 4 {
            let bytes = words[w].to_le_bytes();
            let mut b = 0usize;
            while b < 8 {
                title[w * 8 + b] = bytes[b];
                b += 1;
            }
            w += 1;
        }
        let mut title_len = 32usize;
        let mut t = 0usize;
        while t < 32 {
            if title[t] == 0 {
                title_len = t;
                break;
            }
            t += 1;
        }
        s.meta[index] = MetaEntry {
            owner,
            id,
            flags,
            title_len: title_len as u8,
            title,
        };
        s.meta_received |= 1u8 << index;
        let _ = send_msg(sys::MSG_SHELL_STATE_ACK, 0, 0, 0, 0, 0, 0);
        let expected_mask: u8 = if count >= 8 { 0xff } else { (1u16 << count).wrapping_sub(1) as u8 };
        if s.meta_received & expected_mask == expected_mask {
            s.meta_received = 0;
            apply_meta_snapshot();
        }
    } else {
        let _ = send_msg(sys::MSG_SHELL_STATE_ACK, 0, 0, 0, 0, 0, 0);
    }
}

#[inline(never)]
fn handle_notify_message(message: &sys::Message) {
    let lengths = message.arg0;
    let title_len = (lengths & 0xff) as usize;
    let body_len = ((lengths >> 8) & 0xff) as usize;
    let mut title = [0u8; 32];
    let mut body = [0u8; 80];
    let title_words = [message.arg1, message.arg2];
    let body_words = [message.arg3, message.arg4];
    let mut w = 0usize;
    while w < 2 {
        let bytes = title_words[w].to_le_bytes();
        let mut b = 0usize;
        while b < 8 {
            let pos = w * 8 + b;
            if pos < 32 && pos < title_len {
                title[pos] = bytes[b];
            }
            b += 1;
        }
        w += 1;
    }
    w = 0;
    while w < 2 {
        let bytes = body_words[w].to_le_bytes();
        let mut b = 0usize;
        while b < 8 {
            let pos = w * 8 + b;
            if pos < 80 && pos < body_len {
                body[pos] = bytes[b];
            }
            b += 1;
        }
        w += 1;
    }
    let tl = title_len.min(32);
    let bl = body_len.min(80);
    // Reject empty or non-printable payloads defensively.
    if tl == 0 || bl == 0 {
        return;
    }
    let mut i = 0usize;
    while i < tl {
        if title[i] < 0x20 || title[i] >= 0x7f {
            title[i] = b'?';
        }
        i += 1;
    }
    i = 0;
    while i < bl {
        if body[i] < 0x20 || body[i] >= 0x7f {
            body[i] = b'?';
        }
        i += 1;
    }
    add_notif(&title[..tl], &body[..bl]);
}

#[inline(never)]
fn apply_theme(index: u64, accent: usize, _wallpaper_mode: u64, _wallpaper_colour: u32) {
    install_theme(index, accent);
    // SAFETY: single-threaded shell process.
    unsafe {
        *core::ptr::addr_of_mut!(SHELL_THEME_INDEX) = index;
    }
    let mut i = 0usize;
    while i < 4 {
        let id = (i + 1) as u8;
        redraw_surface(id);
        let surface = st().surfaces[i];
        if surface.w > 0 && surface.h > 0 {
            let _ = send_update_rect(id, Rect::new(0, 0, surface.w, surface.h));
        }
        i += 1;
    }
    log_begin();
    put(b"theme name=");
    put(th().name.as_bytes());
    put(b" accent=");
    put(theme::accent_token(accent).name.as_bytes());
    put(b"\r\n");
}

fn handle_message(message: &sys::Message) {
    match message.kind {
        sys::MSG_SHELL_SCREEN => {}
        sys::MSG_WINDOW_STATE => handle_state_message(message),
        sys::MSG_SHELL_DISMISS => {
            if message.arg0 == 5 {
                if st().open != OPEN_CLOSED {
                    close_current(b"outside");
                }
            } else if message.arg0 == 6 {
                if st().open != OPEN_CLOSED {
                    close_current(b"focus");
                }
            }
        }
        sys::MSG_SHELL_COMMAND => handle_shell_command(message.arg0),
        sys::MSG_FONT => {
            if let Some(info) = ui_font_loader::on_message(message) {
                log_shell_ui_font(info);
                redraw_all_surfaces();
                log_metrics();
            }
        }
        sys::MSG_ICONS => {
            if let Some(info) = icon_loader::on_message(message) {
                icon_loader::log(info, put);
                redraw_all_surfaces();
            }
        }
        sys::MSG_THEME => apply_theme(
            message.arg0,
            message.arg1 as usize,
            message.arg2,
            message.arg3 as u32,
        ),
        sys::MSG_SHELL_NOTIFY => handle_notify_message(message),
        sys::MSG_SHELL_REAP => handle_reap(message.arg0),
        sys::MSG_INPUT => handle_input(message),
        sys::MSG_PEER_GONE => {
            sys::exit(4);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Surface setup and main loop
// ---------------------------------------------------------------------------

fn create_surface(surface_id: u8, x: i64, y: i64, w: i64, h: i64, flags: u32) -> bool {
    if w <= 0 || h <= 0 || surface_id < 1 || surface_id > SURF_COUNT as u8 {
        return false;
    }
    let raw = (w as u64).saturating_mul(h as u64).saturating_mul(4);
    let size = raw.saturating_add(4095) & !4095u64;
    let handle = sys::shm_create(size);
    if handle < 0 {
        return false;
    }
    let handle = handle as u64;
    let ptr = sys::shm_map(handle);
    if ptr < 0 {
        let _ = sys::handle_close(handle);
        return false;
    }
    {
        let s = st();
        s.surfaces[(surface_id - 1) as usize] = Surface {
            id: surface_id as u64,
            x,
            y,
            w,
            h,
            ptr: ptr as u64,
            size,
            handle,
        };
    }
    if surface_id == SURF_TASKBAR {
        redraw_surface(SURF_TASKBAR);
    }
    let message = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: flags | sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: surface_id as u64,
        arg1: x as u64,
        arg2: y as u64,
        arg3: w as u64,
        arg4: h as u64,
        handle,
    };
    if sys::channel_send(0, &message) != 0 {
        return false;
    }
    wait_ack() == 0
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    *font_mut() = font::embedded_font();
    icons::reset_embedded();
    log_icons();
    {
        let s = st();
        *s = State::EMPTY;
    }
    let opened = sys::channel_open();
    if opened != 0 {
        sys::exit(1);
    }
    if send_msg(sys::MSG_SHELL_HELLO, 0, 0, 0, 0, 0, 0) != 0 {
        sys::exit(1);
    }
    let screen_w: i64;
    let screen_h: i64;
    loop {
        match recv_one() {
            Ok(message) => {
                if message.kind == sys::MSG_SHELL_SCREEN {
                    screen_w = message.arg0 as i64;
                    screen_h = message.arg1 as i64;
                    scale::set_percent(message.arg2 as i64);
                    // M4K: the compositor parsed /disk/etc/settings.cfg at
                    // startup and carries the result in arg3/arg4.
                    let packed = message.arg3;
                    let loaded = settings_core::Settings {
                        theme: packed & 0xFF,
                        accent: ((packed >> 8) & 0xFF) as usize,
                        wallpaper: message.arg4 as u32,
                        reduced_motion: (packed >> 24) & 1 != 0,
                    };
                    settings_core::log_source(put, b"shell", (packed >> 16) & 1 != 0, &loaded);
                    // SAFETY: single-threaded shell process.
                    unsafe {
                        *core::ptr::addr_of_mut!(REDUCED_MOTION) = loaded.reduced_motion;
                    }
                    install_theme(loaded.theme, loaded.accent);
                    // SAFETY: single-threaded shell process.
                    unsafe {
                        *core::ptr::addr_of_mut!(SHELL_THEME_INDEX) = loaded.theme;
                    }
                    break;
                }
                push_pending(message);
            }
            Err(_) => sys::exit(1),
        }
    }
    st().meta_count = 0;
    st().meta_received = 0;
    // M4L-3: read the network state before the taskbar is first drawn so the
    // tray icon and Quick Settings tile show the right state immediately.
    refresh_network(true, false);
    scan_disk_recent();

    // Taskbar: visible frameless shell surface.
    let taskbar_w = screen_w;
    let taskbar_h = p(48);
    if !create_surface(
        SURF_TASKBAR,
        0,
        screen_h - taskbar_h,
        taskbar_w,
        taskbar_h,
        sys::MSG_FLAG_SHELL,
    ) {
        sys::exit(2);
    }

    // Flyouts: hidden frameless shell surfaces with rounded compositor clip.
    let start_w = p(START_W).min(screen_w - p(16));
    let start_h = p(START_H).min(screen_h - p(48) - p(12));
    let start_x = (screen_w - start_w) / 2;
    let start_y = screen_h - p(56) - start_h;
    if !create_surface(
        SURF_START,
        start_x,
        start_y,
        start_w,
        start_h,
        sys::MSG_FLAG_SHELL | sys::MSG_FLAG_SHELL_FLYOUT | sys::MSG_FLAG_INITIAL_HIDDEN,
    ) {
        sys::exit(2);
    }
    let qs_w = p(384);
    let qs_h = p(196);
    let qs_x = screen_w - p(8) - qs_w;
    let qs_y = screen_h - p(56) - qs_h;
    if !create_surface(
        SURF_QS,
        qs_x,
        qs_y,
        qs_w,
        qs_h,
        sys::MSG_FLAG_SHELL | sys::MSG_FLAG_SHELL_FLYOUT | sys::MSG_FLAG_INITIAL_HIDDEN,
    ) {
        sys::exit(2);
    }
    let notif_w = p(384);
    let notif_h = p(480).min(screen_h - p(64));
    let notif_x = screen_w - p(8) - notif_w;
    let notif_y = screen_h - p(56) - notif_h;
    if !create_surface(
        SURF_NOTIF,
        notif_x,
        notif_y,
        notif_w,
        notif_h,
        sys::MSG_FLAG_SHELL | sys::MSG_FLAG_SHELL_FLYOUT | sys::MSG_FLAG_INITIAL_HIDDEN,
    ) {
        sys::exit(2);
    }
    // Network tray tooltip: hidden frameless shell surface above the tray.
    let tip_w = p(160);
    let tip_h = p(44);
    let tip_x = screen_w - p(8) - tip_w;
    let tip_y = screen_h - taskbar_h - p(8) - tip_h;
    if !create_surface(
        SURF_TOOLTIP,
        tip_x,
        tip_y,
        tip_w,
        tip_h,
        sys::MSG_FLAG_SHELL | sys::MSG_FLAG_SHELL_FLYOUT | sys::MSG_FLAG_INITIAL_HIDDEN,
    ) {
        sys::exit(2);
    }
    // The taskbar was drawn before creation; push its full surface once.
    let taskbar = taskbar_surface();
    let _ = send_update_rect(SURF_TASKBAR, Rect::new(0, 0, taskbar.w, taskbar.h));
    log_layout(screen_w, screen_h);
    if send_msg(sys::MSG_SHELL_READY, 0, 0, 0, 0, 0, 0) != 0 {
        sys::exit(2);
    }
    let pid = sys::getpid();
    log_ready(if pid > 0 { pid as u64 } else { 0 });
    log_taskbar_shown(screen_w);
    let clock = clock_now();
    log_clock_source(&clock, clock_is_valid(), clock_offset_minutes());
    st().clock_key = clock_key(&clock);
    loop {
        if let Some(message) = pop_pending() {
            handle_message(&message);
            continue;
        }
        update_clock_if_needed();
        if st().net_watch {
            refresh_network(false, true);
        }
        if !st().idle_logged {
            st().idle_logged = true;
            log_idle();
        }
        if hover_motion_active() {
            // M4V-2 hover/press transition: 60 Hz frames paced on clock_ns and
            // wait_event_ns. Channel messages still wake the shell at once.
            let mut message = sys::Message::EMPTY;
            let deadline = sys::clock_ns().saturating_add(motion::FRAME_NS);
            let mask = sys::wait_event_ns(Some(&mut message), &[], deadline);
            if mask < 0 {
                sys::exit(4);
            }
            if mask & 1 != 0 {
                handle_message(&message);
            } else {
                let s = st();
                let surf = s.hover_surf;
                let ctrl = s.hover_id;
                if surf != 0 && ctrl >= 0 {
                    redraw_surface(surf);
                    let _ = send_update_rect(surf, surface_control_rect(surf, ctrl));
                }
            }
            continue;
        }
        let mut wait = ticks_until_next_minute();
        if st().net_watch && (wait == 0 || wait > NET_RETRY_TICKS) {
            wait = NET_RETRY_TICKS;
        }
        if wait == 0 {
            match recv_one() {
                Ok(message) => handle_message(&message),
                Err(_) => sys::exit(4),
            }
            continue;
        }
        let woke = sys::sleep_wakeable(wait);
        if woke == 1 {
            match recv_one() {
                Ok(message) => handle_message(&message),
                Err(_) => sys::exit(4),
            }
        } else if woke == 0 {
            // Bounded network retry while link is up without an address.
            if st().net_watch && st().net_retry_left > 0 {
                st().net_retry_left -= 1;
                if st().net_retry_left == 0 {
                    st().net_watch = false;
                }
            }
        } else if woke < 0 {
            sys::exit(4);
        }
    }
}
