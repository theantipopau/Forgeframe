//! Milestone 3B: raw console input ring shared by COM1 and the PS/2 keyboard.
//!
//! Both IRQ handlers only read their device, push bytes into the fixed ring,
//! count overflow, wake a blocked reader and return so the dispatcher can send
//! the LAPIC EOI. There is no allocation, no lock that a reader could hold and
//! no printing in the handler path. Line editing belongs to the user shell.

#![cfg_attr(feature = "legacy-pic-timer", allow(dead_code))]

use core::sync::atomic::{AtomicU64, Ordering};

use crate::kprintln;

/// Fixed ring capacity. A burst larger than this is counted and the excess
/// bytes are dropped; the ring indices stay inside the array.
pub const RING_SIZE: usize = 32;

struct Ring {
    bytes: [u8; RING_SIZE],
    head: usize,
    tail: usize,
    len: usize,
}

impl Ring {
    const fn new() -> Self {
        Self {
            bytes: [0; RING_SIZE],
            head: 0,
            tail: 0,
            len: 0,
        }
    }
}

static mut RING: Ring = Ring::new();
static OVERFLOW: AtomicU64 = AtomicU64::new(0);
static PUSHED: AtomicU64 = AtomicU64::new(0);

/// Push one byte from IRQ context (IF=0). No allocation, lock or printing.
pub fn push_byte(byte: u8) {
    // SAFETY: single core, IF=0 in every caller (IRQ handler or the test
    // probe), so the ring has one owner at a time.
    let ring = unsafe { &mut *core::ptr::addr_of_mut!(RING) };
    if ring.len >= RING_SIZE {
        OVERFLOW.fetch_add(1, Ordering::Relaxed);
        return;
    }
    ring.bytes[ring.tail] = byte;
    ring.tail = (ring.tail + 1) % RING_SIZE;
    ring.len += 1;
    PUSHED.fetch_add(1, Ordering::Relaxed);
    crate::sched::wake_console_reader_from_irq();
}

/// Pop up to `destination.len()` bytes. Called with IF=0 from syscall or
/// scheduler context.
pub fn pop_into(destination: &mut [u8]) -> usize {
    // SAFETY: as in `push_byte`; the console ring is only accessed with IF=0.
    let ring = unsafe { &mut *core::ptr::addr_of_mut!(RING) };
    let count = destination.len().min(ring.len);
    let mut index = 0usize;
    while index < count {
        destination[index] = ring.bytes[ring.head];
        ring.head = (ring.head + 1) % RING_SIZE;
        index += 1;
    }
    ring.len -= count;
    #[cfg(not(feature = "qemu-test-exit"))]
    if count > 0 {
        crate::framebuffer::terminal_note_input();
    }
    count
}

pub fn overflow_count() -> u64 {
    OVERFLOW.load(Ordering::Relaxed)
}

pub fn pushed_count() -> u64 {
    PUSHED.load(Ordering::Relaxed)
}

/// COM1 IRQ4 handler path: drain the UART receive FIFO into the ring.
pub fn on_com1_irq() {
    crate::serial::drain_receive_interrupt();
}

/// PS/2 IRQ1 handler path: translate scancodes and push bytes into the ring.
pub fn on_keyboard_irq() {
    crate::keyboard::handle_irq();
}

/// Initialise both console input devices before interrupts are enabled.
pub fn init_devices(i8042_present: bool) -> bool {
    let keyboard_ready = if i8042_present {
        crate::keyboard::init()
    } else {
        false
    };
    crate::serial::enable_receive_interrupt();
    kprintln!(
        "FORGEFRAME: m3b console ring-size={} layout=raw drivers=com1+ps2 com1-irq=4 com1-rx=yes keyboard-ready={} max-line-editing=user-space",
        RING_SIZE,
        if keyboard_ready { "yes" } else { "no" }
    );
    keyboard_ready
}
