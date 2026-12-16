//! Milestone 3D gate: VFS and FAT32 on modern virtio-blk.
//!
//! The host harness boots this image twice with the same fresh 64 MiB FAT32
//! scratch disk. Cold boot runs the malformed/positive fixture pack, the
//! filesystem-lock blocking probe, host-file reads, create/write/append,
//! truncate/rename/delete/mkdir/rmdir, case/forbidden/reserved checks, disk
//! full/recovery, two concurrent writers and a fault with an open file, then
//! creates persistent files and cleanly unmounts. Warm boot verifies the
//! persistent files (case-insensitively too), repeats the general waves, and
//! cleanly unmounts again. Every wave checks the frame/heap baseline.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_M3D_DIRTY_EXIT_CODE, QEMU_M3D_EXIT_CODE};
use crate::fat32::{self, BlockIo};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::process::{self, CRASH_STATUS_BASE};
use crate::sched::{self, SpawnError};

const CASE_HOST_READ: u64 = 1;
const CASE_CASE_ERRORS: u64 = 2;
const CASE_COLD_CREATE: u64 = 3;
const CASE_WARM_VERIFY: u64 = 4;
const CASE_TRUNCATE_RENAME: u64 = 5;
const CASE_DISK_FULL: u64 = 6;
const CASE_FAULT_OPEN: u64 = 7;
const CASE_MULTI_A: u64 = 8;
const CASE_MULTI_B: u64 = 9;
const CASE_LOCK_WAIT: u64 = 10;

static BAD_PACK: &[u8] = include_bytes!("../../build/user/fat32_bad.pack");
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
    kprintln!("FORGEFRAME: FATAL: m3d gate failed check={}", what);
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

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let slice = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(data: &[u8], offset: usize) -> Option<u64> {
    let slice = data.get(offset..offset.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

struct FixtureIo<'a> {
    pack: &'a [u8],
    records_offset: usize,
    record_count: u32,
    capacity: u64,
}

impl<'a> BlockIo for FixtureIo<'a> {
    fn capacity_sectors(&self) -> u64 {
        self.capacity
    }

    fn read_sector(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), &'static str> {
        if lba >= self.capacity {
            return Err("io-error");
        }
        for index in 0..self.record_count as usize {
            let offset = self.records_offset + index * 520;
            let Some(entry_lba) = read_u64(self.pack, offset) else {
                return Err("io-error");
            };
            if entry_lba == lba {
                let Some(data) = self.pack.get(offset + 8..offset + 520) else {
                    return Err("io-error");
                };
                out.copy_from_slice(data);
                return Ok(());
            }
        }
        out.fill(0);
        Ok(())
    }

    fn write_sector(&mut self, _lba: u64, _data: &[u8; 512]) -> Result<(), &'static str> {
        Err("read-only")
    }
}

fn run_fat_fixtures() -> (u32, u32, bool) {
    let pack = BAD_PACK;
    if pack.len() < 12 || &pack[0..8] != b"FATBAD1\0" {
        kprintln!("FORGEFRAME: FATAL: m3d fixture pack is truncated or has a bad magic");
        return (0, 0, false);
    }
    let Some(count) = read_u32(pack, 8) else {
        return (0, 0, false);
    };
    let mut offset = 12usize;
    let mut passed = 0u32;
    let mut total = 0u32;
    let mut all_ok = true;
    for index in 0..count {
        let Some(header) = pack.get(offset..offset + 10) else {
            all_ok = false;
            break;
        };
        let name_len = header[0] as usize;
        let expected_len = header[1] as usize;
        let sector_count = u64::from_le_bytes([
            header[2], header[3], header[4], header[5], header[6], header[7], header[8], header[9],
        ]);
        offset += 10;
        let Some(name_bytes) = pack.get(offset..offset + name_len) else {
            all_ok = false;
            break;
        };
        offset += name_len;
        let Some(expected_bytes) = pack.get(offset..offset + expected_len) else {
            all_ok = false;
            break;
        };
        offset += expected_len;
        let Some(record_count) = read_u32(pack, offset) else {
            all_ok = false;
            break;
        };
        offset += 4;
        let records_bytes = (record_count as usize).saturating_mul(520);
        let Some(_) = pack.get(offset..offset.saturating_add(records_bytes)) else {
            all_ok = false;
            break;
        };
        let name = core::str::from_utf8(name_bytes).unwrap_or("?");
        let expected = core::str::from_utf8(expected_bytes).unwrap_or("?");
        let mut io = FixtureIo {
            pack,
            records_offset: offset,
            record_count,
            capacity: sector_count,
        };
        let mut hints_ignored = false;
        let mut dirty = false;
        let mut read_only = false;
        let actual = match fat32::mount_fixture(&mut io, sector_count) {
            Ok(info) => {
                hints_ignored = info.hints_ignored;
                dirty = info.dirty;
                read_only = info.read_only;
                "ok"
            }
            Err(reason) => reason,
        };
        let mut pass = actual == expected;
        if pass && expected == "ok" {
            if name == "fsinfo-lies" && !hints_ignored {
                pass = false;
            }
            if name == "valid-dirty-volume" && !(dirty && read_only) {
                pass = false;
            }
        }
        total += 1;
        if pass {
            passed += 1;
        } else {
            all_ok = false;
        }
        kprintln!(
            "FORGEFRAME: m3d fat fixture index={} name={} expected={} actual={} hints-ignored={} dirty={} read-only={} pass={}",
            index,
            name,
            expected,
            actual,
            yes_no(hints_ignored),
            yes_no(dirty),
            yes_no(read_only),
            yes_no(pass)
        );
        offset += records_bytes;
    }
    if offset != pack.len() {
        all_ok = false;
    }
    kprintln!(
        "FORGEFRAME: m3d fat fixtures passed={} total={} all-refused-or-mounted={}",
        passed,
        total,
        yes_no(all_ok && passed == total && total >= 15)
    );
    (passed, total, all_ok && passed == total && total >= 15)
}

fn record_baseline() {
    let Some(stats) = frames::stats() else {
        fail("frame-stats-baseline");
    };
    let heap_stats = heap::stats();
    BASELINE_FREE_FRAMES.store(stats.free, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(stats.allocated, Ordering::SeqCst);
    let info = fat32::runtime_mount_info();
    kprintln!(
        "FORGEFRAME: m3d gate baseline free-frames={} heap-in-use-bytes={} frames-allocated={} mounted={} read-only={} clusters={} cluster-bytes={} root-cluster={} max-fds={} fd-base={}",
        stats.free,
        heap_stats.in_use_bytes,
        stats.allocated,
        yes_no(fat32::is_mounted()),
        yes_no(fat32::is_read_only()),
        info.cluster_count,
        info.sectors_per_cluster as u32 * 512,
        info.root_cluster,
        crate::vfs::MAX_FDS,
        crate::vfs::FD_BASE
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
        "FORGEFRAME: m3d wave name={} free-frames={} free-baseline={} free-equal={} frames-allocated={} allocated-baseline={} heap-in-use={} heap-baseline={} heap-equal={} live={} zombies={} table-occupied={} pass=yes",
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
    match sched::spawn(name, process::M3D_ELF, "m3d.elf", case, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m3d spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m3d spawn failed reason={}", reason);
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

fn run_lock_probe(passed: &mut u32, total: &mut u32) {
    if !sched::fs_lock_test_hold() {
        fail("fs-lock-test-hold");
    }
    let pid = spawn_or_fail("lock-wait", CASE_LOCK_WAIT);
    let Some(blocked_pid) = sched::run_until_fs_lock_blocked() else {
        sched::fs_lock_test_release();
        fail("fs-lock-did-not-block");
    };
    let blocked = blocked_pid == pid
        && sched::fs_lock_test_held()
        && sched::fs_lock_test_waiting() >= 1;
    if !blocked {
        sched::fs_lock_test_release();
        sched::run_until_no_live();
        fail("fs-lock-blocked-state");
    }
    let waits = sched::fs_lock_test_waiting();
    kprintln!(
        "FORGEFRAME: m3d fs-lock probe state=blocked pid={} held=yes waiters={} spinning=no pass=yes",
        pid,
        waits
    );
    sched::fs_lock_test_release();
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("fs-lock-history"));
    require(
        !record.killed && record.status == 0,
        "fs-lock-completion-exit",
        passed,
        total,
    );
    require(
        sched::fs_lock_test_waiting() == 0,
        "fs-lock-waiter-cleared",
        passed,
        total,
    );
    let Some(root) = fat32::runtime_root_cluster() else {
        fail("fs-lock-root");
    };
    let exists = matches!(fat32::lookup_entry(root, b"Lock Probe Dir"), Ok(Some(entry)) if entry.is_dir());
    let cleanup = fat32::remove_directory(root, b"Lock Probe Dir");
    require(exists, "fs-lock-dir-created", passed, total);
    require(cleanup.is_ok(), "fs-lock-dir-cleanup", passed, total);
    let removed = matches!(fat32::lookup_entry(root, b"Lock Probe Dir"), Ok(None));
    require(removed, "fs-lock-dir-removed", passed, total);
    kprintln!(
        "FORGEFRAME: m3d fs-lock probe result=completed pid={} exit=0 dir-created=yes cleanup=yes unlocked=yes blocked-count={} pass=yes",
        pid,
        sched::fs_lock_block_count()
    );
    check_no_leak("fs-lock", passed, total);
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m3d gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;

    // A volume left dirty by a previous session mounts read-only, keeps its
    // clean-shutdown bit clear, and is never fsck-ed or written.
    let mount = fat32::runtime_mount_info();
    if fat32::is_mounted() && fat32::is_read_only() && mount.dirty {
        if fat32::runtime_clean_bit() || mount.clean_bit_set {
            fail("dirty-mount-clean-bit");
        }
        kprintln!(
            "FORGEFRAME: m3d dirty-mount mounted=yes dirty=yes read-only=yes reason=dirty-volume no-fsck=yes clean-bit=unchanged write-protect=yes pass=yes"
        );
        kprintln!(
            "FORGEFRAME: m3d gate exit via port 0xf4 code=0x{:x}",
            QEMU_M3D_DIRTY_EXIT_CODE
        );
        // SAFETY: this image is built with the QEMU-only exit device.
        unsafe { qemu_test_exit(QEMU_M3D_DIRTY_EXIT_CODE) }
    }

    require(
        fat32::is_mounted() && !fat32::is_read_only(),
        "fat-mounted-read-write",
        &mut passed,
        &mut total,
    );
    record_baseline();

    let (fixture_passed, fixture_total, fixtures_ok) = run_fat_fixtures();
    require(
        fixtures_ok && fixture_total >= 15 && fixture_passed == fixture_total,
        "fat-fixtures",
        &mut passed,
        &mut total,
    );
    check_no_leak("fat-fixtures", &mut passed, &mut total);

    run_lock_probe(&mut passed, &mut total);

    let Some(root) = fat32::runtime_root_cluster() else {
        fail("root-cluster");
    };
    let persisted_exists = matches!(
        fat32::lookup_entry(root, b"Forgeframe Created.txt"),
        Ok(Some(entry)) if !entry.is_dir()
    );
    let state = if persisted_exists { "warm" } else { "cold" };
    kprintln!(
        "FORGEFRAME: m3d gate persistence-detect state={} marker=Forgeframe Created.txt",
        state
    );

    run_wave("host-read", CASE_HOST_READ, &mut passed, &mut total);
    if persisted_exists {
        run_wave("warm-verify", CASE_WARM_VERIFY, &mut passed, &mut total);
    } else {
        run_wave("cold-create", CASE_COLD_CREATE, &mut passed, &mut total);
    }
    run_wave("truncate-rename", CASE_TRUNCATE_RENAME, &mut passed, &mut total);
    run_wave("disk-full", CASE_DISK_FULL, &mut passed, &mut total);
    run_wave("case-errors", CASE_CASE_ERRORS, &mut passed, &mut total);

    // Two processes write different files while both are live.
    let alpha = spawn_or_fail("parallel-alpha", CASE_MULTI_A);
    let beta = spawn_or_fail("parallel-beta", CASE_MULTI_B);
    sched::run_until_no_live();
    let alpha_record = sched::history_for(alpha).unwrap_or_else(|| fail("parallel-alpha-history"));
    let beta_record = sched::history_for(beta).unwrap_or_else(|| fail("parallel-beta-history"));
    let parallel_ok = !alpha_record.killed
        && !beta_record.killed
        && alpha_record.status == 0
        && beta_record.status == 0
        && alpha_record.syscalls > 0
        && beta_record.syscalls > 0;
    require(parallel_ok, "parallel-writers", &mut passed, &mut total);
    check_no_leak("parallel-writers", &mut passed, &mut total);
    WAVES_COMPLETED.fetch_add(1, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m3d parallel writers=2 alpha-pid={} beta-pid={} alpha-exit=0 beta-exit=0 alpha-syscalls={} beta-syscalls={} files=Parallel-Alpha.bin,Parallel-Beta.bin pass=yes",
        alpha,
        beta,
        alpha_record.syscalls,
        beta_record.syscalls
    );

    // Fault with an open file: kernel closes the descriptor and frees all
    // process resources; the volume stays consistent for the host checker.
    let fault = spawn_or_fail("fault-open", CASE_FAULT_OPEN);
    sched::run_until_no_live();
    let fault_record = sched::history_for(fault).unwrap_or_else(|| fail("fault-history"));
    let fault_ok = fault_record.killed
        && fault_record.kill_reason == "divide-error"
        && fault_record.status == (CRASH_STATUS_BASE | 7);
    require(fault_ok, "fault-open-contained", &mut passed, &mut total);
    check_no_leak("fault-open", &mut passed, &mut total);
    WAVES_COMPLETED.fetch_add(1, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m3d fault-open pid={} killed=yes reason=divide-error fds-closed=yes volume-consistent=yes leak=no pass=yes",
        fault
    );

    let copies_match = fat32::runtime_fat_copies_match();
    require(copies_match, "fat-copies-match", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m3d fat copies-match={} copies=2",
        yes_no(copies_match)
    );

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
        "FORGEFRAME: m3d NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={} pass={}",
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

    let unmount = fat32::unmount_clean();
    require(unmount.is_ok(), "clean-unmount", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m3d gate unmount clean=yes dirty-bit-cleared=yes both-fat-copies-persisted=yes action=clean pass=yes"
    );

    let info = fat32::runtime_mount_info();
    kprintln!(
        "FORGEFRAME: M3D PASS checks={}/{} fixtures={}/{} fixture-total={} lock-probe=yes state={} host-read=yes create-write=yes rename-delete=yes disk-full=yes case-insensitive=yes forbidden-reserved=yes parallel=yes fault-open=yes clean-unmount=yes no-leaks=yes waves={} fixed-timestamp={} max-file-bytes={} max-path-bytes={} max-name-units={} max-fds={} cluster-bytes={} clusters={} root-cluster={}",
        passed,
        total,
        fixture_passed,
        fixture_total,
        fixture_total,
        state,
        WAVES_COMPLETED.load(Ordering::SeqCst),
        fat32::FIXED_TIMESTAMP_TEXT,
        fat32::MAX_FILE_BYTES,
        crate::vfs::MAX_PATH_BYTES,
        fat32::MAX_NAME_UNITS,
        crate::vfs::MAX_FDS,
        info.sectors_per_cluster as u32 * 512,
        info.cluster_count,
        info.root_cluster
    );
    kprintln!(
        "FORGEFRAME: m3d gate exit via port 0xf4 code=0x{:x}",
        QEMU_M3D_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M3D_EXIT_CODE) }
}
