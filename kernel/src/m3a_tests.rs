//! Milestone 3A read-only RAM filesystem gate.
//!
//! Runs after the normal-boot hello. The gate reads several files whole and in
//! small chunks, checks two processes keep independent descriptor offsets,
//! checks the documented errors for bad paths, pointers and descriptors, fills
//! the descriptor table, opens files before a fault and before a normal exit,
//! and proves free frames and heap return to baseline after every wave.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{halt_forever, qemu_test_exit, QEMU_M3A_EXIT_CODE};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::process::{self, CRASH_STATUS_BASE};
use crate::ramfs;
use crate::sched::{self, SpawnError};

// These numbers must match user/src/m3a.rs.
const CASE_READ_FILES: u64 = 1;
const CASE_INDEPENDENT_A: u64 = 2;
const CASE_INDEPENDENT_B: u64 = 3;
const CASE_FAULT_OPEN: u64 = 4;
const CASE_ERRORS: u64 = 5;
const CASE_FULL_TABLE: u64 = 6;
const CASE_EXIT_OPEN: u64 = 7;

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
        "FORGEFRAME: FATAL: m3a gate failed check={} (see build/logs/m3a-*.log)",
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

pub fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("frame stats unavailable at baseline");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(stats.allocated, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m3a gate baseline free-frames={} heap-in-use-bytes={} frames-allocated={} max-fds={} fd-base={}",
        stats.free,
        heap_stats.in_use_bytes,
        stats.allocated,
        ramfs::MAX_FDS,
        ramfs::FD_BASE
    );
}

fn spawn_or_fail(name: &'static str, case: u64) -> u64 {
    match sched::spawn(name, process::M3A_ELF, "m3a.elf", case, 0) {
        Ok(pid) => {
            SPAWNED.fetch_add(1, Ordering::SeqCst);
            pid
        }
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m3a spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m3a spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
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
        "FORGEFRAME: m3a wave name={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass=yes",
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

fn run_read_files(passed: &mut u32, total: &mut u32) {
    let pid = spawn_or_fail("read-files", CASE_READ_FILES);
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("read-files-history"));
    require(
        !record.killed && record.status == 0,
        "read-files-exit-zero",
        passed,
        total,
    );
    wave_check("read-files", passed, total);
}

fn run_independent_offsets(passed: &mut u32, total: &mut u32) {
    let a = spawn_or_fail("independent-a", CASE_INDEPENDENT_A);
    let b = spawn_or_fail("independent-b", CASE_INDEPENDENT_B);
    sched::run_until_no_live();
    let ra = sched::history_for(a).unwrap_or_else(|| fail("independent-a-history"));
    let rb = sched::history_for(b).unwrap_or_else(|| fail("independent-b-history"));
    require(
        !ra.killed && !rb.killed && ra.status == 0 && rb.status == 0,
        "independent-offsets-exit-zero",
        passed,
        total,
    );
    require(
        ra.syscalls > 0 && rb.syscalls > 0,
        "independent-offsets-syscalls",
        passed,
        total,
    );
    wave_check("independent-offsets", passed, total);
}

fn run_errors(passed: &mut u32, total: &mut u32) {
    let pid = spawn_or_fail("errors", CASE_ERRORS);
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("errors-history"));
    require(
        !record.killed && record.status == 0,
        "errors-results",
        passed,
        total,
    );
    wave_check("errors", passed, total);
}

fn run_full_table(passed: &mut u32, total: &mut u32) {
    let pid = spawn_or_fail("full-table", CASE_FULL_TABLE);
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("full-table-history"));
    require(
        !record.killed && record.status == 0,
        "full-table-refusal",
        passed,
        total,
    );
    wave_check("full-table", passed, total);
}

fn run_fault_open(passed: &mut u32, total: &mut u32) {
    let pid = spawn_or_fail("fault-open", CASE_FAULT_OPEN);
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("fault-open-history"));
    let expected = CRASH_STATUS_BASE | 7;
    require(
        record.killed
            && record.kill_reason == "divide-error"
            && record.status == expected,
        "fault-open-contained",
        passed,
        total,
    );
    wave_check("fault-open", passed, total);
}

fn run_exit_open(passed: &mut u32, total: &mut u32) {
    let pid = spawn_or_fail("exit-open", CASE_EXIT_OPEN);
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("exit-open-history"));
    require(
        !record.killed && record.status == 0,
        "exit-open-clean",
        passed,
        total,
    );
    wave_check("exit-open", passed, total);
}

/// Run every M3A wave after the normal-boot hello.
pub fn run_gate() {
    kprintln!();
    kprintln!("FORGEFRAME: m3a gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;

    run_read_files(&mut passed, &mut total);
    run_independent_offsets(&mut passed, &mut total);
    run_errors(&mut passed, &mut total);
    run_full_table(&mut passed, &mut total);
    run_fault_open(&mut passed, &mut total);
    run_exit_open(&mut passed, &mut total);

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
        "FORGEFRAME: m3a NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={}",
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
    let bad_images = ramfs::bad_image_count();
    kprintln!(
        "FORGEFRAME: M3A PASS checks={}/{} processes={} hello=yes read-files=yes independent-offsets=yes errors=yes full-table=yes fault-open=no-leak=yes exit-open=yes bad-images-refused={} no-leaks=yes max-fds={} fd-base={} max-path-bytes={} image-bytes={}",
        passed,
        total,
        SPAWNED.load(Ordering::SeqCst),
        bad_images,
        ramfs::MAX_FDS,
        ramfs::FD_BASE,
        ramfs::MAX_PATH_BYTES,
        ramfs::image_bytes()
    );
}

pub fn finish_gate() -> ! {
    kprintln!(
        "FORGEFRAME: m3a gate exit via port 0x{:x} (test image, code 0x{:x})",
        0xf4,
        QEMU_M3A_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M3A_EXIT_CODE) }
}
