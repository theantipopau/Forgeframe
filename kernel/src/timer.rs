//! Milestone 1D: the first hardware interrupts.
//!
//! The legacy 8259 PICs are remapped to vectors `0x20..0x2F`, the PIT runs
//! channel 0 at 100 Hz, and vector 32 (IRQ0) increments a monotonic counter.
//! Interrupts are enabled only after the IDT gates, the PIC masks and the PIT
//! are all in place, and the boot log proves each step by reading it back.
//!
//! The handler has three hard constraints, because it runs on the stack of
//! whatever it interrupted:
//!
//! * it takes no lock, so it cannot deadlock against code that already holds one,
//! * it allocates nothing,
//! * it prints nothing, so a tick storm cannot flood COM1.
//!
//! It only increments an atomic, reads the PIC in-service register for the two
//! spurious vectors, and writes the end-of-interrupt byte. All three are safe
//! from an interrupt context on one CPU.
//!
//! The spurious rules are the subtle part:
//!
//! * IRQ7: if the primary in-service bit 7 is clear, the interrupt was spurious
//!   and the primary must **not** receive an EOI.
//! * IRQ15: if the secondary in-service bit 7 is clear, the secondary raised
//!   nothing, but the primary's cascade line did see the edge, so the primary
//!   receives an EOI and the secondary does not.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{cpu, idt, pic, pit};
use crate::kprintln;

/// Vector of IRQ0, the PIT, after the remap.
pub const IRQ0_VECTOR: u64 = 32;
/// Vector of IRQ7, the primary's spurious-interrupt case.
pub const IRQ7_VECTOR: u64 = 39;
/// Vector of IRQ15, the secondary's spurious-interrupt case.
pub const IRQ15_VECTOR: u64 = 47;

/// Monotonic tick count. Only the IRQ0 handler writes it.
static TICKS: AtomicU64 = AtomicU64::new(0);
/// Spurious IRQ7/IRQ15 deliveries that were correctly not acknowledged.
static SPURIOUS: AtomicU64 = AtomicU64::new(0);
/// Deliveries on a line that is masked and whose in-service bit was clear.
static UNEXPECTED: AtomicU64 = AtomicU64::new(0);

/// Ticks since the PIT started. Monotonic; wraps only after 2^64 ticks.
///
/// The timer test images are the only readers in this slice, so these three
/// accessors are compiled only there. A later slice that waits on time moves
/// them out of the gate.
#[cfg(any(feature = "m1d-timer-test", feature = "m1d-masked-test"))]
#[inline]
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Spurious IRQ7/IRQ15 deliveries seen so far.
#[cfg(any(feature = "m1d-timer-test", feature = "m1d-masked-test"))]
#[inline]
pub fn spurious_count() -> u64 {
    SPURIOUS.load(Ordering::Relaxed)
}

/// Deliveries that no mask allowed and that the in-service register denied.
#[cfg(any(feature = "m1d-timer-test", feature = "m1d-masked-test"))]
#[inline]
pub fn unexpected_count() -> u64 {
    UNEXPECTED.load(Ordering::Relaxed)
}

/// What one delivered vector requires, decided without touching hardware.
///
/// Keeping this pure means the spurious-interrupt rules can be checked against
/// a table in a test image. They are the one mistake that can silently stop
/// every future tick, and no image can provoke a real spurious IRQ on demand.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// IRQ0: count the tick, then EOI the primary.
    Tick,
    /// A real line on the primary: EOI the primary only.
    EoiPrimary,
    /// A real line on the secondary: EOI the secondary, then the primary.
    EoiBoth,
    /// Spurious IRQ7: no EOI at all, by the 8259 rule.
    SpuriousNoEoi,
    /// Spurious IRQ15: EOI the primary only, because the cascade line saw it.
    SpuriousPrimaryOnly,
    /// A masked line whose in-service bit is clear: count it, send no EOI.
    Unexpected,
    /// A masked secondary line whose in-service bit is clear: count it, EOI the
    /// primary because the cascade line may have raised it.
    UnexpectedPrimary,
}

/// Decide the action for `vector` from the two in-service registers.
///
/// The registers are passed in so the decision is a pure function of the
/// hardware state the caller read. Masked lines are still decoded: a delivery
/// there is a bug, and the decision says whether a safe EOI is possible.
pub fn action(vector: u64, primary_isr: u8, secondary_isr: u8) -> Action {
    match vector {
        IRQ0_VECTOR => Action::Tick,
        33..=38 => {
            let line = 1u8 << (vector - 32);
            if primary_isr & line != 0 {
                Action::EoiPrimary
            } else {
                Action::Unexpected
            }
        }
        IRQ7_VECTOR => {
            if primary_isr & 0x80 != 0 {
                Action::EoiPrimary
            } else {
                Action::SpuriousNoEoi
            }
        }
        40..=46 => {
            let line = 1u8 << (vector - 40);
            if secondary_isr & line != 0 {
                Action::EoiBoth
            } else {
                Action::UnexpectedPrimary
            }
        }
        IRQ15_VECTOR => {
            if secondary_isr & 0x80 != 0 {
                Action::EoiBoth
            } else {
                Action::SpuriousPrimaryOnly
            }
        }
        _ => Action::Unexpected,
    }
}

/// The C entry point the IRQ stub calls.
///
/// The stub has already saved every general-purpose register and pushed a
/// uniform 56-byte frame, so this function may clobber caller-saved registers
/// freely. It must return normally: the stub restores the interrupted context
/// and executes `iretq`.
#[no_mangle]
pub extern "C" fn forgeframe_irq_dispatch(vector: u64) {
    // IRQ0 needs no in-service read, so the tick path pays no extra port I/O.
    let primary_isr = if vector == IRQ0_VECTOR {
        0
    } else {
        // SAFETY: the stub runs at CPL0 after `init` programmed the controller.
        unsafe { pic::in_service(true) }
    };
    let secondary_isr = if (40..=47).contains(&vector) {
        // SAFETY: as above, for the secondary controller.
        unsafe { pic::in_service(false) }
    } else {
        0
    };

    match action(vector, primary_isr, secondary_isr) {
        Action::Tick => {
            TICKS.fetch_add(1, Ordering::Relaxed);
            // SAFETY: only the line the primary delivered is acknowledged.
            unsafe { pic::eoi_primary() };
        }
        Action::EoiPrimary => {
            // SAFETY: the in-service bit proved the line was real.
            unsafe { pic::eoi_primary() };
        }
        Action::EoiBoth => {
            // SAFETY: the secondary in-service bit proved the line was real.
            unsafe { pic::eoi_secondary_and_primary() };
        }
        Action::SpuriousNoEoi => {
            // Spurious IRQ7: no EOI to the primary, by the 8259 rule.
            SPURIOUS.fetch_add(1, Ordering::Relaxed);
        }
        Action::SpuriousPrimaryOnly => {
            // Spurious IRQ15: the secondary raised nothing, but the primary's
            // cascade line did, so the primary alone is acknowledged.
            SPURIOUS.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the cascade line is the one being acknowledged.
            unsafe { pic::eoi_primary() };
        }
        Action::Unexpected => {
            UNEXPECTED.fetch_add(1, Ordering::Relaxed);
        }
        Action::UnexpectedPrimary => {
            UNEXPECTED.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the cascade line may be holding an unacknowledged edge.
            unsafe { pic::eoi_primary() };
        }
    }
}

/// Install the timer, then enable interrupts.
///
/// Order is deliberate: the IDT gates exist first, then the controllers move
/// and take their masks, then the PIT starts, and only then is `IF` set. An
/// interrupt cannot be delivered before every table and mask is ready.
///
/// # Safety
/// Must run once, at CPL0, after the page tables are active and before any code
/// that can fault can be interrupted.
pub unsafe fn init(primary_mask: u8) -> bool {
    // 1. IDT gates 32..47 must be present before any IRQ can be delivered.
    // SAFETY: single-threaded boot, IDT already installed, interrupts disabled.
    let gates_ok = unsafe { idt::install_irq_gates() };
    if !gates_ok {
        kprintln!("FORGEFRAME: FATAL: m1d IRQ gates did not read back");
        return false;
    }

    // 2. Remap the controllers away from the exception vectors and mask.
    // SAFETY: interrupts are still disabled, so no vector can be delivered
    // between the remap and the gate installation above.
    unsafe { pic::remap(primary_mask, u8::MAX) };

    // 3. Start the PIT.
    // SAFETY: as above; the first tick is one period away and `IF` is clear.
    unsafe { pit::start() };

    // 4. Read back the masks before enabling anything.
    // SAFETY: reading the controllers this function just programmed.
    let (primary_imr, secondary_imr) = unsafe { (pic::read_mask(true), pic::read_mask(false)) };
    let mask_ok = primary_imr == primary_mask && secondary_imr == u8::MAX;

    kprintln!(
        "FORGEFRAME: m1d pic remapped primary=0x{:02x}..0x{:02x} secondary=0x{:02x}..0x{:02x} icw4=8086",
        pic::PRIMARY_VECTOR_BASE,
        pic::PRIMARY_VECTOR_BASE + 7,
        pic::SECONDARY_VECTOR_BASE,
        pic::SECONDARY_VECTOR_BASE + 7
    );
    kprintln!(
        "FORGEFRAME: m1d pic masks primary=0x{:02x} secondary=0x{:02x} irq0-open={} all-others-masked={} match={}",
        primary_imr,
        secondary_imr,
        yes_no(primary_imr & 0x01 == 0),
        yes_no(primary_imr & 0xFE == 0xFE && secondary_imr == 0xFF),
        yes_no(mask_ok)
    );
    kprintln!(
        "FORGEFRAME: m1d pit channel=0 mode=2 input-hz={} divisor={} nominal-milli-hz={} configured-not-measured=yes",
        pit::INPUT_HZ,
        pit::DIVISOR,
        pit::nominal_milli_hz()
    );

    if !mask_ok {
        kprintln!("FORGEFRAME: FATAL: m1d PIC mask read-back does not match the request");
        return false;
    }

    // 5. The firmware leaves the local APIC enabled and LINT0 masked, so the
    //    8259's output cannot reach the CPU. Disable the APIC: the PIC then
    //    drives INTR directly. M1D does not program the APIC otherwise.
    let (apic_off, apic_present, apic_base) = cpu::disable_local_apic();
    kprintln!(
        "FORGEFRAME: m1d apic present={} disabled={} base=0x{:x} mode=legacy-pic",
        yes_no(apic_present),
        yes_no(apic_off),
        apic_base
    );
    if !apic_off {
        kprintln!("FORGEFRAME: FATAL: m1d could not leave APIC mode, so the PIC cannot reach the CPU");
        return false;
    }

    // 6. Enable interrupts last, then prove it. A readiness marker printed
    //    before this check could claim a state the CPU does not have.
    // SAFETY: every table, mask and timer above is ready; the handler only
    // touches the atomic, the PIC and the stack it was given.
    unsafe { cpu::enable_interrupts() };

    let enabled = cpu::interrupts_enabled();
    if !enabled {
        kprintln!("FORGEFRAME: FATAL: m1d sti did not set IF, so no tick can be delivered");
        return false;
    }
    kprintln!(
        "FORGEFRAME: m1d interrupts enabled if=yes tick-vector={} source=pit rate-hz=100-approximate",
        IRQ0_VECTOR
    );
    kprintln!(
        "FORGEFRAME: INTERRUPT READY (vector 32 = IRQ0, PIT 100 Hz configured, handler lock-free and silent)"
    );
    true
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
