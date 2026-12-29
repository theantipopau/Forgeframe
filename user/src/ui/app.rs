//! Compositor window client helpers and damage tracking for toolkit apps.
//!
//! An app creates one shared buffer and one window, draws with [`Canvas`], and
//! reports only changed widget rectangles as `MSG_BUFFER_UPDATE` messages. The
//! event loop blocks in `channel_recv` when idle, so an idle app uses no CPU.

use super::draw::{Canvas, Rect};
use crate::sys;

pub const MAX_DAMAGE_RECTS: usize = 6;
/// `recv_until_ns` return value when the deadline expired with no message.
pub const RECV_TIMEOUT: i64 = 2;

#[derive(Clone, Copy)]
pub struct DamageList {
    rects: [Rect; MAX_DAMAGE_RECTS],
    count: usize,
}

impl DamageList {
    pub const fn new() -> Self {
        Self {
            rects: [Rect::EMPTY; MAX_DAMAGE_RECTS],
            count: 0,
        }
    }

    pub fn clear(&mut self) {
        self.count = 0;
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn count(&self) -> usize {
        self.count
    }

    pub fn get(&self, index: usize) -> Option<Rect> {
        if index < self.count {
            Some(self.rects[index])
        } else {
            None
        }
    }

    /// Add one damage rectangle. When the bounded list is full, merge all
    /// pending rectangles into one bounding rectangle so no damage is lost.
    pub fn add(&mut self, rect: Rect) {
        if rect.is_empty() {
            return;
        }
        if self.count < MAX_DAMAGE_RECTS {
            self.rects[self.count] = rect;
            self.count += 1;
            return;
        }
        self.rects[0] = self.bounds_with(rect);
        self.count = 1;
    }

    /// One bounding rectangle covering every damage rectangle, or `Rect::EMPTY`
    /// when the list is empty. This is the single rectangle a coalesced redraw
    /// sends to the compositor.
    pub fn bounds(&self) -> Rect {
        self.bounds_with(Rect::EMPTY)
    }

    fn bounds_with(&self, extra: Rect) -> Rect {
        let mut merged = extra;
        let mut index = 0usize;
        while index < self.count {
            merged = merged.union(self.rects[index]);
            index += 1;
        }
        merged
    }
}

pub struct WindowClient {
    pub window_id: u64,
    pub x: i64,
    pub y: i64,
    pub width: i64,
    pub height: i64,
    pub buffer: u64,
    pub handle: u64,
    pub buffer_size: u64,
}

fn pack_title(title: &[u8]) -> [u64; 4] {
    let mut bytes = [0u8; 32];
    let mut index = 0usize;
    while index < title.len() && index < 32 {
        bytes[index] = title[index];
        index += 1;
    }
    let mut words = [0u64; 4];
    let mut word = 0usize;
    while word < 4 {
        let base = word * 8;
        words[word] = (bytes[base] as u64)
            | ((bytes[base + 1] as u64) << 8)
            | ((bytes[base + 2] as u64) << 16)
            | ((bytes[base + 3] as u64) << 24)
            | ((bytes[base + 4] as u64) << 32)
            | ((bytes[base + 5] as u64) << 40)
            | ((bytes[base + 6] as u64) << 48)
            | ((bytes[base + 7] as u64) << 56);
        word += 1;
    }
    words
}

// Messages that arrive while `create` waits for its two acknowledgements (the
// window-create ACK and the title ACK) are kept here and handed to the app by
// `WindowClient::recv`, so the initial MSG_THEME is not lost.
const PENDING_CAP: usize = 4;
static mut PENDING: [sys::Message; PENDING_CAP] = [sys::Message::EMPTY; PENDING_CAP];
static mut PENDING_HEAD: usize = 0;
static mut PENDING_COUNT: usize = 0;
static mut DRAIN_MESSAGE: sys::Message = sys::Message::EMPTY;

fn queue_pending(message: sys::Message) {
    // SAFETY: single-threaded user process.
    unsafe {
        let head = *core::ptr::addr_of!(PENDING_HEAD);
        let count = *core::ptr::addr_of!(PENDING_COUNT);
        if count < PENDING_CAP {
            let buf = &mut *core::ptr::addr_of_mut!(PENDING);
            buf[(head + count) % PENDING_CAP] = message;
            *core::ptr::addr_of_mut!(PENDING_COUNT) = count + 1;
        }
    }
}

fn take_pending(message: &mut sys::Message) -> bool {
    // SAFETY: single-threaded user process.
    unsafe {
        let count = *core::ptr::addr_of!(PENDING_COUNT);
        if count == 0 {
            return false;
        }
        let head = *core::ptr::addr_of!(PENDING_HEAD);
        let buf = &*core::ptr::addr_of!(PENDING);
        *message = buf[head];
        *core::ptr::addr_of_mut!(PENDING_HEAD) = (head + 1) % PENDING_CAP;
        *core::ptr::addr_of_mut!(PENDING_COUNT) = count - 1;
        true
    }
}

fn wait_ack() -> Result<(), i64> {
    loop {
        let mut message = sys::Message::EMPTY;
        let result = sys::channel_recv(&mut message);
        if result != 0 {
            return Err(result);
        }
        if message.kind == sys::MSG_ACK {
            if message.arg1 as i64 == 0 {
                return Ok(());
            }
            return Err(message.arg1 as i64);
        }
        if message.kind == sys::MSG_PEER_GONE {
            return Err(-5);
        }
        queue_pending(message);
    }
}

impl WindowClient {
    pub fn create(
        window_id: u64,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
        title: &[u8],
        pointer_events: bool,
    ) -> Result<Self, i64> {
        Self::create_inner(window_id, x, y, width, height, title, pointer_events, false)
    }

    /// Create an app window at the Windows 11 style default size: about 60% of
    /// the work area (screen minus taskbar), centred and cascaded by slot.
    /// The compositor reports the screen size and current app window count.
    pub fn create_default(
        window_id: u64,
        title: &[u8],
        pointer_events: bool,
    ) -> Result<Self, i64> {
        let opened = sys::channel_open();
        if opened != 0 {
            return Err(opened);
        }
        let query = sys::Message {
            kind: sys::MSG_SCREEN_QUERY,
            flags: 0,
            sender_pid: 0,
            arg0: window_id,
            arg1: 0,
            arg2: 0,
            arg3: 0,
            arg4: 0,
            handle: 0,
        };
        if sys::channel_send(0, &query) != 0 {
            return Err(-11);
        }
        let mut info = sys::Message::EMPTY;
        loop {
            if sys::channel_recv(&mut info) != 0 {
                return Err(-11);
            }
            if info.kind == sys::MSG_SCREEN_INFO {
                break;
            }
            queue_pending(info);
        }
        let screen_w = info.arg0 as i64;
        let work_h = info.arg1 as i64;
        let scale = info.arg2 as i64;
        let slot = info.arg3 as i64;
        if screen_w <= 0 || work_h <= 0 {
            return Err(-1);
        }
        let scale_pct = if scale > 0 { scale } else { 100 };
        // M4V-1D: keep at least the 512 logical px base width so the Files
        // command bar and search field fit on small screens (800x600).
        let min_w = super::scale::px_at(512, scale_pct);
        let mut width = (screen_w * 60 / 100).max(min_w).max(1);
        let mut height = (work_h * 60 / 100).max(1);
        width = width.min(1600).min(screen_w);
        height = height.min(960).min(work_h);
        let cascade = slot.clamp(0, 8) * super::scale::px_at(24, if scale > 0 { scale } else { 100 });
        // Keep the whole outer frame (2 px border plus 32 px title bar) inside
        // the work area, so a cascaded window never covers the taskbar.
        let border_px = super::scale::px_at(2, scale_pct);
        let title_px = super::scale::px_at(32, scale_pct);
        let max_x = (screen_w - width - 2 * border_px).max(0);
        let max_y = (work_h - height - title_px - 2 * border_px).max(0);
        let x = (((screen_w - width) / 2) + cascade).clamp(0, max_x);
        let y = (((work_h - height) / 2) + cascade).clamp(0, max_y);
        Self::create_inner(window_id, x, y, width, height, title, pointer_events, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn create_inner(
        window_id: u64,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
        title: &[u8],
        pointer_events: bool,
        already_open: bool,
    ) -> Result<Self, i64> {
        if width <= 0 || height <= 0 {
            return Err(-1);
        }
        let raw_size = (width as u64)
            .saturating_mul(height as u64)
            .saturating_mul(4);
        // shm_create requires a whole number of 4096-byte pages.
        let size = raw_size.saturating_add(4095) & !4095u64;
        let handle = sys::shm_create(size);
        if handle < 0 {
            return Err(handle);
        }
        let handle = handle as u64;
        let buffer = sys::shm_map(handle);
        if buffer < 0 {
            let _ = sys::handle_close(handle);
            return Err(buffer);
        }
        let buffer = buffer as u64;
        if !already_open {
            let opened = sys::channel_open();
            if opened != 0 {
                let _ = sys::shm_unmap(buffer);
                let _ = sys::handle_close(handle);
                return Err(opened);
            }
        }
        let mut flags = sys::MSG_FLAG_PASS_HANDLE;
        if pointer_events {
            flags |= sys::MSG_FLAG_POINTER_EVENTS;
        }
        let create = sys::Message {
            kind: sys::MSG_WINDOW_CREATE,
            flags,
            sender_pid: 0,
            arg0: window_id,
            arg1: x as u64,
            arg2: y as u64,
            arg3: width as u64,
            arg4: height as u64,
            handle,
        };
        let sent = sys::channel_send(0, &create);
        if sent != 0 {
            let _ = sys::shm_unmap(buffer);
            let _ = sys::handle_close(handle);
            return Err(sent);
        }
        if let Err(code) = wait_ack() {
            let _ = sys::shm_unmap(buffer);
            let _ = sys::handle_close(handle);
            return Err(code);
        }
        let words = pack_title(title);
        let set_title = sys::Message {
            kind: sys::MSG_WINDOW_SET_TITLE,
            flags: 0,
            sender_pid: 0,
            arg0: window_id,
            arg1: words[0],
            arg2: words[1],
            arg3: words[2],
            arg4: words[3],
            handle: 0,
        };
        let sent = sys::channel_send(0, &set_title);
        if sent != 0 {
            let _ = sys::shm_unmap(buffer);
            let _ = sys::handle_close(handle);
            return Err(sent);
        }
        if let Err(code) = wait_ack() {
            let _ = sys::shm_unmap(buffer);
            let _ = sys::handle_close(handle);
            return Err(code);
        }
        Ok(Self {
            window_id,
            x,
            y,
            width,
            height,
            buffer,
            handle,
            buffer_size: size,
        })
    }

    /// Borrow the mapped shared buffer as a bounds-checked canvas.
    pub fn canvas(&mut self) -> Canvas<'_> {
        let count = ((self.width.max(0) as usize).saturating_mul(self.height.max(0) as usize))
            .min((self.buffer_size / 4) as usize);
        // SAFETY: the kernel mapped `buffer` read/write for `buffer_size` bytes
        // and the slice length is clamped to that mapping.
        let pixels = unsafe { core::slice::from_raw_parts_mut(self.buffer as *mut u32, count) };
        Canvas::new(pixels, self.width, self.height)
    }

    pub fn send_update(&self, rect: Rect) -> i64 {
        if rect.is_empty() {
            return 0;
        }
        let message = sys::Message {
            kind: sys::MSG_BUFFER_UPDATE,
            flags: 0,
            sender_pid: 0,
            arg0: self.window_id,
            arg1: rect.x as u64,
            arg2: rect.y as u64,
            arg3: rect.w as u64,
            arg4: rect.h as u64,
            handle: 0,
        };
        sys::channel_send(0, &message)
    }

    /// Send one `MSG_BUFFER_UPDATE` per damage rectangle.
    pub fn flush(&self, damage: &DamageList) -> i64 {
        let mut index = 0usize;
        while index < damage.count() {
            if let Some(rect) = damage.get(index) {
                let result = self.send_update(rect);
                if result != 0 {
                    return result;
                }
            }
            index += 1;
        }
        0
    }

    /// Send one `MSG_BUFFER_UPDATE` for the bounding rectangle of all damage.
    pub fn flush_merged(&self, damage: &DamageList) -> i64 {
        let bounds = damage.bounds();
        if bounds.is_empty() {
            return 0;
        }
        self.send_update(bounds)
    }

    /// Try to receive one queued message without blocking. Returns true when a
    /// message was copied; startup messages queued during `create` come first,
    /// then pending channel messages are polled with a zero-timeout wait_event.
    pub fn try_recv(&self, message: &mut sys::Message) -> bool {
        if take_pending(message) {
            return true;
        }
        sys::wait_event(Some(message), &[], 0) > 0
    }

    /// Drain every queued message in arrival order. `first` is an optional
    /// message already received by the caller. `apply` returns true to stop
    /// early, for example after a close or exit request.
    ///
    /// The receive buffer is a static so this helper adds no 64-byte message
    /// frame to a caller that is already deep in a 64 KiB user stack.
    #[inline(never)]
    pub fn drain_pending<F: FnMut(&sys::Message) -> bool>(
        &self,
        first: Option<&sys::Message>,
        apply: &mut F,
    ) {
        let mut applied = 0usize;
        if let Some(message) = first {
            applied += 1;
            if apply(message) {
                return;
            }
        }
        loop {
            // SAFETY: single-threaded user process; `try_recv` copies the
            // message before `apply` runs and no recursive drain is entered.
            let message = unsafe { &mut *core::ptr::addr_of_mut!(DRAIN_MESSAGE) };
            if !self.try_recv(message) {
                break;
            }
            applied += 1;
            if apply(message) {
                return;
            }
        }
        // A multi-message burst may be split across channel batches while the
        // compositor delivers buffered input. Keep draining across short gaps
        // so the whole burst is applied before one redraw. A single key or
        // click (two messages or fewer) still redraws immediately.
        while applied >= 4 {
            // SAFETY: single-threaded user process; same static buffer as above.
            let message = unsafe { &mut *core::ptr::addr_of_mut!(DRAIN_MESSAGE) };
            if sys::wait_event(Some(message), &[], 2) <= 0 {
                break;
            }
            applied += 1;
            if apply(message) {
                return;
            }
        }
    }

    pub fn recv(&self, message: &mut sys::Message) -> i64 {
        if take_pending(message) {
            return 0;
        }
        sys::channel_recv(message)
    }

    /// Receive one message, waiting until `deadline_ns` with `wait_event_ns`.
    /// Returns 0 when a message was copied, `RECV_TIMEOUT` (2) on deadline
    /// expiry, or a negative error. Used by menus to pace a 60 Hz fade while
    /// still waking immediately for compositor messages such as input.
    pub fn recv_until_ns(&self, message: &mut sys::Message, deadline_ns: u64) -> i64 {
        if take_pending(message) {
            return 0;
        }
        let mask = sys::wait_event_ns(Some(message), &[], deadline_ns);
        if mask < 0 {
            return mask;
        }
        if mask & 1 != 0 {
            0
        } else {
            RECV_TIMEOUT
        }
    }

    /// Ask the compositor to update this window's title. The ACK is ignored by
    /// the caller's message loop, so this is safe to call while handling an
    /// input message without consuming later messages.
    pub fn set_title(&self, title: &[u8]) -> i64 {
        let words = pack_title(title);
        let message = sys::Message {
            kind: sys::MSG_WINDOW_SET_TITLE,
            flags: 0,
            sender_pid: 0,
            arg0: self.window_id,
            arg1: words[0],
            arg2: words[1],
            arg3: words[2],
            arg4: words[3],
            handle: 0,
        };
        sys::channel_send(0, &message)
    }

    /// Acknowledge `MSG_WINDOW_CLOSE` and take ownership of the close, for
    /// example while showing a confirmation prompt. The compositor cancels
    /// that window's close deadline and logs `close-request=deferred`; the
    /// caller later destroys the window or keeps it open. Returns 0 when the
    /// acknowledgement was queued.
    pub fn ack_close(&self) -> i64 {
        let message = sys::Message {
            kind: sys::MSG_WINDOW_CLOSE_ACK,
            flags: 0,
            sender_pid: 0,
            arg0: self.window_id,
            arg1: 0,
            arg2: 0,
            arg3: 0,
            arg4: 0,
            handle: 0,
        };
        sys::channel_send(0, &message)
    }

    /// Ask the compositor to destroy this window, wait for its ACK and release
    /// the client-side shared buffer mapping and handle. This is the client
    /// half of the close protocol; the compositor destroy path stays as the
    /// fallback when a close request cannot be delivered.
    pub fn destroy_and_release(&mut self) -> i64 {
        let message = sys::Message {
            kind: sys::MSG_WINDOW_DESTROY,
            flags: 0,
            sender_pid: 0,
            arg0: self.window_id,
            arg1: 0,
            arg2: 0,
            arg3: 0,
            arg4: 0,
            handle: 0,
        };
        let sent = sys::channel_send(0, &message);
        let mut result = if sent != 0 { sent } else { -5 };
        if sent == 0 {
            loop {
                let mut reply = sys::Message::EMPTY;
                if sys::channel_recv(&mut reply) != 0 {
                    break;
                }
                if reply.kind == sys::MSG_PEER_GONE {
                    break;
                }
                if reply.kind == sys::MSG_ACK && reply.arg0 == self.window_id {
                    result = reply.arg1 as i64;
                    break;
                }
            }
        }
        let _ = sys::shm_unmap(self.buffer);
        let _ = sys::handle_close(self.handle);
        self.buffer = 0;
        self.handle = 0;
        self.buffer_size = 0;
        result
    }
}
