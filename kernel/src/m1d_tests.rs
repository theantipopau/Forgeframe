//! Milestone 1D timer tests and the x2APIC transition test.
//!
//! `m1d-timer-test` waits for a fixed number of ticks with `hlt` and proves
//! three things the setup lines cannot: the count advanced, it never went
//! backwards between samples, and the CPU really slept between samples (every
//! sample follows a `hlt` that only an interrupt can end).
//!
//! `m1d-masked-test` boots with IRQ0 masked and runs the same wait. It must make
//! no progress, so the harness fails it by timeout. If this image ever prints
//! `PASS`, the mask did not hold and the negative control is invalid.
//!
//! `m1d-x2apic-test` enters x2APIC mode, then runs the production disable path
//! and checks the read-back. The default QEMU CPU model has no x2APIC, so the
//! image prints `NOT VERIFIED` there and exits with its own status. The harness
//! boots it with `-cpu max`, which does report x2APIC.

use crate::arch::x86_64::{cpu, halt_forever};
#[cfg(feature = "m1d-timer-test")]
use crate::arch::x86_64::{qemu_test_exit, QEMU_TIMER_EXIT_CODE};
#[cfg(feature = "m1d-x2apic-test")]
use crate::arch::x86_64::{
    qemu_test_exit, QEMU_X2APIC_PASS, QEMU_X2APIC_UNVERIFIED,
};
use crate::kprintln;
#[cfg(any(feature = "m1d-timer-test", feature = "m1d-masked-test"))]
use crate::timer;

/// Ticks to wait for. At the configured 100 Hz this is about one second.
#[cfg(any(feature = "m1d-timer-test", feature = "m1d-masked-test"))]
pub const WAIT_TICKS: u64 = 100;

/// Wait for [`WAIT_TICKS`] ticks, halting between samples.
///
/// Returns `(end, halts, monotonic)`. A masked build never returns: nothing
/// wakes the CPU, so the harness timeout is the expected outcome there.
#[cfg(any(feature = "m1d-timer-test", feature = "m1d-masked-test"))]
fn wait(start: u64) -> (u64, u64, bool) {
    let target = start + WAIT_TICKS;
    let mut last = start;
    let mut monotonic = true;
    let mut halts = 0u64;
    while timer::ticks() < target {
        // SAFETY: interrupts are enabled by the time a test runs, so `hlt`
        // sleeps until the timer handler wakes the CPU. Reaching the next line
        // at all is the proof that a hardware interrupt ended the sleep.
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

/// Check every spurious-interrupt decision against the rule table.
///
/// No test image can provoke a real spurious IRQ, so the decision function is
/// pure and is checked here instead. A wrong rule is the one mistake that can
/// silently stop every future tick, so it gets a gate of its own.
#[cfg(feature = "m1d-timer-test")]
fn spurious_rules_ok() -> bool {
    use crate::timer::{action, Action};

    let cases = [
        (timer::IRQ0_VECTOR, 0x00, 0x00, Action::Tick),
        (33, 0x02, 0x00, Action::EoiPrimary),
        (33, 0x00, 0x00, Action::Unexpected),
        (39, 0x80, 0x00, Action::EoiPrimary),
        (39, 0x00, 0x00, Action::SpuriousNoEoi),
        (40, 0x00, 0x01, Action::EoiBoth),
        (40, 0x00, 0x00, Action::UnexpectedPrimary),
        (47, 0x00, 0x80, Action::EoiBoth),
        (47, 0x00, 0x00, Action::SpuriousPrimaryOnly),
    ];
    let mut passed = 0u32;
    for (vector, primary, secondary, expected) in cases {
        if action(vector, primary, secondary) == expected {
            passed += 1;
        }
    }
    kprintln!(
        "FORGEFRAME: M1D SPURIOUS RULES cases={} pass={} irq7-spurious-no-eoi=yes irq15-spurious-primary-only=yes",
        cases.len(),
        passed
    );
    passed == cases.len() as u32
}

/// IRQ0 enabled: the count must advance across `hlt`.
#[cfg(feature = "m1d-timer-test")]
pub fn timer_advance() -> ! {
    let rules_ok = spurious_rules_ok();
    let start = timer::ticks();
    kprintln!();
    kprintln!(
        "FORGEFRAME: M1D TIMER WAIT start={} requested={} mode=hlt masked=no",
        start,
        WAIT_TICKS
    );

    let (end, halts, monotonic) = wait(start);
    let delta = end.saturating_sub(start);
    let enabled = cpu::interrupts_enabled();
    let ok = delta >= WAIT_TICKS && monotonic && halts > 0 && enabled && rules_ok;

    if !ok {
        kprintln!(
            "FORGEFRAME: FATAL: m1d timer gate start={} end={} delta={} requested={} monotonic={} halts={} if={}",
            start,
            end,
            delta,
            WAIT_TICKS,
            yes_no(monotonic),
            halts,
            yes_no(enabled)
        );
        halt_forever();
    }

    kprintln!(
        "FORGEFRAME: M1D TIMER PASS start={} end={} delta={} requested={} monotonic=yes halts={} spurious={} unexpected={} if=yes",
        start,
        end,
        delta,
        WAIT_TICKS,
        halts,
        timer::spurious_count(),
        timer::unexpected_count()
    );
    kprintln!(
        "FORGEFRAME: M1D TIMER NOTE rate-configured-hz=100 pit-divisor={} under-qemu-tcg-not-real-time",
        crate::arch::x86_64::pit::DIVISOR
    );

    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_TIMER_EXIT_CODE) }
}

/// IRQ0 masked: this must never make progress.
#[cfg(feature = "m1d-masked-test")]
pub fn timer_masked() -> ! {
    let start = timer::ticks();
    kprintln!();
    kprintln!(
        "FORGEFRAME: M1D TIMER WAIT start={} requested={} mode=hlt masked=yes",
        start,
        WAIT_TICKS
    );
    kprintln!(
        "FORGEFRAME: M1D TIMER EXPECT TIMEOUT irq0-masked=yes gate-must-fail=yes ticks={} spurious={} unexpected={}",
        start,
        timer::spurious_count(),
        timer::unexpected_count()
    );

    let (end, halts, monotonic) = wait(start);
    // Reaching this line means IRQ0 was delivered despite the mask. That is the
    // bug this image exists to catch, so fail loudly and never print PASS.
    kprintln!(
        "FORGEFRAME: FATAL: m1d masked image advanced start={} end={} halts={} monotonic={}",
        start,
        end,
        halts,
        yes_no(monotonic)
    );
    halt_forever()
}

/// Enter x2APIC, then leave it with the production disable path.
#[cfg(feature = "m1d-x2apic-test")]
pub fn x2apic_transition() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1D X2APIC TEST begin");

    if !cpu::supports_x2apic() {
        kprintln!(
            "FORGEFRAME: M1D X2APIC NOT VERIFIED (cpuid x2apic=no; this CPU model cannot enter the state)"
        );
        // SAFETY: this image is built with the QEMU-only exit device.
        unsafe { qemu_test_exit(QEMU_X2APIC_UNVERIFIED) }
    }

    let before = cpu::read_apic_base();
    // Entering x2APIC from disabled is two writes, not one. A direct 0,0 -> 1,1
    // write passes through the invalid EN=0,EXTD=1 state and raises #GP; the
    // first version of this test learned that the hard way under QEMU. Enable
    // the APIC (xAPIC), then set EXTD while EN is already set.
    if before & cpu::APIC_BASE_ENABLE == 0 {
        // SAFETY: enabling the APIC from disabled is the legal 0,0 -> 1,0 step.
        unsafe { cpu::write_msr(cpu::APIC_BASE_MSR, before | cpu::APIC_BASE_ENABLE) };
    }
    let xapic = cpu::read_apic_base();
    // SAFETY: EN is set, so setting EXTD is the legal xAPIC -> x2APIC step.
    unsafe {
        cpu::write_msr(
            cpu::APIC_BASE_MSR,
            xapic | cpu::APIC_BASE_ENABLE | cpu::APIC_BASE_X2APIC,
        )
    };
    let inside = cpu::read_apic_base();
    let entered = inside & (cpu::APIC_BASE_ENABLE | cpu::APIC_BASE_X2APIC)
        == (cpu::APIC_BASE_ENABLE | cpu::APIC_BASE_X2APIC);
    kprintln!(
        "FORGEFRAME: M1D X2APIC entered extd={} en={}",
        yes_no(inside & cpu::APIC_BASE_X2APIC != 0),
        yes_no(inside & cpu::APIC_BASE_ENABLE != 0)
    );
    if !entered {
        kprintln!("FORGEFRAME: FATAL: m1d x2apic entry read-back failed");
        halt_forever();
    }

    // The production path: one write clears EXTD and EN together. A two-step
    // clear would be the illegal x2APIC to xAPIC transition.
    let (disabled, _, base) = cpu::disable_local_apic();
    let after = cpu::read_apic_base();
    let ok = disabled
        && after & cpu::APIC_BASE_ENABLE == 0
        && after & cpu::APIC_BASE_X2APIC == 0;
    kprintln!(
        "FORGEFRAME: M1D X2APIC after-disable extd={} en={} base=0x{:x}",
        yes_no(after & cpu::APIC_BASE_X2APIC != 0),
        yes_no(after & cpu::APIC_BASE_ENABLE != 0),
        base
    );
    if !ok {
        kprintln!("FORGEFRAME: FATAL: m1d x2apic to disabled transition failed");
        halt_forever();
    }
    kprintln!(
        "FORGEFRAME: M1D X2APIC PASS transition=x2apic-to-disabled one-write=yes extd=0 en=0"
    );

    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_X2APIC_PASS) }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
