//! M4F stabilisation stress gate: tickless sleep/wake and i8042 input/wake
//! cycles plus exact-text typing through the shared PS/2 controller.
//!
//! The host drives 10,000 QMP mouse moves (one input/wake cycle each, sent in
//! small serial-acknowledged batches so the PS/2 queue and 512-event ring never
//! overflow), then
//! types 2,000 letters while moving the mouse and compares the consumer's
//! reconstructed text. In parallel seven sleepers perform 10,003 one-tick
//! sleep/wake cycles, alternating one-shot idle and running-tick mode. The
//! documented wake tolerance is 2 ticks (20 ms at 100 Hz).

use crate::arch::x86_64::{qemu_test_exit, QEMU_M4F_STRESS_EXIT_CODE};
use crate::input;
use crate::kprintln;
use crate::process;
use crate::sched::{self, SpawnError};
use crate::timer;

const SLEEPER_COUNT: u64 = 7;
const SLEEP_CYCLES_TOTAL: u64 = 10_000;
const SLEEP_CYCLES_PER_SLEEPER: u64 = (SLEEP_CYCLES_TOTAL + SLEEPER_COUNT - 1) / SLEEPER_COUNT;
const SLEEP_TOLERANCE_TICKS: u64 = 2;
const INPUT_TARGET: u64 = 10_000;

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m4f stress gate failed check={}", what);
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(0x7F) }
}

fn require(condition: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if condition {
        *passed += 1;
    } else {
        fail(what);
    }
}

fn spawn_or_fail(compositor: bool, case: u64) -> u64 {
    let result = if compositor {
        sched::spawn_compositor(
            "stress-input",
            process::M4F_STRESS_ELF,
            "m4f-stress.elf",
            case,
            0,
        )
    } else {
        sched::spawn(
            "stress-sleeper",
            process::M4F_STRESS_ELF,
            "m4f-stress.elf",
            case,
            0,
        )
    };
    match result {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m4f stress spawn refused reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m4f stress spawn refused reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m4f stress gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;

    let one_shot = timer::one_shot_available();
    require(one_shot, "one-shot-available", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4f stress config one-shot={} tick-hz={} sleepers={} sleep-cycles={} input-target={} text-target=2000 sleep-tolerance-ticks={}",
        yes_no(one_shot),
        timer::TICK_HZ,
        SLEEPER_COUNT,
        SLEEPER_COUNT * SLEEP_CYCLES_PER_SLEEPER,
        INPUT_TARGET,
        SLEEP_TOLERANCE_TICKS
    );

    let ticks_before = timer::ticks();
    let irqs_before = timer::timer_interrupt_count();
    let halts_before = sched::idle_halt_count();
    let pushed_before = input::pushed_count();
    let dropped_before = input::dropped_count();
    let (sleep_before, _) = sched::stress_sleep_stats();

    // Keyboard events must go to the compositor input ring for the text phase.
    input::set_desktop_mode(true);
    let consumer = spawn_or_fail(true, 2);
    let mut sleepers = [0u64; SLEEPER_COUNT as usize];
    let mut index = 0u64;
    while index < SLEEPER_COUNT {
        let argument = 1u64 | (index << 8) | (SLEEP_CYCLES_PER_SLEEPER << 16);
        sleepers[index as usize] = spawn_or_fail(false, argument);
        index += 1;
    }
    kprintln!(
        "FORGEFRAME: m4f stress ready consumer-pid={} sleepers={} sleep-cycles={} input-target={} text-target=2000 sleep-tolerance-ticks={}",
        consumer,
        SLEEPER_COUNT,
        SLEEPER_COUNT * SLEEP_CYCLES_PER_SLEEPER,
        INPUT_TARGET,
        SLEEP_TOLERANCE_TICKS
    );

    sched::run_until_no_live();

    let mut sleepers_ok = true;
    for &pid in sleepers.iter() {
        let Some(record) = sched::history_for(pid) else {
            fail("sleeper-history");
        };
        if record.killed || record.status != 0 {
            sleepers_ok = false;
        }
    }
    require(sleepers_ok, "sleeper-exit-status", &mut passed, &mut total);
    let Some(consumer_record) = sched::history_for(consumer) else {
        fail("consumer-history");
    };
    require(
        !consumer_record.killed && consumer_record.status == 0,
        "consumer-exit-status",
        &mut passed,
        &mut total,
    );

    let ticks_after = timer::ticks();
    let irqs_after = timer::timer_interrupt_count();
    let halts_after = sched::idle_halt_count();
    let pushed_after = input::pushed_count();
    let dropped_after = input::dropped_count();
    let (sleep_after, max_late) = sched::stress_sleep_stats();
    let sleep_wakes = sleep_after.saturating_sub(sleep_before);
    let pushed = pushed_after.saturating_sub(pushed_before);
    let dropped = dropped_after.saturating_sub(dropped_before);
    let tick_delta = ticks_after.saturating_sub(ticks_before);
    let irq_delta = irqs_after.saturating_sub(irqs_before);
    let halt_delta = halts_after.saturating_sub(halts_before);
    let pending = input::pending_count();

    let sleep_ok = sleep_wakes >= SLEEP_CYCLES_TOTAL && max_late <= SLEEP_TOLERANCE_TICKS;
    let ticks_ok = ticks_after > ticks_before && tick_delta >= 1400;
    let input_ok = pushed >= INPUT_TARGET && dropped == 0 && pending == 0;
    require(sleep_ok, "sleep-wake-count-and-lateness", &mut passed, &mut total);
    require(ticks_ok, "ticks-keep-advancing", &mut passed, &mut total);
    require(input_ok, "input-wake-cycles-no-drop", &mut passed, &mut total);

    let pass = sleep_ok && ticks_ok && input_ok && one_shot;
    kprintln!(
        "FORGEFRAME: m4f stress done sleep-cycles={} sleep-wakes={} sleep-max-late-ticks={} sleep-tolerance-ticks={} input-pushed={} input-dropped={} input-pending={} ticks-before={} ticks-after={} tick-delta={} timer-irqs={} idle-halts={} checks={}/{} pass={}",
        SLEEPER_COUNT * SLEEP_CYCLES_PER_SLEEPER,
        sleep_wakes,
        max_late,
        SLEEP_TOLERANCE_TICKS,
        pushed,
        dropped,
        pending,
        ticks_before,
        ticks_after,
        tick_delta,
        irq_delta,
        halt_delta,
        passed,
        total,
        yes_no(pass)
    );
    kprintln!(
        "FORGEFRAME: M4F STRESS PASS sleep-cycles={} input-cycles={} max-late-ticks={} tolerance-ticks={} ticks={}",
        sleep_wakes,
        pushed,
        max_late,
        SLEEP_TOLERANCE_TICKS,
        tick_delta
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M4F_STRESS_EXIT_CODE) }
}
