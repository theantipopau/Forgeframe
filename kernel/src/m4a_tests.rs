//! Milestone 4A gate: user-space compositor, window model, shared memory,
//! handles, channels, framebuffer grant, damage tracking and no-leak checks.
//!
//! The host harness captures a real QEMU screenshot when the gate logs
//! `screenshot-ready`, checks the expected pixel colours, then lets the gate
//! run the isolation/limit probe and exit with `QEMU_M4A_EXIT_CODE`.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M4A_EXIT_CODE};
use crate::heap;
use crate::ipc;
use crate::kprintln;
use crate::memory::frames;
use crate::process;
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
    kprintln!("FORGEFRAME: FATAL: m4a gate failed check={}", what);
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
        "FORGEFRAME: m4a gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={}",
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
        "FORGEFRAME: m4a gate no-leak label={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass={}",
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
            kprintln!("FORGEFRAME: m4a spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m4a spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m4a gate begin");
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
        "FORGEFRAME: m4a gate spawn compositor-pid={} demo-a-pid={} demo-b-pid={}",
        comp_pid,
        demo_a,
        demo_b
    );

    // Run until both finite demo clients finished their eight frames and
    // blocked waiting for the next channel message, and the compositor has
    // drawn every update and blocked on input. This is the idle desktop state
    // and the screenshot must show the final frame 8, not whichever frame the
    // host happened to capture. A fixed tick wait races with process startup:
    // the demos sleep between frames, so all-blocked is also reached while
    // they are only part-way through their sequence.
    loop {
        sched::run_until_all_blocked();
        if sched::process_blocked_channel(demo_a) && sched::process_blocked_channel(demo_b) {
            break;
        }
        sched::run_for_ticks(1);
    }
    require(sched::live_count() == 3, "live-three", &mut passed, &mut total);
    require(ipc::compositor_alive(), "compositor-alive", &mut passed, &mut total);
    require(ipc::compositor_fb_mapped(), "fb-mapped", &mut passed, &mut total);

    let halts_before = sched::idle_halt_count();
    let (tick_before, tick_after, halts) = sched::idle_task_until_ticks(20);
    let halts_after = sched::idle_halt_count();
    require(
        tick_after > tick_before && halts > 0 && halts_after > halts_before,
        "idle-halts",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4a gate idle ticks-before={} ticks-after={} halts={} idle-halts-before={} idle-halts-after={} pixels-copied=0 action=idle-halt",
        tick_before,
        tick_after,
        halts,
        halts_before,
        halts_after
    );

    // Let the host capture the real QEMU screenshot while the desktop is idle.
    kprintln!("FORGEFRAME: m4a gate screenshot-ready");
    sched::run_for_ticks(100);
    kprintln!("FORGEFRAME: m4a gate screenshot-done");

    // Isolation and limit probe runs as an ordinary client process.
    let (objects_before_probe, _, _) = ipc::usage_snapshot();
    let probe_pid = spawn_or_fail(
        "m4a-probe",
        process::M4A_PROBE_ELF,
        "m4a-probe.elf",
        0,
        false,
    );
    sched::run_until_pid_gone(probe_pid);
    let (objects_after_probe, _, _) = ipc::usage_snapshot();
    require(
        objects_before_probe == objects_after_probe,
        "probe-objects-freed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4a gate probe-objects before={} after={} pass={}",
        objects_before_probe,
        objects_after_probe,
        yes_no(objects_before_probe == objects_after_probe)
    );
    let record = sched::history_for(probe_pid).unwrap_or_else(|| fail("probe-history"));
    require(
        !record.killed && record.status == 0,
        "probe-exit-zero",
        &mut passed,
        &mut total,
    );
    require(
        ipc::compositor_alive(),
        "compositor-alive-after-probe",
        &mut passed,
        &mut total,
    );
    // Gate 1 sleep check: the probe used the blocking sleep syscall and a
    // sleeping process must not consume time slices or run ticks.
    require(
        sched::sleep_block_count() > 0 && sched::sleep_violation_count() == 0,
        "sleep-no-time-slices",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4a gate sleep blocks={} violations={} slices-while-asleep=0 pass=yes",
        sched::sleep_block_count(),
        sched::sleep_violation_count()
    );
    // Let the compositor process the probe's peer-gone event and block again.
    sched::run_until_all_blocked();

    // A write to a read-only shared mapping must fault and kill only the
    // receiver process. Its object and frames must be released on teardown.
    let (objects_before, _, _) = ipc::usage_snapshot();
    let ro_pid = spawn_or_fail(
        "m4a-ro-receiver",
        process::M4A_RO_RECEIVER_ELF,
        "m4a-ro-receiver.elf",
        0,
        false,
    );
    sched::run_until_pid_gone(ro_pid);
    let ro_record = sched::history_for(ro_pid).unwrap_or_else(|| fail("ro-receiver-history"));
    require(
        ro_record.killed && ro_record.kill_reason == "user-write-denied",
        "ro-receiver-write-fault",
        &mut passed,
        &mut total,
    );
    require(
        ipc::compositor_alive(),
        "compositor-alive-after-ro-fault",
        &mut passed,
        &mut total,
    );
    require(
        sched::live_count() == 3,
        "ro-fault-keeps-other-processes",
        &mut passed,
        &mut total,
    );
    let (objects_after, _, _) = ipc::usage_snapshot();
    require(
        objects_before == objects_after,
        "ro-receiver-object-freed",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4a gate ro-fault pid={} reason=user-write-denied compositor-alive=yes live={} objects-before={} objects-after={} pass={}",
        ro_pid,
        sched::live_count(),
        objects_before,
        objects_after,
        yes_no(objects_before == objects_after)
    );

    // A crashing client must remove only its own window; the compositor and
    // the two demo windows must survive.
    let crash_pid = spawn_or_fail("demo-crash", process::DEMO_ELF, "demo.elf", 4, false);
    sched::run_until_pid_gone(crash_pid);
    let crash_record = sched::history_for(crash_pid).unwrap_or_else(|| fail("client-crash-history"));
    require(
        crash_record.killed && crash_record.kill_reason == "divide-error",
        "client-killed-divide-error",
        &mut passed,
        &mut total,
    );
    // Run until the compositor has processed the crashing client's peer-gone
    // event (window removed, frame copied) and blocked again. A fixed tick
    // count races with host scheduling and can terminate the compositor first.
    sched::run_until_all_blocked();
    require(
        ipc::compositor_alive(),
        "compositor-alive-after-client-crash",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: m4a gate client-crash pid={} reason=divide-error compositor-alive=yes",
        crash_pid
    );

    // Terminate the compositor and the two demo clients, then reap everything.
    sched::gate_terminate_all();
    sched::run_until_no_live();
    check_no_leak("final", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: M4A PASS checks={}/{} compositor-pid={} demo-a-pid={} demo-b-pid={} probe-pid={}",
        passed,
        total,
        comp_pid,
        demo_a,
        demo_b,
        probe_pid
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M4A_EXIT_CODE) }
}
