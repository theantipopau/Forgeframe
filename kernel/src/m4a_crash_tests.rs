//! Milestone 4A crash gate: the compositor faults while it owns the screen.
//!
//! The kernel must contain the fault, take the framebuffer back, redraw the
//! text console and log why. The host harness captures a real QEMU screenshot
//! after the crash and checks that the screen shows the kernel console, not the
//! desktop.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M4A_CRASH_EXIT_CODE};
use crate::framebuffer;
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
    kprintln!("FORGEFRAME: FATAL: m4a crash gate failed check={}", what);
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
        "FORGEFRAME: m4a crash baseline frames-allocated={} free-frames={} heap-in-use-bytes={}",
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
        "FORGEFRAME: m4a crash no-leak label={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass={}",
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
            kprintln!("FORGEFRAME: m4a crash spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m4a crash spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m4a crash gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    record_baseline();

    // Arm the kernel text console and draw a known line before the compositor
    // takes the screen, so the restore path has content to redraw.
    framebuffer::terminal_arm();
    framebuffer::terminal_note_input();
    for byte in b"FORGEFRAME CONSOLE BEFORE COMPOSITOR\r\n" {
        framebuffer::terminal_user_byte(*byte);
    }
    require(
        !framebuffer::console_is_suspended(),
        "console-active-before",
        &mut passed,
        &mut total,
    );

    let comp_pid = spawn_or_fail(
        "compositor",
        process::COMPOSITOR_ELF,
        "compositor.elf",
        2,
        true,
    );
    let demo_a = spawn_or_fail("demo-a", process::DEMO_ELF, "demo.elf", 2, false);
    let demo_b = spawn_or_fail("demo-b", process::DEMO_ELF, "demo.elf", 3, false);
    kprintln!(
        "FORGEFRAME: m4a crash spawn compositor-pid={} demo-a-pid={} demo-b-pid={}",
        comp_pid,
        demo_a,
        demo_b
    );

    // The compositor crashes on purpose after 300 ticks of handling frames.
    sched::run_until_pid_gone(comp_pid);
    let record = sched::history_for(comp_pid).unwrap_or_else(|| fail("compositor-history"));
    require(
        record.killed && record.kill_reason == "divide-error",
        "compositor-killed-divide-error",
        &mut passed,
        &mut total,
    );
    require(
        !ipc::compositor_alive(),
        "compositor-not-alive",
        &mut passed,
        &mut total,
    );
    require(
        !framebuffer::console_is_suspended(),
        "console-restored",
        &mut passed,
        &mut total,
    );

    kprintln!("FORGEFRAME: m4a crash screenshot-ready");
    sched::run_for_ticks(100);
    kprintln!("FORGEFRAME: m4a crash screenshot-done");

    // The demo clients either exited with -5 after the compositor died or are
    // still blocked; terminate any survivors and reap everything.
    sched::gate_terminate_all();
    sched::run_until_no_live();
    check_no_leak("final", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: M4A CRASH PASS checks={}/{} compositor-pid={} demo-a-pid={} demo-b-pid={}",
        passed,
        total,
        comp_pid,
        demo_a,
        demo_b
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M4A_CRASH_EXIT_CODE) }
}
