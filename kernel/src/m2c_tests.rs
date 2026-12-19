//! Milestone 2C scheduler and multi-process gates.
//!
//! `m2c-gate-test` runs after the normal-boot hello. It drives the scheduler
//! through fairness between two non-yielding busy processes, fault containment,
//! blocking wait for normal exit/crash/non-child/bad pointer, explicit yield,
//! immediate wait on an already-zombie child with a spawn while that zombie
//! exists, FPU/SSE isolation across many preemptions, deep-stack write syscalls
//! from two concurrent processes, table-full refusal with no leak, orphan
//! reaping, the idle hlt task, and a final frame/heap no-leak check. Every wave
//! also checks frames, heap and the empty process table before moving on.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{halt_forever, qemu_test_exit, QEMU_M2C_EXIT_CODE};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::process::{self, CRASH_STATUS_BASE};
use crate::sched::{self, RunRecord, SpawnError, FAIRNESS_PERCENT, MAX_PROCESSES, TIME_SLICE_TICKS};

// These numbers must match user/src/m2c.rs.
const CASE_SIMPLE_EXIT: u64 = 1;
const CASE_EXIT_7: u64 = 2;
const CASE_EXIT_7_DELAYED: u64 = 18;
const CASE_EXIT_9: u64 = 3;
const CASE_EXIT_3: u64 = 4;
const CASE_ORPHAN_CHILD: u64 = 5;
const CASE_CRASH_DIVIDE: u64 = 6;
const CASE_BUSY: u64 = 7;
const CASE_FPU: u64 = 8;
const CASE_STACK_WRITER_A: u64 = 9;
const CASE_STACK_WRITER_B: u64 = 10;
const CASE_WAIT_NORMAL: u64 = 11;
const CASE_WAIT_CRASH: u64 = 12;
const CASE_WAIT_NONCHILD: u64 = 13;
const CASE_WAIT_BADPTR: u64 = 14;
const CASE_SURVIVE: u64 = 15;
const CASE_YIELD: u64 = 16;
const CASE_WAIT_IMMEDIATE: u64 = 17;
const YIELD_ROUNDS: u64 = 4;

const HOLDER_NAMES: [&str; MAX_PROCESSES] = [
    "holder-0",
    "holder-1",
    "holder-2",
    "holder-3",
    "holder-4",
    "holder-5",
    "holder-6",
    "holder-7",
];

static BASELINE_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
static BASELINE_HEAP_IN_USE: AtomicU64 = AtomicU64::new(0);
static BASELINE_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static SPAWNED: AtomicU64 = AtomicU64::new(0);

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!(
        "FORGEFRAME: FATAL: m2c gate failed check={} (see build/logs/m2c-*.log)",
        what
    );
    halt_forever()
}

fn require(ok: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if ok {
        *passed += 1;
    } else {
        fail(what);
    }
}

/// Record the state before the normal-boot hello process is created.
pub fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("frame stats unavailable at baseline");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(stats.allocated, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m2c gate baseline free-frames={} heap-in-use-bytes={} frames-allocated={} max-processes={} time-slice-ticks={} policy=preemptive-round-robin",
        stats.free,
        heap_stats.in_use_bytes,
        stats.allocated,
        MAX_PROCESSES,
        TIME_SLICE_TICKS
    );
}

fn spawn_or_fail(name: &'static str, case: u64, parent_pid: u64) -> u64 {
    match sched::spawn(name, process::M2C_ELF, "m2c.elf", case, parent_pid) {
        Ok(pid) => {
            SPAWNED.fetch_add(1, Ordering::SeqCst);
            pid
        }
        Err(SpawnError::TableFull) => fail("spawn-refused-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m2c spawn failed reason=elf-refused code={}", reason);
            fail("spawn-refused-elf")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m2c spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn history_or_fail(pid: u64, what: &str) -> RunRecord {
    match sched::history_for(pid) {
        Some(record) => record,
        None => fail(what),
    }
}

fn wave_check(label: &str, passed: &mut u32, total: &mut u32) {
    let Some(stats) = frames::stats() else {
        fail("frame stats unavailable");
    };
    let heap_now = heap::stats();
    let baseline_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let baseline_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let baseline_alloc = BASELINE_ALLOCATED.load(Ordering::SeqCst);
    let free_ok = stats.free == baseline_free && stats.allocated == baseline_alloc;
    let heap_ok = heap_now.in_use_bytes == baseline_heap;
    let live = sched::live_count();
    let zombies = sched::zombie_count();
    let occupied = sched::occupied_count();
    require(free_ok, "wave-no-frame-leak", passed, total);
    require(heap_ok, "wave-no-heap-leak", passed, total);
    require(live == 0, "wave-no-live-process", passed, total);
    require(zombies == 0, "wave-no-zombie", passed, total);
    require(occupied == 0, "wave-table-empty", passed, total);
    kprintln!(
        "FORGEFRAME: m2c wave name={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass=yes",
        label,
        stats.free,
        baseline_free,
        yes_no(stats.free == baseline_free),
        stats.allocated,
        baseline_alloc,
        heap_now.in_use_bytes,
        baseline_heap,
        yes_no(heap_ok),
        live,
        zombies,
        occupied
    );
}

fn check_both_exited_zero(a: &RunRecord, b: &RunRecord) -> bool {
    !a.killed && !b.killed && a.status == 0 && b.status == 0
}

fn fairness_verdict(ra: &RunRecord, rb: &RunRecord) -> (bool, u64, u64, u64, u64) {
    let both = check_both_exited_zero(ra, rb);
    let no_yield = ra.yields == 0 && rb.yields == 0;
    let slice_diff = ra.slices.abs_diff(rb.slices);
    let tick_diff = ra.run_ticks.abs_diff(rb.run_ticks);
    let slice_limit = sched::fairness_slice_limit(ra.slices.max(rb.slices));
    let tick_limit = sched::fairness_tick_limit(ra.run_ticks.max(rb.run_ticks));
    let progressed = ra.slices >= 2
        && rb.slices >= 2
        && ra.preemptions >= 1
        && rb.preemptions >= 1
        && ra.run_ticks >= 2
        && rb.run_ticks >= 2;
    let fair = both
        && no_yield
        && progressed
        && slice_diff <= slice_limit
        && tick_diff <= tick_limit;
    (fair, slice_diff, tick_diff, slice_limit, tick_limit)
}

fn run_fairness(passed: &mut u32, total: &mut u32) {
    let a = spawn_or_fail("busy-a", CASE_BUSY, 0);
    let b = spawn_or_fail("busy-b", CASE_BUSY, 0);
    sched::run_until_no_live();
    let ra = history_or_fail(a, "busy-a-history");
    let rb = history_or_fail(b, "busy-b-history");
    let (fair, slice_diff, tick_diff, slice_limit, tick_limit) = fairness_verdict(&ra, &rb);
    require(fair, "fairness-two-busy", passed, total);
    kprintln!(
        "FORGEFRAME: m2c fairness busy-a-pid={} busy-b-pid={} a-slices={} b-slices={} slice-diff={} a-run-ticks={} b-run-ticks={} tick-diff={} a-preemptions={} b-preemptions={} a-yields={} b-yields={} tolerance-slices={} tolerance-ticks={} tolerance-percent={} non-yielding=yes both-progressed=yes fair={}",
        a,
        b,
        ra.slices,
        rb.slices,
        slice_diff,
        ra.run_ticks,
        rb.run_ticks,
        tick_diff,
        ra.preemptions,
        rb.preemptions,
        ra.yields,
        rb.yields,
        slice_limit,
        tick_limit,
        FAIRNESS_PERCENT,
        yes_no(fair)
    );
    wave_check("fairness", passed, total);
}

fn run_fairness_negative_control(passed: &mut u32, total: &mut u32) {
    sched::set_unfair_slice_mode(true);
    let a = spawn_or_fail("unfair-a", CASE_BUSY, 0);
    let b = spawn_or_fail("unfair-b", CASE_BUSY, 0);
    sched::run_until_no_live();
    sched::set_unfair_slice_mode(false);
    let ra = history_or_fail(a, "unfair-a-history");
    let rb = history_or_fail(b, "unfair-b-history");
    let (fair, slice_diff, tick_diff, slice_limit, tick_limit) = fairness_verdict(&ra, &rb);
    let rejected = !fair && slice_diff > slice_limit;
    require(rejected, "fairness-negative-control", passed, total);
    kprintln!(
        "FORGEFRAME: m2c fairness-negative-control unfair-a-pid={} unfair-b-pid={} a-slices={} b-slices={} slice-diff={} a-run-ticks={} b-run-ticks={} tick-diff={} tolerance-slices={} tolerance-ticks={} unfair-slice-ticks=4,1 fair={} rejected={}",
        a,
        b,
        ra.slices,
        rb.slices,
        slice_diff,
        ra.run_ticks,
        rb.run_ticks,
        tick_diff,
        slice_limit,
        tick_limit,
        yes_no(fair),
        yes_no(rejected)
    );
    wave_check("fairness-negative-control", passed, total);
}

fn run_fault_containment(passed: &mut u32, total: &mut u32) {
    // The survivor is spawned first so it gets a slice before the crasher runs.
    let survivor = spawn_or_fail("survivor", CASE_SURVIVE, 0);
    let crash = spawn_or_fail("crasher", CASE_CRASH_DIVIDE, 0);
    sched::run_until_no_live();
    let rs = history_or_fail(survivor, "survivor-history");
    let rc = history_or_fail(crash, "crasher-history");
    let crash_ok = rc.killed
        && rc.kill_reason == "divide-error"
        && rc.status == (CRASH_STATUS_BASE | 7);
    let survivor_ok = !rs.killed && rs.status == 0 && rs.run_ticks > 0;
    require(crash_ok, "fault-containment-crash-status", passed, total);
    require(survivor_ok, "fault-containment-survivor", passed, total);
    kprintln!(
        "FORGEFRAME: m2c fault-containment survivor-pid={} survivor-status={} survivor-killed={} survivor-run-ticks={} crasher-pid={} crasher-status=0x{:x} crasher-killed={} reason={} kernel-alive=yes survivor-continued=yes pass={}",
        survivor,
        rs.status,
        yes_no(rs.killed),
        rs.run_ticks,
        crash,
        rc.status,
        yes_no(rc.killed),
        rc.kill_reason,
        yes_no(crash_ok && survivor_ok)
    );
    wave_check("fault-containment", passed, total);
}

fn run_wait_normal(passed: &mut u32, total: &mut u32) {
    // Parent first: the child sleeps briefly before exiting so the parent is
    // already blocked in wait, exercising the blocked wait-completion path
    // rather than the immediate-zombie path (covered by wait-immediate).
    let parent = spawn_or_fail("wait-parent-normal", 0, 0);
    let child = spawn_or_fail("child-exit7", CASE_EXIT_7_DELAYED, 0);
    require(sched::set_parent(child, parent), "wait-normal-set-parent", passed, total);
    require(
        sched::set_initial_argument(parent, (child << 8) | CASE_WAIT_NORMAL),
        "wait-normal-argument",
        passed,
        total,
    );
    sched::run_until_no_live();
    let rp = history_or_fail(parent, "wait-parent-normal-history");
    let rc = history_or_fail(child, "child-exit7-history");
    let ok = !rp.killed
        && rp.status == 0
        && rp.wait_blocks > 0
        && rc.status == 7
        && rc.reaped_reason == "wait"
        && !rc.killed;
    require(ok, "wait-normal-status-and-reap", passed, total);
    kprintln!(
        "FORGEFRAME: m2c wait-normal parent-pid={} parent-status={} child-pid={} child-status={} child-reaped={} parent-wait-blocked={} pass={}",
        parent,
        rp.status,
        child,
        rc.status,
        rc.reaped_reason,
        yes_no(rp.wait_blocks > 0),
        yes_no(ok)
    );
    wave_check("wait-normal", passed, total);
}

fn run_wait_crash(passed: &mut u32, total: &mut u32) {
    let parent = spawn_or_fail("wait-parent-crash", 0, 0);
    let child = spawn_or_fail("child-crash", CASE_CRASH_DIVIDE, 0);
    require(sched::set_parent(child, parent), "wait-crash-set-parent", passed, total);
    require(
        sched::set_initial_argument(parent, (child << 8) | CASE_WAIT_CRASH),
        "wait-crash-argument",
        passed,
        total,
    );
    sched::run_until_no_live();
    let rp = history_or_fail(parent, "wait-parent-crash-history");
    let rc = history_or_fail(child, "child-crash-history");
    let expected = CRASH_STATUS_BASE | 7;
    let ok = !rp.killed
        && rp.status == 0
        && rc.killed
        && rc.kill_reason == "divide-error"
        && rc.status == expected
        && rc.reaped_reason == "wait";
    require(ok, "wait-crash-status-and-reap", passed, total);
    kprintln!(
        "FORGEFRAME: m2c wait-crash parent-pid={} parent-status={} child-pid={} child-status=0x{:x} expected=0x{:x} child-reason={} child-reaped={} parent-wait-blocked={} pass={}",
        parent,
        rp.status,
        child,
        rc.status,
        expected,
        rc.kill_reason,
        rc.reaped_reason,
        yes_no(rp.wait_blocks > 0),
        yes_no(ok)
    );
    wave_check("wait-crash", passed, total);
}

fn run_wait_bad_pointer(passed: &mut u32, total: &mut u32) {
    let parent = spawn_or_fail("wait-parent-badptr", 0, 0);
    let child = spawn_or_fail("child-exit9", CASE_EXIT_9, 0);
    require(sched::set_parent(child, parent), "wait-badptr-set-parent", passed, total);
    require(
        sched::set_initial_argument(parent, (child << 8) | CASE_WAIT_BADPTR),
        "wait-badptr-argument",
        passed,
        total,
    );
    sched::run_until_no_live();
    let rp = history_or_fail(parent, "wait-parent-badptr-history");
    let rc = history_or_fail(child, "child-exit9-history");
    let ok = !rp.killed
        && rp.status == 0
        && !rc.killed
        && rc.status == 9
        && rc.reaped_reason == "orphan";
    require(ok, "wait-badptr-error-and-orphan-reap", passed, total);
    kprintln!(
        "FORGEFRAME: m2c wait-bad-pointer parent-pid={} parent-status={} child-pid={} child-status={} child-reaped={} wait-result=-2 immediate=yes pass={}",
        parent,
        rp.status,
        child,
        rc.status,
        rc.reaped_reason,
        yes_no(ok)
    );
    wave_check("wait-bad-pointer", passed, total);
}

fn run_wait_nonchild(passed: &mut u32, total: &mut u32) {
    let target = spawn_or_fail("nonchild-target", CASE_SURVIVE, 0);
    let waiter = spawn_or_fail(
        "wait-nonchild",
        (target << 8) | CASE_WAIT_NONCHILD,
        0,
    );
    sched::run_until_no_live();
    let rt = history_or_fail(target, "nonchild-target-history");
    let rw = history_or_fail(waiter, "wait-nonchild-history");
    let ok = !rt.killed
        && rt.status == 0
        && !rw.killed
        && rw.status == 0
        && rw.wait_blocks == 0;
    require(ok, "wait-nonchild-error", passed, total);
    kprintln!(
        "FORGEFRAME: m2c wait-nonchild waiter-pid={} waiter-status={} target-pid={} target-status={} wait-result=-3 immediate=yes waiter-blocked={} pass={}",
        waiter,
        rw.status,
        target,
        rt.status,
        yes_no(rw.wait_blocks > 0),
        yes_no(ok)
    );
    wave_check("wait-nonchild", passed, total);
}

fn run_fpu_isolation(passed: &mut u32, total: &mut u32) {
    let a = spawn_or_fail("fpu-a", (0xa1u64 << 8) | CASE_FPU, 0);
    let b = spawn_or_fail("fpu-b", (0xb2u64 << 8) | CASE_FPU, 0);
    sched::run_until_no_live();
    let ra = history_or_fail(a, "fpu-a-history");
    let rb = history_or_fail(b, "fpu-b-history");
    let both = check_both_exited_zero(&ra, &rb);
    let many_switches = ra.preemptions >= 4
        && rb.preemptions >= 4
        && ra.slices >= 4
        && rb.slices >= 4;
    let ok = both && many_switches && ra.yields == 0 && rb.yields == 0;
    require(both, "fpu-isolation-values", passed, total);
    require(many_switches, "fpu-isolation-many-switches", passed, total);
    kprintln!(
        "FORGEFRAME: m2c fpu-isolation fpu-a-pid={} fpu-b-pid={} a-status={} b-status={} a-preemptions={} b-preemptions={} a-slices={} b-slices={} xmm-registers=16 mxcsr-distinct=yes mismatch=0 many-switches={} pass={}",
        a,
        b,
        ra.status,
        rb.status,
        ra.preemptions,
        rb.preemptions,
        ra.slices,
        rb.slices,
        yes_no(many_switches),
        yes_no(ok)
    );
    wave_check("fpu-isolation", passed, total);
}

fn run_syscall_stack_safety(passed: &mut u32, total: &mut u32) {
    let a = spawn_or_fail("stack-writer-a", CASE_STACK_WRITER_A, 0);
    let b = spawn_or_fail("stack-writer-b", CASE_STACK_WRITER_B, 0);
    sched::run_until_no_live();
    let ra = history_or_fail(a, "stack-writer-a-history");
    let rb = history_or_fail(b, "stack-writer-b-history");
    let both = check_both_exited_zero(&ra, &rb);
    let many_calls = ra.syscalls >= 8_000 && rb.syscalls >= 8_000;
    let preempted = ra.preemptions >= 4 && rb.preemptions >= 4;
    let ok = both && many_calls && preempted;
    require(both, "syscall-stack-canaries", passed, total);
    require(many_calls, "syscall-stack-many-writes", passed, total);
    require(preempted, "syscall-stack-preempted", passed, total);
    kprintln!(
        "FORGEFRAME: m2c syscall-stack-safety a-pid={} b-pid={} a-status={} b-status={} a-syscalls={} b-syscalls={} a-preemptions={} b-preemptions={} a-slices={} b-slices={} depths=8,3 canaries=ok wrong-rsp=no pass={}",
        a,
        b,
        ra.status,
        rb.status,
        ra.syscalls,
        rb.syscalls,
        ra.preemptions,
        rb.preemptions,
        ra.slices,
        rb.slices,
        yes_no(ok)
    );
    wave_check("syscall-stack-safety", passed, total);
}

fn run_table_full(passed: &mut u32, total: &mut u32) {
    let Some(frames_before) = frames::stats() else {
        fail("frame stats unavailable before table-full");
    };
    let heap_before = heap::stats().in_use_bytes;
    let mut holder_pids = [0u64; MAX_PROCESSES];
    for (index, name) in HOLDER_NAMES.iter().enumerate() {
        holder_pids[index] = spawn_or_fail(name, CASE_SIMPLE_EXIT, 0);
    }
    let occupied = sched::occupied_count();
    let Some(frames_filled) = frames::stats() else {
        fail("frame stats unavailable after filling table");
    };
    let fill_allocated = frames_filled.free < frames_before.free;
    require(occupied == MAX_PROCESSES as u64, "table-full-occupied", passed, total);
    require(fill_allocated, "table-full-allocated-frames", passed, total);

    let refused = matches!(
        sched::spawn("holder-overflow", process::M2C_ELF, "m2c.elf", CASE_SIMPLE_EXIT, 0),
        Err(SpawnError::TableFull)
    );
    let Some(frames_after) = frames::stats() else {
        fail("frame stats unavailable after refusal");
    };
    let heap_after = heap::stats().in_use_bytes;
    let frames_ok = frames_after.free == frames_filled.free
        && frames_after.allocated == frames_filled.allocated;
    let heap_ok = heap_after == heap_before;
    require(refused, "table-full-refused", passed, total);
    require(frames_ok, "table-full-frames-unchanged", passed, total);
    require(heap_ok, "table-full-heap-unchanged", passed, total);
    kprintln!(
        "FORGEFRAME: m2c table-full max-processes={} spawned={} occupied={} refused={} reason=table-full free-frames-before={} free-frames-after-refusal={} frames-unchanged={} heap-in-use-before={} heap-in-use-after-refusal={} heap-unchanged={} pass=yes",
        MAX_PROCESSES,
        MAX_PROCESSES,
        occupied,
        yes_no(refused),
        frames_filled.free,
        frames_after.free,
        yes_no(frames_ok),
        heap_before,
        heap_after,
        yes_no(heap_ok)
    );
    sched::run_until_no_live();
    let mut all_holders_ok = true;
    for (index, pid) in holder_pids.iter().enumerate() {
        let record = history_or_fail(*pid, HOLDER_NAMES[index]);
        if record.killed || record.status != 0 || record.reaped_reason != "orphan" {
            all_holders_ok = false;
        }
    }
    require(all_holders_ok, "table-full-holders-reaped", passed, total);
    wave_check("table-full", passed, total);
}

fn run_orphan(passed: &mut u32, total: &mut u32) {
    // Parent exits first (lower slot), leaving the live child with parent 0;
    // the child exits later and must be reaped by the kernel as an orphan.
    let parent = spawn_or_fail("orphan-parent", CASE_EXIT_3, 0);
    let child = spawn_or_fail("orphan-child", CASE_ORPHAN_CHILD, 0);
    require(sched::set_parent(child, parent), "orphan-set-parent", passed, total);
    sched::run_until_no_live();
    let rp = history_or_fail(parent, "orphan-parent-history");
    let rc = history_or_fail(child, "orphan-child-history");
    let ok = !rp.killed
        && rp.status == 3
        && rp.reaped_reason == "orphan"
        && !rc.killed
        && rc.status == 5
        && rc.reaped_reason == "orphan"
        && sched::zombie_count() == 0
        && sched::live_count() == 0;
    require(ok, "orphan-reaped-by-kernel", passed, total);
    kprintln!(
        "FORGEFRAME: m2c orphan parent-pid={} parent-status={} parent-reaped={} child-pid={} child-status={} child-reaped={} zombies-left={} live-left={} pass={}",
        parent,
        rp.status,
        rp.reaped_reason,
        child,
        rc.status,
        rc.reaped_reason,
        sched::zombie_count(),
        sched::live_count(),
        yes_no(ok)
    );
    wave_check("orphan", passed, total);
}

fn run_yield(passed: &mut u32, total: &mut u32) {
    let case = (YIELD_ROUNDS << 8) | CASE_YIELD;
    let a = spawn_or_fail("yield-a", case, 0);
    let b = spawn_or_fail("yield-b", case, 0);
    sched::run_until_no_live();
    let ra = history_or_fail(a, "yield-a-history");
    let rb = history_or_fail(b, "yield-b-history");
    let both = check_both_exited_zero(&ra, &rb);
    let ok = both
        && ra.yields == YIELD_ROUNDS
        && rb.yields == YIELD_ROUNDS
        && ra.slices >= YIELD_ROUNDS + 1
        && rb.slices >= YIELD_ROUNDS + 1;
    require(ok, "yield-return-count-and-progress", passed, total);
    kprintln!(
        "FORGEFRAME: m2c yield-proof yield-a-pid={} yield-b-pid={} a-status={} b-status={} a-yields={} b-yields={} a-slices={} b-slices={} round={} pass={}",
        a,
        b,
        ra.status,
        rb.status,
        ra.yields,
        rb.yields,
        ra.slices,
        rb.slices,
        YIELD_ROUNDS,
        yes_no(ok)
    );
    wave_check("yield-proof", passed, total);
}

fn run_wait_immediate(passed: &mut u32, total: &mut u32) {
    // Parent starts first and busy-delays so the child exits and becomes a
    // zombie while the parent is still live. The gate stops the scheduler at
    // live<=1 to observe that zombie, then spawns another process (which must
    // get a new pid) before letting the parent take the immediate-wait path.
    let parent = spawn_or_fail("wait-parent-immediate", 0, 0);
    let child = spawn_or_fail("child-exit7-immediate", CASE_EXIT_7, 0);
    require(
        sched::set_parent(child, parent),
        "wait-immediate-set-parent",
        passed,
        total,
    );
    require(
        sched::set_initial_argument(parent, (child << 8) | CASE_WAIT_IMMEDIATE),
        "wait-immediate-argument",
        passed,
        total,
    );
    sched::run_until_live_at_most(1);
    let zombies_at_spawn = sched::zombie_count();
    let zombie_pid_in_use = sched::pid_in_use(child);
    let spawned = spawn_or_fail("spawn-during-zombie", CASE_SIMPLE_EXIT, 0);
    let spawn_unique = spawned != child && spawned != parent && zombie_pid_in_use;
    require(
        zombies_at_spawn == 1 && spawn_unique,
        "zombie-pid-not-reused-on-spawn",
        passed,
        total,
    );
    sched::run_until_no_live();
    let rp = history_or_fail(parent, "wait-parent-immediate-history");
    let rc = history_or_fail(child, "child-exit7-immediate-history");
    let rs = history_or_fail(spawned, "spawn-during-zombie-history");
    let ok = !rp.killed
        && rp.status == 0
        && rp.wait_blocks == 0
        && !rc.killed
        && rc.status == 7
        && rc.reaped_reason == "wait"
        && !rs.killed
        && rs.status == 0
        && rs.reaped_reason == "orphan";
    require(ok, "wait-immediate-status-and-reap", passed, total);
    kprintln!(
        "FORGEFRAME: m2c wait-immediate parent-pid={} parent-status={} child-pid={} child-status={} child-reaped={} parent-wait-blocked={} path=immediate spawn-while-zombie-pid={} spawn-pid-unique={} zombies-before-spawn={} pass={}",
        parent,
        rp.status,
        child,
        rc.status,
        rc.reaped_reason,
        yes_no(rp.wait_blocks > 0),
        spawned,
        yes_no(spawn_unique),
        zombies_at_spawn,
        yes_no(ok && spawn_unique && zombies_at_spawn == 1)
    );
    wave_check("wait-immediate", passed, total);
}

fn run_idle_task(passed: &mut u32, total: &mut u32) {
    let live = sched::live_count();
    let zombies = sched::zombie_count();
    let occupied = sched::occupied_count();
    let (before, after, halts) = sched::idle_task_until_ticks(5);
    let delta = after.saturating_sub(before);
    let ok = live == 0 && zombies == 0 && occupied == 0 && delta >= 5 && halts >= 1;
    require(ok, "idle-hlt-ticks-advance", passed, total);
    kprintln!(
        "FORGEFRAME: m2c idle-task live={} zombies={} table-occupied={} ticks-before={} ticks-after={} delta={} min-ticks=5 halts={} instructed=hlt ticks-advanced={} pass={}",
        live,
        zombies,
        occupied,
        before,
        after,
        delta,
        halts,
        yes_no(delta >= 5 && halts >= 1),
        yes_no(ok)
    );
}

/// Run every M2C positive wave after the normal-boot hello.
pub fn run_gate() {
    kprintln!();
    kprintln!("FORGEFRAME: m2c gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;

    run_fairness(&mut passed, &mut total);
    run_fault_containment(&mut passed, &mut total);
    run_wait_normal(&mut passed, &mut total);
    run_wait_crash(&mut passed, &mut total);
    run_wait_bad_pointer(&mut passed, &mut total);
    run_wait_nonchild(&mut passed, &mut total);
    run_fpu_isolation(&mut passed, &mut total);
    run_syscall_stack_safety(&mut passed, &mut total);
    run_table_full(&mut passed, &mut total);
    run_orphan(&mut passed, &mut total);
    run_yield(&mut passed, &mut total);
    run_wait_immediate(&mut passed, &mut total);
    run_fairness_negative_control(&mut passed, &mut total);
    run_idle_task(&mut passed, &mut total);

    let Some(stats) = frames::stats() else {
        fail("frame stats unavailable at end of gate");
    };
    let heap_now = heap::stats();
    let baseline_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let baseline_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let baseline_alloc = BASELINE_ALLOCATED.load(Ordering::SeqCst);
    let free_equal = stats.free == baseline_free && stats.allocated == baseline_alloc;
    let heap_equal = heap_now.in_use_bytes == baseline_heap;
    let table_empty = sched::occupied_count() == 0;
    let idle_empty = sched::live_count() == 0 && sched::zombie_count() == 0;
    require(free_equal, "no-frame-leak", &mut passed, &mut total);
    require(heap_equal, "no-heap-in-use-leak", &mut passed, &mut total);
    require(table_empty && idle_empty, "final-table-empty", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m2c NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={}",
        baseline_free,
        stats.free,
        yes_no(stats.free == baseline_free),
        baseline_alloc,
        stats.allocated,
        baseline_heap,
        heap_now.in_use_bytes,
        yes_no(heap_equal),
        sched::occupied_count(),
        sched::live_count(),
        sched::zombie_count()
    );
    kprintln!(
        "FORGEFRAME: M2C PASS checks={}/{} processes={} hello=yes fairness=yes non-yielding=yes fault-containment=yes wait-normal=yes wait-crash=yes wait-nonchild=yes wait-bad-pointer=yes wait-immediate=yes yield=yes fpu-isolation=yes syscall-stack-safety=yes table-full=yes orphan=yes idle-hlt=yes no-leaks=yes max-processes={} time-slice-ticks={} total-switches={}",
        passed,
        total,
        SPAWNED.load(Ordering::SeqCst),
        MAX_PROCESSES,
        TIME_SLICE_TICKS,
        sched::total_switches()
    );
}

pub fn finish_gate() -> ! {
    kprintln!(
        "FORGEFRAME: m2c gate exit via port 0x{:x} (test image, code 0x{:x})",
        0xf4,
        QEMU_M2C_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M2C_EXIT_CODE) }
}
