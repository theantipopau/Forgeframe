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

use core::arch::global_asm;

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
const TITLE_COLOR: u32 = 0x002b_3a4d;

const BORDER: i64 = 2;
const TITLE_H: i64 = 24;
const RADIUS: i64 = 8;
const MIN_W: i64 = 32;
const MIN_H: i64 = 24;
const MAX_W: i64 = 512;
const MAX_H: i64 = 384;

const MAX_WINDOWS: usize = 8;
const MAX_DAMAGE: usize = 32;
const MAX_WORK: usize = 16;

fn put(bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let end = (offset + 200).min(bytes.len());
        let result = sys::write(1, &bytes[offset..end]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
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
    };

    fn outer_w(&self) -> i64 {
        self.w + 2 * BORDER
    }

    fn outer_h(&self) -> i64 {
        self.h + TITLE_H + 2 * BORDER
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
static mut IDLE_LOGGED: bool = false;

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
    if RADIUS <= 0 {
        return true;
    }
    let r = RADIUS;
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

fn window_pixel(window: &Window, px: i64, py: i64) -> u32 {
    let screen = display();
    let lx = px - window.x;
    let ly = py - window.y;
    let outer_w = window.outer_w();
    let outer_h = window.outer_h();
    if lx < 0 || ly < 0 || lx >= outer_w || ly >= outer_h {
        return pack_color(screen, DESKTOP_COLOR);
    }
    if !in_rounded(lx, ly, outer_w, outer_h) {
        return pack_color(screen, DESKTOP_COLOR);
    }
    if lx < BORDER || lx >= outer_w - BORDER || ly < BORDER || ly >= outer_h - BORDER {
        return pack_color(screen, BORDER_COLOR);
    }
    if ly < BORDER + TITLE_H {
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
    pack_color(screen, BORDER_COLOR)
}

fn compose_pixel(px: i64, py: i64) -> u32 {
    let screen = display();
    let count = *window_count();
    let mut index = count;
    while index != 0 {
        index -= 1;
        let window = windows()[index];
        if !window.used || !window.visible {
            continue;
        }
        if px >= window.x
            && py >= window.y
            && px < window.x + window.outer_w()
            && py < window.y + window.outer_h()
        {
            return window_pixel(&window, px, py);
        }
    }
    pack_color(screen, DESKTOP_COLOR)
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
        current += 1;
    }
    windows()[count - 1] = Window::EMPTY;
    *window_count() = count - 1;
}

fn raise_window(index: usize) {
    let count = *window_count();
    if index + 1 >= count {
        return;
    }
    let window = windows()[index];
    let mut current = index;
    while current + 1 < count {
        windows()[current] = windows()[current + 1];
        current += 1;
    }
    windows()[count - 1] = window;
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

fn handle_create(message: &sys::Message) {
    let owner = message.sender_pid;
    let id = message.arg0;
    let x = message.arg1 as i64;
    let y = message.arg2 as i64;
    let w = message.arg3 as i64;
    let h = message.arg4 as i64;
    let handle = message.handle;
    if message.flags & sys::MSG_FLAG_PASS_HANDLE == 0
        || w < MIN_W
        || h < MIN_H
        || w > MAX_W
        || h > MAX_H
        || find_window(owner, id).is_some()
        || *window_count() >= MAX_WINDOWS
    {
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
    let needed = (w as u64) * (h as u64) * 4;
    let size = sys::shm_size(handle);
    if size < 0 || (size as u64) < needed {
        send_ack(owner, id, -1);
        return;
    }
    let buffer_ptr = sys::shm_map(handle);
    if buffer_ptr < 0 {
        send_ack(owner, id, -1);
        return;
    }
    let (cx, cy) = clamp_position(x, y, outer_w, outer_h);
    let index = *window_count();
    windows()[index] = Window {
        used: true,
        owner,
        id,
        x: cx,
        y: cy,
        w,
        h,
        visible: true,
        buffer_handle: handle,
        buffer_ptr: buffer_ptr as u64,
        buffer_size: size as u64,
    };
    *window_count() = index + 1;
    add_damage(cx, cy, outer_w, outer_h);
    present();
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
        add_damage(window.x, window.y, window.outer_w(), window.outer_h());
        window.visible = visible;
        windows()[index] = window;
        present();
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
    let content_x = window.x + BORDER;
    let content_y = window.y + BORDER + TITLE_H;
    add_damage(content_x + dx, content_y + dy, dw, dh);
    present();
    send_ack(owner, id, 0);
}

fn handle_peer_gone(message: &sys::Message) {
    let owner = message.sender_pid;
    let mut removed = 0u64;
    let mut index = 0usize;
    while index < *window_count() {
        let window = windows()[index];
        if window.used && window.owner == owner {
            add_damage(window.x, window.y, window.outer_w(), window.outer_h());
            let _ = sys::shm_unmap(window.buffer_ptr);
            let _ = sys::handle_close(window.buffer_handle);
            remove_window(index);
            removed += 1;
        } else {
            index += 1;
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

fn handle_message(message: &sys::Message) {
    match message.kind {
        sys::MSG_WINDOW_CREATE => handle_create(message),
        sys::MSG_WINDOW_DESTROY => handle_destroy(message),
        sys::MSG_WINDOW_MOVE => handle_move(message),
        sys::MSG_WINDOW_RESIZE => handle_resize(message),
        sys::MSG_WINDOW_RAISE => handle_raise(message),
        sys::MSG_WINDOW_SHOW => handle_show(message),
        sys::MSG_BUFFER_UPDATE => handle_update(message),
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
    // SAFETY: single-threaded process; DISPLAY is written once before use.
    unsafe {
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

    add_damage(0, 0, info.width as i64, info.height as i64);
    present();

    let crash_case = case == 2;
    let start_ticks = current_ticks();
    loop {
        if !*idle_logged() {
            put(b"FORGEFRAME: m4a compositor idle frames=");
            put_u64(*frame_count());
            put(b" pixels-copied=0 action=channel-recv-block\r\n");
            *idle_logged() = true;
        }
        let mut message = sys::Message::EMPTY;
        let received = sys::channel_recv(&mut message);
        if received != 0 {
            put(b"FORGEFRAME: m4a compositor recv-error ret=");
            put_i64(received);
            put(b"\r\n");
            sys::exit(3);
        }
        handle_message(&message);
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
