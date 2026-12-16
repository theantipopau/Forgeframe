//! Milestone 3B gate: MADT fixtures, console/IOAPIC checks and shell
//! supervision with restart limit and no-leak checks.
//!
//! The gate image is driven from the host by COM1 and QEMU `sendkey` input.
//! The kernel logs fixture results, hardware routing facts, each shell restart
//! and leak check, then prints `M3B PASS` and exits through the QEMU test port
//! when the restart limit stops the supervisor.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::acpi;
use crate::arch::x86_64::halt_forever;
use crate::console;
use crate::ioapic;
use crate::kprintln;
use crate::sched;
use crate::supervisor;

static FIXTURES_OK: AtomicBool = AtomicBool::new(false);

fn finalize_checksum(buffer: &mut [u8], length: usize, checksum_offset: usize) {
    buffer[checksum_offset] = 0;
    let mut sum = 0u8;
    for byte in &buffer[..length] {
        sum = sum.wrapping_add(*byte);
    }
    buffer[checksum_offset] = 0u8.wrapping_sub(sum);
}

fn build_rsdp(buffer: &mut [u8]) -> usize {
    buffer[0..8].copy_from_slice(b"RSD PTR ");
    buffer[8] = 0; // checksum
    buffer[9..15].copy_from_slice(b"FFTEST");
    buffer[15] = 1; // revision 1
    buffer[16..20].copy_from_slice(&0x1000u32.to_le_bytes());
    finalize_checksum(buffer, 20, 8);
    20
}

fn append_entry(buffer: &mut [u8], offset: &mut usize, entry: &[u8]) {
    let end = *offset + entry.len();
    buffer[*offset..end].copy_from_slice(entry);
    *offset = end;
}

fn build_madt(
    buffer: &mut [u8],
    include_ioapic: bool,
    override_entry: Option<(u8, u32, u16)>,
    extra_past_end: bool,
) -> usize {
    buffer[0..4].copy_from_slice(b"APIC");
    buffer[4..8].copy_from_slice(&0u32.to_le_bytes());
    buffer[8] = 3;
    buffer[9] = 0;
    buffer[10..16].copy_from_slice(b"FFTEST");
    buffer[16..24].copy_from_slice(b"MADT    ");
    buffer[24..28].copy_from_slice(&1u32.to_le_bytes());
    buffer[36..40].copy_from_slice(&0xFEE0_0000u32.to_le_bytes());
    buffer[40..44].copy_from_slice(&1u32.to_le_bytes());
    let mut offset = 44usize;
    // Type 0: local APIC, 8 bytes, enabled.
    let lapic = [0u8, 8, 0, 0, 1, 0, 0, 0];
    append_entry(buffer, &mut offset, &lapic);
    if include_ioapic {
        // Type 1: IOAPIC, 12 bytes, id 0, address 0xFEC00000, GSI base 0.
        let mut ioapic_entry = [0u8; 12];
        ioapic_entry[0] = 1;
        ioapic_entry[1] = 12;
        ioapic_entry[2] = 0;
        ioapic_entry[4..8].copy_from_slice(&0xFEC0_0000u32.to_le_bytes());
        ioapic_entry[8..12].copy_from_slice(&0u32.to_le_bytes());
        append_entry(buffer, &mut offset, &ioapic_entry);
    }
    if let Some((source, gsi, flags)) = override_entry {
        let mut entry = [0u8; 10];
        entry[0] = 2;
        entry[1] = 10;
        entry[2] = 0;
        entry[3] = source;
        entry[4..8].copy_from_slice(&gsi.to_le_bytes());
        entry[8..10].copy_from_slice(&flags.to_le_bytes());
        append_entry(buffer, &mut offset, &entry);
    }
    let mut declared = offset;
    if extra_past_end {
        // Header says an 8-byte local APIC entry starts here, but the table
        // ends after the first two bytes of that entry.
        buffer[offset] = 0;
        buffer[offset + 1] = 8;
        declared = offset + 2;
    }
    buffer[4..8].copy_from_slice(&(declared as u32).to_le_bytes());
    finalize_checksum(buffer, declared, 9);
    declared
}

fn expect_fixture(name: &str, expected: &str, actual: Result<(), &'static str>) -> bool {
    let got = match actual {
        Ok(()) => "ok",
        Err(reason) => reason,
    };
    let pass = got == expected;
    kprintln!(
        "FORGEFRAME: m3b fixture name={} expected={} actual={} pass={}",
        name,
        expected,
        got,
        if pass { "yes" } else { "no" }
    );
    pass
}

fn run_fixtures() -> bool {
    let mut buffer = [0u8; 256];
    let mut all_ok = true;

    let length = build_rsdp(&mut buffer);
    buffer[8] ^= 0xFF;
    all_ok &= expect_fixture(
        "bad-rsdp-checksum",
        "rsdp-bad-checksum",
        acpi::parse_rsdp(&buffer[..length]).map(|_| ()),
    );

    // Positive control for an RSDP v1 (20 bytes, RSDT address, no XSDT).
    let mut v1 = [0u8; 36];
    let v1_len = build_rsdp(&mut v1);
    let v1_ok = acpi::parse_rsdp(&v1[..v1_len]).and_then(|rsdp| {
        if rsdp.revision == 1 && rsdp.rsdt_address == 0x1000 && rsdp.xsdt_address == 0 {
            Ok(())
        } else {
            Err("rsdp-v1-mismatch")
        }
    });
    all_ok &= expect_fixture("valid-v1-rsdp", "ok", v1_ok);

    // RSDT (4-byte) and XSDT (8-byte) entry decoding including bounds.
    let mut rsdt = [0u8; 40];
    rsdt[0..4].copy_from_slice(b"RSDT");
    rsdt[36..40].copy_from_slice(&0x1234_5000u32.to_le_bytes());
    let mut xsdt = [0u8; 44];
    xsdt[0..4].copy_from_slice(b"XSDT");
    xsdt[36..44].copy_from_slice(&0x1_2345_0000u64.to_le_bytes());
    let sdt_decode = if acpi::sdt_entry(false, &rsdt, 36) == Some(0x1234_5000)
        && acpi::sdt_entry(true, &xsdt, 36) == Some(0x1_2345_0000)
        && acpi::sdt_entry(false, &rsdt, 37).is_none()
        && acpi::sdt_entry(true, &rsdt, 36).is_none()
    {
        Ok(())
    } else {
        Err("sdt-entry-decode")
    };
    all_ok &= expect_fixture("sdt-entry-decode", "ok", sdt_decode);

    let mut valid = [0u8; 256];
    let valid_len = build_madt(&mut valid, true, None, false);

    // Bad MADT checksum.
    let mut bad = valid;
    bad[9] ^= 0xFF;
    // MADT flags are at offset 40; entries begin at 44.

    all_ok &= expect_fixture(
        "bad-madt-checksum",
        "madt-bad-checksum",
        acpi::parse_madt(&bad[..valid_len]).map(|_| ()),
    );

    // Truncated table: fewer than the fixed MADT header bytes.
    all_ok &= expect_fixture(
        "truncated-table",
        "madt-truncated",
        acpi::parse_madt(&valid[..40]).map(|_| ()),
    );

    // Entry running past the declared table end.
    let mut past = [0u8; 256];
    let past_len = build_madt(&mut past, true, None, true);
    all_ok &= expect_fixture(
        "entry-past-end",
        "madt-entry-past-end",
        acpi::parse_madt(&past[..past_len]).map(|_| ()),
    );

    // Zero IOAPICs.
    let mut zero = [0u8; 256];
    let zero_len = build_madt(&mut zero, false, None, false);
    all_ok &= expect_fixture(
        "zero-ioapics",
        "madt-no-ioapics",
        acpi::parse_madt(&zero[..zero_len]).map(|_| ()),
    );

    // Override pointing at a GSI no IOAPIC covers.
    let mut missing = [0u8; 256];
    let missing_len = build_madt(&mut missing, true, Some((1, 99, 0)), false);
    all_ok &= expect_fixture(
        "override-missing-irq",
        "madt-override-missing-irq",
        acpi::parse_madt(&missing[..missing_len]).map(|_| ()),
    );

    // Positive control: the same builder with a valid override parses.
    let mut good = [0u8; 256];
    let good_len = build_madt(&mut good, true, Some((4, 4, 0)), false);
    let positive = acpi::parse_madt(&good[..good_len]).map(|_| ());
    all_ok &= expect_fixture("valid-control", "ok", positive);

    // Positive control for override routing: ISA IRQ4 redirected to GSI 7,
    // active-low level must apply GSI, polarity and trigger to the route.
    let mut redirected = [0u8; 256];
    let redirected_len = build_madt(&mut redirected, true, Some((4, 7, 0x000f)), false);
    let override_route = acpi::parse_madt(&redirected[..redirected_len])
        .and_then(|madt| acpi::effective_route(&madt, 4))
        .and_then(|route| {
            let low = ioapic::redirection_low_word(&route, 66, false);
            let masked = ioapic::redirection_low_word(&route, 66, true);
            if route.gsi == 7
                && route.active_low
                && route.level
                && route.override_index.is_some()
                && low & 0xff == 66
                && low & (1 << 13) != 0
                && low & (1 << 15) != 0
                && low & (1 << 16) == 0
                && masked & (1 << 16) != 0
            {
                Ok(())
            } else {
                Err("override-route-mismatch")
            }
        });
    all_ok &= expect_fixture("override-applies", "ok", override_route);

    FIXTURES_OK.store(all_ok, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m3b fixtures passed={} total=10 all-refused-or-parsed={}",
        if all_ok { 10 } else { 0 },
        if all_ok { "yes" } else { "no" }
    );
    all_ok
}

fn run_console_overflow_probe() -> bool {
    let overflow_before = console::overflow_count();
    let pushed_before = console::pushed_count();
    let mut pattern = [0u8; 40];
    let mut index = 0usize;
    while index < pattern.len() {
        pattern[index] = b'A' + index as u8;
        index += 1;
    }
    // Run the same push path the IRQ handlers use with IF=0 and no reader,
    // as if a 40-byte burst arrived while the ring already had no free slot
    // after its 32-byte capacity. The eight excess bytes must be counted and
    // dropped, and the 32 retained bytes must read back in order.
    let flags: u64;
    // SAFETY: save the caller's interrupt state and enter IF=0 for the probe.
    unsafe {
        core::arch::asm!("pushfq; pop {}", out(reg) flags, options(nomem, nostack));
        core::arch::asm!("cli", options(nomem, nostack));
    }
    for byte in pattern {
        console::push_byte(byte);
    }
    let overflow_after = console::overflow_count();
    let pushed_after = console::pushed_count();
    let mut drained = [0u8; 32];
    let count = console::pop_into(&mut drained);
    let mut extra = [0u8; 4];
    let extra_count = console::pop_into(&mut extra);
    // SAFETY: restore the caller's interrupt flag exactly as saved above.
    unsafe {
        if flags & (1 << 9) != 0 {
            core::arch::asm!("sti", options(nomem, nostack));
        }
    }
    let mut intact = count == 32 && extra_count == 0;
    let mut position = 0usize;
    while intact && position < 32 {
        if drained[position] != pattern[position] {
            intact = false;
        }
        position += 1;
    }
    let dropped = overflow_after.wrapping_sub(overflow_before);
    let pushed_delta = pushed_after.wrapping_sub(pushed_before);
    let pass = intact
        && dropped == 8
        && pushed_delta == 32
        && overflow_before == 0
        && overflow_after == 8;
    kprintln!(
        "FORGEFRAME: m3b console overflow-probe burst=40 capacity={} accepted={} dropped={} overflow-before={} overflow-after={} pushed-delta={} ring-intact={} empty-after={} pass={}",
        console::RING_SIZE,
        pushed_delta,
        dropped,
        overflow_before,
        overflow_after,
        pushed_delta,
        if intact { "yes" } else { "no" },
        if extra_count == 0 { "yes" } else { "no" },
        if pass { "yes" } else { "no" }
    );
    pass
}

pub fn run_gate() -> ! {
    let overflow_probe_ok = run_console_overflow_probe();
    let fixtures_ok = run_fixtures();
    let boot_logo_ok = crate::framebuffer::run_boot_logo_fixtures();
    let summary = supervisor::supervise();
    let checks_ok = overflow_probe_ok
        && fixtures_ok
        && boot_logo_ok
        && ioapic::verified()
        && ioapic::ioapic_count() >= 1
        && acpi::madt_first_ioapic_address() == ioapic::ioapic_first_address()
        && ioapic::unmasked_total() == 2
        && summary.leak_failures == 0
        && supervisor::leak_failures() == 0
        && supervisor::terminations() == summary.terminations
        && summary.restarts == supervisor::MAX_SHELL_RESTARTS
        && summary.terminations == supervisor::MAX_SHELL_RESTARTS + 1
        && sched::live_count() == 0
        && sched::zombie_count() == 0
        && sched::occupied_count() == 0;
    if !checks_ok {
        kprintln!(
            "FORGEFRAME: FATAL: m3b gate failed ring-probe={} fixtures={} boot-logo={} ioapic={} restarts={} terminations={} leak-failures={} live={} zombies={} occupied={}",
            if overflow_probe_ok { "yes" } else { "no" },
            if fixtures_ok { "yes" } else { "no" },
            if boot_logo_ok { "yes" } else { "no" },
            if ioapic::verified() { "yes" } else { "no" },
            summary.restarts,
            summary.terminations,
            summary.leak_failures,
            sched::live_count(),
            sched::zombie_count(),
            sched::occupied_count()
        );
        halt_forever();
    }
    kprintln!(
        "FORGEFRAME: M3B PASS checks=1/1 ring-probe=yes fixtures=10/10 madt-lapics={} madt-ioapics={} ioapic-id={} ioapic-address=0x{:08x} madt-overrides={} ioapic-masked={} ioapic-unmasked={} ioapic-map=uncached-nx ioapic-verified=yes restarts={} max-restarts={} terminations={} console-overflow={} console-pushed={} idle-halts={} console-blocks={} baseline-free-frames={} baseline-allocated={} baseline-heap={} leaks=no",
        acpi::madt_lapic_count(),
        acpi::madt_ioapic_count(),
        ioapic::ioapic_first_id(),
        ioapic::ioapic_first_address(),
        acpi::madt_override_count(),
        ioapic::masked_total(),
        ioapic::unmasked_total(),
        summary.restarts,
        supervisor::MAX_SHELL_RESTARTS,
        summary.terminations,
        console::overflow_count(),
        console::pushed_count(),
        sched::idle_halt_count(),
        sched::console_block_count(),
        summary.baseline_free_frames,
        summary.baseline_allocated_frames,
        summary.baseline_heap_in_use
    );
    kprintln!("FORGEFRAME: m3b gate exit via port 0xf4");
    // SAFETY: this image has `qemu-test-exit`; value 0x1F makes QEMU exit 63.
    unsafe { crate::arch::x86_64::qemu_test_exit(0x1F) }
}
