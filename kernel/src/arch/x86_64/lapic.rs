//! Milestone 1E: the local APIC timer in xAPIC mode or x2APIC mode.
//!
//! In xAPIC mode the APIC is reached through its MMIO page, which M1F maps
//! uncached and non-executable in the higher-half MMIO window. The physical
//! base still comes from `IA32_APIC_BASE`; the lower-half identity mapping is
//! gone. When firmware hands over in x2APIC mode (`IA32_APIC_BASE.EXTD=1`,
//! `EN=1`) there is no MMIO page: the same register offsets are accessed
//! through the x2APIC MSRs at `0x800 + offset/16`, and EOI is one MSR write.
//! The mode is chosen once from `IA32_APIC_BASE` in [`init`] and never changed.
//! This module never touches the global enable bit unless the firmware left the
//! APIC off: a global disable would reset SVR, TPR, every LVT entry and the
//! timer, and the audit in `docs/milestone-1d.md` shows the only legal way out
//! of x2APIC is one write that clears EXTD and EN. Leaving the state alone and
//! enabling the APIC in software through the spurious-interrupt vector register
//! avoids both.
//!
//! The timer is calibrated against PIT channel 2 over a fixed 10 ms window. The
//! measured count is approximate: QEMU TCG advances device clocks by host time,
//! not by a real APIC bus clock, so the number proves the mechanism and the
//! order of magnitude, not a real-time frequency.
//!
//! The handler contract is the M1D one: an atomic, the EOI register, no lock, no
//! allocation, no printing. [`eoi`] is that one MMIO or MSR write.

use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use super::{cpu, paging, pit};
use crate::kprintln;
use crate::limine;

// Register offsets in the xAPIC page (Intel SDM Vol 3A, 11.4.1).
const REG_ID: u32 = 0x020;
const REG_TPR: u32 = 0x080;
const REG_EOI: u32 = 0x0B0;
const REG_SVR: u32 = 0x0F0;
const REG_LVT_TIMER: u32 = 0x320;
const REG_TIMER_INITIAL: u32 = 0x380;
const REG_TIMER_CURRENT: u32 = 0x390;
const REG_TIMER_DIVIDE: u32 = 0x3E0;

/// Software-enable bit in the spurious-interrupt vector register.
const SVR_ENABLE: u32 = 1 << 8;
/// Vector the APIC delivers when it has no better vector (spurious).
const SVR_SPURIOUS_VECTOR: u32 = 0xFF;
/// LVT bit that suppresses delivery.
const LVT_MASKED: u32 = 1 << 16;
/// LVT bit that selects periodic mode.
const LVT_PERIODIC: u32 = 1 << 17;
/// Divide configuration value for divide-by-16.
const TIMER_DIVIDE_16: u32 = 0b0011;

/// Vector of the periodic tick. The IDT owns the number; this is the same value
/// in the form the dispatcher compares with. One owner means a change cannot
/// leave the gate and the stub disagreeing.
pub const TICK_VECTOR: u64 = super::idt::LAPIC_TICK_VECTOR as u64;
/// Vector the APIC raises for its spurious interrupt, as the IDT defines it.
pub const SPURIOUS_VECTOR: u64 = super::idt::LAPIC_SPURIOUS_VECTOR as u64;
/// Requested tick rate.
pub const TICK_HZ: u64 = 100;
/// Calibration window in microseconds: one requested tick period.
pub const WINDOW_US: u64 = 1_000_000 / TICK_HZ;
/// Upper bound on poll iterations while the PIT window runs. A window that
/// never ends fails the boot instead of hanging it.
const CALIBRATION_SPINS: u64 = 200_000_000;

/// APIC access mode chosen by [`init`].
const MODE_UNINIT: u64 = 0;
const MODE_XAPIC: u64 = 1;
const MODE_X2APIC: u64 = 2;
/// MSR base for the x2APIC register set (Intel SDM Vol 3A, 11.12.1):
/// register offset `off` in the xAPIC page maps to MSR `0x800 + off/16`.
const X2APIC_MSR_BASE: u32 = 0x800;

/// MMIO or physical base stored by [`init`]. Zero means the APIC was never set up.
static BASE: AtomicU64 = AtomicU64::new(0);
/// Access mode stored by [`init`] (xAPIC MMIO or x2APIC MSRs).
static MODE: AtomicU64 = AtomicU64::new(MODE_UNINIT);

fn base() -> u64 {
    BASE.load(Ordering::Relaxed)
}

fn mode_name() -> &'static str {
    if MODE.load(Ordering::Relaxed) == MODE_X2APIC {
        "x2apic"
    } else {
        "xapic"
    }
}

fn x2apic_msr(offset: u32) -> u32 {
    X2APIC_MSR_BASE + (offset >> 4)
}

fn read(offset: u32) -> u32 {
    if MODE.load(Ordering::Relaxed) == MODE_X2APIC {
        // SAFETY: x2APIC mode is active (IA32_APIC_BASE.EXTD=1, EN=1), so the
        // x2APIC MSRs exist; CPL0 only.
        cpu::read_msr(x2apic_msr(offset)) as u32
    } else {
        let address = base() + offset as u64;
        // SAFETY: `init` stored a base whose page M1C mapped writable, uncached
        // and NX, and checked that mapping through the active tables. The
        // registers are 32 bits wide at 16-byte-aligned offsets.
        unsafe { ptr::read_volatile(address as *const u32) }
    }
}

fn write(offset: u32, value: u32) {
    if MODE.load(Ordering::Relaxed) == MODE_X2APIC {
        // SAFETY: as `read`; x2APIC MSRs exist only in x2APIC mode.
        unsafe { cpu::write_msr(x2apic_msr(offset), value as u64) };
    } else {
        let address = base() + offset as u64;
        // SAFETY: as `read`; these are the APIC's own registers.
        unsafe { ptr::write_volatile(address as *mut u32, value) }
    }
}

/// Acknowledge the current APIC interrupt.
///
/// One write to the EOI register, MMIO in xAPIC mode or MSR `0x80b` in x2APIC
/// mode. Safe from an interrupt handler: no lock, no allocation, no printing,
/// and the address or MSR is already set up.
pub fn eoi() {
    if MODE.load(Ordering::Relaxed) == MODE_X2APIC {
        // SAFETY: x2APIC EOI is one MSR write and ignores the value written.
        unsafe { cpu::write_msr(x2apic_msr(REG_EOI), 0) };
    } else {
        // SAFETY: the base is set by `init` before interrupts are enabled, and
        // EOI ignores the value written.
        unsafe { ptr::write_volatile((base() + REG_EOI as u64) as *mut u32, 0) }
    }
}

/// Check the MMIO page and enable the APIC in software.
///
/// Returns the base address, or `None` with a printed reason.
pub fn init() -> Option<u64> {
    if !cpu::supports_apic() {
        kprintln!("FORGEFRAME: FATAL: m1e the CPU reports no local APIC");
        return None;
    }
    let state = cpu::apic_state();
    if state.x2apic {
        // Firmware handed over in x2APIC mode: no MMIO page exists, so use the
        // x2APIC MSRs for SVR, TPR, EOI, LVT timer, counts and divide.
        if !cpu::supports_x2apic() {
            kprintln!(
                "FORGEFRAME: FATAL: m1e firmware set x2APIC (base=0x{:x}) but CPUID reports no x2APIC support",
                state.base
            );
            return None;
        }
        if !state.enabled {
            kprintln!(
                "FORGEFRAME: FATAL: m1e firmware left an invalid APIC state (base=0x{:x} x2apic=yes enabled=no)",
                state.base
            );
            return None;
        }
        MODE.store(MODE_X2APIC, Ordering::Relaxed);
        BASE.store(state.base, Ordering::Relaxed);
        kprintln!("FORGEFRAME: m1e apic global-enable=already-set action=keep reason=firmware-x2apic-mode");
        write(REG_TPR, 0);
        write(REG_SVR, SVR_ENABLE | SVR_SPURIOUS_VECTOR);
        let svr = read(REG_SVR);
        let id = read(REG_ID);
        let enabled = svr & SVR_ENABLE != 0;
        kprintln!(
            "FORGEFRAME: m1e apic mode=x2apic base=0x{:x} id=0x{:02x} svr=0x{:03x} spurious-vector={} enabled={} tpr=0 access=msr eoi-msr=0x{:x} mmio=unused",
            state.base,
            (id >> 24) & 0xff,
            svr,
            SVR_SPURIOUS_VECTOR,
            yes_no(enabled),
            x2apic_msr(REG_EOI)
        );
        if !enabled {
            kprintln!("FORGEFRAME: FATAL: m1e SVR did not keep its enable bit (x2APIC)");
            return None;
        }
        kprintln!(
            "FORGEFRAME: m1e apic x2apic handover=firmware registers=msr verified=yes"
        );
        return Some(state.base);
    }
    if !state.enabled {
        // Legal 0,0 -> 1,0. This resets the APIC register state, which is safe
        // here because nothing has been programmed yet and SVR/LVT follow below.
        // SAFETY: EXTD is clear, so this cannot attempt the illegal x2APIC step.
        unsafe { cpu::enable_local_apic() };
        kprintln!("FORGEFRAME: m1e apic global-enable=set-by-kernel reason=firmware-left-it-off");
    } else {
        kprintln!("FORGEFRAME: m1e apic global-enable=already-set action=keep reason=disable-resets-svr-lvt-tpr-and-timer");
    }

    // The physical page is mapped in the higher-half MMIO window (M1F). The
    // identity mapping must be absent: the lower half belongs to user space.
    let virt = paging::APIC_MMIO_VIRT_BASE + (state.base & 0xfff);
    MODE.store(MODE_XAPIC, Ordering::Relaxed);
    BASE.store(virt, Ordering::Relaxed);

    let mapping = paging::probe(virt, limine::hhdm_offset());
    let identity = paging::probe(state.base, limine::hhdm_offset());
    let identity_absent = identity.walked && !identity.mapped;
    let mapping_ok = mapping.walked
        && mapping.mapped
        && mapping.physical == state.base
        && mapping.writable
        && mapping.pcd
        && mapping.pwt
        && mapping.no_execute
        && identity_absent;
    kprintln!(
        "FORGEFRAME: m1f apic mmio virt=0x{:x} phys=0x{:x} page=4k walked={} writable={} pcd={} pwt={} nx={} identity-mapped={} verified={}",
        virt,
        state.base,
        yes_no(mapping.walked),
        yes_no(mapping.writable),
        yes_no(mapping.pcd),
        yes_no(mapping.pwt),
        yes_no(mapping.no_execute),
        yes_no(!identity_absent),
        yes_no(mapping_ok)
    );
    if !mapping_ok {
        kprintln!(
            "FORGEFRAME: FATAL: m1f the APIC page is not mapped writable, PCD+PWT, NX in the higher half, or its identity mapping is still present"
        );
        return None;
    }

    // Enable delivery in software, then prove it by read-back.
    write(REG_TPR, 0);
    write(REG_SVR, SVR_ENABLE | SVR_SPURIOUS_VECTOR);
    let svr = read(REG_SVR);
    let id = read(REG_ID);
    let enabled = svr & SVR_ENABLE != 0;
    kprintln!(
        "FORGEFRAME: m1e apic mode=xapic base=0x{:x} id=0x{:02x} svr=0x{:03x} spurious-vector={} enabled={} tpr=0",
        state.base,
        (id >> 24) & 0xff,
        svr,
        SVR_SPURIOUS_VECTOR,
        yes_no(enabled)
    );
    if !enabled {
        kprintln!("FORGEFRAME: FATAL: m1e SVR did not keep its enable bit");
        return None;
    }
    Some(state.base)
}

/// Measure how many APIC timer counts pass in one PIT window.
///
/// The APIC timer runs one-shot, masked, divided by 16, from its maximum count.
/// PIT channel 2 runs mode 0 with the same 10 ms divisor, so the two start and
/// stop together. Returns counts per window, which is also the periodic reload
/// for a 100 Hz tick.
pub fn calibrate() -> Option<u32> {
    // Interrupts are still disabled, so nothing else touches the timer between
    // these writes. The LVT is masked for the whole calibration.
    write(REG_TIMER_DIVIDE, TIMER_DIVIDE_16);
    write(REG_LVT_TIMER, LVT_MASKED | TICK_VECTOR as u32);
    write(REG_TIMER_INITIAL, u32::MAX);
    let start = read(REG_TIMER_CURRENT);
    // SAFETY: as above, for channel 2 of the PIT.
    unsafe { pit::start_calibration_window() };
    let ended = pit::wait_for_calibration_window(CALIBRATION_SPINS);
    let end = read(REG_TIMER_CURRENT);
    // SAFETY: closes the channel-2 gate so the speaker stays silent.
    unsafe {
        pit::stop_calibration_window();
        write(REG_TIMER_INITIAL, 0);
    }

    if !ended {
        kprintln!(
            "FORGEFRAME: FATAL: m1e the {} us PIT calibration window did not end",
            WINDOW_US
        );
        return None;
    }
    let elapsed = start.wrapping_sub(end);
    let sane = start != 0 && elapsed > 0 && elapsed <= 0x7fff_ffff;
    let approx_hz = elapsed as u64 * 1_000_000 / WINDOW_US;
    kprintln!(
        "FORGEFRAME: m1e calibrated window-us={} apic-counts={} start={} end={} divider=16 approx-hz={} mode={} source=pit-channel-2 note=qemu-tcg-approximate",
        WINDOW_US,
        elapsed,
        start,
        end,
        approx_hz,
        mode_name()
    );
    if !sane {
        kprintln!("FORGEFRAME: FATAL: m1e calibration count is outside the usable range");
        return None;
    }
    Some(elapsed)
}

/// Probe the one-shot LVT mode before interrupts are enabled.
///
/// One-shot uses the same timer and vector with the periodic bit (17) clear
/// and the mask bit (16) clear. The LVT must read back exactly that, or the
/// tickless path falls back to periodic mode.
#[cfg(not(feature = "m1e-masked-test"))]
pub fn probe_one_shot() -> bool {
    write(REG_TIMER_DIVIDE, TIMER_DIVIDE_16);
    write(REG_TIMER_INITIAL, 0);
    write(REG_LVT_TIMER, TICK_VECTOR as u32);
    let lvt = read(REG_LVT_TIMER);
    write(REG_TIMER_INITIAL, 0);
    let ok = lvt & (LVT_MASKED | LVT_PERIODIC) == 0
        && (lvt & 0xff) as u64 == TICK_VECTOR;
    ok
}

/// Program one one-shot period on [`TICK_VECTOR`].
pub fn start_one_shot(count: u32) {
    write(REG_TIMER_DIVIDE, TIMER_DIVIDE_16);
    write(REG_TIMER_INITIAL, 0);
    write(REG_LVT_TIMER, TICK_VECTOR as u32);
    write(REG_TIMER_INITIAL, count.max(1));
}

/// Current timer count, or zero once a one-shot period has expired.
pub fn current_count() -> u32 {
    read(REG_TIMER_CURRENT)
}

/// Program the periodic LVT reload without logging. Used when the scheduler
/// returns from idle to running processes, and to restore the full reload
/// after the first shortened period carries the fractional remainder.
pub fn start_periodic_count(initial: u32) {
    write(REG_TIMER_DIVIDE, TIMER_DIVIDE_16);
    write(REG_TIMER_INITIAL, 0);
    write(REG_LVT_TIMER, LVT_PERIODIC | TICK_VECTOR as u32);
    write(REG_TIMER_INITIAL, initial.max(1));
}

/// Start the periodic tick on [`TICK_VECTOR`].
#[cfg(not(feature = "m1e-masked-test"))]
pub fn start_periodic(initial: u32) {
    start_periodic_count(initial);
    kprintln!(
        "FORGEFRAME: m1e periodic vector={} initial={} divider=16 mode=periodic lvt=unmasked eoi=apic",
        TICK_VECTOR,
        initial
    );
}

/// Start the timer with its LVT masked. The negative control builds this.
#[cfg(feature = "m1e-masked-test")]
pub fn start_masked(initial: u32) {
    write(REG_TIMER_DIVIDE, TIMER_DIVIDE_16);
    write(REG_TIMER_INITIAL, 0);
    write(REG_LVT_TIMER, LVT_MASKED | TICK_VECTOR as u32);
    write(REG_TIMER_INITIAL, initial);
    kprintln!(
        "FORGEFRAME: m1e periodic vector={} initial={} divider=16 mode=periodic lvt=masked eoi=apic",
        TICK_VECTOR,
        initial
    );
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
