//! Milestone 4C desktop shell gate: taskbar, Start menu, Quick Settings,
//! notifications, clock, running-app taskbar actions, child reaping, idle
//! blocking and no leaks.
//!
//! The host harness drives QMP mouse/keyboard and captures real screenshots
//! during the phase markers logged here.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M4C_EXIT_CODE};
use crate::heap;
use crate::input;
use crate::ipc;
use crate::kprintln;
use crate::memory::frames;
use crate::process;
use crate::ps2mouse;
use crate::sched::{self, SpawnError};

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
    kprintln!("FORGEFRAME: FATAL: m4c gate failed check={}", what);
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
        "FORGEFRAME: m4c gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={}",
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
        "FORGEFRAME: m4c gate no-leak label={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass={}",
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
            kprintln!("FORGEFRAME: m4c spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m4c spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn phase(name: &str, ticks: u64) {
    kprintln!("FORGEFRAME: m4c gate phase={}", name);
    sched::run_for_ticks(ticks);
}

fn idle_check(tag: &str, passed: &mut u32, total: &mut u32) {
    let halts_before = sched::idle_halt_count();
    let ready_before = sched::ready_count();
    let input_before = input::pending_count();
    kprintln!("FORGEFRAME: m4c gate idle-begin tag={}", tag);
    let (tick_before, tick_after, halts) = sched::idle_task_until_ticks(20);
    let halts_after = sched::idle_halt_count();
    let ready_after = sched::ready_count();
    let input_after = input::pending_count();
    require(
        tick_after > tick_before && halts > 0 && halts_after > halts_before,
        "idle-halts",
        passed,
        total,
    );
    require(
        ready_before == 0 && ready_after == 0 && input_before == 0 && input_after == 0,
        "idle-no-runnable-work",
        passed,
        total,
    );
    kprintln!(
        "FORGEFRAME: m4c gate idle tag={} ticks-before={} ticks-after={} halts={} idle-halts-before={} idle-halts-after={} ready-before={} ready-after={} input-pending={} action=idle-halt",
        tag,
        tick_before,
        tick_after,
        halts,
        halts_before,
        halts_after,
        ready_before,
        ready_after,
        input_after
    );
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m4c gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    record_baseline();

    let comp_pid = spawn_or_fail(
        "compositor",
        process::COMPOSITOR_ELF,
        "compositor.elf",
        1,
        true,
    );
    let shell_pid = spawn_or_fail(
        "desktop-shell",
        process::DESKTOP_SHELL_ELF,
        "shell.elf",
        0,
        false,
    );
    let demo_a = spawn_or_fail("demo-a", process::TOOLKIT_DEMO_ELF, "toolkit-demo.elf", 0, false);
    let demo_b = spawn_or_fail("demo-b", process::TOOLKIT_DEMO_ELF, "toolkit-demo.elf", 0, false);
    let demo_c = spawn_or_fail("demo-c", process::TOOLKIT_DEMO_ELF, "toolkit-demo.elf", 0, false);
    let demo_d = spawn_or_fail("demo-d", process::TOOLKIT_DEMO_ELF, "toolkit-demo.elf", 0, false);
    kprintln!(
        "FORGEFRAME: m4c gate spawn compositor-pid={} shell-pid={} demo-pids={},{},{},{}",
        comp_pid,
        shell_pid,
        demo_a,
        demo_b,
        demo_c,
        demo_d
    );

    sched::run_until_all_blocked();
    require(sched::live_count() == 6, "live-six", &mut passed, &mut total);
    require(ipc::compositor_alive(), "compositor-alive", &mut passed, &mut total);
    require(ipc::compositor_fb_mapped(), "fb-mapped", &mut passed, &mut total);
    require(input::desktop_mode(), "desktop-input-mode", &mut passed, &mut total);
    require(input::pushed_count() == 0, "no-input-before-host", &mut passed, &mut total);
    require(
        ps2mouse::sync_error_count() == 0,
        "mouse-no-sync-errors-before-host",
        &mut passed,
        &mut total,
    );

    idle_check("initial", &mut passed, &mut total);

    let client_pid = spawn_or_fail(
        "m4c-test-client",
        process::M4C_TEST_CLIENT_ELF,
        "m4c-test-client.elf",
        0,
        false,
    );
    kprintln!("FORGEFRAME: m4c gate test-client pid={}", client_pid);
    sched::run_until_pid_gone(client_pid);
    let record = sched::history_for(client_pid).unwrap_or_else(|| fail("client-history"));
    require(
        !record.killed && record.status == 0,
        "test-client-exit-zero",
        &mut passed,
        &mut total,
    );
    sched::run_until_all_blocked();
    require(sched::live_count() == 6, "live-six-after-client", &mut passed, &mut total);

    // Host-driven phases.
    phase("desktop", 250);
    phase("start", 300);
    phase("filter", 350);
    phase("launch", 400);
    phase("files-focus", 300);
    phase("files-minimize", 300);
    phase("files-restore", 300);
    phase("files-chrome", 3600);
    phase("start-escape", 300);
    phase("start-outside", 300);
    phase("win-toggle", 350);
    phase("qs-open", 650);
    phase("qs-keys", 500);
    phase("launch-fail", 350);
    phase("notif-panel", 700);
    phase("notif-keys", 500);
    phase("panel-focus", 300);
    phase("taskbar-action", 350);
    phase("files-quit", 500);
    phase("final-shot", 300);
    phase("chrome-close", 500);

    sched::run_until_all_blocked();
    // Files exited and the chrome-close phase closed one toolkit demo window,
    // so the compositor, shell and three demo processes remain live.
    require(sched::live_count() == 5, "live-five-after-files-exit", &mut passed, &mut total);
    require(sched::zombie_count() == 0, "no-zombies-after-reap", &mut passed, &mut total);
    require(ipc::compositor_alive(), "compositor-alive-final", &mut passed, &mut total);
    require(input::dropped_count() == 0, "input-ring-no-drops", &mut passed, &mut total);
    require(ps2mouse::packet_count() > 0, "mouse-packets-decoded", &mut passed, &mut total);
    require(
        ps2mouse::sync_error_count() == 0,
        "mouse-live-sync-errors-zero",
        &mut passed,
        &mut total,
    );

    idle_check("final", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: m4c gate input pushed={} dropped={} ring-pending={} mouse-packets={} sync-errors={} overflow-errors={} wheel={}",
        input::pushed_count(),
        input::dropped_count(),
        input::pending_count(),
        ps2mouse::packet_count(),
        ps2mouse::sync_error_count(),
        ps2mouse::overflow_error_count(),
        yes_no(ps2mouse::wheel_supported())
    );

    sched::gate_terminate_all();
    sched::run_until_no_live();
    check_no_leak("final", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: M4C PASS checks={}/{} compositor-pid={} shell-pid={} client-pid={}",
        passed,
        total,
        comp_pid,
        shell_pid,
        client_pid
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M4C_EXIT_CODE) }
}
