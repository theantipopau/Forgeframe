//! Milestone 3B: shell restart supervisor.
//!
//! The kernel starts the user-space shell through the M2B ELF loader, waits
//! for it to exit or fault, logs the reason, checks that frames and heap
//! returned to the supervisor's baseline, and starts a fresh shell. After
//! [`MAX_SHELL_RESTARTS`] restarts the loop stops so a crash loop cannot spin
//! forever. This is the first small step towards the server edition's service
//! supervisor.

use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
use crate::heap;
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
use crate::kprintln;
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
use crate::memory::frames;
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
use crate::process;
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
use crate::sched;

/// Documented maximum number of fresh shell launches after the first one.
pub const MAX_SHELL_RESTARTS: u64 = 3;
/// Documented maximum shell command line length in bytes (user shell).
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
pub const SHELL_MAX_LINE_BYTES: usize = 64;

static SHELL_RESTARTS: AtomicU64 = AtomicU64::new(0);
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
static SHELL_TERMINATIONS: AtomicU64 = AtomicU64::new(0);
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
static LEAK_FAILURES: AtomicU64 = AtomicU64::new(0);

#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub struct SupervisorSummary {
    pub restarts: u64,
    pub terminations: u64,
    pub leak_failures: u64,
    pub baseline_free_frames: u64,
    pub baseline_allocated_frames: u64,
    pub baseline_heap_in_use: u64,
}

#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
fn fatal(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m3b supervisor {}", what);
    crate::arch::x86_64::halt_forever()
}

pub fn restarts() -> u64 {
    SHELL_RESTARTS.load(Ordering::SeqCst)
}

pub fn max_restarts() -> u64 {
    MAX_SHELL_RESTARTS
}

#[cfg(feature = "m3b-gate-test")]
pub fn terminations() -> u64 {
    SHELL_TERMINATIONS.load(Ordering::SeqCst)
}

#[cfg(feature = "m3b-gate-test")]
pub fn leak_failures() -> u64 {
    LEAK_FAILURES.load(Ordering::SeqCst)
}

/// Run the shell supervisor until the restart limit is reached.
#[cfg(any(feature = "m3b-gate-test", not(feature = "qemu-test-exit")))]
pub fn supervise() -> SupervisorSummary {
    #[cfg(not(feature = "qemu-test-exit"))]
    crate::framebuffer::terminal_arm();
    #[allow(unused_mut)]
    let mut desktop_live = 0u64;
    #[cfg(feature = "m4a-desktop")]
    if crate::limine::desktop_profile_requested() {
        let comp = match sched::spawn_compositor(
            "compositor",
            process::COMPOSITOR_ELF,
            "compositor.elf",
            0,
            0,
        ) {
            Ok(pid) => pid,
            Err(_) => fatal("compositor spawn failed"),
        };
        let desktop_shell = match sched::spawn(
            "desktop-shell",
            process::DESKTOP_SHELL_ELF,
            "shell.elf",
            0,
            0,
        ) {
            Ok(pid) => pid,
            Err(_) => fatal("desktop shell spawn failed"),
        };
        let toolkit_demo = match sched::spawn(
            "toolkit-demo",
            process::TOOLKIT_DEMO_ELF,
            "toolkit-demo.elf",
            0,
            0,
        ) {
            Ok(pid) => pid,
            Err(_) => fatal("toolkit-demo spawn failed"),
        };
        desktop_live = sched::live_count();
        kprintln!(
            "FORGEFRAME: m4a desktop start profile=desktop compositor-pid={} shell-pid={} toolkit-demo-pid={} live={}",
            comp,
            desktop_shell,
            toolkit_demo,
            desktop_live
        );
    }
    let Some(stats) = frames::stats() else {
        fatal("frame stats unavailable");
    };
    let heap_baseline = heap::stats();
    let baseline_free = stats.free;
    let baseline_allocated = stats.allocated;
    let baseline_heap = heap_baseline.in_use_bytes;
    SHELL_RESTARTS.store(0, Ordering::SeqCst);
    SHELL_TERMINATIONS.store(0, Ordering::SeqCst);
    LEAK_FAILURES.store(0, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m3b supervisor start shell=m3b.elf max-restarts={} max-line-bytes={} baseline-free-frames={} baseline-allocated-frames={} baseline-heap-in-use={} desktop-live={}",
        MAX_SHELL_RESTARTS,
        SHELL_MAX_LINE_BYTES,
        baseline_free,
        baseline_allocated,
        baseline_heap,
        desktop_live
    );

    let mut restarts = 0u64;
    let mut terminations = 0u64;
    loop {
        let launch = restarts + 1;
        let pid = match sched::spawn("shell", process::SHELL_ELF, "m3b.elf", 0, 0) {
            Ok(pid) => pid,
            Err(_) => fatal("shell spawn failed"),
        };
        kprintln!(
            "FORGEFRAME: m3b shell launch n={} pid={} parent=0 restarts={} max-restarts={}",
            launch,
            pid,
            restarts,
            MAX_SHELL_RESTARTS
        );
        if launch == 1 {
            kprintln!(
                "FORGEFRAME: m3b shell ready pid={} launch=1 scheduled=yes marker=first-shell",
                pid
            );
        }
        sched::run_until_pid_gone(pid);
        let record = match sched::history_for(pid) {
            Some(record) => record,
            None => fatal("shell history record missing after reap"),
        };
        terminations += 1;
        SHELL_TERMINATIONS.store(terminations, Ordering::SeqCst);
        let reason = if record.killed { record.kill_reason } else { "exit" };
        let Some(stats) = frames::stats() else {
            fatal("frame stats unavailable after shell");
        };
        let heap_stats = heap::stats();
        let live = sched::live_count();
        let zombies = sched::zombie_count();
        let occupied = sched::occupied_count();
        let free_equal = stats.free == baseline_free;
        let allocated_equal = stats.allocated == baseline_allocated;
        let heap_equal = heap_stats.in_use_bytes == baseline_heap;
        let clean = free_equal
            && allocated_equal
            && heap_equal
            && live == desktop_live
            && zombies == 0
            && occupied == live;
        if !clean {
            LEAK_FAILURES.fetch_add(1, Ordering::SeqCst);
        }
        kprintln!(
            "FORGEFRAME: m3b shell ended shell={} pid={} status=0x{:x} killed={} reason={} terminations={} restarts={} max-restarts={}",
            launch,
            pid,
            record.status,
            yes_no(record.killed),
            reason,
            terminations,
            restarts,
            MAX_SHELL_RESTARTS
        );
        kprintln!(
            "FORGEFRAME: m3b shell NO-LEAK after=termination-{} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} allocated-equal={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass={}",
            terminations,
            stats.free,
            baseline_free,
            yes_no(free_equal),
            stats.allocated,
            baseline_allocated,
            yes_no(allocated_equal),
            heap_stats.in_use_bytes,
            baseline_heap,
            yes_no(heap_equal),
            live,
            zombies,
            occupied,
            yes_no(clean)
        );
        if restarts >= MAX_SHELL_RESTARTS {
            kprintln!(
                "FORGEFRAME: m3b shell restart-limit reached terminations={} restarts={} max-restarts={} action=stop",
                terminations,
                restarts,
                MAX_SHELL_RESTARTS
            );
            return SupervisorSummary {
                restarts,
                terminations,
                leak_failures: LEAK_FAILURES.load(Ordering::SeqCst),
                baseline_free_frames: baseline_free,
                baseline_allocated_frames: baseline_allocated,
                baseline_heap_in_use: baseline_heap,
            };
        }
        restarts += 1;
        SHELL_RESTARTS.store(restarts, Ordering::SeqCst);
        kprintln!(
            "FORGEFRAME: m3b shell restart n={} max-restarts={} previous-status=0x{:x} previous-killed={} previous-reason={}",
            restarts,
            MAX_SHELL_RESTARTS,
            record.status,
            yes_no(record.killed),
            reason
        );
    }
}
