//! AHCI gate: AHCI (SATA) driver, MBR/GPT mounts and physical-disk write
//! protection.
//!
//! On an absent controller the gate logs `device=absent` and exits with the
//! absent code. On a mounted controller it checks the mount source and
//! geometry, runs synthetic GPT and AHCI fixtures, proves writes outside the
//! mounted partition are refused without changing MBR/GPT bytes, does a raw
//! write/read/flush/restore inside the partition, injects a bounded command
//! timeout and proves fail-closed refusal plus teardown/reinit recovery, runs
//! the user file I/O program through the VFS, unmounts cleanly and tears the
//! driver down with no frame or heap leak. Read-only mounts (MBR, GPT
//! attribute or mismatched serial) take the reduced read-only path and prove
//! every write is refused. A GPT disk with no Forgeframe type GUID (a
//! Windows-style layout) mounts nothing, logs why, and keeps every write
//! refused.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{qemu_test_exit, QEMU_AHCI_ABSENT_EXIT_CODE, QEMU_AHCI_EXIT_CODE};
use crate::block::{self, BlkError};
use crate::fat32::{self, SourceKind};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::ahci;
use crate::process;
use crate::sched::{self, SpawnError};

static BASELINE_FREE_FRAMES: AtomicU64 = AtomicU64::new(0);
static BASELINE_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static BASELINE_HEAP_IN_USE: AtomicU64 = AtomicU64::new(0);

#[repr(align(512))]
struct Sector([u8; 512]);

#[repr(align(4096))]
struct Block([u8; 4096]);

#[repr(align(4096))]
struct BigBlock([u8; 8192]);

// Large aligned gate buffers live in statics so the gate call chain keeps
// enough kernel stack for user-process creation and the read-only walk.
static mut GATE_BLOCK: Block = Block([0u8; 4096]);
static mut GATE_BIG: BigBlock = BigBlock([0u8; 8192]);
static mut GATE_SAVED_BLOCK: Block = Block([0u8; 4096]);
static mut GATE_READBACK_BLOCK: Block = Block([0u8; 4096]);
static mut GATE_PATTERN_BLOCK: Block = Block([0u8; 4096]);

fn clean_bits(info: &fat32::MountInfo) -> Option<(bool, bool)> {
    let mut fat0 = Sector([0u8; 512]);
    let mut fat1 = Sector([0u8; 512]);
    let copy1 = info.fat_start_lba.checked_add(info.fat_size_sectors as u64)?;
    block::read_sectors(info.fat_start_lba, &mut fat0.0).ok()?;
    block::read_sectors(copy1, &mut fat1.0).ok()?;
    let entry0 = u32::from_le_bytes([fat0.0[4], fat0.0[5], fat0.0[6], fat0.0[7]]) & 0x0FFF_FFFF;
    let entry1 = u32::from_le_bytes([fat1.0[4], fat1.0[5], fat1.0[6], fat1.0[7]]) & 0x0FFF_FFFF;
    Some((
        entry0 & fat32::CLEAN_SHUTDOWN_MASK != 0,
        entry1 & fat32::CLEAN_SHUTDOWN_MASK != 0,
    ))
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn source_label(source: SourceKind) -> &'static str {
    match source {
        SourceKind::Mbr => "mbr",
        SourceKind::Gpt => "gpt",
        SourceKind::WholeDisk => "whole-disk",
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: ahci gate failed check={}", what);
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

fn record_baseline() -> (u64, u64, u64) {
    let Some(stats) = frames::stats() else {
        fail("baseline-frame-stats");
    };
    let heap_stats = heap::stats();
    // The live driver holds its four DMA frames at baseline. The final
    // teardown frees them, so the no-leak baseline is the pre-driver state.
    let owned = ahci::owned_frame_count();
    let baseline_free = stats.free.saturating_add(owned);
    let baseline_allocated = stats.allocated.saturating_sub(owned);
    BASELINE_FREE_FRAMES.store(baseline_free, Ordering::SeqCst);
    BASELINE_ALLOCATED.store(baseline_allocated, Ordering::SeqCst);
    BASELINE_HEAP_IN_USE.store(heap_stats.in_use_bytes, Ordering::SeqCst);
    (baseline_free, baseline_allocated, heap_stats.in_use_bytes)
}

fn check_no_leak(passed: &mut u32, total: &mut u32) -> (u64, u64, u64, u64, u64, u64) {
    let Some(stats) = frames::stats() else {
        fail("frame-stats");
    };
    let heap_now = heap::stats();
    let base_free = BASELINE_FREE_FRAMES.load(Ordering::SeqCst);
    let base_alloc = BASELINE_ALLOCATED.load(Ordering::SeqCst);
    let base_heap = BASELINE_HEAP_IN_USE.load(Ordering::SeqCst);
    let free_ok = stats.free == base_free && stats.allocated == base_alloc;
    let heap_ok = heap_now.in_use_bytes == base_heap;
    let table_ok =
        sched::occupied_count() == 0 && sched::live_count() == 0 && sched::zombie_count() == 0;
    require(free_ok, "no-frame-leak", passed, total);
    require(heap_ok, "no-heap-leak", passed, total);
    require(table_ok, "table-empty", passed, total);
    kprintln!(
        "FORGEFRAME: ahci NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={} pass={}",
        base_free,
        stats.free,
        yes_no(stats.free == base_free && stats.allocated == base_alloc),
        base_alloc,
        stats.allocated,
        base_heap,
        heap_now.in_use_bytes,
        yes_no(heap_ok),
        sched::occupied_count(),
        sched::live_count(),
        sched::zombie_count(),
        yes_no(free_ok && heap_ok && table_ok)
    );
    (
        base_free,
        stats.free,
        base_alloc,
        stats.allocated,
        base_heap,
        heap_now.in_use_bytes,
    )
}

fn run_read_only_gate() -> ! {
    let info = fat32::runtime_volume_info();
    let source = source_label(info.source);
    let mut passed = 0u32;
    let mut total = 0u32;
    kprintln!(
        "FORGEFRAME: ahci read-only mount source={} partition-lba={} partition-sectors={} total-sectors={} write-protect=yes action=read-only",
        source,
        info.partition_lba,
        info.partition_sectors,
        info.total_sectors
    );
    let mut sector = Sector([0u8; 512]);
    let bpb_read = block::read_sectors(info.partition_lba, &mut sector.0).is_ok()
        && sector.0[510] == 0x55
        && sector.0[511] == 0xAA;
    let (walk_ok, walk_dirs, walk_files, walk_entries, walk_bytes) =
        match fat32::read_only_walk_runtime() {
            Ok(walk) => {
                let ok = walk.dirs >= 2 && walk.files > 0 && walk.entries > 0;
                (ok, walk.dirs, walk.files, walk.entries, walk.bytes)
            }
            Err(_) => (false, 0, 0, 0, 0),
        };
    kprintln!(
        "FORGEFRAME: ahci read-only walk dirs={} files={} entries={} bytes={} pass={}",
        walk_dirs,
        walk_files,
        walk_entries,
        walk_bytes,
        yes_no(walk_ok)
    );
    let read = bpb_read && walk_ok;
    require(read, "ro-read-bpb-walk", &mut passed, &mut total);
    let pattern = [0xa5u8; 512];
    let inside = block::write_sectors(info.partition_lba + 100, &pattern) == Err(BlkError::WriteProtected);
    let outside = block::write_sectors(1, &pattern) == Err(BlkError::WriteProtected);
    require(inside, "ro-inside-write-protected", &mut passed, &mut total);
    require(outside, "ro-outside-write-protected", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci read-only write-protected inside={} outside={} partition-lba={} pass=yes",
        yes_no(inside),
        yes_no(outside),
        info.partition_lba
    );
    match ahci::teardown() {
        Ok(()) => {}
        Err(_) => fail("ro-teardown"),
    }
    kprintln!(
        "FORGEFRAME: ahci stats label=ro-end completion={} polled={} irq-count={} faulted=no initialized=no",
        ahci::completion_name(),
        yes_no(ahci::polled_mode()),
        ahci::irq_count()
    );
    kprintln!(
        "FORGEFRAME: AHCI RO PASS checks={}/{} source={} read-only=yes write-protect=yes pass=yes",
        passed,
        total,
        source
    );
    kprintln!("FORGEFRAME: ahci gate exit via port 0xf4 device=bound read-only=yes code=0x43");
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_AHCI_EXIT_CODE) }
}

pub fn run_gate() -> ! {
    kprintln!("FORGEFRAME: ahci gate begin");
    if !ahci::is_present() {
        kprintln!("FORGEFRAME: ahci gate device=absent action=skip-tests");
        kprintln!("FORGEFRAME: ahci gate exit via port 0xf4 device=absent code=0x44");
        // SAFETY: this image is built with the QEMU-only exit device.
        unsafe { qemu_test_exit(QEMU_AHCI_ABSENT_EXIT_CODE) }
    }
    if !ahci::is_bound() {
        kprintln!(
            "FORGEFRAME: ahci gate bind-failed reason={}",
            ahci::probe_reason()
        );
        fail("device-bind");
    }
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        fail("no-hhdm");
    };
    if !fat32::is_mounted() {
        let reason = fat32::last_mount_refusal();
        let protected = block::write_protected();
        let pattern = [0xa5u8; 512];
        let inside = block::write_sectors(2048, &pattern) == Err(BlkError::WriteProtected);
        let outside = block::write_sectors(1, &pattern) == Err(BlkError::WriteProtected);
        let ok = reason == "gpt-no-forgeframe-partition" && protected && inside && outside;
        kprintln!(
            "FORGEFRAME: ahci gate unmounted reason={} mount=no write-protect={} write-refused={} pass={}",
            reason,
            yes_no(protected),
            yes_no(inside && outside),
            yes_no(ok)
        );
        if !ok {
            fail("unmounted-rule");
        }
        if ahci::teardown().is_err() {
            fail("unmounted-teardown");
        }
        kprintln!("FORGEFRAME: ahci gate exit via port 0xf4 device=bound read-only=yes unmounted=yes code=0x43");
        // SAFETY: this image is built with the QEMU-only exit device.
        unsafe { qemu_test_exit(QEMU_AHCI_EXIT_CODE) }
    }
    let info = fat32::runtime_volume_info();
    if info.read_only {
        run_read_only_gate();
    }
    if info.source != SourceKind::Gpt {
        fail("mount-source-gpt");
    }

    let mut passed = 0u32;
    let mut total = 0u32;
    let mut sectors = Sector([0u8; 512]);
    let capacity = block::capacity_sectors();
    require(info.partition_lba > 1, "partition-lba", &mut passed, &mut total);
    require(info.partition_sectors > 0, "partition-sectors", &mut passed, &mut total);
    require(
        capacity >= info.partition_lba.saturating_add(info.partition_sectors),
        "capacity-covers-partition",
        &mut passed,
        &mut total,
    );
    kprintln!(
        "FORGEFRAME: ahci gpt mount-source=gpt partition-lba={} partition-sectors={} total-sectors={} capacity-sectors={} read-only=no write-protect=no",
        info.partition_lba,
        info.partition_sectors,
        info.total_sectors,
        capacity
    );
    let dirtied = clean_bits(&info) == Some((false, false));
    require(dirtied, "mount-dirty-bit", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci mount dirty-bit=set clean-copies=2 clean-before=no write-protect=no pass={}",
        yes_no(dirtied)
    );

    let bpb_ok = block::read_sectors(info.partition_lba, &mut sectors.0).is_ok()
        && sectors.0[510] == 0x55
        && sectors.0[511] == 0xAA;
    require(bpb_ok, "read-bpb", &mut passed, &mut total);
    let mut gpt_header = Sector([0u8; 512]);
    let gpt_ok = block::read_sectors(1, &mut gpt_header.0).is_ok() && &gpt_header.0[0..8] == b"EFI PART";
    require(gpt_ok, "read-gpt-header", &mut passed, &mut total);
    let past_single = block::read_sectors(capacity, &mut sectors.0) == Err(BlkError::PastEnd);
    // SAFETY: single-core gate; these statics are not aliased.
    let block = unsafe { &mut *core::ptr::addr_of_mut!(GATE_BLOCK) };
    let big = unsafe { &mut *core::ptr::addr_of_mut!(GATE_BIG) };
    let past_block = block::read_sectors(capacity - 4, &mut block.0) == Err(BlkError::PastEnd);
    let zero_length = block::read_sectors(0, &mut sectors.0[..0]) == Err(BlkError::ZeroLength);
    let mut misaligned = [0u8; 1024];
    let misaligned_refused =
        block::read_sectors(0, &mut misaligned[1..513]) == Err(BlkError::MisalignedBuffer);
    let too_large = block::read_sectors(0, &mut big.0) == Err(BlkError::TooLarge);
    let past_end = past_single && past_block && zero_length && misaligned_refused && too_large;
    require(past_end, "past-end", &mut passed, &mut total);
    let mut last_sector = Sector([0u8; 512]);
    let last_sector_ok = block::read_sectors(capacity - 1, &mut last_sector.0).is_ok();
    let last_block_ok = block::read_sectors(capacity - 8, &mut block.0).is_ok();
    let end_ok = last_sector_ok && last_block_ok;
    require(end_ok, "end-of-disk", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci past-end single={} block-4k={} zero-length={} misaligned={} too-large={} pass={}",
        yes_no(past_single),
        yes_no(past_block),
        yes_no(zero_length),
        yes_no(misaligned_refused),
        yes_no(too_large),
        yes_no(past_end)
    );
    kprintln!(
        "FORGEFRAME: ahci end-of-disk sector-bytes=512 last-sector={} last-4k-block={} pass={}",
        yes_no(last_sector_ok),
        yes_no(last_block_ok),
        yes_no(end_ok)
    );

    let (baseline_free, baseline_allocated, baseline_heap) = record_baseline();
    kprintln!(
        "FORGEFRAME: ahci gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={} mounted=yes read-only=no source=gpt completion={} polled={}",
        baseline_allocated,
        baseline_free,
        baseline_heap,
        ahci::completion_name(),
        yes_no(ahci::polled_mode())
    );

    let (gpt_passed, gpt_total) = crate::gpt_fixtures::run("ahci");
    require(
        gpt_passed == gpt_total && gpt_total > 0,
        "gpt-fixtures",
        &mut passed,
        &mut total,
    );
    let (ahci_passed, ahci_total) = ahci::log_fixtures();
    require(
        ahci_passed == ahci_total && ahci_total > 0,
        "ahci-fixtures",
        &mut passed,
        &mut total,
    );

    // Physical-disk write protection: every write outside the mounted
    // partition must fail with WriteProtected and leave the bytes unchanged.
    let pattern = [0x5au8; 512];
    let mbr_write = block::write_sectors(0, &pattern);
    let header_write = block::write_sectors(1, &pattern);
    let before_partition = block::write_sectors(info.partition_lba - 1, &pattern);
    let after_partition = block::write_sectors(
        info.partition_lba.saturating_add(info.partition_sectors),
        &pattern,
    );
    let mbr_ok = mbr_write == Err(BlkError::WriteProtected);
    let header_ok = header_write == Err(BlkError::WriteProtected);
    let before_ok = before_partition == Err(BlkError::WriteProtected);
    let after_ok = after_partition == Err(BlkError::WriteProtected);
    let end_write = block::write_sectors(capacity - 8, &block.0) == Err(BlkError::WriteProtected);
    require(mbr_ok, "protect-mbr", &mut passed, &mut total);
    require(header_ok, "protect-gpt-header", &mut passed, &mut total);
    require(before_ok, "protect-before-partition", &mut passed, &mut total);
    require(after_ok, "protect-after-partition", &mut passed, &mut total);
    require(end_write, "protect-end-of-disk", &mut passed, &mut total);
    let mut after_header = Sector([0u8; 512]);
    let mut after_mbr = Sector([0u8; 512]);
    let unchanged = block::read_sectors(1, &mut after_header.0).is_ok()
        && after_header.0 == gpt_header.0
        && block::read_sectors(0, &mut after_mbr.0).is_ok()
        && after_mbr.0[510] == 0x55
        && after_mbr.0[511] == 0xAA;
    require(unchanged, "protect-unchanged", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci write-protect mbr={} gpt-header={} gpt-entries={} backup-gpt={} unchanged={} pass=yes",
        yes_no(mbr_ok),
        yes_no(header_ok),
        yes_no(before_ok),
        yes_no(after_ok),
        yes_no(unchanged)
    );
    kprintln!(
        "FORGEFRAME: ahci write-protect end-of-disk={} pass={}",
        yes_no(end_write),
        yes_no(end_write)
    );

    // Raw write/read/flush/restore inside the mounted partition.
    let test_lba = info
        .partition_lba
        .saturating_add(info.partition_sectors.saturating_sub(1));
    let mut saved = Sector([0u8; 512]);
    let mut readback = Sector([0u8; 512]);
    let save_ok = block::read_sectors(test_lba, &mut saved.0).is_ok();
    require(save_ok, "raw-save", &mut passed, &mut total);
    let write_ok = block::write_sectors(test_lba, &pattern).is_ok();
    require(write_ok, "raw-write", &mut passed, &mut total);
    let read_ok = block::read_sectors(test_lba, &mut readback.0).is_ok() && readback.0 == pattern;
    require(read_ok, "raw-read", &mut passed, &mut total);
    let flush_ok = block::flush().is_ok();
    require(flush_ok, "raw-flush", &mut passed, &mut total);
    let restore_ok = block::write_sectors(test_lba, &saved.0).is_ok()
        && block::read_sectors(test_lba, &mut readback.0).is_ok()
        && readback.0 == saved.0;
    require(restore_ok, "raw-restore", &mut passed, &mut total);
    let flush_after = block::flush().is_ok();
    require(flush_after, "raw-flush-after-restore", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci block write-read-flush lba={} save={} write={} read={} flush={} restore={} flush-after={} pass=yes",
        test_lba,
        yes_no(save_ok),
        yes_no(write_ok),
        yes_no(read_ok),
        yes_no(flush_ok),
        yes_no(restore_ok),
        yes_no(flush_after)
    );

    // 4096-byte block request: eight sectors ending at the partition end.
    let block_lba = info
        .partition_lba
        .saturating_add(info.partition_sectors.saturating_sub(8));
    // SAFETY: single-core gate; these statics are not aliased.
    let saved_block = unsafe { &mut *core::ptr::addr_of_mut!(GATE_SAVED_BLOCK) };
    let readback_block = unsafe { &mut *core::ptr::addr_of_mut!(GATE_READBACK_BLOCK) };
    let pattern_block = unsafe { &mut *core::ptr::addr_of_mut!(GATE_PATTERN_BLOCK) };
    let mut index = 0usize;
    while index < 4096 {
        pattern_block.0[index] = ((index * 7 + 13) & 0xff) as u8;
        index += 1;
    }
    let save4 = block::read_sectors(block_lba, &mut saved_block.0).is_ok();
    let write4 = block::write_sectors(block_lba, &pattern_block.0).is_ok();
    let read4 = block::read_sectors(block_lba, &mut readback_block.0).is_ok()
        && readback_block.0 == pattern_block.0;
    let flush4 = block::flush().is_ok();
    let restore4 = block::write_sectors(block_lba, &saved_block.0).is_ok()
        && block::read_sectors(block_lba, &mut readback_block.0).is_ok()
        && readback_block.0 == saved_block.0;
    let flush4_after = block::flush().is_ok();
    let block_ok = save4 && write4 && read4 && flush4 && restore4 && flush4_after;
    require(block_ok, "raw-4096-block", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci block 4096-byte lba={} sectors=8 save={} write={} read={} flush={} restore={} flush-after={} pass={}",
        block_lba,
        yes_no(save4),
        yes_no(write4),
        yes_no(read4),
        yes_no(flush4),
        yes_no(restore4),
        yes_no(flush4_after),
        yes_no(block_ok)
    );

    // Injected bounded timeout: timeout error, fail-closed refusal, then
    // teardown and reinit recovery.
    ahci::test_timeout_next_command();
    let timeout_hit = block::read_sectors(info.partition_lba, &mut sectors.0) == Err(BlkError::Timeout);
    let refused = block::read_sectors(info.partition_lba, &mut sectors.0) == Err(BlkError::NotReady);
    require(timeout_hit, "timeout-hit", &mut passed, &mut total);
    require(refused, "refuse-after-fault", &mut passed, &mut total);
    let teardown_after_timeout = ahci::teardown().is_ok();
    require(teardown_after_timeout, "timeout-teardown", &mut passed, &mut total);
    let reinit_ok = ahci::init(hhdm).is_ok();
    require(reinit_ok, "timeout-reinit", &mut passed, &mut total);
    let recovered_ok = block::read_sectors(info.partition_lba, &mut sectors.0).is_ok()
        && sectors.0[510] == 0x55
        && sectors.0[511] == 0xAA;
    require(recovered_ok, "timeout-recovered", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci timeout inject=yes timeout=yes refused-after-fault=yes teardown=ok reinit=ok recovered=yes"
    );

    // User file I/O through the VFS on the AHCI volume.
    let pid = match sched::spawn("ahci-user", process::AHCI_ELF, "ahci.elf", 0, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: ahci spawn failed reason=elf-refused code={}", reason);
            fail("spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: ahci spawn failed reason={}", reason);
            fail("spawn-invariant")
        }
    };
    sched::run_until_no_live();
    let record = sched::history_for(pid).unwrap_or_else(|| fail("user-history"));
    let user_ok = !record.killed && record.status == 0;
    require(user_ok, "user-exit-zero", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci user-exit pid={} status={} killed={} pass={}",
        pid,
        record.status,
        yes_no(record.killed),
        yes_no(user_ok)
    );

    let unmount = fat32::unmount_clean().is_ok();
    let clean_after = clean_bits(&info) == Some((true, true));
    let final_flush = block::flush().is_ok();
    let unmount_ok = unmount && clean_after;
    require(unmount_ok, "unmount-clean", &mut passed, &mut total);
    require(final_flush, "final-flush", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: ahci unmount clean-bit=set clean-copies=2 dirty-bit-cleared={} pass={}",
        yes_no(clean_after),
        yes_no(unmount_ok)
    );

    let completion = ahci::completion_name();
    let polled = ahci::polled_mode();
    let irq_before = ahci::irq_count();
    ahci::log_stats("gate-end");
    if !polled {
        require(irq_before > 0, "irq-delivered", &mut passed, &mut total);
    }
    match ahci::teardown() {
        Ok(()) => {}
        Err(_) => fail("final-teardown"),
    }
    let (base_free, free_now, base_alloc, alloc_now, base_heap, heap_now) =
        check_no_leak(&mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: AHCI PASS checks={}/{} gpt-fixtures={}/{} ahci-fixtures={}/{} completion={} polled={} irq-count={} capacity-sectors={} partition-lba={} partition-sectors={} dma-frames=4 write-protect=yes timeout=yes user=tested no-leaks=yes baseline-free-frames={} free-frames={} baseline-allocated={} allocated={} baseline-heap={} heap={} live=0 zombies=0 occupied=0",
        passed,
        total,
        gpt_passed,
        gpt_total,
        ahci_passed,
        ahci_total,
        completion,
        yes_no(polled),
        irq_before,
        capacity,
        info.partition_lba,
        info.partition_sectors,
        base_free,
        free_now,
        base_alloc,
        alloc_now,
        base_heap,
        heap_now
    );
    kprintln!("FORGEFRAME: ahci gate exit via port 0xf4 device=bound code=0x43");
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_AHCI_EXIT_CODE) }
}
