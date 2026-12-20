//! Milestone 4F gate: tickless idle and display scaling.
//!
//! Tickless half: measure the periodic timer interrupt rate over 10 seconds of
//! guest time before the first process starts, then prove the idle desktop with
//! only blocked processes costs far fewer timer interrupts over the same
//! 10-second period. Prove one-shot is active, a 1-second sleep wakes on time,
//! and the shell clock's minute deadline wakes at exactly the minute boundary
//! and reschedules the next one.
//!
//! Scaling half: verify the documented resolution rule and console font
//! choice, then spawn the compositor, shell, Files and the toolkit demo so the
//! host can capture screenshots at 100, 125, 150 and 200 percent. Each app
//! logs its layout and `clipped=no`; the host also drives the shell flyouts.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M4F_EXIT_CODE};
use crate::display;
use crate::heap;
use crate::ipc;
use crate::kprintln;
use crate::memory::frames;
use crate::process;
use crate::sched::{self, SpawnError};
use crate::timer;

static BASELINE_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
static BASELINE_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static BASELINE_HEAP_IN_USE: AtomicU64 = AtomicU64::new(0);

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m4f gate failed check={}", what);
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

fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("baseline-frame-stats");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(stats.allocated, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m4f gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={}",
        stats.allocated,
        stats.free,
        heap_stats.in_use_bytes
    );
}

fn check_no_leak(label: &str, passed: &mut u32, total: &mut u32) {
    let Some(stats) = frames::stats() else {
        fail("frame-stats");
    };
    let heap_now = heap::stats();
    let base_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let base_alloc = BASELINE_ALLOCATED.load(Ordering::SeqCst);
    let base_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let free_ok = stats.free == base_free && stats.allocated == base_alloc;
    let heap_ok = heap_now.in_use_bytes == base_heap;
    let table_ok = sched::occupied_count() == 0
        && sched::live_count() == 0
        && sched::zombie_count() == 0;
    require(free_ok, "no-frame-leak", passed, total);
    require(heap_ok, "no-heap-leak", passed, total);
    require(table_ok, "table-empty", passed, total);
    kprintln!(
        "FORGEFRAME: m4f gate no-leak label={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass={}",
        label,
        stats.free,
        base_free,
        yes_no(stats.free == base_free && stats.allocated == base_alloc),
        stats.allocated,
        base_alloc,
        heap_now.in_use_bytes,
        base_heap,
        yes_no(heap_ok),
        sched::live_count(),
        sched::zombie_count(),
        sched::occupied_count(),
        yes_no(free_ok && heap_ok && table_ok)
    );
}

fn spawn_or_fail(
    name: &'static str,
    image: &[u8],
    label: &'static str,
    case: u64,
    compositor: bool,
) -> u64 {
    let result = if compositor {
        sched::spawn_compositor(name, image, label, case, 0)
    } else {
        sched::spawn(name, image, label, case, 0)
    };
    match result {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m4f spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m4f spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn phase(name: &str, ticks: u64) {
    kprintln!("FORGEFRAME: m4f gate phase={}", name);
    sched::run_for_ticks(ticks);
}

struct IdleSample {
    tick_before: u64,
    tick_after: u64,
    irqs: u64,
    idle_before: u64,
    idle_after: u64,
}

fn measure_idle(ticks: u64) -> IdleSample {
    let tick_before = timer::ticks();
    let (idle_before, _running_before, irqs_before) = timer::tickless_stats();
    sched::run_for_ticks(ticks);
    let tick_after = timer::ticks();
    let (idle_after, _running_after, irqs_after) = timer::tickless_stats();
    IdleSample {
        tick_before,
        tick_after,
        irqs: irqs_after.saturating_sub(irqs_before),
        idle_before,
        idle_after,
    }
}

fn measure_periodic_baseline(ticks: u64) -> (u64, u64) {
    let tick_before = timer::ticks();
    let irqs_before = timer::timer_interrupt_count();
    while timer::ticks() < tick_before.saturating_add(ticks) {
        core::hint::spin_loop();
    }
    let tick_after = timer::ticks();
    let irqs_after = timer::timer_interrupt_count();
    (tick_after.saturating_sub(tick_before), irqs_after.saturating_sub(irqs_before))
}

/// Mark the host-visible start and end of an idle window so the host can
/// compare guest uptime against elapsed wall time.
fn measure_idle_with_markers(tag: &str, ticks: u64) -> IdleSample {
    let tick_before = timer::ticks();
    let (idle_before, _running_before, irqs_before) = timer::tickless_stats();
    kprintln!(
        "FORGEFRAME: m4f gate idle-begin tag={} ticks={} requested-ticks={} guest-ms={}",
        tag,
        tick_before,
        ticks,
        ticks.saturating_mul(1000) / timer::TICK_HZ
    );
    sched::run_for_ticks(ticks);
    let tick_after = timer::ticks();
    let (idle_after, _running_after, irqs_after) = timer::tickless_stats();
    let sample = IdleSample {
        tick_before,
        tick_after,
        irqs: irqs_after.saturating_sub(irqs_before),
        idle_before,
        idle_after,
    };
    kprintln!(
        "FORGEFRAME: m4f gate idle-end tag={} ticks-before={} ticks-after={} tick-delta={} timer-irqs={} requested-ticks={} guest-ms={}",
        tag,
        sample.tick_before,
        sample.tick_after,
        sample.tick_after.saturating_sub(sample.tick_before),
        sample.irqs,
        ticks,
        ticks.saturating_mul(1000) / timer::TICK_HZ
    );
    sample
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m4f gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    record_baseline();

    // Display scale rule boundaries and active selection/console font.
    let rule_ok = display::scale_for_resolution(800) == 100
        && display::scale_for_resolution(1280) == 100
        && display::scale_for_resolution(1599) == 100
        && display::scale_for_resolution(1600) == 125
        && display::scale_for_resolution(2239) == 125
        && display::scale_for_resolution(2240) == 150
        && display::scale_for_resolution(2879) == 150
        && display::scale_for_resolution(2880) == 200;
    let active_scale = display::scale_percent();
    let valid = display::valid_scale(active_scale);
    let font_scale = display::console_font_scale();
    let font_ok = (active_scale >= 200) == (font_scale == 2);
    kprintln!(
        "FORGEFRAME: m4f gate display scale={} valid={} console-font={} font-scale={} rule-check={} rule=width<1600:100,width<2240:125,width<2880:150,else:200",
        active_scale,
        yes_no(valid),
        if font_scale == 2 { "16x32" } else { "8x16" },
        font_scale,
        yes_no(rule_ok)
    );
    require(rule_ok, "display-rule", &mut passed, &mut total);
    require(valid, "display-scale-valid", &mut passed, &mut total);
    require(font_ok, "console-font-scale", &mut passed, &mut total);

    let one_shot = timer::one_shot_available();
    require(one_shot, "one-shot-available", &mut passed, &mut total);

    // Periodic timer baseline over 10 seconds of guest time (1000 ticks at
    // 100 Hz), before any process is launched and before one-shot is allowed.
    const BASELINE_TICKS: u64 = 1000;
    const DESKTOP_IDLE_TICKS: u64 = 1000;
    let (base_delta_ticks, baseline_irqs) = measure_periodic_baseline(BASELINE_TICKS);
    require(
        base_delta_ticks >= BASELINE_TICKS && baseline_irqs >= BASELINE_TICKS * 9 / 10,
        "periodic-baseline",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4f gate periodic-baseline ticks={} timer-irqs={} one-shot={} mode=periodic-forced guest-ms={}",
        base_delta_ticks,
        baseline_irqs,
        yes_no(one_shot),
        base_delta_ticks.saturating_mul(1000) / timer::TICK_HZ
    );

    // Pin the wall-clock anchor to 2026-12-17 00:00 UTC at tick 0, so tick
    // 6000 is 00:01 UTC plus the boot-configured fixed time-zone offset.
    // Start the desktop at tick 0; its startup duration varies with host
    // scheduling. After both processes block with the tick-6000 deadline
    // recorded, move the tick counter to 5850 so the idle-before-clock window
    // always has a fixed 150-tick gap before that deadline.
    crate::rtc::set_baseline_for_gate(crate::rtc::FIXED_EPOCH_SECONDS);
    timer::set_ticks_for_gate(0);
    let comp_pid = spawn_or_fail(
        "compositor",
        process::COMPOSITOR_ELF,
        "compositor.elf",
        0,
        true,
    );
    let shell_pid = spawn_or_fail(
        "desktop-shell",
        process::DESKTOP_SHELL_ELF,
        "shell.elf",
        0,
        false,
    );
    kprintln!(
        "FORGEFRAME: m4f gate spawn compositor-pid={} shell-pid={}",
        comp_pid,
        shell_pid
    );
    sched::run_until_all_blocked();
    require(sched::live_count() == 2, "live-two", &mut passed, &mut total);
    require(ipc::compositor_alive(), "compositor-alive", &mut passed, &mut total);
    require(ipc::compositor_fb_mapped(), "fb-mapped", &mut passed, &mut total);
    let clock_deadline = sched::gate_next_sleep_deadline().unwrap_or(0);
    require(
        clock_deadline == 6000,
        "clock-deadline-registered",
        &mut passed,
        &mut total,
    );
    timer::set_ticks_for_gate(5850);

    // Idle gap before the clock deadline: 20 ticks must cost about one timer
    // interrupt instead of one per tick.
    let idle_before_clock = measure_idle(20);
    let ticks_before_clock = idle_before_clock.tick_after - idle_before_clock.tick_before;
    require(
        ticks_before_clock >= 20
            && idle_before_clock.tick_after < clock_deadline
            && idle_before_clock.irqs <= 2
            && idle_before_clock.irqs * 100 <= baseline_irqs,
        "tickless-before-clock",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4f gate idle tag=before-clock ticks-before={} ticks-after={} tick-delta={} timer-irqs={} periodic-baseline-irqs={} idle-programs={} deadline={} pass={}",
        idle_before_clock.tick_before,
        idle_before_clock.tick_after,
        ticks_before_clock,
        idle_before_clock.irqs,
        baseline_irqs,
        idle_before_clock.idle_after - idle_before_clock.idle_before,
        clock_deadline,
        yes_no(idle_before_clock.irqs * 100 <= baseline_irqs)
    );

    // Run past the minute boundary. The timer must wake the shell at tick 6000
    // and the shell must register its next minute sleep deadline at 12000.
    let clock_sample = measure_idle(180);
    let next_deadline = sched::gate_next_sleep_deadline().unwrap_or(0);
    require(
        clock_sample.tick_after >= 6000
            && clock_sample.irqs <= 4
            && next_deadline == 12000,
        "clock-wake-on-time",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4f gate clock-wake ticks-before={} ticks-after={} timer-irqs={} deadline=6000 next-deadline={} pass={}",
        clock_sample.tick_before,
        clock_sample.tick_after,
        clock_sample.irqs,
        next_deadline,
        yes_no(next_deadline == 12000 && clock_sample.irqs <= 4)
    );

    // 1-second sleep probe: one-shot deadline wake and on-time tick accounting.
    let probe_pid = spawn_or_fail(
        "m4f-probe",
        process::M4F_PROBE_ELF,
        "m4f-probe.elf",
        0,
        false,
    );
    let probe_tick_before = timer::ticks();
    let probe_irqs_before = timer::timer_interrupt_count();
    sched::run_until_pid_gone(probe_pid);
    let probe_tick_after = timer::ticks();
    let probe_irqs = timer::timer_interrupt_count().saturating_sub(probe_irqs_before);
    let record = sched::history_for(probe_pid).unwrap_or_else(|| fail("probe-history"));
    let probe_delta = probe_tick_after.saturating_sub(probe_tick_before);
    let probe_ok = !record.killed && record.status == 0 && probe_delta >= 100 && probe_delta <= 130;
    require(probe_ok, "sleep-probe", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4f gate sleep-probe ticks-before={} ticks-after={} tick-delta={} timer-irqs={} exit-status={} killed={} pass={}",
        probe_tick_before,
        probe_tick_after,
        probe_delta,
        probe_irqs,
        record.status,
        yes_no(record.killed),
        yes_no(probe_ok)
    );
    sched::run_until_all_blocked();

    // Files window for desktop and shell flyout screenshots.
    let files_pid = spawn_or_fail(
        "files",
        process::M4F_FILES_ELF,
        "files.elf",
        0,
        false,
    );
    sched::run_until_all_blocked();
    require(sched::live_count() == 3, "live-three-files", &mut passed, &mut total);
    kprintln!("FORGEFRAME: m4f gate app files-pid={}", files_pid);

    phase("desktop", 300);
    phase("start", 320);
    phase("qs", 320);
    phase("notif", 320);

    // Replace the Files window with the toolkit demo for the final screenshot,
    // then prove the idle desktop is still tickless with both apps blocked.
    sched::gate_terminate_pid(files_pid);
    sched::run_until_pid_gone(files_pid);
    let demo_pid = spawn_or_fail(
        "toolkit-demo",
        process::TOOLKIT_DEMO_ELF,
        "toolkit-demo.elf",
        0,
        false,
    );
    sched::run_until_all_blocked();
    kprintln!("FORGEFRAME: m4f gate app toolkit-pid={}", demo_pid);
    phase("toolkit", 320);

    // Same 10-second guest interval as the periodic baseline, now with the
    // tickless idle path active on the desktop.
    let idle_final = measure_idle_with_markers("desktop", DESKTOP_IDLE_TICKS);
    let final_delta = idle_final.tick_after - idle_final.tick_before;
    let final_ok = final_delta >= DESKTOP_IDLE_TICKS
        && final_delta <= DESKTOP_IDLE_TICKS + 2
        && idle_final.irqs <= 2
        && idle_final.irqs >= 1
        && idle_final.irqs * 100 <= baseline_irqs;
    require(final_ok, "tickless-idle-desktop", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4f gate idle tag=desktop ticks-before={} ticks-after={} tick-delta={} timer-irqs={} periodic-baseline-irqs={} ratio={}:1 idle-programs={} pass={}",
        idle_final.tick_before,
        idle_final.tick_after,
        final_delta,
        idle_final.irqs,
        baseline_irqs,
        baseline_irqs / idle_final.irqs.max(1),
        idle_final.idle_after - idle_final.idle_before,
        yes_no(final_ok)
    );
    phase("final", 120);

    sched::run_until_all_blocked();
    sched::gate_terminate_all();
    sched::run_until_no_live();
    check_no_leak("final", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: M4F PASS checks={}/{} scale={} one-shot={} periodic-baseline-irqs={} tickless-idle-irqs={}",
        passed,
        total,
        active_scale,
        yes_no(one_shot),
        baseline_irqs,
        idle_final.irqs
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M4F_EXIT_CODE) }
}
