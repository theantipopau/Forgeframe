//! Milestone 3E gate: exec from disk through the syscall table.
//!
//! The host stages the two user ELFs, the readme file and the malformed and
//! oversized ELF fixtures under `/disk/bin` on a fresh FAT32 scratch disk. This
//! kernel module spawns the embedded `m3e.elf` driver in five waves: argument
//! and path errors, valid arguments and exit statuses, the readfile program,
//! two concurrent disk programs, and a crashing disk program followed by a
//! healthy one. Every wave proves the frame and heap baseline returned and the
//! process table is empty.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M3E_EXIT_CODE};
use crate::fat32;
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::process;
use crate::sched::{self, SpawnError};

const CASE_ERRORS: u64 = 1;
const CASE_ARGS: u64 = 2;
const CASE_READ: u64 = 3;
const CASE_CONCURRENT: u64 = 4;
const CASE_CRASH: u64 = 5;

static BASELINE_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
static BASELINE_HEAP_IN_USE: AtomicU64 = AtomicU64::new(0);
static BASELINE_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static WAVES_COMPLETED: AtomicU64 = AtomicU64::new(0);

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m3e gate failed check={}", what);
    // Distinct failure exit code so the harness fails fast.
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

pub fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("baseline-frame-stats");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(stats.allocated, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m3e gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={} mounted={} read-only={} max-argc={} max-arg-bytes={} max-file-bytes={}",
        stats.allocated,
        stats.free,
        heap_stats.in_use_bytes,
        yes_no(fat32::is_mounted()),
        yes_no(fat32::is_read_only()),
        process::MAX_SPAWN_ARGC,
        process::MAX_SPAWN_ARG_BYTES,
        process::MAX_SPAWN_FILE_BYTES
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
    require(free_ok, "wave-no-frame-leak", passed, total);
    require(heap_ok, "wave-no-heap-leak", passed, total);
    require(table_ok, "wave-table-empty", passed, total);
    kprintln!(
        "FORGEFRAME: m3e wave name={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass=yes",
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
        sched::occupied_count()
    );
}

fn spawn_or_fail(name: &'static str, case: u64) -> u64 {
    match sched::spawn(name, process::M3E_ELF, "m3e.elf", case, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m3e spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m3e spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    }
}

fn run_wave(name: &'static str, case: u64, passed: &mut u32, total: &mut u32) {
    let pid = spawn_or_fail(name, case);
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("wave-history"));
    require(
        !record.killed && record.status == 0,
        "wave-exit-zero",
        passed,
        total,
    );
    check_no_leak(name, passed, total);
    WAVES_COMPLETED.fetch_add(1, Ordering::SeqCst);
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m3e gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    require(
        fat32::is_mounted() && !fat32::is_read_only(),
        "fat-mounted-read-write",
        &mut passed,
        &mut total,
    );
    record_baseline();

    run_wave("errors", CASE_ERRORS, &mut passed, &mut total);
    run_wave("args", CASE_ARGS, &mut passed, &mut total);
    run_wave("read", CASE_READ, &mut passed, &mut total);
    run_wave("concurrent", CASE_CONCURRENT, &mut passed, &mut total);
    run_wave("crash", CASE_CRASH, &mut passed, &mut total);

    let Some(stats) = frames::stats() else {
        fail("frame-stats-final");
    };
    let heap_now = heap::stats();
    let base_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let base_alloc = BASELINE_ALLOCATED.load(Ordering::SeqCst);
    let base_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let free_equal = stats.free == base_free && stats.allocated == base_alloc;
    let heap_equal = heap_now.in_use_bytes == base_heap;
    let live = sched::live_count();
    let zombies = sched::zombie_count();
    let occupied = sched::occupied_count();
    let clean = free_equal && heap_equal && live == 0 && zombies == 0 && occupied == 0;
    require(free_equal, "no-frame-leak", &mut passed, &mut total);
    require(heap_equal, "no-heap-leak", &mut passed, &mut total);
    require(clean, "clean-process-table", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m3e NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={} pass={}",
        base_free,
        stats.free,
        yes_no(free_equal),
        base_alloc,
        stats.allocated,
        base_heap,
        heap_now.in_use_bytes,
        yes_no(heap_equal),
        occupied,
        live,
        zombies,
        yes_no(clean)
    );
    kprintln!(
        "FORGEFRAME: M3E PASS checks={}/{} waves={} arg-page=0x{:016x}..0x{:016x} max-argc={} max-arg-bytes={} max-file-bytes={} malformed-refused=yes bad-paths=yes arg-limits=yes table-full=yes readfile=yes concurrent=yes crash-contained=yes no-leaks=yes fixed-timestamp={}",
        passed,
        total,
        WAVES_COMPLETED.load(Ordering::SeqCst),
        process::USER_ARG_BASE,
        process::USER_ARG_END,
        process::MAX_SPAWN_ARGC,
        process::MAX_SPAWN_ARG_BYTES,
        process::MAX_SPAWN_FILE_BYTES,
        fat32::FIXED_TIMESTAMP_TEXT
    );
    kprintln!(
        "FORGEFRAME: m3e gate exit via port 0xf4 code=0x{:x}",
        QEMU_M3E_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M3E_EXIT_CODE) }
}
