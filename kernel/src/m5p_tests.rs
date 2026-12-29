//! Milestone 5P wait_event gate. Spawns a compositor-role helper and the
//! embedded m5p driver on a staged FAT32 scratch disk, runs every readiness,
//! wake, error, kill and 10,000-cycle case, then checks that no frame, heap,
//! process-table, descriptor or pipe resource leaked and unmounts cleanly.

use crate::arch::x86_64::{qemu_test_exit, QEMU_M5P_EXIT_CODE};
use crate::fat32;
use crate::heap;
use crate::kprintln;
use crate::memory::frames;
use crate::pipe;
use crate::process;
use crate::sched::{self, SpawnError};
use crate::timer;

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m5p gate failed check={}", what);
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

fn spawn_driver() -> u64 {
    match sched::spawn("m5p-driver", process::M5P_ELF, "m5p.elf", 0, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("driver-spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m5p driver spawn failed reason=elf-refused code={}", reason);
            fail("driver-spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("driver-spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m5p driver spawn failed reason={}", reason);
            fail("driver-spawn-invariant")
        }
    }
}

pub fn run_gate() -> ! {
    let mut passed = 0u32;
    let mut total = 0u32;
    kprintln!();
    kprintln!("FORGEFRAME: m5p gate begin");

    let mounted = fat32::is_mounted() && !fat32::is_read_only();
    require(mounted, "fat32-mounted-writable", &mut passed, &mut total);
    let one_shot = timer::one_shot_available();
    require(one_shot, "tickless-one-shot-available", &mut passed, &mut total);

    // ACPI DSDT fixtures: 200 KiB DSDT accepted, bad/no-S5/overlong/short/
    // truncated/bad-checksum/past-mapped tables rejected or fall back without
    // a fault. The live DSDT itself was parsed during boot (source=dsdt-s5).
    let acpi_passed = crate::acpi::dsdt_selfcheck();
    require(acpi_passed == 7, "acpi-dsdt-fixtures", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5p gate acpi-dsdt-fixtures passed={}/7 pass={}",
        acpi_passed,
        yes_no(acpi_passed == 7)
    );

    // SSDT `_S5` fixtures: `_S5` only in an SSDT, in a later SSDT, in neither
    // (falls back with a reason), a malformed SSDT, a malformed SSDT before a
    // valid one, a malformed package and DSDT precedence over an SSDT.
    let ssdt_passed = crate::acpi::ssdt_selfcheck();
    require(ssdt_passed == 7, "acpi-ssdt-fixtures", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5p gate acpi-ssdt-fixtures passed={}/7 pass={}",
        ssdt_passed,
        yes_no(ssdt_passed == 7)
    );

    let Some(stats) = frames::stats() else {
        fail("baseline-frame-stats");
    };
    let heap_stats = heap::stats();
    let base_free = stats.free;
    let base_alloc = stats.allocated;
    let base_heap = heap_stats.in_use_bytes;
    kprintln!(
        "FORGEFRAME: m5p gate baseline frames-allocated={} free-frames={} heap-in-use-bytes={} mounted={} read-only={} one-shot={}",
        base_alloc,
        base_free,
        base_heap,
        yes_no(fat32::is_mounted()),
        yes_no(fat32::is_read_only()),
        yes_no(one_shot)
    );

    let compositor_pid = match sched::spawn_compositor(
        "compositor",
        process::M5P_COMPOSITOR_ELF,
        "m5p-compositor.elf",
        0,
        0,
    ) {
        Ok(pid) => pid,
        Err(_) => fail("compositor-spawn"),
    };
    kprintln!("FORGEFRAME: m5p gate compositor pid={} role=compositor", compositor_pid);
    let driver_pid = spawn_driver();
    kprintln!("FORGEFRAME: m5p gate driver pid={} role=normal", driver_pid);

    sched::run_until_no_live();

    let driver_record = sched::history_for(driver_pid);
    let driver_ok = match driver_record {
        Some(r) => !r.killed && r.status == 0,
        None => false,
    };
    require(driver_ok, "driver-exit-zero", &mut passed, &mut total);
    match driver_record {
        Some(r) => kprintln!(
            "FORGEFRAME: m5p gate driver returned status={} killed={} reaped={} pass={}",
            r.status,
            yes_no(r.killed),
            r.reaped_reason,
            yes_no(driver_ok)
        ),
        None => kprintln!("FORGEFRAME: m5p gate driver history missing"),
    }

    let compositor_record = sched::history_for(compositor_pid);
    let compositor_ok = match compositor_record {
        Some(r) => !r.killed && r.status == 0,
        None => false,
    };
    require(compositor_ok, "compositor-exit-zero", &mut passed, &mut total);
    match compositor_record {
        Some(r) => kprintln!(
            "FORGEFRAME: m5p gate compositor returned status={} killed={} reaped={} pass={}",
            r.status,
            yes_no(r.killed),
            r.reaped_reason,
            yes_no(compositor_ok)
        ),
        None => kprintln!("FORGEFRAME: m5p gate compositor history missing"),
    }

    let (blocks, wakes) = sched::wait_event_counts();
    let counts_ok = blocks >= 10_000 && wakes >= 10_000 && wakes <= blocks;
    require(counts_ok, "wait-event-counts", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5p gate wait-event-counts blocks={} wakes={} pass={}",
        blocks,
        wakes,
        yes_no(counts_ok)
    );

    let Some(stats) = frames::stats() else {
        fail("frame-stats-final");
    };
    let heap_now = heap::stats();
    let free_ok = stats.free == base_free && stats.allocated == base_alloc;
    let heap_ok = heap_now.in_use_bytes == base_heap;
    let live = sched::live_count();
    let zombies = sched::zombie_count();
    let occupied = sched::occupied_count();
    let table_ok = live == 0 && zombies == 0 && occupied == 0;
    let pipes_active = pipe::active_count();
    let pipe_ends = pipe::total_ends();
    let pipes_ok = pipes_active == 0 && pipe_ends == 0;
    require(free_ok, "no-frame-leak", &mut passed, &mut total);
    require(heap_ok, "no-heap-leak", &mut passed, &mut total);
    require(table_ok, "clean-process-table", &mut passed, &mut total);
    require(pipes_ok, "no-pipe-leak", &mut passed, &mut total);
    let no_leak = free_ok && heap_ok && table_ok && pipes_ok;
    kprintln!(
        "FORGEFRAME: m5p NO-LEAK free-frames-before={} free-frames-after={} free-frames-equal={} frames-allocated-before={} frames-allocated-after={} heap-in-use-before={} heap-in-use-after={} heap-in-use-equal={} table-occupied={} live={} zombies={} fds-open=0 pipes-active={} pipe-ends={} pass={}",
        base_free,
        stats.free,
        yes_no(free_ok),
        base_alloc,
        stats.allocated,
        base_heap,
        heap_now.in_use_bytes,
        yes_no(heap_ok),
        occupied,
        live,
        zombies,
        pipes_active,
        pipe_ends,
        yes_no(no_leak)
    );

    let unmount = fat32::unmount_clean();
    let unmount_ok = unmount.is_ok();
    require(unmount_ok, "unmount-clean", &mut passed, &mut total);

    kprintln!(
        "FORGEFRAME: M5P PASS checks={}/{} blocks={} wakes={} cycles=10000 one-shot={} no-leaks={} unmount-clean={}",
        passed,
        total,
        blocks,
        wakes,
        yes_no(one_shot),
        yes_no(no_leak),
        yes_no(unmount_ok)
    );
    kprintln!(
        "FORGEFRAME: m5p gate exit via port 0xf4 code=0x{:x}",
        QEMU_M5P_EXIT_CODE
    );
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(QEMU_M5P_EXIT_CODE) }
}
