//! Milestone 4B: bounded input event ring for the compositor.
//!
//! Keyboard and PS/2 mouse IRQ handlers push fixed 32-byte events into this
//! ring. The ring lives in static storage, allocates nothing, takes no lock and
//! prints nothing from interrupt context. Only the compositor may read events,
//! through `SYS_INPUT_READ`.

#![cfg_attr(not(feature = "m4b-gate-test"), allow(dead_code))]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Fixed size of one input event in bytes.
pub const INPUT_EVENT_BYTES: usize = 32;
/// Bounded queue capacity. Sized to hold one unpaced 200-character typing
/// burst (404 key events) while the compositor is preempted by a slow client
/// that is draining the previous batch; a 64-entry ring dropped keys then.
pub const INPUT_RING_SIZE: usize = 512;

/// Event kinds shared with `user/src/sys.rs`.
pub const INPUT_KEY_DOWN: u32 = 1;
pub const INPUT_KEY_UP: u32 = 2;
pub const INPUT_MOUSE_MOVE: u32 = 3;
pub const INPUT_MOUSE_DOWN: u32 = 4;
pub const INPUT_MOUSE_UP: u32 = 5;
pub const INPUT_MOUSE_WHEEL: u32 = 6;

/// Modifier bits shared with `user/src/sys.rs`.
pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 2;
pub const MOD_ALT: u32 = 4;
pub const MOD_WIN: u32 = 8;

/// Fixed 32-byte event layout shared by kernel and user space.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct InputEvent {
    pub kind: u32,
    pub mods: u32,
    pub code: u32,
    pub value: i32,
    pub dx: i32,
    pub dy: i32,
    pub reserved: u64,
}

const _: () = assert!(core::mem::size_of::<InputEvent>() == INPUT_EVENT_BYTES);

impl InputEvent {
    pub const EMPTY: Self = Self {
        kind: 0,
        mods: 0,
        code: 0,
        value: 0,
        dx: 0,
        dy: 0,
        reserved: 0,
    };

    pub fn to_bytes(&self) -> [u8; INPUT_EVENT_BYTES] {
        let mut out = [0u8; INPUT_EVENT_BYTES];
        out[0..4].copy_from_slice(&self.kind.to_le_bytes());
        out[4..8].copy_from_slice(&self.mods.to_le_bytes());
        out[8..12].copy_from_slice(&self.code.to_le_bytes());
        out[12..16].copy_from_slice(&self.value.to_le_bytes());
        out[16..20].copy_from_slice(&self.dx.to_le_bytes());
        out[20..24].copy_from_slice(&self.dy.to_le_bytes());
        out[24..32].copy_from_slice(&self.reserved.to_le_bytes());
        out
    }
}

struct InputRing {
    events: [InputEvent; INPUT_RING_SIZE],
    head: usize,
    tail: usize,
    len: usize,
}

impl InputRing {
    const fn new() -> Self {
        Self {
            events: [InputEvent::EMPTY; INPUT_RING_SIZE],
            head: 0,
            tail: 0,
            len: 0,
        }
    }
}

static mut RING: InputRing = InputRing::new();
static DESKTOP_MODE: AtomicBool = AtomicBool::new(false);
static PUSHED: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// Reset the ring at boot and log the documented limits when input is enabled.
pub fn init(enabled: bool) {
    // SAFETY: single-threaded boot, interrupts disabled.
    unsafe {
        *core::ptr::addr_of_mut!(RING) = InputRing::new();
    }
    DESKTOP_MODE.store(false, Ordering::Release);
    if enabled {
        crate::kprintln!(
            "FORGEFRAME: m4b input init ring-size={} event-bytes={} mouse-irq=12 vector=67 compositor-only=yes",
            INPUT_RING_SIZE,
            INPUT_EVENT_BYTES
        );
    }
}

/// Route keyboard bytes to the compositor instead of the M3B console ring.
pub fn set_desktop_mode(enabled: bool) {
    DESKTOP_MODE.store(enabled, Ordering::Release);
}

pub fn desktop_mode() -> bool {
    DESKTOP_MODE.load(Ordering::Acquire)
}

/// Discard queued events when the compositor exits.
pub fn clear() {
    // SAFETY: single core, IF=0 in every caller (scheduler/service context).
    unsafe {
        let ring = &mut *core::ptr::addr_of_mut!(RING);
        ring.head = 0;
        ring.tail = 0;
        ring.len = 0;
    }
}

/// Push one event from an IRQ handler or the sync-loss probe. No allocation,
/// lock or printing. Wakes the compositor when it is blocked in input_read.
pub fn push_from_irq(event: InputEvent) -> bool {
    // SAFETY: single core, IF=0 in IRQ and scheduler contexts; one owner.
    let ring = unsafe { &mut *core::ptr::addr_of_mut!(RING) };
    if ring.len >= INPUT_RING_SIZE {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    ring.events[ring.tail] = event;
    ring.tail = (ring.tail + 1) % INPUT_RING_SIZE;
    ring.len += 1;
    PUSHED.fetch_add(1, Ordering::Relaxed);
    crate::sched::wake_input_reader_from_irq();
    true
}

/// Pop the oldest event. Called with IF=0 in syscall or scheduler context.
pub fn pop_event() -> Option<InputEvent> {
    // SAFETY: single core, IF=0 in every caller.
    let ring = unsafe { &mut *core::ptr::addr_of_mut!(RING) };
    if ring.len == 0 {
        return None;
    }
    let event = ring.events[ring.head];
    ring.head = (ring.head + 1) % INPUT_RING_SIZE;
    ring.len -= 1;
    Some(event)
}

pub fn pending_count() -> usize {
    // SAFETY: single core; length read only.
    unsafe { (*core::ptr::addr_of!(RING)).len }
}

pub fn pushed_count() -> u64 {
    PUSHED.load(Ordering::Relaxed)
}

pub fn dropped_count() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
