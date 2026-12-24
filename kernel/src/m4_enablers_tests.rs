//! Milestone 4V visual-enablers gate (kernel slices 1-3).
//!
//! Proves, in one boot: PAT write-combining is active and the compositor
//! framebuffer is mapped WC; the high-resolution clock reports a valid source
//! and advances; the pacing probe completes 120 frames at 16.667 ms on
//! nanosecond deadlines; anonymous memory maps zeroed RW NX pages, refuses at
//! the per-process cap and at the system cap (4096 pages across four holders),
//! unmaps cleanly, and frees frames on exit and on fault; the idle desktop
//! still costs 1..=2 timer interrupts over 10 seconds; and every frame, heap
//! byte and process-table slot returns to the boot baseline.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::anon;
use crate::arch::x86_64::{qemu_test_exit, QEMU_M4V_ENABLERS_EXIT_CODE};
use crate::heap;
use crate::ipc;
use crate::kprintln;
use crate::memory::frames;
use crate::pat;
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
    kprintln!("FORGEFRAME: FATAL: m4v enablers gate failed check={}", what);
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
        "FORGEFRAME: m4v gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={}",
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
    let anon_ok = anon::system_used_pages() == 0;
    require(free_ok, "no-frame-leak", passed, total);
    require(heap_ok, "no-heap-leak", passed, total);
    require(table_ok, "table-empty", passed, total);
    require(anon_ok, "anon-empty", passed, total);
    kprintln!(
        "FORGEFRAME: m4v gate no-leak label={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} anon-used={} live={} zombies={} table-occupied={} pass={}",
        label,
        stats.free,
        base_free,
        yes_no(free_ok),
        stats.allocated,
        base_alloc,
        heap_now.in_use_bytes,
        base_heap,
        yes_no(heap_ok),
        anon::system_used_pages(),
        sched::live_count(),
        sched::zombie_count(),
        sched::occupied_count(),
        yes_no(free_ok && heap_ok && table_ok && anon_ok)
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
            kprintln!("FORGEFRAME: m4v spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m4v spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m4v enablers gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    record_baseline();

    // Slice 1: PAT write-combining is enabled (or the logged fallback is in
    // force) before the compositor maps the framebuffer.
    let pat_ok = pat::write_combining_ready();
    require(pat_ok, "pat-wc-ready", &mut passed, &mut total);

    // Slice 2: clock source must be one of the documented values: 1 invariant
    // TSC (calibrated against PIT channel 2) or 2 ticks (10 ms resolution).
    let clock_source = timer::clock_source();
    let clock_hz = timer::clock_hz();
    let clock_ok = (clock_source == timer::CLOCK_SOURCE_TSC || clock_source == timer::CLOCK_SOURCE_TICKS)
        && clock_hz > 0
        && (clock_source != timer::CLOCK_SOURCE_TICKS || clock_hz == timer::TICK_HZ);
    require(clock_ok, "clock-source-valid", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate clock source={} hz={} pat-wc={}",
        clock_source,
        clock_hz,
        yes_no(pat_ok)
    );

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
        "FORGEFRAME: m4v gate spawn compositor-pid={} shell-pid={}",
        comp_pid,
        shell_pid
    );
    sched::run_until_all_blocked();
    require(sched::live_count() == 2, "live-two", &mut passed, &mut total);
    require(ipc::compositor_alive(), "compositor-alive", &mut passed, &mut total);
    require(ipc::compositor_fb_mapped(), "fb-mapped", &mut passed, &mut total);
    let fb_wc = ipc::compositor_fb_wc();
    require(fb_wc, "fb-write-combining", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate fb cache={} pat-wc={} pass={}",
        if fb_wc { "wc" } else { "uncached" },
        yes_no(pat_ok),
        yes_no(fb_wc)
    );

    // Clock advances monotonically across two ticks with the desktop idle.
    let clock_before = timer::clock_ns();
    sched::run_for_ticks(2);
    let clock_after = timer::clock_ns();
    let clock_advances = clock_after > clock_before;
    require(clock_advances, "clock-advances", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate clock-advance before-ns={} after-ns={} delta-ns={} source={} pass={}",
        clock_before,
        clock_after,
        clock_after.saturating_sub(clock_before),
        clock_source,
        yes_no(clock_advances)
    );
    sched::run_until_all_blocked();

    // Slice 2 pacing probe: 120 frames at 16.667 ms on nanosecond deadlines.
    let pace_pid = spawn_or_fail(
        "m4v-pace",
        process::M4V_PACE_ELF,
        "m4v-pace.elf",
        0,
        false,
    );
    sched::run_until_pid_gone(pace_pid);
    let pace_record = sched::history_for(pace_pid).unwrap_or_else(|| fail("pace-history"));
    let pace_ok = !pace_record.killed && pace_record.status == 0;
    require(pace_ok, "pace-probe", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate pace exit-status={} killed={} clock-source={} pass={}",
        pace_record.status,
        yes_no(pace_record.killed),
        clock_source,
        yes_no(pace_ok)
    );
    sched::run_until_all_blocked();

    // Slice 3 anon probe: zeroed pages, per-process cap, unmap, reuse, and
    // exit with 48 pages live (the kernel release path must free them).
    let anon_pid = spawn_or_fail(
        "m4v-anon",
        process::M4V_ANON_ELF,
        "m4v-anon.elf",
        0,
        false,
    );
    sched::run_until_pid_gone(anon_pid);
    let anon_record = sched::history_for(anon_pid).unwrap_or_else(|| fail("anon-history"));
    let anon_ok = !anon_record.killed && anon_record.status == 0;
    let exit_released = anon::system_used_pages() == 0;
    require(anon_ok, "anon-probe", &mut passed, &mut total);
    require(exit_released, "anon-exit-release", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate anon exit-status={} killed={} system-used={} released={} pass={}",
        anon_record.status,
        yes_no(anon_record.killed),
        anon::system_used_pages(),
        yes_no(exit_released),
        yes_no(anon_ok && exit_released)
    );

    // Fault with 8 pages live: the process is killed and teardown frees them.
    let fault_pid = spawn_or_fail(
        "m4v-anon-fault",
        process::M4V_ANON_ELF,
        "m4v-anon.elf",
        3,
        false,
    );
    sched::run_until_pid_gone(fault_pid);
    let fault_record = sched::history_for(fault_pid).unwrap_or_else(|| fail("fault-history"));
    let fault_released = anon::system_used_pages() == 0;
    let fault_ok = fault_record.killed && fault_released;
    require(fault_ok, "anon-fault-release", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate anon-fault killed={} reason={} system-used={} released={} pass={}",
        yes_no(fault_record.killed),
        fault_record.kill_reason,
        anon::system_used_pages(),
        yes_no(fault_released),
        yes_no(fault_ok)
    );
    sched::run_until_all_blocked();

    // System cap: four holders each map the 1024-page per-process cap; the
    // fifth process must be refused with -11 at the 4096-page system cap.
    let mut holders = [0u64; 4];
    let mut holder_index = 0usize;
    while holder_index < 4 {
        holders[holder_index] = spawn_or_fail(
            "m4v-anon-holder",
            process::M4V_ANON_ELF,
            "m4v-anon.elf",
            1,
            false,
        );
        holder_index += 1;
    }
    sched::run_until_all_blocked();
    let holders_live = sched::live_count() == 6;
    let held_pages = anon::system_used_pages();
    require(holders_live, "holders-live", &mut passed, &mut total);
    require(held_pages == 4096, "holders-system-cap", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate anon-holders live={} system-used={} system-cap={} pass={}",
        sched::live_count(),
        held_pages,
        anon::ANON_MAX_PAGES_SYSTEM,
        yes_no(holders_live && held_pages == 4096)
    );
    let syscap_pid = spawn_or_fail(
        "m4v-anon-syscap",
        process::M4V_ANON_ELF,
        "m4v-anon.elf",
        2,
        false,
    );
    sched::run_until_pid_gone(syscap_pid);
    let syscap_record = sched::history_for(syscap_pid).unwrap_or_else(|| fail("syscap-history"));
    let syscap_ok = !syscap_record.killed
        && syscap_record.status == 0
        && anon::system_used_pages() == 4096;
    require(syscap_ok, "anon-system-cap-refusal", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate anon-syscap exit-status={} killed={} system-used={} refused=yes pass={}",
        syscap_record.status,
        yes_no(syscap_record.killed),
        anon::system_used_pages(),
        yes_no(syscap_ok)
    );
    let mut kill_index = 0usize;
    while kill_index < 4 {
        sched::gate_terminate_pid(holders[kill_index]);
        sched::run_until_pid_gone(holders[kill_index]);
        kill_index += 1;
    }
    sched::run_until_all_blocked();
    let holders_released = anon::system_used_pages() == 0 && sched::live_count() == 2;
    require(holders_released, "holders-release", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate anon-holders-release live={} system-used={} pass={}",
        sched::live_count(),
        anon::system_used_pages(),
        yes_no(holders_released)
    );

    // Tickless idle desktop: 10 seconds must cost 1..=2 timer interrupts.
    let tick_before = timer::ticks();
    let (idle_before, _running_before, irqs_before) = timer::tickless_stats();
    sched::run_for_ticks(1000);
    let tick_after = timer::ticks();
    let (idle_after, _running_after, irqs_after) = timer::tickless_stats();
    let tick_delta = tick_after.saturating_sub(tick_before);
    let irqs = irqs_after.saturating_sub(irqs_before);
    let idle_ok = tick_delta >= 1000 && tick_delta <= 1002 && irqs >= 1 && irqs <= 2;
    require(idle_ok, "idle-desktop-1-irq-in-10s", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4v gate idle ticks-before={} ticks-after={} tick-delta={} timer-irqs={} idle-programs={} pass={}",
        tick_before,
        tick_after,
        tick_delta,
        irqs,
        idle_after.saturating_sub(idle_before),
        yes_no(idle_ok)
    );

    sched::run_until_all_blocked();
    sched::gate_terminate_all();
    sched::run_until_no_live();
    check_no_leak("final", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: M4V-ENABLERS PASS checks={}/{} pat-wc={} fb-cache={} clock-source={} clock-hz={} idle-irqs={}",
        passed,
        total,
        yes_no(pat_ok),
        if fb_wc { "wc" } else { "uncached" },
        clock_source,
        clock_hz,
        irqs
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M4V_ENABLERS_EXIT_CODE) }
}
