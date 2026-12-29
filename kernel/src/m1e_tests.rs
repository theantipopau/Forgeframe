//! Milestone 1E timer tests, on the local APIC timer.
//!
//! `m1e-timer-test` waits for [`WAIT_TICKS`] ticks with `hlt` and checks that
//! the count advanced, never went backwards, and that the CPU really slept
//! between samples.
//!
//! `m1e-masked-test` is the negative control: the APIC timer LVT is masked, so
//! no tick may arrive. The image must make no progress and the harness fails it
//! by timeout. If it ever prints `PASS`, the mask did not hold.
//!
//! The 8259 check is part of the positive gate: the image reports both
//! interrupt masks and the number of stray PIC vectors the dispatcher saw. Both
//! masks must be `0xff` and the stray count must be zero.

use crate::arch::x86_64::{cpu, halt_forever};
#[cfg(feature = "m1e-timer-test")]
use crate::arch::x86_64::pic;
#[cfg(feature = "m1e-timer-test")]
use crate::arch::x86_64::{qemu_test_exit, QEMU_APIC_TIMER_EXIT_CODE};
use crate::kprintln;
use crate::timer;

/// Ticks to wait for. At the requested 100 Hz this is about one second.
pub const WAIT_TICKS: u64 = 100;

/// Wait for [`WAIT_TICKS`] ticks, halting between samples.
///
/// Returns `(end, halts, monotonic)`. A masked build never returns: nothing
/// wakes the CPU, so the harness timeout is the expected outcome.
fn wait(start: u64) -> (u64, u64, bool) {
    let target = start + WAIT_TICKS;
    let mut last = start;
    let mut monotonic = true;
    let mut halts = 0u64;
    while timer::ticks() < target {
        // SAFETY: interrupts are enabled by the time a test runs, so `hlt`
        // sleeps until the APIC timer handler wakes the CPU. Reaching the next
        // line at all proves a hardware interrupt ended the sleep.
        cpu::hlt();
        halts += 1;
        let now = timer::ticks();
        if now < last {
            monotonic = false;
        }
        last = now;
    }
    (timer::ticks(), halts, monotonic)
}

/// APIC timer enabled: the count must advance across `hlt`.
#[cfg(feature = "m1e-timer-test")]
pub fn timer_advance() -> ! {
    let start = timer::ticks();
    kprintln!();
    kprintln!(
        "FORGEFRAME: M1E TIMER WAIT start={} requested={} mode=hlt masked=no",
        start,
        WAIT_TICKS
    );

    let (end, halts, monotonic) = wait(start);
    let delta = end.saturating_sub(start);
    #[cfg(feature = "m1e-x2apic-test")]
    let one_shot_ok = one_shot_probe();
    // SAFETY: reading the two 8259 masks this image programmed.
    let (primary_imr, secondary_imr) = unsafe { (pic::read_mask(true), pic::read_mask(false)) };
    let enabled = cpu::interrupts_enabled();
    let pic_masked = primary_imr == 0xff && secondary_imr == 0xff;
    #[cfg(feature = "m1e-x2apic-test")]
    let one_shot_ok = one_shot_ok && timer::one_shot_available();
    #[cfg(not(feature = "m1e-x2apic-test"))]
    let one_shot_ok = true;
    let ok = delta >= WAIT_TICKS
        && monotonic
        && halts > 0
        && enabled
        && pic_masked
        && timer::pic_stray_count() == 0
        && timer::unexpected_count() == 0
        && one_shot_ok;

    if !ok {
        kprintln!(
            "FORGEFRAME: FATAL: m1e timer gate start={} end={} delta={} requested={} monotonic={} halts={} unexpected={} pic-strays={} imr-primary=0x{:02x} imr-secondary=0x{:02x} if={}",
            start,
            end,
            delta,
            WAIT_TICKS,
            yes_no(monotonic),
            halts,
            timer::unexpected_count(),
            timer::pic_stray_count(),
            primary_imr,
            secondary_imr,
            yes_no(enabled)
        );
        halt_forever();
    }

    kprintln!(
        "FORGEFRAME: M1E TIMER PASS start={} end={} delta={} requested={} monotonic=yes halts={} spurious={} unexpected={} pic-strays=0 imr-primary=0x{:02x} imr-secondary=0x{:02x} if=yes eoi=apic vector={}",
        start,
        end,
        delta,
        WAIT_TICKS,
        halts,
        timer::spurious_count(),
        timer::unexpected_count(),
        primary_imr,
        secondary_imr,
        crate::arch::x86_64::lapic::TICK_VECTOR
    );

    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_APIC_TIMER_EXIT_CODE) }
}

/// Tickless one-shot wake in x2APIC mode: arm the production idle path for a
/// five-tick deadline, halt, and require the timer interrupt to wake the CPU
/// and advance the tick count. Returns to periodic mode afterwards.
#[cfg(feature = "m1e-x2apic-test")]
fn one_shot_probe() -> bool {
    if !timer::one_shot_available() {
        kprintln!("FORGEFRAME: M1E ONESHOT mode=tickless available=no arm=no ok=no");
        return false;
    }
    let before = timer::ticks();
    let target = before + 5;
    let arm = timer::arm_idle_until(Some(target));
    let armed = arm == timer::IdleArm::Armed;
    let mut halts = 0u64;
    while timer::ticks() < target && halts < 100_000 {
        // SAFETY: interrupts are enabled here; hlt sleeps until the one-shot
        // timer or another interrupt wakes the CPU.
        cpu::hlt();
        halts += 1;
    }
    let after = timer::ticks();
    timer::arm_running_tick();
    let ok = armed && halts > 0 && after >= target;
    kprintln!(
        "FORGEFRAME: M1E ONESHOT mode=tickless available=yes arm={} start={} end={} requested=5 halts={} ok={}",
        yes_no(armed),
        before,
        after,
        halts,
        yes_no(ok)
    );
    ok
}

/// LVT masked: this must never make progress.
#[cfg(feature = "m1e-masked-test")]
pub fn timer_masked() -> ! {
    let start = timer::ticks();
    kprintln!();
    kprintln!(
        "FORGEFRAME: M1E TIMER WAIT start={} requested={} mode=hlt masked=yes",
        start,
        WAIT_TICKS
    );
    kprintln!(
        "FORGEFRAME: M1E TIMER EXPECT TIMEOUT lvt-masked=yes gate-must-fail=yes ticks={} spurious={}",
        start,
        timer::spurious_count()
    );

    let (end, halts, monotonic) = wait(start);
    // Reaching this line means a tick arrived despite the masked LVT. That is
    // the bug this image exists to catch, so fail loudly and never print PASS.
    kprintln!(
        "FORGEFRAME: FATAL: m1e masked image advanced start={} end={} halts={} monotonic={}",
        start,
        end,
        halts,
        yes_no(monotonic)
    );
    halt_forever()
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
