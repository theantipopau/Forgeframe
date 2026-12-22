//! Shared i8042 output-buffer drain for the PS/2 keyboard and mouse.
//!
//! Both IRQ1 and IRQ12 enter here. Every byte is read from port 0x60 only after
//! the status port reports output-buffer full (bit 0); the AUX bit (bit 5)
//! selects the destination decoder, so a keyboard byte is never decoded as a
//! mouse byte and a mouse byte is never discarded. The loop has no small
//! 16-byte cap: it drains every pending byte until the output buffer is empty.

use crate::arch::x86_64::{inb, outb};

const PORT_DATA: u16 = 0x60;
const PORT_STATUS: u16 = 0x64;
const PROBE_SPINS: u32 = 200_000;
const STATUS_OUTPUT_FULL: u8 = 1 << 0;
const STATUS_AUX_DATA: u8 = 1 << 5;

/// Upper bound on bytes drained in one IRQ. The 8042 FIFO is far smaller; this
/// only guarantees the handler terminates if the controller misbehaves.
const MAX_DRAIN: usize = 4096;

/// Probe the i8042 controller with bounded timeouts. Returns `"ok"`,
/// `"absent"` (status reads as 0xff) or `"silent"` (self-test timed out or
/// returned something other than 0x55). No call spins without a bound.
pub fn probe() -> &'static str {
    // SAFETY: fixed 8042 status port read at CPL0.
    let status = unsafe { inb(PORT_STATUS) };
    if status == 0xff {
        return "absent";
    }
    let mut spins = 0u32;
    while spins < PROBE_SPINS {
        // SAFETY: fixed status port read at CPL0.
        if unsafe { inb(PORT_STATUS) } & 0x02 == 0 {
            break;
        }
        spins += 1;
    }
    if spins >= PROBE_SPINS {
        return "silent";
    }
    // SAFETY: input buffer is empty and the status port did not read 0xff;
    // send the controller self-test command.
    unsafe { outb(PORT_STATUS, 0xaa) };
    let mut spins = 0u32;
    while spins < PROBE_SPINS {
        // SAFETY: fixed status port read at CPL0.
        if unsafe { inb(PORT_STATUS) } & 0x01 != 0 {
            let byte = unsafe { inb(PORT_DATA) };
            return if byte == 0x55 { "ok" } else { "silent" };
        }
        spins += 1;
    }
    "silent"
}

/// Drain all pending 8042 output bytes from either device.
pub fn drain() {
    let mut drained = 0usize;
    while drained < MAX_DRAIN {
        // SAFETY: fixed 8042 status port read at CPL0 with interrupts disabled.
        let status = unsafe { inb(PORT_STATUS) };
        if status & STATUS_OUTPUT_FULL == 0 {
            break;
        }
        let auxiliary = status & STATUS_AUX_DATA != 0;
        // SAFETY: the status port reported a byte in the output buffer; bit 5
        // tells which device produced it.
        let byte = unsafe { inb(PORT_DATA) };
        if auxiliary {
            crate::ps2mouse::handle_byte(byte);
        } else {
            crate::keyboard::handle_byte(byte);
        }
        drained += 1;
    }
}
