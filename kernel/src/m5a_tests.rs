//! Milestone 5A gate: FAT32 unlink without a FAT scan, plus pipes, stdio
//! redirection and kill.
//!
//! The host stages a fresh 64 MiB FAT32 scratch disk with 200 small files in
//! `/disk/bench` and the `/disk/bin` probe programs. This kernel module spawns
//! the embedded `m5a.elf` driver in waves, checks every wave's exit status and
//! proves the frame, heap, descriptor and pipe baselines return to zero, then
//! unmounts the volume cleanly and exits with the dedicated QEMU code.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M5A_EXIT_CODE};
use crate::fat32;
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::pipe;
use crate::process;
use crate::sched::{self, SpawnError};

const CASE_FAT_BENCH: u64 = 1;
const CASE_DRIVER: u64 = 2;
const CASE_HOLD: u64 = 3;
const CASE_EXIT_OPEN: u64 = 4;
const CASE_PIPE_FULL: u64 = 5;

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
    kprintln!("FORGEFRAME: FATAL: m5a gate failed check={}", what);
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

fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("baseline-frame-stats");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(stats.allocated, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m5a gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={} mounted={} read-only={}",
        stats.allocated,
        stats.free,
        heap_stats.in_use_bytes,
        yes_no(fat32::is_mounted()),
        yes_no(fat32::is_read_only())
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
    let pipes_active = pipe::active_count();
    let pipe_ends = pipe::total_ends();
    let pipes_ok = pipes_active == 0 && pipe_ends == 0;
    require(free_ok, "wave-no-frame-leak", passed, total);
    require(heap_ok, "wave-no-heap-leak", passed, total);
    require(table_ok, "wave-table-empty", passed, total);
    require(pipes_ok, "wave-no-pipe-leak", passed, total);
    kprintln!(
        "FORGEFRAME: m5a wave name={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pipes-active={} pipe-ends={} pass=yes",
        label,
        stats.free,
        base_free,
        yes_no(free_ok),
        stats.allocated,
        base_alloc,
        heap_now.in_use_bytes,
        base_heap,
        yes_no(heap_ok),
        sched::live_count(),
        sched::zombie_count(),
        sched::occupied_count(),
        pipes_active,
        pipe_ends
    );
}

fn spawn_or_fail(name: &'static str, case: u64) -> u64 {
    match sched::spawn(name, process::M5A_ELF, "m5a.elf", case, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m5a spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m5a spawn failed reason={}", reason);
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

/// Fill the 16-pipe system table with four helpers (4 pipes each), then prove
/// a fifth process is refused cleanly with -11 and that terminating the
/// helpers returns the pipe table and all resource baselines to zero.
fn run_pipe_full_wave(passed: &mut u32, total: &mut u32) {
    let mut helpers = [0u64; 4];
    let mut made = 0usize;
    while made < 4 {
        helpers[made] = spawn_or_fail("pipe-hold", CASE_HOLD);
        made += 1;
    }
    let _ = helpers;
    sched::run_until_all_blocked();
    let active = pipe::active_count();
    let ends = pipe::total_ends();
    kprintln!(
        "FORGEFRAME: m5a pipe-full helpers=4 active={} ends={} max-pipes={} max-pipe-ends-per-process={} state=all-blocked",
        active,
        ends,
        pipe::MAX_PIPES,
        pipe::MAX_PIPE_ENDS_PER_PROCESS
    );
    require(active == pipe::MAX_PIPES, "pipe-table-full", passed, total);
    require(ends == (pipe::MAX_PIPES * 2) as u64, "pipe-table-ends", passed, total);
    let pid = spawn_or_fail("pipe-full", CASE_PIPE_FULL);
    sched::run_until_all_blocked();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("pipe-full-history"));
    require(
        !record.killed && record.status == 0,
        "pipe-full-exit-zero",
        passed,
        total,
    );
    let active_after = pipe::active_count();
    require(
        active_after == pipe::MAX_PIPES,
        "pipe-full-still-full",
        passed,
        total,
    );
    sched::gate_terminate_all();
    sched::run_until_no_live();
    let released_active = pipe::active_count();
    let released_ends = pipe::total_ends();
    require(
        released_active == 0 && released_ends == 0,
        "pipe-full-released",
        passed,
        total,
    );
    kprintln!(
        "FORGEFRAME: m5a pipe-full-wave refused-process-status=0 active-before-terminate={} released-active={} released-ends={} pass=yes",
        active_after,
        released_active,
        released_ends
    );
    check_no_leak("pipe-full", passed, total);
    WAVES_COMPLETED.fetch_add(1, Ordering::SeqCst);
}

/// A parent exits with pipes still open while its orphan child holds inherited
/// ends. The child sees EOF, both processes are reaped and no pipe survives.
fn run_exit_open_wave(passed: &mut u32, total: &mut u32) {
    let pid = spawn_or_fail("exit-open", CASE_EXIT_OPEN);
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("exit-open-history"));
    require(
        !record.killed && record.status == 0,
        "exit-open-exit-zero",
        passed,
        total,
    );
    let active = pipe::active_count();
    let ends = pipe::total_ends();
    require(
        active == 0 && ends == 0,
        "exit-open-no-pipe-leak",
        passed,
        total,
    );
    kprintln!(
        "FORGEFRAME: m5a exit-open-wave active={} ends={} live={} zombies={} pass=yes",
        active,
        ends,
        sched::live_count(),
        sched::zombie_count()
    );
    check_no_leak("exit-open", passed, total);
    WAVES_COMPLETED.fetch_add(1, Ordering::SeqCst);
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m5a gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    require(
        fat32::is_mounted() && !fat32::is_read_only(),
        "fat-mounted-read-write",
        &mut passed,
        &mut total,
    );
    record_baseline();

    run_wave("fat-bench", CASE_FAT_BENCH, &mut passed, &mut total);
    run_wave("driver", CASE_DRIVER, &mut passed, &mut total);
    run_pipe_full_wave(&mut passed, &mut total);
    run_exit_open_wave(&mut passed, &mut total);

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
    let pipes_active = pipe::active_count();
    let pipe_ends = pipe::total_ends();
    let pipes_created = pipe::created_total();
    let pipes_released = pipe::released_total();
    let fat_scans = fat32::full_fat_scan_count();
    let pipes_ok = pipes_active == 0 && pipe_ends == 0 && pipes_created == pipes_released;
    require(free_equal, "no-frame-leak", &mut passed, &mut total);
    require(heap_equal, "no-heap-leak", &mut passed, &mut total);
    require(
        live == 0 && zombies == 0 && occupied == 0,
        "clean-process-table",
        &mut passed,
        &mut total,
    );
    require(pipes_ok, "no-pipe-leak", &mut passed, &mut total);
    require(fat_scans == 1, "fat-scan-mount-only", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5a NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={} pipes-active={} pipe-ends={} pipes-created={} pipes-released={} fat-full-scans={} pass={}",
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
        pipes_active,
        pipe_ends,
        pipes_created,
        pipes_released,
        fat_scans,
        yes_no(free_equal && heap_equal && live == 0 && zombies == 0 && occupied == 0 && pipes_ok && fat_scans == 1)
    );

    let unmount = fat32::unmount_clean();
    require(unmount.is_ok(), "unmount-clean", &mut passed, &mut total);

    let waves = WAVES_COMPLETED.load(Ordering::SeqCst);
    let unmount_ok = unmount.is_ok();
    kprintln!(
        "FORGEFRAME: M5A PASS checks={}/{} waves={} fat-unlink-no-scan=yes pipes=yes stdio=yes kill=yes no-leaks=yes unmount-clean={} fixed-timestamp={}",
        passed,
        total,
        waves,
        yes_no(unmount_ok),
        fat32::FIXED_TIMESTAMP_TEXT
    );
    kprintln!(
        "FORGEFRAME: m5a gate exit via port 0xf4 code=0x{:x}",
        QEMU_M5A_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M5A_EXIT_CODE) }
}
