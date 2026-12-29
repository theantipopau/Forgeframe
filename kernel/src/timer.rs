//! Milestone 1D and 1E: the timer interrupt.
//!
//! Two sources, chosen at build time:
//!
//! * default: the local APIC timer, periodic, vector 64, EOI to the APIC (M1E);
//! * `legacy-pic-timer`: PIT channel 0 through the 8259 PICs, vector 32 (M1D).
//!
//! The legacy path stays behind a feature so its gate keeps passing. It is also
//! the fallback if the APIC path is unavailable.
//!
//! The handler has three hard constraints, because it runs on the stack of
//! whatever it interrupted:
//!
//! * it takes no lock, so it cannot deadlock against code that already holds one,
//! * it allocates nothing,
//! * it prints nothing, so a tick storm cannot flood COM1.
//!
//! The APIC path touches only an atomic and the APIC's EOI register. The PIC
//! path also reads the in-service registers for the two spurious vectors and
//! writes the end-of-interrupt byte, all of which is safe from an interrupt
//! context on one CPU.
//!
//! The PIC spurious rules are the subtle part:
//!
//! * IRQ7: if the primary in-service bit 7 is clear, the interrupt was spurious
//!   and the primary must **not** receive an EOI.
//! * IRQ15: if the secondary in-service bit 7 is clear, the secondary raised
//!   nothing, but the primary's cascade line did see the edge, so the primary
//!   receives an EOI and the secondary does not.
//!
//! The APIC spurious vector is simpler: it never receives an EOI. A spurious
//! interrupt has no in-service state to clear, and an EOI would clear a real
//! interrupt that is still being serviced.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(not(feature = "legacy-pic-timer"))]
use core::sync::atomic::AtomicU32;

use crate::arch::x86_64::{cpu, idt, pic};
#[cfg(not(feature = "legacy-pic-timer"))]
use crate::arch::x86_64::lapic;
#[cfg(not(feature = "legacy-pic-timer"))]
use crate::arch::x86_64::pit;
#[cfg(feature = "legacy-pic-timer")]
use crate::arch::x86_64::pit;
use crate::kprintln;

/// Vector of IRQ0, the PIT, after the remap.
#[cfg(feature = "legacy-pic-timer")]
pub const IRQ0_VECTOR: u64 = 32;
/// Vector of IRQ7, the primary's spurious-interrupt case.
#[cfg(feature = "legacy-pic-timer")]
pub const IRQ7_VECTOR: u64 = 39;
/// Vector of IRQ15, the secondary's spurious-interrupt case.
#[cfg(feature = "legacy-pic-timer")]
pub const IRQ15_VECTOR: u64 = 47;

/// Monotonic tick count. The timer handler and tickless idle rearm update it.
static TICKS: AtomicU64 = AtomicU64::new(0);
/// Total timer interrupt deliveries (M4F gate measures idle tickless rate).
static TIMER_INTERRUPTS: AtomicU64 = AtomicU64::new(0);
/// Calibration count for one 100 Hz tick period.
#[cfg(not(feature = "legacy-pic-timer"))]
static PERIODIC_RELOAD: AtomicU32 = AtomicU32::new(0);
/// Counts not yet converted into a whole tick, carried across one-shot arms.
#[cfg(not(feature = "legacy-pic-timer"))]
static RESIDUAL_COUNTS: AtomicU32 = AtomicU32::new(0);
/// Initial count of the currently armed one-shot period; zero when consumed.
#[cfg(not(feature = "legacy-pic-timer"))]
static ARMED_COUNTS: AtomicU32 = AtomicU32::new(0);
/// True while the APIC timer LVT is in one-shot mode (idle only).
#[cfg(not(feature = "legacy-pic-timer"))]
static ONE_SHOT_MODE: AtomicBool = AtomicBool::new(false);
/// True when the one-shot LVT probe passed. False keeps periodic fallback.
static ONE_SHOT_OK: AtomicBool = AtomicBool::new(false);
/// True after returning from idle mid-tick: the first periodic reload was
/// shortened to consume the carried remainder, and the next tick restores it.
#[cfg(not(feature = "legacy-pic-timer"))]
static PERIODIC_AFTER_FIRST: AtomicBool = AtomicBool::new(false);
/// When less than `PERIODIC_RELOAD / MIN_PERIODIC_FIRST_DIVISOR` counts remain
/// to the next tick boundary, count that tick immediately and start a full
/// periodic period instead of arming a near-zero periodic reload. A periodic
/// reload of a few counts fires far faster than any useful tick; under QEMU
/// TCG it starves the timer/IO loop and freezes the VM.
#[cfg(not(feature = "legacy-pic-timer"))]
const MIN_PERIODIC_FIRST_DIVISOR: u32 = 16;
#[cfg(not(feature = "legacy-pic-timer"))]
static TICKLESS_LOG_ONCE: AtomicBool = AtomicBool::new(false);
static IDLE_PROGRAMS: AtomicU64 = AtomicU64::new(0);
/// Set once the timer init has enabled interrupts and proved IF=1. Only after
/// this point may the bounded serial transmit wait open an interrupt window.
static INTERRUPT_WINDOW_READY: AtomicBool = AtomicBool::new(false);
/// Clock source identifiers reported through SYSINFO and the boot log.
pub const CLOCK_SOURCE_TSC: u64 = 1;
pub const CLOCK_SOURCE_TICKS: u64 = 2;
static CLOCK_SOURCE: AtomicU64 = AtomicU64::new(0);
static CLOCK_TSC_HZ: AtomicU64 = AtomicU64::new(0);
#[cfg(not(feature = "legacy-pic-timer"))]
static CLOCK_TSC_BASE: AtomicU64 = AtomicU64::new(0);

/// True when interrupts are initialised and safe to enable for a bounded wait.
pub fn interrupt_window_ready() -> bool {
    INTERRUPT_WINDOW_READY.load(Ordering::Relaxed)
}
static RUNNING_PROGRAMS: AtomicU64 = AtomicU64::new(0);
/// Spurious deliveries that were correctly not acknowledged.
static SPURIOUS: AtomicU64 = AtomicU64::new(0);
/// Deliveries on a masked line whose in-service bit was clear.
static UNEXPECTED: AtomicU64 = AtomicU64::new(0);
/// 8259 vectors that arrived while the APIC timer was the tick source.
#[cfg(not(feature = "legacy-pic-timer"))]
static PIC_STRAY: AtomicU64 = AtomicU64::new(0);

/// Documented approximate timer rate used for the shell's uptime display.
pub const TICK_HZ: u64 = 100;

/// Ticks since the timer started. Monotonic; wraps only after 2^64 ticks.
#[inline]
#[allow(dead_code)]
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Total timer interrupts delivered so far.
#[inline]
#[allow(dead_code)]
pub fn timer_interrupt_count() -> u64 {
    TIMER_INTERRUPTS.load(Ordering::Relaxed)
}

/// Nanoseconds in one 100 Hz tick when the clock is derived from ticks.
pub const TICK_NS: u64 = 1_000_000_000 / TICK_HZ;
/// Clock source currently in use (0 before init, 1 TSC, 2 ticks).
pub fn clock_source() -> u64 {
    CLOCK_SOURCE.load(Ordering::Relaxed)
}

/// Clock rate in hertz: the calibrated invariant TSC rate when that source is
/// in use, or the tick rate (100) when the clock is derived from ticks.
pub fn clock_hz() -> u64 {
    if clock_source() == CLOCK_SOURCE_TSC {
        CLOCK_TSC_HZ.load(Ordering::Relaxed)
    } else {
        TICK_HZ
    }
}

/// Monotonic nanoseconds for SYS_CLOCK_NS and sub-tick deadlines. With an
/// invariant TSC the value comes from calibrated RDTSC; otherwise it is
/// derived from the 100 Hz tick count (10 ms resolution).
pub fn clock_ns() -> u64 {
    #[cfg(not(feature = "legacy-pic-timer"))]
    {
        if clock_source() == CLOCK_SOURCE_TSC {
            let hz = CLOCK_TSC_HZ.load(Ordering::Relaxed);
            if hz != 0 {
                let now = rdtsc();
                let delta = now.wrapping_sub(CLOCK_TSC_BASE.load(Ordering::Relaxed));
                return ((delta as u128 * 1_000_000_000u128) / hz as u128) as u64;
            }
        }
    }
    ticks().saturating_mul(TICK_NS)
}

#[cfg(not(feature = "legacy-pic-timer"))]
#[inline]
fn rdtsc() -> u64 {
    // SAFETY: reads the TSC; it changes no state.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// CPUID evidence for an invariant (nonstop) TSC: leaf 1 EDX bit 4 (TSC),
/// maximum extended leaf >= 0x80000007, and leaf 0x80000007 EDX bit 8.
/// Returns `(invariant, leaf1_edx, max_extended, leaf80000007_edx)`.
#[cfg(not(feature = "legacy-pic-timer"))]
fn tsc_invariant() -> (bool, u32, u32, u32) {
    let leaf1_edx = core::arch::x86_64::__cpuid(1).edx;
    let max_extended = core::arch::x86_64::__cpuid(0x8000_0000).eax;
    let ext7_edx = if max_extended >= 0x8000_0007 {
        core::arch::x86_64::__cpuid(0x8000_0007).edx
    } else {
        0
    };
    let invariant = leaf1_edx & (1 << 4) != 0
        && max_extended >= 0x8000_0007
        && ext7_edx & (1 << 8) != 0;
    (invariant, leaf1_edx, max_extended, ext7_edx)
}

/// Calibrate the TSC against the 10 ms PIT channel-2 window. Uses the
/// invariant TSC only when CPUID reports it; otherwise the clock derives from
/// ticks. Interrupts are still disabled at this boot point.
#[cfg(not(feature = "legacy-pic-timer"))]
fn init_clock() {
    const WINDOW_NS: u64 = 1_000_000_000 / TICK_HZ;
    const SPINS: u64 = 200_000_000;
    let (invariant, leaf1_edx, max_extended, ext7_edx) = tsc_invariant();
    if !invariant {
        CLOCK_SOURCE.store(CLOCK_SOURCE_TICKS, Ordering::Relaxed);
        CLOCK_TSC_HZ.store(0, Ordering::Relaxed);
        kprintln!(
            "FORGEFRAME: m4v clock source=ticks tick-hz={} invariant-tsc=no resolution-ns={} cpuid-leaf1-edx=0x{:x} cpuid-max-ext=0x{:x} cpuid-ext7-edx=0x{:x} note=derived-from-ticks",
            TICK_HZ,
            TICK_NS,
            leaf1_edx,
            max_extended,
            ext7_edx
        );
        return;
    }
    let start = rdtsc();
    // SAFETY: boot, interrupts disabled, PIT channel 2 is owned by the
    // calibration path that already used it for the APIC timer.
    unsafe { pit::start_calibration_window() };
    let ended = pit::wait_for_calibration_window(SPINS);
    let end = rdtsc();
    // SAFETY: closes the channel-2 gate so the speaker stays silent.
    unsafe { pit::stop_calibration_window() };
    let delta = end.wrapping_sub(start);
    let hz = if ended && delta != 0 {
        ((delta as u128 * 1_000_000_000u128) / WINDOW_NS as u128) as u64
    } else {
        0
    };
    if !(10_000_000..=100_000_000_000).contains(&hz) {
        CLOCK_SOURCE.store(CLOCK_SOURCE_TICKS, Ordering::Relaxed);
        CLOCK_TSC_HZ.store(0, Ordering::Relaxed);
        kprintln!(
            "FORGEFRAME: m4v clock source=ticks tick-hz={} invariant-tsc=yes calibration=rejected tsc-delta={} ended={} action=derive-from-ticks",
            TICK_HZ,
            delta,
            yes_no(ended)
        );
        return;
    }
    CLOCK_TSC_BASE.store(rdtsc(), Ordering::Relaxed);
    CLOCK_TSC_HZ.store(hz, Ordering::Relaxed);
    CLOCK_SOURCE.store(CLOCK_SOURCE_TSC, Ordering::Relaxed);
    kprintln!(
        "FORGEFRAME: m4v clock source=tsc-invariant tsc-hz={} calibrated-against=pit-channel-2 window-us={} invariant-tsc=yes cpuid-leaf1-edx=0x{:x} cpuid-max-ext=0x{:x} cpuid-ext7-edx=0x{:x} note=qemu-tcg-approximate",
        hz,
        WINDOW_NS / 1000,
        leaf1_edx,
        max_extended,
        ext7_edx
    );
}

/// True when the APIC one-shot mode passed its read-back probe.
#[inline]
#[allow(dead_code)]
pub fn one_shot_available() -> bool {
    ONE_SHOT_OK.load(Ordering::Relaxed)
}

/// Counters for the tickless gate: (idle programs, running programs, timer IRQs).
#[inline]
#[allow(dead_code)]
pub fn tickless_stats() -> (u64, u64, u64) {
    (
        IDLE_PROGRAMS.load(Ordering::Relaxed),
        RUNNING_PROGRAMS.load(Ordering::Relaxed),
        TIMER_INTERRUPTS.load(Ordering::Relaxed),
    )
}

#[cfg(not(feature = "legacy-pic-timer"))]
fn counts_per_tick() -> u32 {
    PERIODIC_RELOAD.load(Ordering::Relaxed).max(1)
}

/// Add elapsed APIC counts to the fractional tick carry and return the whole
/// ticks produced. Used when moving between periodic and one-shot mode.
#[cfg(not(feature = "legacy-pic-timer"))]
fn account_counts(delta_counts: u32) -> u64 {
    let cpt = counts_per_tick();
    let residual = RESIDUAL_COUNTS.load(Ordering::Relaxed);
    let total = residual as u64 + delta_counts as u64;
    let ticks = total / cpt as u64;
    RESIDUAL_COUNTS.store((total % cpt as u64) as u32, Ordering::Relaxed);
    if ticks != 0 {
        TICKS.fetch_add(ticks, Ordering::Relaxed);
    }
    ticks
}

/// Consume the counts elapsed in the current one-shot program. Reading the
/// current-count register works for an active period; zero means it expired.
#[cfg(not(feature = "legacy-pic-timer"))]
fn sync_one_shot() -> u64 {
    let armed = ARMED_COUNTS.swap(0, Ordering::Relaxed);
    if armed == 0 {
        return 0;
    }
    let current = lapic::current_count();
    let elapsed = if current == 0 {
        armed
    } else {
        armed.saturating_sub(current)
    };
    account_counts(elapsed)
}

/// Counts for the next one-tick boundary, subtracting any fractional carry.
#[cfg(not(feature = "legacy-pic-timer"))]
fn next_tick_counts() -> u32 {
    let cpt = counts_per_tick();
    let residual = RESIDUAL_COUNTS.load(Ordering::Relaxed).min(cpt - 1);
    (cpt - residual).max(1)
}

#[cfg(not(feature = "legacy-pic-timer"))]
fn log_tickless_ready() {
    if !TICKLESS_LOG_ONCE.swap(true, Ordering::Relaxed) {
        kprintln!(
            "FORGEFRAME: m4f tickless mode=oneshot available=yes vector={} tick-hz={} fallback=periodic-if-unavailable",
            lapic::TICK_VECTOR,
            TICK_HZ
        );
    }
}

/// Switch from periodic to one-shot, capturing the elapsed part of the
/// current periodic period so the tick count does not lose time at the switch.
#[cfg(not(feature = "legacy-pic-timer"))]
fn enter_one_shot_mode() {
    if ONE_SHOT_MODE.load(Ordering::Relaxed) {
        return;
    }
    let cpt = counts_per_tick();
    let current = lapic::current_count();
    if current == 0 {
        // The periodic period expired (possibly with the tick IRQ pending under
        // IF=0). Account the full period before switching so that tick is not
        // lost when start_one_shot overwrites the timer.
        account_counts(cpt);
    } else if current <= cpt {
        // In periodic mode the counter reloads from cpt; elapsed since the last
        // tick is cpt - current.
        account_counts(cpt - current);
    }
    PERIODIC_AFTER_FIRST.store(false, Ordering::Relaxed);
    ONE_SHOT_MODE.store(true, Ordering::Relaxed);
    ARMED_COUNTS.store(0, Ordering::Relaxed);
    log_tickless_ready();
}

/// Switch from one-shot back to periodic before a ready process runs. The
/// first periodic period consumes any fractional remainder carried from the
/// one-shot accounting; the timer IRQ then restores the full reload. If the
/// next tick boundary is closer than `cpt / MIN_PERIODIC_FIRST_DIVISOR`
/// counts, that tick is counted immediately and the periodic timer starts at
/// the full reload, so no near-zero periodic interval is ever programmed.
#[cfg(not(feature = "legacy-pic-timer"))]
fn enter_periodic_mode() {
    if !ONE_SHOT_MODE.load(Ordering::Relaxed) {
        return;
    }
    let _ = sync_one_shot();
    let cpt = counts_per_tick();
    let residual = RESIDUAL_COUNTS.load(Ordering::Relaxed).min(cpt - 1);
    let remaining = cpt - residual;
    let min_first = (cpt / MIN_PERIODIC_FIRST_DIVISOR).max(1);
    let first = if remaining < min_first {
        TICKS.fetch_add(1, Ordering::Relaxed);
        cpt
    } else {
        remaining
    };
    RESIDUAL_COUNTS.store(0, Ordering::Relaxed);
    ARMED_COUNTS.store(0, Ordering::Relaxed);
    PERIODIC_AFTER_FIRST.store(first != cpt, Ordering::Relaxed);
    ONE_SHOT_MODE.store(false, Ordering::Relaxed);
    lapic::start_periodic_count(first);
}

/// Convert elapsed one-shot APIC counts into ticks when a non-timer hardware
/// interrupt arrives during an idle gap, then immediately re-arm a tracked
/// one-tick program. Leaving ARMED_COUNTS at zero while the hardware counter
/// kept running lost the elapsed time at the next scheduler re-arm.
#[cfg(not(feature = "legacy-pic-timer"))]
pub fn sync_hardware_interrupt() {
    if ONE_SHOT_MODE.load(Ordering::Relaxed) {
        let _ = sync_one_shot();
        let counts = next_tick_counts();
        ARMED_COUNTS.store(counts, Ordering::Relaxed);
        lapic::start_one_shot(counts);
    }
}

/// M4F gate only: move the tick counter close to a minute boundary so the
/// clock wake can be proven without a 60 second wait. Never used elsewhere.
#[cfg(feature = "m4f-gate-test")]
pub fn set_ticks_for_gate(value: u64) {
    TICKS.store(value, Ordering::Relaxed);
}

/// Scheduler entry: keep the 100 Hz periodic tick running while a process is
/// ready. If the timer was in one-shot idle mode, restore periodic mode and
/// carry the fractional remainder into the first period.
///
/// When one-shot mode is unavailable (legacy PIT or failed probe) this does
/// nothing and the periodic tick continues as the documented fallback.
#[cfg(not(feature = "legacy-pic-timer"))]
pub fn arm_running_tick() {
    if !ONE_SHOT_OK.load(Ordering::Relaxed) {
        return;
    }
    enter_periodic_mode();
    RUNNING_PROGRAMS.fetch_add(1, Ordering::Relaxed);
}


/// Result of arming the idle timer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IdleArm {
    /// Timer armed for a future deadline or the far-future free-running count.
    #[cfg(not(feature = "legacy-pic-timer"))]
    Armed,
    /// The requested deadline is not in the future. The minimum count was armed
    /// for the hardware timebase, but the caller must NOT halt; it must run
    /// scheduler completions immediately.
    Expired,
    /// One-shot mode is unavailable; the periodic timer stays active.
    Unsupported,
}

/// Scheduler idle: program the APIC one-shot timer for `deadline` only.
///
/// With `None` (only interrupt-blocked processes, no sleep deadline), the
/// timer is loaded with its maximum count and acts as a free-running timebase:
/// the next hardware interrupt or that far-future expiry converts the elapsed
/// counts into ticks. A deadline at or before `now` arms the minimum one count
/// and returns [`IdleArm::Expired`] so the scheduler runs immediately instead
/// of halting on an already expired deadline.
#[cfg(not(feature = "legacy-pic-timer"))]
pub fn arm_idle_until(deadline: Option<u64>) -> IdleArm {
    arm_idle_until_ns(deadline, None)
}

/// Scheduler idle with both a tick deadline and an absolute monotonic-ns
/// deadline. The earlier of the two is programmed into the one-shot APIC
/// timer; a nanosecond deadline is converted to APIC counts through the PIT
/// calibration (counts per 10 ms tick period), so a sub-tick deadline wakes
/// the CPU before the next 100 Hz tick.
#[cfg(not(feature = "legacy-pic-timer"))]
pub fn arm_idle_until_ns(deadline: Option<u64>, deadline_ns: Option<u64>) -> IdleArm {
    if !ONE_SHOT_OK.load(Ordering::Relaxed) {
        return IdleArm::Unsupported;
    }
    enter_one_shot_mode();
    let _ = sync_one_shot();
    let now = ticks();
    let cpt = counts_per_tick() as u64;
    let residual = RESIDUAL_COUNTS.load(Ordering::Relaxed) as u64;
    let max_counts = u32::MAX as u64;
    let mut wanted: Option<u64> = None;
    let mut expired = false;
    match deadline {
        None => {}
        Some(target) if target <= now => {
            expired = true;
            wanted = Some(1);
        }
        Some(target) => {
            let remaining_ticks = target - now;
            // A one-shot count is 32 bits. Longer deadlines are reached in
            // chained periods; each expiry adds the elapsed ticks and rearms.
            let max_ticks = ((max_counts - residual) / cpt).max(1);
            let ticks_this_shot = remaining_ticks.min(max_ticks);
            let counts = ticks_this_shot * cpt - residual;
            wanted = Some(counts.clamp(1, max_counts));
        }
    }
    if let Some(ns) = deadline_ns {
        let now_ns = clock_ns();
        if ns <= now_ns {
            expired = true;
            wanted = Some(wanted.map(|current| current.min(1)).unwrap_or(1));
        } else {
            let counts = if clock_source() == CLOCK_SOURCE_TSC {
                // TSC clock: wake just after the true nanosecond deadline. Round
                // the APIC counts up so the one-shot never fires early.
                let delta = ns - now_ns;
                let counts = ((delta as u128 * cpt as u128 + TICK_NS as u128 - 1)
                    / TICK_NS as u128) as u64;
                counts.clamp(1, max_counts)
            } else {
                // Tick-derived clock: the clock only changes at a tick boundary,
                // so round the deadline up to the tick that will satisfy it and
                // program that boundary. A sub-tick count here would spin in
                // 1-count one-shot interrupts without the clock advancing.
                let target_tick = (ns - 1) / TICK_NS + 1;
                let remaining_ticks = target_tick.saturating_sub(now).max(1);
                let max_ticks = ((max_counts - residual) / cpt).max(1);
                let ticks_this_shot = remaining_ticks.min(max_ticks);
                (ticks_this_shot * cpt - residual).clamp(1, max_counts)
            };
            wanted = Some(wanted.map(|current| current.min(counts)).unwrap_or(counts));
        }
    }
    let counts = wanted.unwrap_or(max_counts) as u32;
    ARMED_COUNTS.store(counts, Ordering::Relaxed);
    lapic::start_one_shot(counts);
    IDLE_PROGRAMS.fetch_add(1, Ordering::Relaxed);
    if expired { IdleArm::Expired } else { IdleArm::Armed }
}

/// Legacy PIC fallback: no one-shot source, so the PIT stays periodic.
#[cfg(feature = "legacy-pic-timer")]
pub fn arm_running_tick() {}

#[cfg(feature = "legacy-pic-timer")]
pub fn arm_idle_until(_deadline: Option<u64>) -> IdleArm {
    IdleArm::Unsupported
}

#[cfg(feature = "legacy-pic-timer")]
pub fn arm_idle_until_ns(_deadline: Option<u64>, _deadline_ns: Option<u64>) -> IdleArm {
    IdleArm::Unsupported
}

/// Spurious deliveries seen so far.
#[cfg(any(
    feature = "m1d-timer-test",
    feature = "m1d-masked-test",
    feature = "m1e-timer-test",
    feature = "m1e-masked-test"
))]
#[inline]
pub fn spurious_count() -> u64 {
    SPURIOUS.load(Ordering::Relaxed)
}

/// Deliveries that no mask allowed and that the in-service register denied.
#[cfg(any(
    feature = "m1d-timer-test",
    feature = "m1d-masked-test",
    feature = "m1e-timer-test"
))]
#[inline]
pub fn unexpected_count() -> u64 {
    UNEXPECTED.load(Ordering::Relaxed)
}

/// 8259 vectors that arrived while every line was masked.
#[cfg(feature = "m1e-timer-test")]
#[inline]
pub fn pic_stray_count() -> u64 {
    PIC_STRAY.load(Ordering::Relaxed)
}

/// What one delivered PIC vector requires, decided without touching hardware.
///
/// Keeping this pure means the spurious-interrupt rules can be checked against
/// a table in a test image. They are the one mistake that can silently stop
/// every future tick, and no image can provoke a real spurious IRQ on demand.
#[cfg(feature = "legacy-pic-timer")]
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
#[cfg(feature = "legacy-pic-timer")]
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
/// The stub has already saved every general-purpose register and pushed the
/// 176-byte `TrapFrame` (15 registers, vector, error code, hardware frame),
/// passing its address in RDI. This function may clobber caller-saved
/// registers freely. It returns normally unless the timer hook preempts the
/// current ring-3 process, in which case the scheduler resumes on the main
/// kernel stack instead of returning through this stub.
#[no_mangle]
pub extern "C" fn forgeframe_irq_dispatch(frame: *mut crate::arch::x86_64::idt::TrapFrame) {
    let vector = if frame.is_null() {
        0
    } else {
        // SAFETY: the stub built the frame on the current stack before calling.
        unsafe { (*frame).vector }
    };
    // M1G: an interrupt context must never allocate. The flag is checked by
    // the heap allocator, which fails closed with a clear FATAL line instead
    // of taking its critical section inside the handler.
    crate::heap::enter_interrupt_context();
    cpu::irq_handler_enter();
    #[cfg(feature = "legacy-pic-timer")]
    pic_dispatch(vector);
    #[cfg(not(feature = "legacy-pic-timer"))]
    apic_dispatch(vector);
    cpu::irq_handler_leave();
    #[cfg(not(feature = "legacy-pic-timer"))]
    let is_tick = vector == lapic::TICK_VECTOR;
    #[cfg(feature = "legacy-pic-timer")]
    let is_tick = vector == IRQ0_VECTOR;
    if is_tick {
        // EOI and the tick increment happened above; the hook saves the frame
        // and FPU state and switches only after TIME_SLICE_TICKS. It allocates
        // and prints nothing, and leaves interrupt context itself if it switches.
        crate::sched::on_timer_tick(frame);
    }
    if crate::sched::take_irq_wake() {
        // Any IRQ that readied a process must reschedule at once instead of
        // returning to the interrupted process or back to the idle halt; the
        // hook leaves interrupt context itself when it switches.
        crate::sched::reschedule_from_irq(frame);
    }
    crate::heap::leave_interrupt_context();
}

/// Tick and spurious handling for the local APIC timer.
#[cfg(not(feature = "legacy-pic-timer"))]
fn apic_dispatch(vector: u64) {
    if vector == lapic::TICK_VECTOR {
        // Periodic mode advances one tick per delivery. One-shot mode converts
        // the elapsed APIC counts into whole ticks, then rearms one tick; the
        // scheduler loop overwrites that arm with the next real deadline before
        // it halts, so an idle gap still costs one interrupt.
        if ONE_SHOT_MODE.load(Ordering::Relaxed) {
            let _ = sync_one_shot();
            let counts = next_tick_counts();
            ARMED_COUNTS.store(counts, Ordering::Relaxed);
            lapic::start_one_shot(counts);
        } else {
            if PERIODIC_AFTER_FIRST.swap(false, Ordering::Relaxed) {
                lapic::start_periodic_count(counts_per_tick());
            }
            TICKS.fetch_add(1, Ordering::Relaxed);
        }
        TIMER_INTERRUPTS.fetch_add(1, Ordering::Relaxed);
        lapic::eoi();
        #[cfg(feature = "m1g-irq-alloc-test")]
        if crate::m1g_tests::irq_alloc_armed() {
            // Negative control: allocation from the timer handler must be
            // detected and refused by the heap, never succeed. A direct
            // allocator call is used because the optimizer may eliminate an
            // unused Box allocation under the global-allocator contract.
            let layout = core::alloc::Layout::from_size_align(16, 16).unwrap();
            let pointer = unsafe {
                <crate::heap::HeapAllocator as core::alloc::GlobalAlloc>::alloc(
                    &crate::heap::HeapAllocator,
                    layout,
                )
            };
            kprintln!(
                "FORGEFRAME: FATAL: m1g heap allocation from interrupt context was NOT refused pointer=0x{:016x}",
                pointer as u64
            );
            crate::arch::x86_64::halt_forever();
        }
    } else if vector == lapic::SPURIOUS_VECTOR {
        // No EOI for the spurious vector: there is no in-service state, and an
        // EOI would clear a real interrupt.
        SPURIOUS.fetch_add(1, Ordering::Relaxed);
    } else if vector == crate::arch::x86_64::idt::IOAPIC_KEYBOARD_VECTOR as u64 {
        // IOAPIC IRQ1: handler reads the keyboard, pushes bytes and wakes a
        // reader; the dispatcher then sends the LAPIC EOI.
        sync_hardware_interrupt();
        crate::console::on_keyboard_irq();
        lapic::eoi();
    } else if vector == crate::arch::x86_64::idt::IOAPIC_COM1_VECTOR as u64 {
        // IOAPIC IRQ4: handler drains COM1 receive bytes into the console
        // ring; no allocation, lock or printing occurs in this path.
        sync_hardware_interrupt();
        crate::console::on_com1_irq();
        lapic::eoi();
    } else if vector == crate::arch::x86_64::idt::IOAPIC_MOUSE_VECTOR as u64 {
        // IOAPIC IRQ12: read auxiliary bytes, decode packets into the bounded
        // input ring and wake the compositor; then send the LAPIC EOI.
        sync_hardware_interrupt();
        crate::ps2mouse::handle_irq();
        lapic::eoi();
    } else if vector == crate::arch::x86_64::idt::DISK_VECTOR as u64 {
        // M5A: virtio-blk completion (MSI-X or IOAPIC INTx). The handler only
        // counts the interrupt and advances the generation; it allocates and
        // prints nothing. The scheduler loop wakes the disk waiter.
        sync_hardware_interrupt();
        #[cfg(any(
            not(feature = "qemu-test-exit"),
            feature = "m3c-gate-test",
            feature = "m3d-gate-test",
            feature = "m3e-gate-test",
            feature = "m4c-gate-test",
            feature = "m4e-gate-test",
            feature = "m4f-gate-test",
            feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"
        ))]
        crate::block::handle_irq();
        #[cfg(any(
            not(feature = "qemu-test-exit"),
            feature = "m3c-gate-test",
            feature = "m3d-gate-test",
            feature = "m3e-gate-test",
            feature = "m4c-gate-test",
            feature = "m4e-gate-test",
            feature = "m4f-gate-test",
            feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"
        ))]
        if crate::sched::wake_disk_waiters_from_irq() {
            crate::sched::note_irq_wake();
        }
        lapic::eoi();
    } else if vector == crate::arch::x86_64::idt::NET_VECTOR as u64 {
        // M5B: virtio-net RX/TX completion (MSI-X or IOAPIC INTx). The handler
        // moves completed RX buffers into a bounded queue and bumps the
        // completion generation; it allocates and prints nothing.
        sync_hardware_interrupt();
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
        crate::netdev::handle_irq();
        lapic::eoi();
    } else if vector == crate::arch::x86_64::idt::USB_VECTOR as u64 {
        // M6: xHCI USB completion (MSI-X, MSI or IOAPIC INTx). The handler only
        // acknowledges the controller and wakes the scheduler worker.
        sync_hardware_interrupt();
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "m6-usb-gate-test"))]
        crate::usb::handle_irq();
        lapic::eoi();
    } else if (32..=47).contains(&vector) {
        // A masked 8259 line got through. Count it and acknowledge so the
        // controller cannot stay stuck; the M1E gate fails on this counter.
        PIC_STRAY.fetch_add(1, Ordering::Relaxed);
        if (40..=47).contains(&vector) {
            // SAFETY: a secondary line was delivered, so the cascade is active.
            unsafe { pic::eoi_secondary_and_primary() };
        } else {
            // SAFETY: a primary line was delivered.
            unsafe { pic::eoi_primary() };
        }
    } else {
        UNEXPECTED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Tick and spurious handling for the 8259 PICs.
#[cfg(feature = "legacy-pic-timer")]
fn pic_dispatch(vector: u64) {
    // IRQ0 needs no in-service read, so the tick path pays no extra port I/O.
    let primary_isr = if vector == IRQ0_VECTOR {
        0
    } else {
        // SAFETY: the stub runs at CPL0 after `init_pic` programmed the controller.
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

/// Start the local APIC timer, then enable interrupts.
///
/// Order is deliberate: the IDT gates exist first, then the 8259 is remapped and
/// fully masked, then the APIC page is checked and enabled in software, then the
/// timer is calibrated against the PIT, then it runs periodically, and only then
/// is `IF` set.
///
/// # Safety
/// Must run once, at CPL0, after the page tables are active and before any code
/// that can fault can be interrupted.
#[cfg(not(feature = "legacy-pic-timer"))]
pub unsafe fn init_apic() -> bool {
    // 1. IDT gates 64 and 255 must be present before any APIC vector arrives.
    // SAFETY: single-threaded boot, IDT already installed, interrupts disabled.
    let gates_ok = unsafe { idt::install_apic_gates() };
    if !gates_ok {
        kprintln!("FORGEFRAME: FATAL: m1e APIC gates did not read back");
        return false;
    }

    // 2. Keep the remap and close every 8259 line. A stray PIC vector then
    //    cannot land on an exception vector, and cannot preempt the APIC tick.
    // SAFETY: interrupts are still disabled, so no vector can be delivered
    // between the remap and the masks.
    unsafe { pic::remap(pic::ALL_MASKED, pic::ALL_MASKED) };
    // SAFETY: reading the controllers this function just programmed.
    let (primary_imr, secondary_imr) = unsafe { (pic::read_mask(true), pic::read_mask(false)) };
    let masked = primary_imr == 0xff && secondary_imr == 0xff;
    kprintln!(
        "FORGEFRAME: m1e pic remapped primary=0x{:02x}..0x{:02x} secondary=0x{:02x}..0x{:02x} masks primary=0x{:02x} secondary=0x{:02x} all-masked={}",
        pic::PRIMARY_VECTOR_BASE,
        pic::PRIMARY_VECTOR_BASE + 7,
        pic::SECONDARY_VECTOR_BASE,
        pic::SECONDARY_VECTOR_BASE + 7,
        primary_imr,
        secondary_imr,
        yes_no(masked)
    );
    if !masked {
        kprintln!("FORGEFRAME: FATAL: m1e the 8259 masks did not read back as closed");
        return false;
    }

    // 3. Check the APIC page or x2APIC MSRs and enable the APIC through SVR.
    //    This never disables the APIC: a global disable would reset SVR, TPR
    //    and the LVT, and the M1D audit shows the only legal exit from x2APIC is
    //    one write that clears EXTD and EN. Keeping EN set avoids both problems.
    //    The M1E x2APIC gate simulates firmware that hands over in x2APIC mode
    //    by entering it just before this call.
    #[cfg(feature = "m1e-x2apic-test")]
    {
        match unsafe { cpu::enter_x2apic() } {
            Ok(()) => {
                let base = cpu::read_apic_base();
                kprintln!(
                    "FORGEFRAME: m1e x2apic handover=forced extd={} en={} reason=gate-simulates-firmware-x2apic base=0x{:x}",
                    yes_no(base & cpu::APIC_BASE_X2APIC != 0),
                    yes_no(base & cpu::APIC_BASE_ENABLE != 0),
                    base & !0xfff
                );
            }
            Err(reason) => {
                kprintln!("FORGEFRAME: FATAL: m1e x2apic gate entry failed reason={}", reason);
                return false;
            }
        }
    }
    if lapic::init().is_none() {
        return false;
    }

    // 4. Measure the timer against PIT channel 2 over one tick period.
    let Some(initial) = lapic::calibrate() else {
        return false;
    };
    PERIODIC_RELOAD.store(initial, Ordering::Relaxed);
    init_clock();

    // 5. Probe one-shot support for the M4F tickless idle path. The negative
    //    control keeps its LVT masked and never enables the one-shot path.
    #[cfg(feature = "m1e-masked-test")]
    {
        ONE_SHOT_OK.store(false, Ordering::Relaxed);
        lapic::start_masked(initial);
    }
    #[cfg(not(feature = "m1e-masked-test"))]
    {
        let one_shot = lapic::probe_one_shot();
        ONE_SHOT_OK.store(one_shot, Ordering::Relaxed);
        kprintln!(
            "FORGEFRAME: m4f timer one-shot available={} mode=periodic-at-boot fallback=periodic",
            yes_no(one_shot)
        );
        lapic::start_periodic(initial);
    }

    // 6. Enable interrupts last, then prove it.
    // SAFETY: every table, mask and the timer above are ready; the handler only
    // touches the atomic and the APIC's EOI register.
    unsafe { cpu::enable_interrupts() };

    let enabled = cpu::interrupts_enabled();
    if !enabled {
        kprintln!("FORGEFRAME: FATAL: m1e sti did not set IF, so no tick can be delivered");
        return false;
    }
    INTERRUPT_WINDOW_READY.store(true, Ordering::Relaxed);
    kprintln!(
        "FORGEFRAME: m1e interrupts enabled if=yes tick-vector={} source=local-apic-timer mode=periodic rate-hz=100-approximate eoi=apic",
        lapic::TICK_VECTOR
    );
    kprintln!(
        "FORGEFRAME: INTERRUPT READY (vector 64 = local APIC timer, periodic, EOI to the APIC, handler lock-free and silent)"
    );
    true
}

/// Start the 8259/PIT tick, then enable interrupts.
///
/// Order is deliberate: the IDT gates exist first, then the controllers move
/// and take their masks, then the PIT starts, and only then is `IF` set. An
/// interrupt cannot be delivered before every table and mask is ready.
///
/// # Safety
/// Must run once, at CPL0, after the page tables are active and before any code
/// that can fault can be interrupted.
#[cfg(feature = "legacy-pic-timer")]
pub unsafe fn init_pic(primary_mask: u8) -> bool {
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

    // 3. Start the PIT. The PIT has no one-shot tickless path here, so the
    //    periodic fallback stays active for the whole boot.
    // SAFETY: as above; the first tick is one period away and `IF` is clear.
    unsafe { pit::start() };
    ONE_SHOT_OK.store(false, Ordering::Relaxed);
    CLOCK_SOURCE.store(CLOCK_SOURCE_TICKS, Ordering::Relaxed);
    CLOCK_TSC_HZ.store(0, Ordering::Relaxed);
    kprintln!(
        "FORGEFRAME: m4v clock source=ticks tick-hz={} invariant-tsc=no resolution-ns={} note=derived-from-ticks reason=legacy-pic-timer",
        TICK_HZ,
        TICK_NS
    );
    kprintln!(
        "FORGEFRAME: m4f timer one-shot available=no mode=periodic fallback=periodic source=legacy-pic-timer"
    );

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
    //    drives INTR directly.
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

    // 6. Enable interrupts last, then prove it.
    // SAFETY: every table, mask and timer above is ready; the handler only
    // touches the atomic, the PIC and the stack it was given.
    unsafe { cpu::enable_interrupts() };

    let enabled = cpu::interrupts_enabled();
    if !enabled {
        kprintln!("FORGEFRAME: FATAL: m1d sti did not set IF, so no tick can be delivered");
        return false;
    }
    INTERRUPT_WINDOW_READY.store(true, Ordering::Relaxed);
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
