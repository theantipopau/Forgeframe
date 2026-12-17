//! Milestone 4B gate: PS/2 mouse IRQ12 input, compositor focus/z-order,
//! software cursor, drag, keyboard routing/isolation, sync-loss recovery,
//! 1920x1080 shared buffers, dynamic system-wide SHM limit and no leaks.
//!
//! The gate logs phase markers and runs the scheduler while the host harness
//! sends real QMP `input-send-event` mouse, button and key events. The host
//! captures a real screenshot after the drag phase and checks pixels.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M4B_EXIT_CODE};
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
    kprintln!("FORGEFRAME: FATAL: m4b gate failed check={}", what);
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
        "FORGEFRAME: m4b gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={}",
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
        "FORGEFRAME: m4b gate no-leak label={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass={}",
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
            kprintln!("FORGEFRAME: m4b spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m4b spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn phase(name: &str, ticks: u64) {
    kprintln!("FORGEFRAME: m4b gate phase={}", name);
    sched::run_for_ticks(ticks);
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m4b gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    record_baseline();

    let comp_pid = spawn_or_fail(
        "compositor",
        process::COMPOSITOR_ELF,
        "compositor.elf",
        0,
        true,
    );
    let demo_a = spawn_or_fail("demo-a", process::DEMO_ELF, "demo.elf", 0, false);
    let demo_b = spawn_or_fail("demo-b", process::DEMO_ELF, "demo.elf", 1, false);
    kprintln!(
        "FORGEFRAME: m4b gate spawn compositor-pid={} demo-a-pid={} demo-b-pid={}",
        comp_pid,
        demo_a,
        demo_b
    );

    sched::run_until_all_blocked();
    require(sched::live_count() == 3, "live-three", &mut passed, &mut total);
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

    let halts_before = sched::idle_halt_count();
    let ready_before = sched::ready_count();
    let input_before = input::pending_count();
    kprintln!("FORGEFRAME: m4b gate idle-begin");
    let (tick_before, tick_after, halts) = sched::idle_task_until_ticks(20);
    let halts_after = sched::idle_halt_count();
    let ready_after = sched::ready_count();
    let input_after = input::pending_count();
    require(
        tick_after > tick_before && halts > 0 && halts_after > halts_before,
        "idle-halts",
        &mut passed,
        &mut total,
    );
    require(
        ready_before == 0 && ready_after == 0 && input_before == 0 && input_after == 0,
        "idle-no-runnable-work",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4b gate idle ticks-before={} ticks-after={} halts={} idle-halts-before={} idle-halts-after={} ready-before={} ready-after={} input-pending={} action=idle-halt",
        tick_before,
        tick_after,
        halts,
        halts_before,
        halts_after,
        ready_before,
        ready_after,
        input_after
    );

    // Phase 1: host moves the cursor to window A's title bar (250,114).
    phase("move", 200);
    // Phase 2: host clicks A's title bar; A is focused and raised.
    phase("click-a", 120);
    // Phase 3: host sends key 'a'; only focused A must receive it.
    phase("key-a", 120);
    // Phase 4: host moves to B's title bar (690,314) and clicks; B is focused.
    phase("click-b", 240);
    // Phase 5: host sends key 'b'; only focused B must receive it.
    phase("key-b", 120);
    // Phase 5b: host sends Alt+F; the non-shortcut chord reaches focused B.
    phase("alt-f", 160);
    // Phase 6: host sends Alt+Tab; focus cycles back to A.
    phase("alt-tab", 120);
    // Phase 7: host sends Win+D; desktop is shown.
    phase("win-d", 120);
    // Phase 8: host sends Win+D again; windows are restored.
    phase("restore", 120);
    // Phase 9: host moves the cursor to both screen edges to prove clamping.
    phase("clamp", 500);
    // Phase 10: host drags A by its title bar to top-left (360,560).
    phase("drag", 600);

    kprintln!("FORGEFRAME: m4b gate screenshot-ready");
    sched::run_for_ticks(100);
    kprintln!("FORGEFRAME: m4b gate screenshot-done");

    require(ipc::compositor_alive(), "compositor-alive-after-input", &mut passed, &mut total);
    require(input::pushed_count() > 0, "input-events-pushed", &mut passed, &mut total);
    require(input::dropped_count() == 0, "input-ring-no-drops", &mut passed, &mut total);
    require(ps2mouse::packet_count() > 0, "mouse-packets-decoded", &mut passed, &mut total);
    require(
        ps2mouse::sync_error_count() == 0,
        "mouse-live-sync-errors-zero",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4b gate input pushed={} dropped={} ring-pending={} mouse-packets={} sync-errors={} overflow-errors={} wheel={}",
        input::pushed_count(),
        input::dropped_count(),
        input::pending_count(),
        ps2mouse::packet_count(),
        ps2mouse::sync_error_count(),
        ps2mouse::overflow_error_count(),
        yes_no(ps2mouse::wheel_supported())
    );

    // Mouse sync-loss recovery: feed an invalid byte and valid packets to the
    // parser without faulting, then confirm recovery and packet decoding.
    let sync_ok = ps2mouse::run_sync_loss_probe();
    require(sync_ok, "mouse-sync-loss-recovery", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m4b gate sync-loss sync-errors-added=2 recovered-packets=2 fault=no probe={} pass={}",
        yes_no(sync_ok),
        yes_no(sync_ok)
    );

    // Buffer-limit and non-compositor input-isolation probe.
    let probe_pid = spawn_or_fail(
        "m4b-probe",
        process::M4B_PROBE_ELF,
        "m4b-probe.elf",
        0,
        false,
    );
    sched::run_until_pid_gone(probe_pid);
    let record = sched::history_for(probe_pid).unwrap_or_else(|| fail("probe-history"));
    require(
        !record.killed && record.status == 0,
        "probe-exit-zero",
        &mut passed,
        &mut total,
    );
    require(ipc::compositor_alive(), "compositor-alive-after-probe", &mut passed, &mut total);

    sched::gate_terminate_all();
    sched::run_until_no_live();
    check_no_leak("final", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: M4B PASS checks={}/{} compositor-pid={} demo-a-pid={} demo-b-pid={} probe-pid={}",
        passed,
        total,
        comp_pid,
        demo_a,
        demo_b,
        probe_pid
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M4B_EXIT_CODE) }
}
