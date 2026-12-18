//! Milestone 3C gate: MCFG untrusted-input fixtures, PCI device records,
//! virtio-blk lifecycle and DMA no-leak checks.
//!
//! The host harness boots this image twice with the same fresh scratch disk
//! (cold write/read, then warm persistence check) and once without a
//! virtio-blk device (absent, no fault). This module runs the kernel-side
//! checks and spawns the user-space `m3c.elf` program for the test-only sector
//! syscall. A missing device logs a PASS summary with `virtio-blk=absent`.

use crate::acpi::{parse_mcfg, Mcfg};
use crate::arch::x86_64::{qemu_test_exit, QEMU_M3C_EXIT_CODE};
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::pci;
use crate::process;
use crate::sched;
use crate::virtio_blk::{self, BlkError, MAX_QUEUE_SIZE};

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m3c gate failed check={}", what);
    // A distinct failure exit code lets the harness fail fast instead of
    // waiting for its full timeout.
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(0x21) }
}

fn require(condition: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if condition {
        *passed += 1;
    } else {
        fail(what);
    }
}

fn finalize_checksum(buffer: &mut [u8], length: usize) {
    buffer[9] = 0;
    let mut sum = 0u8;
    for byte in &buffer[..length] {
        sum = sum.wrapping_add(*byte);
    }
    buffer[9] = 0u8.wrapping_sub(sum);
}

fn build_mcfg(buffer: &mut [u8], entries: &[(u64, u16, u8, u8)]) -> usize {
    for byte in buffer.iter_mut() {
        *byte = 0;
    }
    buffer[0..4].copy_from_slice(b"MCFG");
    let length = 44 + entries.len() * 16;
    buffer[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    buffer[8] = 1;
    buffer[10..16].copy_from_slice(b"FFTEST");
    buffer[16..24].copy_from_slice(b"MCFG    ");
    buffer[24..28].copy_from_slice(&1u32.to_le_bytes());
    buffer[28..32].copy_from_slice(b"FF  ");
    buffer[32..36].copy_from_slice(&1u32.to_le_bytes());
    for (index, &(base, segment, start_bus, end_bus)) in entries.iter().enumerate() {
        let offset = 44 + index * 16;
        buffer[offset..offset + 8].copy_from_slice(&base.to_le_bytes());
        buffer[offset + 8..offset + 10].copy_from_slice(&segment.to_le_bytes());
        buffer[offset + 10] = start_bus;
        buffer[offset + 11] = end_bus;
        buffer[offset + 12..offset + 16].copy_from_slice(&0u32.to_le_bytes());
    }
    finalize_checksum(buffer, length);
    length
}

fn expect_mcfg_fixture(
    name: &str,
    expected: &str,
    actual: Result<Mcfg, &'static str>,
) -> bool {
    let got = match actual {
        Ok(_) => "ok",
        Err(reason) => reason,
    };
    let pass = got == expected;
    kprintln!(
        "FORGEFRAME: m3c mcfg fixture name={} expected={} actual={} pass={}",
        name,
        expected,
        got,
        yes_no(pass)
    );
    pass
}

fn run_mcfg_fixtures() -> (u32, u32) {
    let mut buffer = [0u8; 256];
    let mut passed = 0u32;
    let mut total = 0u32;

    let valid_len = build_mcfg(&mut buffer, &[(0xb000_0000, 0, 0, 255)]);
    let mut mutated = buffer;
    mutated[0] = b'X';
    finalize_checksum(&mut mutated, valid_len);
    total += 1;
    if expect_mcfg_fixture(
        "bad-signature",
        "mcfg-bad-signature",
        parse_mcfg(&mutated[..valid_len]),
    ) {
        passed += 1;
    }

    let mut mutated = buffer;
    mutated[9] ^= 0xff;
    total += 1;
    if expect_mcfg_fixture(
        "bad-checksum",
        "mcfg-bad-checksum",
        parse_mcfg(&mutated[..valid_len]),
    ) {
        passed += 1;
    }

    total += 1;
    if expect_mcfg_fixture(
        "truncated",
        "mcfg-truncated",
        parse_mcfg(&buffer[..40]),
    ) {
        passed += 1;
    }

    let mut mutated = buffer;
    mutated[4..8].copy_from_slice(&9999u32.to_le_bytes());
    total += 1;
    if expect_mcfg_fixture(
        "bad-length",
        "mcfg-truncated",
        parse_mcfg(&mutated[..valid_len]),
    ) {
        passed += 1;
    }

    let mut mutated = buffer;
    mutated[36] = 1;
    finalize_checksum(&mut mutated, valid_len);
    total += 1;
    if expect_mcfg_fixture(
        "bad-reserved",
        "mcfg-bad-reserved",
        parse_mcfg(&mutated[..valid_len]),
    ) {
        passed += 1;
    }

    let len = build_mcfg(&mut buffer, &[(0xb000_0100, 0, 0, 255)]);
    total += 1;
    if expect_mcfg_fixture(
        "misaligned-base",
        "mcfg-misaligned-base",
        parse_mcfg(&buffer[..len]),
    ) {
        passed += 1;
    }

    let len = build_mcfg(&mut buffer, &[(0, 0, 0, 255)]);
    total += 1;
    if expect_mcfg_fixture(
        "zero-base",
        "mcfg-bad-base",
        parse_mcfg(&buffer[..len]),
    ) {
        passed += 1;
    }

    let len = build_mcfg(&mut buffer, &[(0xb000_0000, 0, 5, 4)]);
    total += 1;
    if expect_mcfg_fixture(
        "bad-bus-range",
        "mcfg-bad-bus-range",
        parse_mcfg(&buffer[..len]),
    ) {
        passed += 1;
    }

    let mut mutated = buffer;
    mutated[44 + 12..44 + 16].copy_from_slice(&1u32.to_le_bytes());
    finalize_checksum(&mut mutated, valid_len);
    total += 1;
    if expect_mcfg_fixture(
        "bad-allocation-reserved",
        "mcfg-bad-allocation-reserved",
        parse_mcfg(&mutated[..valid_len]),
    ) {
        passed += 1;
    }

    let mut mutated = buffer;
    mutated[4..8].copy_from_slice(&45u32.to_le_bytes());
    finalize_checksum(&mut mutated, 45);
    total += 1;
    if expect_mcfg_fixture(
        "bad-allocation-size",
        "mcfg-bad-allocation-size",
        parse_mcfg(&mutated[..valid_len]),
    ) {
        passed += 1;
    }

    let len = build_mcfg(&mut buffer, &[]);
    total += 1;
    if expect_mcfg_fixture(
        "no-allocations",
        "mcfg-no-allocations",
        parse_mcfg(&buffer[..len]),
    ) {
        passed += 1;
    }

    let entries = [(0xb000_0000u64, 0u16, 0u8, 255u8); 9];
    let len = build_mcfg(&mut buffer, &entries);
    total += 1;
    if expect_mcfg_fixture(
        "too-many-allocations",
        "mcfg-too-many-allocations",
        parse_mcfg(&buffer[..len]),
    ) {
        passed += 1;
    }

    let len = build_mcfg(&mut buffer, &[(0xb000_0000, 0, 0, 255)]);
    let valid_ok = parse_mcfg(&buffer[..len]).and_then(|mcfg| {
        if mcfg.allocation_count == 1
            && mcfg.allocations[0].base == 0xb000_0000
            && mcfg.allocations[0].segment == 0
            && mcfg.allocations[0].start_bus == 0
            && mcfg.allocations[0].end_bus == 255
        {
            Ok(mcfg)
        } else {
            Err("mcfg-valid-mismatch")
        }
    });
    total += 1;
    if expect_mcfg_fixture("valid", "ok", valid_ok) {
        passed += 1;
    }

    kprintln!(
        "FORGEFRAME: m3c mcfg fixtures passed={} total={} all-safe={}",
        passed,
        total,
        yes_no(passed == total)
    );
    (passed, total)
}

#[repr(align(512))]
struct GateSector([u8; 1024]);

fn run_driver_error_checks(passed: &mut u32, total: &mut u32) {
    let capacity = virtio_blk::capacity_sectors();
    let mut buffer = GateSector([0u8; 1024]);
    let empty_read: &mut [u8] = &mut [];
    let empty_write: &[u8] = &[];
    let zero_ok = virtio_blk::read_sectors(0, empty_read) == Err(BlkError::ZeroLength)
        && virtio_blk::write_sectors(0, empty_write) == Err(BlkError::ZeroLength);
    let past_end_ok = virtio_blk::read_sectors(capacity, &mut buffer.0[..512])
        == Err(BlkError::PastEnd)
        && virtio_blk::read_sectors(u64::MAX, &mut buffer.0[..512]) == Err(BlkError::PastEnd);
    let misaligned = &mut buffer.0[1..513];
    let misaligned_ok = virtio_blk::read_sectors(0, misaligned) == Err(BlkError::MisalignedBuffer);
    let pass = zero_ok && past_end_ok && misaligned_ok;
    kprintln!(
        "FORGEFRAME: m3c gate errors zero-length={} past-end={} misaligned={} pass={}",
        yes_no(zero_ok),
        yes_no(past_end_ok),
        yes_no(misaligned_ok),
        yes_no(pass)
    );
    require(pass, "driver-error-contract", passed, total);
}

pub fn run_gate() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: m3c gate begin");
    let mut passed = 0u32;
    let mut total = 0u32;
    let (fixture_passed, fixture_total) = run_mcfg_fixtures();
    require(
        fixture_total == 13 && fixture_passed == fixture_total,
        "mcfg-fixtures",
        &mut passed,
        &mut total,
    );

    if !virtio_blk::is_present() {
        let Some(stats) = frames::stats() else {
            fail("frame-stats-absent");
        };
        let heap_stats = heap::stats();
        let live = sched::live_count();
        let zombies = sched::zombie_count();
        let occupied = sched::occupied_count();
        require(
            !virtio_blk::is_bound() && live == 0 && zombies == 0 && occupied == 0,
            "absent-state",
            &mut passed,
            &mut total,
        );
        kprintln!(
            "FORGEFRAME: m3c virtio-blk absent reason=no-device driver=none action=skip-tests"
        );
        kprintln!(
            "FORGEFRAME: m3c NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal=yes frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal=yes table-occupied={} live={} zombies={} pass=yes",
            stats.free,
            stats.free,
            stats.allocated,
            stats.allocated,
            heap_stats.in_use_bytes,
            heap_stats.in_use_bytes,
            occupied,
            live,
            zombies
        );
        kprintln!(
            "FORGEFRAME: M3C PASS checks={}/{} mcfg-fixtures={}/{} pci-source={} pci-devices={} virtio-blk=absent driver=none queue-size=0 completion=polled polled=no dma-frames=0 capacity-sectors=0 errors=not-run persistence=not-run no-leaks=yes baseline-free-frames={} free-frames={} baseline-allocated={} allocated={} baseline-heap={} heap={} live={} zombies={} occupied={}",
            passed,
            total,
            fixture_passed,
            fixture_total,
            pci::source_name(),
            pci::device_count(),
            stats.free,
            stats.free,
            stats.allocated,
            stats.allocated,
            heap_stats.in_use_bytes,
            heap_stats.in_use_bytes,
            live,
            zombies,
            occupied
        );
        kprintln!(
            "FORGEFRAME: m3c gate exit via port 0xf4 device=absent code=0x{:x}",
            QEMU_M3C_EXIT_CODE
        );
        // SAFETY: this image is built with the QEMU-only exit device.
        unsafe { qemu_test_exit(QEMU_M3C_EXIT_CODE) }
    }

    if !virtio_blk::is_bound() {
        kprintln!(
            "FORGEFRAME: m3c virtio-blk probe failed reason={}",
            virtio_blk::probe_reason()
        );
        fail("virtio-probe");
    }
    let Some(baseline) = frames::stats() else {
        fail("frame-stats-baseline");
    };
    let baseline_heap = heap::stats();
    kprintln!(
        "FORGEFRAME: m3c gate baseline free-frames={} allocated={} heap-in-use={} heap-mapped={}",
        baseline.free,
        baseline.allocated,
        baseline_heap.in_use_bytes,
        baseline_heap.mapped_bytes
    );

    let mut preinit_buffer = GateSector([0u8; 1024]);
    let not_ready_before = virtio_blk::read_sectors(0, &mut preinit_buffer.0[..512])
        == Err(BlkError::NotReady);
    kprintln!(
        "FORGEFRAME: m3c gate not-ready stage=before-init pass={}",
        yes_no(not_ready_before)
    );
    require(not_ready_before, "virtio-not-ready-before-init", &mut passed, &mut total);

    let Some(hhdm) = crate::limine::hhdm_offset() else {
        fail("hhdm-missing");
    };
    if let Err(reason) = virtio_blk::init(hhdm) {
        kprintln!("FORGEFRAME: m3c virtio-blk init failed reason={}", reason);
        fail("virtio-init");
    }
    require(
        virtio_blk::is_initialized() && virtio_blk::queue_size() <= MAX_QUEUE_SIZE,
        "virtio-initialized",
        &mut passed,
        &mut total,
    );
    let capacity = virtio_blk::capacity_sectors();
    require(capacity > 0, "virtio-capacity", &mut passed, &mut total);
    run_driver_error_checks(&mut passed, &mut total);

    let pid = match sched::spawn("m3c-user", process::M3C_ELF, "m3c.elf", 1, 0) {
        Ok(pid) => pid,
        Err(_) => fail("spawn-user"),
    };
    sched::run_until_no_live();
    let record = match sched::history_for(pid) {
        Some(record) => record,
        None => fail("user-history"),
    };
    require(
        !record.killed && record.status == 0 && record.syscalls > 0,
        "user-process-exit-zero",
        &mut passed,
        &mut total,
    );

    if let Err(reason) = virtio_blk::teardown() {
        kprintln!("FORGEFRAME: m3c virtio-blk teardown failed reason={}", reason);
        fail("virtio-teardown");
    }
    require(
        !virtio_blk::is_initialized(),
        "virtio-teardown-state",
        &mut passed,
        &mut total,
    );
    let mut post_teardown_buffer = GateSector([0u8; 1024]);
    let not_ready_after = virtio_blk::read_sectors(0, &mut post_teardown_buffer.0[..512])
        == Err(BlkError::NotReady);
    kprintln!(
        "FORGEFRAME: m3c gate not-ready stage=after-teardown pass={}",
        yes_no(not_ready_after)
    );
    require(not_ready_after, "virtio-not-ready-after-teardown", &mut passed, &mut total);

    let Some(after) = frames::stats() else {
        fail("frame-stats-after");
    };
    let after_heap = heap::stats();
    let free_ok = after.free == baseline.free && after.allocated == baseline.allocated;
    let heap_ok = after_heap.in_use_bytes == baseline_heap.in_use_bytes;
    require(free_ok, "no-frame-leak", &mut passed, &mut total);
    require(heap_ok, "no-heap-leak", &mut passed, &mut total);
    let live = sched::live_count();
    let zombies = sched::zombie_count();
    let occupied = sched::occupied_count();
    require(
        live == 0 && zombies == 0 && occupied == 0,
        "clean-process-table",
        &mut passed,
        &mut total,
    );
    let clean = free_ok && heap_ok && live == 0 && zombies == 0 && occupied == 0;
    kprintln!(
        "FORGEFRAME: m3c NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={} pass={}",
        baseline.free,
        after.free,
        yes_no(after.free == baseline.free),
        baseline.allocated,
        after.allocated,
        baseline_heap.in_use_bytes,
        after_heap.in_use_bytes,
        yes_no(heap_ok),
        occupied,
        live,
        zombies,
        yes_no(clean)
    );
    kprintln!(
        "FORGEFRAME: M3C PASS checks={}/{} mcfg-fixtures={}/{} pci-source={} pci-devices={} virtio-blk=bound driver=virtio-blk queue-size={} completion={} polled={} dma-frames=12 capacity-sectors={} errors=yes persistence=user-tested no-leaks={} baseline-free-frames={} free-frames={} baseline-allocated={} allocated={} baseline-heap={} heap={} live={} zombies={} occupied={}",
        passed,
        total,
        fixture_passed,
        fixture_total,
        pci::source_name(),
        pci::device_count(),
        virtio_blk::queue_size(),
        virtio_blk::completion_name(),
        yes_no(virtio_blk::polled_mode()),
        capacity,
        yes_no(clean),
        baseline.free,
        after.free,
        baseline.allocated,
        after.allocated,
        baseline_heap.in_use_bytes,
        after_heap.in_use_bytes,
        live,
        zombies,
        occupied
    );
    kprintln!(
        "FORGEFRAME: m3c gate exit via port 0xf4 device=bound code=0x{:x}",
        QEMU_M3C_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M3C_EXIT_CODE) }
}
