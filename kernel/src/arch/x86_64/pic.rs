//! Legacy 8259A programmable interrupt controllers.
//!
//! Milestone 1D moves both controllers off the architectural exception vectors
//! and onto `0x20..0x2F`, so an IRQ can never be decoded as a fault. Every line
//! is masked except IRQ0 (the PIT); the mask is an explicit argument so the
//! timer negative control can mask every line instead.
//!
//! The controllers are programmed from scratch on every boot: the firmware may
//! leave them in an arbitrary state, and this kernel has no reason to keep it.
//!
//! The spurious-interrupt rules matter here. A spurious IRQ7 can arrive when the
//! primary raises an edge that is gone by the time it is acknowledged; the
//! in-service register says whether the line is really active. A spurious IRQ15
//! behaves the same way on the secondary, but the primary's cascade line (IRQ2)
//! did see the edge, so the primary still needs an EOI. Sending EOI to a
//! controller that did not raise the interrupt can clear an unrelated line.
//!
//! Everything here is port I/O and therefore `unsafe`: the caller must own the
//! controllers, which in this kernel means boot code after the IDT exists.

use super::{inb, outb};

const PRIMARY_COMMAND: u16 = 0x20;
const PRIMARY_DATA: u16 = 0x21;
const SECONDARY_COMMAND: u16 = 0xA0;
const SECONDARY_DATA: u16 = 0xA1;

/// First vector of the primary controller (IRQ0..IRQ7).
pub const PRIMARY_VECTOR_BASE: u8 = 0x20;
/// First vector of the secondary controller (IRQ8..IRQ15).
pub const SECONDARY_VECTOR_BASE: u8 = 0x28;

/// Primary mask with IRQ0 open and IRQ1..IRQ7 masked.
#[cfg(feature = "legacy-pic-timer")]
pub const PRIMARY_IRQ0_ONLY: u8 = 0xFE;
/// Both masks closed. The M1D negative control builds this.
pub const ALL_MASKED: u8 = 0xFF;

const ICW1_INIT_AND_ICW4: u8 = 0x11;
const ICW3_SLAVE_ON_IRQ2: u8 = 0x04;
const ICW3_CASCADE_IDENTITY: u8 = 0x02;
const ICW4_8086: u8 = 0x01;
const OCW2_EOI: u8 = 0x20;
#[cfg(feature = "legacy-pic-timer")]
const OCW3_READ_ISR: u8 = 0x0B;

/// The conventional POST delay port. One write gives the controller time to
/// sample its inputs between initialisation writes.
#[inline]
unsafe fn io_wait() {
    // SAFETY: the caller owns the PIC initialisation, so it also owns port 80.
    unsafe { outb(0x80, 0) }
}

/// Remap both controllers and set the masks.
///
/// # Safety
/// Must run at CPL0 with interrupts disabled, after the IDT has gates for
/// `0x20..0x2F`. Remapping while an interrupt is in flight would deliver an
/// unmapped vector.
pub unsafe fn remap(primary_mask: u8, secondary_mask: u8) {
    // SAFETY: every write below targets the two fixed PIC command/data ports,
    // which this function owns for the duration of the call.
    unsafe {
        outb(PRIMARY_COMMAND, ICW1_INIT_AND_ICW4);
        io_wait();
        outb(SECONDARY_COMMAND, ICW1_INIT_AND_ICW4);
        io_wait();

        outb(PRIMARY_DATA, PRIMARY_VECTOR_BASE);
        io_wait();
        outb(SECONDARY_DATA, SECONDARY_VECTOR_BASE);
        io_wait();

        outb(PRIMARY_DATA, ICW3_SLAVE_ON_IRQ2);
        io_wait();
        outb(SECONDARY_DATA, ICW3_CASCADE_IDENTITY);
        io_wait();

        outb(PRIMARY_DATA, ICW4_8086);
        io_wait();
        outb(SECONDARY_DATA, ICW4_8086);
        io_wait();

        outb(PRIMARY_DATA, primary_mask);
        outb(SECONDARY_DATA, secondary_mask);
    }
}

/// Read the interrupt mask register. Bit set means masked.
///
/// # Safety
/// Port I/O; the caller must own the controller.
pub unsafe fn read_mask(primary: bool) -> u8 {
    // SAFETY: the data port of a controller this kernel initialised.
    unsafe { inb(if primary { PRIMARY_DATA } else { SECONDARY_DATA }) }
}

/// Read the in-service register: one bit per line that is currently being
/// serviced. Bit set means the line really raised the interrupt.
///
/// # Safety
/// Port I/O; the caller must own the controller.
#[cfg(feature = "legacy-pic-timer")]
pub unsafe fn in_service(primary: bool) -> u8 {
    let command = if primary {
        PRIMARY_COMMAND
    } else {
        SECONDARY_COMMAND
    };
    // SAFETY: OCW3 read-ISR is a write to the command port followed by a read of
    // the same port. The controller is ours and interrupts are disabled in the
    // handler, so the register cannot change between the two accesses.
    unsafe {
        outb(command, OCW3_READ_ISR);
        inb(command)
    }
}

/// End the interrupt on the primary controller. The secondary is not touched.
///
/// # Safety
/// Only call this for an interrupt the primary actually delivered.
pub unsafe fn eoi_primary() {
    // SAFETY: non-specific EOI to the primary command port.
    unsafe { outb(PRIMARY_COMMAND, OCW2_EOI) }
}

/// End the interrupt on the secondary, then on the primary (the cascade line).
///
/// # Safety
/// Only call this for an interrupt the secondary actually delivered.
pub unsafe fn eoi_secondary_and_primary() {
    // SAFETY: non-specific EOI to each controller, secondary first.
    unsafe {
        outb(SECONDARY_COMMAND, OCW2_EOI);
        outb(PRIMARY_COMMAND, OCW2_EOI);
    }
}
