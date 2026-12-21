//! Milestone 5C parity gate: real FAT32 timestamps + stat, ACPI shutdown/restart
//! and process list/kill. Runs in two boots against the same scratch disk:
//! boot 1 runs the user driver (timestamps, stat/readdir metadata, process list,
//! CPU ticks, kill rules, non-shell refusals), writes a marker and calls
//! shutdown(2) to restart. Boot 2 runs the copy-and-poweroff case which leaves a
//! file open and calls shutdown(1); the host checks the clean FAT32 volume.

use crate::acpi;
use crate::arch::x86_64::qemu_test_exit;
use crate::fat32;
use crate::kprintln;
use crate::process;
use crate::sched::{self, SpawnError};

fn fail(what: &str) -> ! {
    kprintln!("FORGEFRAME: FATAL: m5c gate failed check={}", what);
    // SAFETY: this image is built with the QEMU-only exit device.
    unsafe { qemu_test_exit(0x7f) }
}

fn require(condition: bool, what: &str, passed: &mut u32, total: &mut u32) {
    *total += 1;
    if condition {
        *passed += 1;
    } else {
        fail(what);
    }
}

fn spawn_driver(case: u64) -> u64 {
    match sched::spawn_shell("m5c-driver", process::M5C_ELF, "m5c.elf", case, 0) {
        Ok(pid) => pid,
        Err(SpawnError::TableFull) => fail("driver-spawn-table-full"),
        Err(SpawnError::ElfRefused(reason)) => {
            kprintln!("FORGEFRAME: m5c driver spawn failed reason=elf-refused code={}", reason);
            fail("driver-spawn-elf-refused")
        }
        Err(SpawnError::OutOfFrames) => fail("driver-spawn-out-of-frames"),
        Err(SpawnError::Invariant(reason)) => {
            kprintln!("FORGEFRAME: m5c driver spawn failed reason={}", reason);
            fail("driver-spawn-invariant")
        }
    }
}

pub fn run_gate() -> ! {
    let mut passed = 0u32;
    let mut total = 0u32;
    kprintln!("FORGEFRAME: m5c gate begin");

    // Malformed FADT fixtures must be rejected without a fault; the valid
    // fixture is accepted. The live FADT was parsed during boot.
    let fixture_passed = acpi::facp_selfcheck();
    require(fixture_passed == 6, "acpi-facp-fixtures", &mut passed, &mut total);
    kprintln!(
        "FORGEFRAME: m5c gate facp-fixtures passed={}/6 pass={}",
        fixture_passed,
        if fixture_passed == 6 { "yes" } else { "no" }
    );

    let mounted = fat32::is_mounted() && !fat32::is_read_only();
    require(mounted, "fat32-mounted-writable", &mut passed, &mut total);

    let second_boot = fat32::lookup_path_info(&[b"restart-marker"], false).is_ok();
    kprintln!(
        "FORGEFRAME: m5c gate boot phase={} marker-present={} fat-mounted={}",
        if second_boot { "second" } else { "first" },
        if second_boot { "yes" } else { "no" },
        if mounted { "yes" } else { "no" }
    );

    if second_boot {
        kprintln!(
            "FORGEFRAME: M5C PASS checks=first-boot-and-restart phase=second-boot poweroff-pending=yes"
        );
        let pid = spawn_driver(2);
        kprintln!("FORGEFRAME: m5c gate second-boot driver pid={}", pid);
        sched::run_until_no_live();
        let record = sched::history_for(pid);
        match record {
            Some(r) => kprintln!(
                "FORGEFRAME: m5c gate second-boot driver returned status={} killed={} (expected ACPI poweroff)",
                r.status,
                if r.killed { "yes" } else { "no" }
            ),
            None => {}
        }
        fail("second-boot-driver-returned-without-shutdown");
    }

    // First boot: a compositor-role process must exist so the driver can
    // prove the shell may not kill it.
    let compositor_pid = match sched::spawn_compositor(
        "compositor",
        process::M5C_BUSY_ELF,
        "m5c-busy.elf",
        99,
        0,
    ) {
        Ok(pid) => pid,
        Err(_) => fail("compositor-spawn"),
    };
    kprintln!("FORGEFRAME: m5c gate compositor pid={} role=compositor", compositor_pid);
    let driver_pid = spawn_driver(1);
    kprintln!("FORGEFRAME: m5c gate first-boot driver pid={} role=shell", driver_pid);
    sched::run_until_no_live();
    let record = sched::history_for(driver_pid);
    match record {
        Some(r) => kprintln!(
            "FORGEFRAME: m5c gate first-boot driver returned status={} killed={} pass={} expected=restart",
            r.status,
            if r.killed { "yes" } else { "no" },
            if !r.killed && r.status == 0 { "yes" } else { "no" }
        ),
        None => {}
    }
    fail("first-boot-driver-returned-without-restart");
}
