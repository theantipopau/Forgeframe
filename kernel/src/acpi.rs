//! Milestone 3B: ACPI RSDP, XSDT/RSDT and MADT parsing as untrusted input.
//!
//! The Limine RSDP response gives an RSDP pointer (an HHDM virtual pointer on
//! this bootloader; a physical address is also accepted) which is resolved to
//! its physical address. Every byte is copied through a bounded scratch
//! mapping, so a bogus length or address is refused or reported without
//! dereferencing an unmapped pointer. The pure byte-slice parsers are also
//! used by the malformed-table fixtures in the M3B gate.
//!
//! Out of scope: AML parsing, PCI interrupt routing and multiple IOAPIC
//! programming beyond the entries each MADT describes.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::paging::{self, Permissions};
use crate::kprintln;

/// Largest ACPI table this slice accepts. QEMU's XSDT and MADT are far below
/// this; refusing larger tables keeps every buffer bounded.
pub const MAX_ACPI_TABLE_BYTES: usize = 4096;
/// Highest physical address accepted for ACPI tables (4 GiB). The PC firmware
/// places these tables below 4 GiB; anything else is treated as malformed.
const MAX_ACPI_PHYSICAL: u64 = 0x1_0000_0000;
/// Higher-half scratch window for ACPI table pages. Distinct from the LAPIC
/// (`a000_0000`) and IOAPIC (`a100_0000`) MMIO windows and the heap.
const ACPI_SCRATCH_VIRT_BASE: u64 = 0xffff_ffff_a200_0000;
const MAX_ACPI_SCRATCH_PAGES: u64 = 64;

pub const MAX_LAPICS: usize = 32;
pub const MAX_IOAPICS: usize = 8;
pub const MAX_OVERRIDES: usize = 16;

static SCRATCH_NEXT: AtomicU64 = AtomicU64::new(0);

static MADT_LAPIC_COUNT: AtomicU64 = AtomicU64::new(0);
static MADT_IOAPIC_COUNT: AtomicU64 = AtomicU64::new(0);
static MADT_OVERRIDE_COUNT: AtomicU64 = AtomicU64::new(0);
static MADT_FIRST_IOAPIC_ADDRESS: AtomicU64 = AtomicU64::new(0);
static MADT_FIRST_IOAPIC_GSI_BASE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub struct Rsdp {
    pub revision: u8,
    pub rsdt_address: u32,
    pub xsdt_address: u64,
}

#[derive(Clone, Copy)]
pub struct LocalApic {
    pub processor_id: u8,
    pub apic_id: u8,
    pub flags: u32,
    pub enabled: bool,
}

#[derive(Clone, Copy)]
pub struct IoApic {
    pub id: u8,
    pub address: u32,
    pub gsi_base: u32,
}

#[derive(Clone, Copy)]
pub struct Override {
    pub bus: u8,
    pub source: u8,
    pub gsi: u32,
    pub flags: u16,
}

impl IoApic {
    const EMPTY: Self = Self {
        id: 0,
        address: 0,
        gsi_base: 0,
    };
}

impl Override {
    const EMPTY: Self = Self {
        bus: 0,
        source: 0,
        gsi: 0,
        flags: 0,
    };
}

impl LocalApic {
    const EMPTY: Self = Self {
        processor_id: 0,
        apic_id: 0,
        flags: 0,
        enabled: false,
    };
}

#[derive(Clone, Copy)]
pub struct Madt {
    pub flags: u32,
    pub lapic_count: usize,
    pub lapics: [LocalApic; MAX_LAPICS],
    pub ioapic_count: usize,
    pub ioapics: [IoApic; MAX_IOAPICS],
    pub override_count: usize,
    pub overrides: [Override; MAX_OVERRIDES],
}

impl Madt {
    pub const EMPTY: Self = Self {
        flags: 0,
        lapic_count: 0,
        lapics: [LocalApic::EMPTY; MAX_LAPICS],
        ioapic_count: 0,
        ioapics: [IoApic::EMPTY; MAX_IOAPICS],
        override_count: 0,
        overrides: [Override::EMPTY; MAX_OVERRIDES],
    };
}

#[derive(Clone, Copy)]
pub struct Route {
    pub irq: u8,
    pub gsi: u32,
    pub active_low: bool,
    pub level: bool,
    pub override_index: Option<usize>,
}

fn le16(bytes: &[u8], offset: usize) -> u16 {
    (bytes[offset] as u16) | ((bytes[offset + 1] as u16) << 8)
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    (bytes[offset] as u32)
        | ((bytes[offset + 1] as u32) << 8)
        | ((bytes[offset + 2] as u32) << 16)
        | ((bytes[offset + 3] as u32) << 24)
}

fn le64(bytes: &[u8], offset: usize) -> u64 {
    (le32(bytes, offset) as u64) | ((le32(bytes, offset + 4) as u64) << 32)
}

/// Decode one XSDT (8-byte) or RSDT (4-byte) table pointer at `offset`, or
/// return `None` when the entry does not fit inside `bytes`.
pub fn sdt_entry(use_xsdt: bool, bytes: &[u8], offset: usize) -> Option<u64> {
    let size = if use_xsdt { 8usize } else { 4usize };
    if offset.checked_add(size)? > bytes.len() {
        return None;
    }
    Some(if use_xsdt {
        le64(bytes, offset)
    } else {
        le32(bytes, offset) as u64
    })
}

fn byte_sum(bytes: &[u8]) -> u8 {
    let mut sum = 0u8;
    for byte in bytes {
        sum = sum.wrapping_add(*byte);
    }
    sum
}

/// Parse an RSDP v1 or v2 exactly as an untrusted byte slice.
pub fn parse_rsdp(bytes: &[u8]) -> Result<Rsdp, &'static str> {
    if bytes.len() < 20 {
        return Err("rsdp-truncated");
    }
    if &bytes[0..8] != b"RSD PTR " {
        return Err("rsdp-bad-signature");
    }
    if byte_sum(&bytes[0..20]) != 0 {
        return Err("rsdp-bad-checksum");
    }
    let revision = bytes[15];
    let rsdt_address = le32(bytes, 16);
    if revision >= 2 {
        if bytes.len() < 36 {
            return Err("rsdp-v2-truncated");
        }
        let length = le32(bytes, 20) as usize;
        if length < 36 || length > MAX_ACPI_TABLE_BYTES {
            return Err("rsdp-bad-length");
        }
        if length > bytes.len() {
            return Err("rsdp-truncated");
        }
        if byte_sum(&bytes[..length]) != 0 {
            return Err("rsdp-bad-checksum-extended");
        }
        Ok(Rsdp {
            revision,
            rsdt_address,
            xsdt_address: le64(bytes, 24),
        })
    } else {
        Ok(Rsdp {
            revision,
            rsdt_address,
            xsdt_address: 0,
        })
    }
}

/// Parse a MADT byte slice and validate every entry and every override before
/// returning it. The whole table checksum is verified first.
pub fn parse_madt(bytes: &[u8]) -> Result<Madt, &'static str> {
    if bytes.len() < 44 {
        return Err("madt-truncated");
    }
    if &bytes[0..4] != b"APIC" {
        return Err("madt-bad-signature");
    }
    let length = le32(bytes, 4) as usize;
    if length < 44 || length > bytes.len() {
        return Err("madt-truncated");
    }
    if length > MAX_ACPI_TABLE_BYTES {
        return Err("madt-too-large");
    }
    if byte_sum(&bytes[..length]) != 0 {
        return Err("madt-bad-checksum");
    }

    let mut madt = Madt::EMPTY;
    // MADT body: 4-byte local APIC address at 36, flags at 40, entries at 44.
    madt.flags = le32(bytes, 40);
    let mut offset = 44usize;
    while offset < length {
        if offset + 2 > length {
            return Err("madt-entry-truncated");
        }
        let entry_type = bytes[offset];
        let entry_len = bytes[offset + 1] as usize;
        if entry_len < 2 {
            return Err("madt-entry-length");
        }
        if offset + entry_len > length {
            return Err("madt-entry-past-end");
        }
        match entry_type {
            0 => {
                if entry_len < 8 {
                    return Err("madt-entry-length");
                }
                if madt.lapic_count >= MAX_LAPICS {
                    return Err("madt-too-many-lapics");
                }
                let flags = le32(bytes, offset + 4);
                madt.lapics[madt.lapic_count] = LocalApic {
                    processor_id: bytes[offset + 2],
                    apic_id: bytes[offset + 3],
                    flags,
                    enabled: flags & 1 != 0,
                };
                madt.lapic_count += 1;
            }
            1 => {
                if entry_len < 12 {
                    return Err("madt-entry-length");
                }
                if madt.ioapic_count >= MAX_IOAPICS {
                    return Err("madt-too-many-ioapics");
                }
                let address = le32(bytes, offset + 4);
                if address == 0 || address & 0xfff != 0 {
                    return Err("madt-ioapic-address");
                }
                madt.ioapics[madt.ioapic_count] = IoApic {
                    id: bytes[offset + 2],
                    address,
                    gsi_base: le32(bytes, offset + 8),
                };
                madt.ioapic_count += 1;
            }
            2 => {
                if entry_len < 10 {
                    return Err("madt-entry-length");
                }
                if madt.override_count >= MAX_OVERRIDES {
                    return Err("madt-too-many-overrides");
                }
                madt.overrides[madt.override_count] = Override {
                    bus: bytes[offset + 2],
                    source: bytes[offset + 3],
                    gsi: le32(bytes, offset + 4),
                    flags: le16(bytes, offset + 8),
                };
                madt.override_count += 1;
            }
            _ => {}
        }
        offset += entry_len;
    }

    if madt.ioapic_count == 0 {
        return Err("madt-no-ioapics");
    }
    for index in 0..madt.override_count {
        let source = madt.overrides[index];
        if source.bus == 0 && source.source > 15 {
            return Err("madt-override-missing-irq");
        }
        let polarity = source.flags & 0x3;
        let trigger = (source.flags >> 2) & 0x3;
        if polarity == 2 || trigger == 2 {
            return Err("madt-override-bad-flags");
        }
        let mut covered = false;
        for ioapic_index in 0..madt.ioapic_count {
            let base = madt.ioapics[ioapic_index].gsi_base;
            if source.gsi >= base && source.gsi < base.saturating_add(24) {
                covered = true;
                break;
            }
        }
        if !covered {
            return Err("madt-override-missing-irq");
        }
    }
    Ok(madt)
}

/// One MCFG ECAM allocation window. Every field comes from untrusted bytes
/// and is validated by [`parse_mcfg`] before use.
#[derive(Clone, Copy)]
pub struct McfgAllocation {
    pub base: u64,
    pub segment: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

impl McfgAllocation {
    const EMPTY: Self = Self {
        base: 0,
        segment: 0,
        start_bus: 0,
        end_bus: 0,
    };
}

pub const MAX_MCFG_ALLOCATIONS: usize = 8;
/// Four-level paging addresses at most 52 physical address bits.
const MAX_PHYSICAL_ADDRESS_EXCLUSIVE: u64 = 1u64 << 52;

/// Parsed ACPI MCFG table. Bounded to [`MAX_MCFG_ALLOCATIONS`] windows.
#[derive(Clone, Copy)]
pub struct Mcfg {
    pub allocation_count: usize,
    pub allocations: [McfgAllocation; MAX_MCFG_ALLOCATIONS],
}

impl Mcfg {
    const EMPTY: Self = Self {
        allocation_count: 0,
        allocations: [McfgAllocation::EMPTY; MAX_MCFG_ALLOCATIONS],
    };
}

static mut MCFG_STATE: Mcfg = Mcfg::EMPTY;
static MCFG_PRESENT: AtomicU64 = AtomicU64::new(0);

/// Parse an ACPI MCFG table as untrusted input.
///
/// Checks signature, declared length, checksum, reserved header bytes,
/// allocation entry alignment, bounded allocation count, non-zero page-aligned
/// ECAM bases, bus range order and address overflow before returning any data.
pub fn parse_mcfg(bytes: &[u8]) -> Result<Mcfg, &'static str> {
    if bytes.len() < 44 {
        return Err("mcfg-truncated");
    }
    if &bytes[0..4] != b"MCFG" {
        return Err("mcfg-bad-signature");
    }
    let length = le32(bytes, 4) as usize;
    if length < 44 || length > bytes.len() {
        return Err("mcfg-truncated");
    }
    if length > MAX_ACPI_TABLE_BYTES {
        return Err("mcfg-too-large");
    }
    if byte_sum(&bytes[..length]) != 0 {
        return Err("mcfg-bad-checksum");
    }
    for byte in &bytes[36..44] {
        if *byte != 0 {
            return Err("mcfg-bad-reserved");
        }
    }
    if (length - 44) % 16 != 0 {
        return Err("mcfg-bad-allocation-size");
    }
    let count = (length - 44) / 16;
    if count == 0 {
        return Err("mcfg-no-allocations");
    }
    if count > MAX_MCFG_ALLOCATIONS {
        return Err("mcfg-too-many-allocations");
    }
    let mut mcfg = Mcfg::EMPTY;
    for index in 0..count {
        let offset = 44 + index * 16;
        let base = le64(bytes, offset);
        let segment = le16(bytes, offset + 8);
        let start_bus = bytes[offset + 10];
        let end_bus = bytes[offset + 11];
        if le32(bytes, offset + 12) != 0 {
            return Err("mcfg-bad-allocation-reserved");
        }
        if base == 0 {
            return Err("mcfg-bad-base");
        }
        if base & 0xfff != 0 {
            return Err("mcfg-misaligned-base");
        }
        if start_bus > end_bus {
            return Err("mcfg-bad-bus-range");
        }
        let bus_count = (end_bus as u64) - (start_bus as u64) + 1;
        let bytes_span = bus_count.checked_shl(20).ok_or("mcfg-address-overflow")?;
        let Some(end) = base.checked_add(bytes_span) else {
            return Err("mcfg-address-overflow");
        };
        if base >= MAX_PHYSICAL_ADDRESS_EXCLUSIVE || end > MAX_PHYSICAL_ADDRESS_EXCLUSIVE {
            return Err("mcfg-address-overflow");
        }
        mcfg.allocations[index] = McfgAllocation {
            base,
            segment,
            start_bus,
            end_bus,
        };
        mcfg.allocation_count += 1;
    }
    Ok(mcfg)
}

fn publish_mcfg(mcfg: &Mcfg) {
    // SAFETY: single core, interrupts disabled during ACPI discovery; the
    // parsed value is Copy and only read later by the PCI enumerator.
    unsafe {
        *core::ptr::addr_of_mut!(MCFG_STATE) = *mcfg;
    }
    MCFG_PRESENT.store(1, Ordering::Relaxed);
}

/// Parsed MCFG table, when a valid one was present in the ACPI tables.
#[cfg_attr(
    not(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5b-gate-test")),
    allow(dead_code)
)]
pub fn mcfg() -> Option<Mcfg> {
    if MCFG_PRESENT.load(Ordering::Relaxed) == 0 {
        return None;
    }
    // SAFETY: published once during boot before PCI enumeration and never
    // modified afterwards.
    Some(unsafe { *core::ptr::addr_of!(MCFG_STATE) })
}

/// Resolve one ISA IRQ through the source override table. A missing override
/// means the identity GSI, edge-triggered and active-high.
pub fn effective_route(madt: &Madt, irq: u8) -> Result<Route, &'static str> {
    let mut gsi = irq as u32;
    let mut flags = 0u16;
    let mut override_index = None;
    for index in 0..madt.override_count {
        let entry = madt.overrides[index];
        if entry.bus == 0 && entry.source == irq {
            gsi = entry.gsi;
            flags = entry.flags;
            override_index = Some(index);
            break;
        }
    }
    let polarity = flags & 0x3;
    let trigger = (flags >> 2) & 0x3;
    if polarity == 2 || trigger == 2 {
        return Err("madt-override-bad-flags");
    }
    Ok(Route {
        irq,
        gsi,
        active_low: polarity == 3,
        level: trigger == 3,
        override_index,
    })
}

fn read_phys_into(physical: u64, destination: &mut [u8], hhdm: u64) -> Result<(), &'static str> {
    if destination.is_empty() {
        return Ok(());
    }
    let end = physical
        .checked_add(destination.len() as u64)
        .ok_or("acpi-address-overflow")?;
    if end > MAX_ACPI_PHYSICAL {
        return Err("acpi-address-invalid");
    }
    let mut offset = 0usize;
    while offset < destination.len() {
        let address = physical + offset as u64;
        let page_physical = address & !0xfff;
        let in_page = (address & 0xfff) as usize;
        let chunk = (4096 - in_page).min(destination.len() - offset);
        let slot = SCRATCH_NEXT.fetch_add(1, Ordering::Relaxed);
        if slot >= MAX_ACPI_SCRATCH_PAGES {
            return Err("acpi-scratch-exhausted");
        }
        let virt = ACPI_SCRATCH_VIRT_BASE + slot * 4096;
        if !paging::map_active_4k(virt, page_physical, Permissions::read_only(), hhdm) {
            return Err("acpi-map-failed");
        }
        let mut index = 0usize;
        while index < chunk {
            // SAFETY: the scratch page was just mapped and verified by
            // `map_active_4k`; every offset is inside that 4 KiB page.
            destination[offset + index] =
                unsafe { core::ptr::read_volatile((virt + in_page as u64 + index as u64) as *const u8) };
            index += 1;
        }
        offset += chunk;
    }
    Ok(())
}

fn load_sdt(physical: u64, buffer: &mut [u8], hhdm: u64) -> Result<usize, &'static str> {
    let mut header = [0u8; 36];
    read_phys_into(physical, &mut header, hhdm)?;
    let length = le32(&header, 4) as usize;
    if length < 36 || length > MAX_ACPI_TABLE_BYTES || length > buffer.len() {
        return Err("sdt-bad-length");
    }
    read_phys_into(physical, &mut buffer[..length], hhdm)?;
    if byte_sum(&buffer[..length]) != 0 {
        return Err("sdt-bad-checksum");
    }
    Ok(length)
}

/// Find the RSDP through Limine, walk XSDT (or RSDT if XSDT is absent), and
/// return the parsed MADT. All physical reads go through `read_phys_into`.
pub fn discover(hhdm: u64) -> Result<Madt, &'static str> {
    let rsdp_raw = crate::limine::rsdp().ok_or("rsdp-missing")?;
    if rsdp_raw == 0 {
        return Err("rsdp-missing");
    }
    // Limine's RSDP response can be a physical address (the protocol value) or
    // an HHDM virtual pointer depending on the bootloader revision; accept the
    // physical form first and resolve a direct-map pointer if it is above 4 GiB.
    let rsdp_physical = if rsdp_raw < MAX_ACPI_PHYSICAL {
        rsdp_raw
    } else if rsdp_raw >= hhdm {
        let candidate = rsdp_raw - hhdm;
        if candidate < MAX_ACPI_PHYSICAL {
            candidate
        } else {
            return Err("rsdp-address-invalid");
        }
    } else {
        return Err("rsdp-address-invalid");
    };
    kprintln!(
        "FORGEFRAME: m3b acpi rsdp-address-raw=0x{:016x} rsdp-physical=0x{:016x} hhdm=0x{:016x}",
        rsdp_raw,
        rsdp_physical,
        hhdm
    );
    let mut rsdp_buffer = [0u8; MAX_ACPI_TABLE_BYTES];
    read_phys_into(rsdp_physical, &mut rsdp_buffer[..20], hhdm)?;
    // Check the v1 header first so a v2 RSDP is not rejected as truncated by
    // the full-slice parser before its longer body has been copied.
    if &rsdp_buffer[0..8] != b"RSD PTR " {
        return Err("rsdp-bad-signature");
    }
    if byte_sum(&rsdp_buffer[..20]) != 0 {
        return Err("rsdp-bad-checksum");
    }
    let revision = rsdp_buffer[15];
    let rsdp = if revision >= 2 {
        read_phys_into(rsdp_physical, &mut rsdp_buffer[..36], hhdm)?;
        let length = le32(&rsdp_buffer, 20) as usize;
        if length < 36 || length > MAX_ACPI_TABLE_BYTES {
            return Err("rsdp-bad-length");
        }
        read_phys_into(rsdp_physical, &mut rsdp_buffer[..length], hhdm)?;
        parse_rsdp(&rsdp_buffer[..length])?
    } else {
        parse_rsdp(&rsdp_buffer[..20])?
    };

    let use_xsdt = rsdp.xsdt_address != 0;
    let sdt_physical = if use_xsdt {
        rsdp.xsdt_address
    } else {
        rsdp.rsdt_address as u64
    };
    if sdt_physical == 0 {
        return Err("sdt-missing");
    }
    let sdt_signature: &[u8; 4] = if use_xsdt { b"XSDT" } else { b"RSDT" };
    let mut sdt_buffer = [0u8; MAX_ACPI_TABLE_BYTES];
    let sdt_length = load_sdt(sdt_physical, &mut sdt_buffer, hhdm)?;
    if &sdt_buffer[0..4] != sdt_signature {
        return Err("sdt-bad-signature");
    }
    let entry_size = if use_xsdt { 8usize } else { 4usize };
    if (sdt_length - 36) % entry_size != 0 {
        return Err("sdt-length-misaligned");
    }

    let mut table_buffer = [0u8; MAX_ACPI_TABLE_BYTES];
    let mut offset = 36usize;
    let mut found_madt: Option<(Madt, u64, usize)> = None;
    let mut found_mcfg: Option<(u64, usize, Mcfg)> = None;
    let mut mcfg_error: Option<&'static str> = None;
    while offset + entry_size <= sdt_length {
        let Some(entry_physical) = sdt_entry(use_xsdt, &sdt_buffer, offset) else {
            break;
        };
        offset += entry_size;
        if entry_physical == 0 {
            continue;
        }
        let mut signature = [0u8; 4];
        read_phys_into(entry_physical, &mut signature, hhdm).map_err(|_| "sdt-entry-unmapped")?;
        if &signature == b"APIC" && found_madt.is_none() {
            let madt_length = load_sdt(entry_physical, &mut table_buffer, hhdm)?;
            let madt = parse_madt(&table_buffer[..madt_length])?;
            found_madt = Some((madt, entry_physical, madt_length));
            continue;
        }
        if &signature == b"MCFG" && found_mcfg.is_none() && mcfg_error.is_none() {
            match load_sdt(entry_physical, &mut table_buffer, hhdm) {
                Ok(mcfg_length) => match parse_mcfg(&table_buffer[..mcfg_length]) {
                    Ok(mcfg) => {
                        publish_mcfg(&mcfg);
                        found_mcfg = Some((entry_physical, mcfg_length, mcfg));
                    }
                    Err(reason) => mcfg_error = Some(reason),
                },
                Err(reason) => mcfg_error = Some(reason),
            }
        }
    }

    let Some((madt, madt_physical, madt_length)) = found_madt else {
        return Err("madt-not-found");
    };
    publish_madt(&madt);
    kprintln!(
        "FORGEFRAME: m3b acpi rsdp-revision={} rsdp-address=0x{:016x} sdt={} sdt-address=0x{:x} sdt-length={} madt-address=0x{:x} madt-length={} checksums=ok",
        rsdp.revision,
        rsdp_physical,
        if use_xsdt { "xsdt" } else { "rsdt" },
        sdt_physical,
        sdt_length,
        madt_physical,
        madt_length
    );
    log_madt(&madt);
    if let Some((mcfg_physical, mcfg_length, mcfg)) = found_mcfg {
        kprintln!(
            "FORGEFRAME: m3c acpi mcfg-address=0x{:x} mcfg-length={} allocations={} checksums=ok",
            mcfg_physical,
            mcfg_length,
            mcfg.allocation_count
        );
        for index in 0..mcfg.allocation_count {
            let entry = mcfg.allocations[index];
            kprintln!(
                "FORGEFRAME: m3c acpi mcfg allocation index={} base=0x{:x} segment={} start-bus={} end-bus={}",
                index,
                entry.base,
                entry.segment,
                entry.start_bus,
                entry.end_bus
            );
        }
    } else if let Some(reason) = mcfg_error {
        kprintln!(
            "FORGEFRAME: m3c acpi mcfg-invalid reason={} action=legacy-fallback",
            reason
        );
    } else {
        kprintln!("FORGEFRAME: m3c acpi mcfg=absent action=legacy-fallback");
    }
    Ok(madt)
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn polarity_name(flags: u16) -> &'static str {
    match flags & 0x3 {
        3 => "active-low",
        1 => "active-high",
        0 => "conforms-active-high",
        _ => "reserved",
    }
}

fn trigger_name(flags: u16) -> &'static str {
    match (flags >> 2) & 0x3 {
        3 => "level",
        1 => "edge",
        0 => "conforms-edge",
        _ => "reserved",
    }
}

fn publish_madt(madt: &Madt) {
    MADT_LAPIC_COUNT.store(madt.lapic_count as u64, Ordering::Relaxed);
    MADT_IOAPIC_COUNT.store(madt.ioapic_count as u64, Ordering::Relaxed);
    MADT_OVERRIDE_COUNT.store(madt.override_count as u64, Ordering::Relaxed);
    if madt.ioapic_count != 0 {
        MADT_FIRST_IOAPIC_ADDRESS.store(madt.ioapics[0].address as u64, Ordering::Relaxed);
        MADT_FIRST_IOAPIC_GSI_BASE.store(madt.ioapics[0].gsi_base as u64, Ordering::Relaxed);
    }
}

fn log_madt(madt: &Madt) {
    kprintln!(
        "FORGEFRAME: m3b madt lapics={} ioapics={} overrides={} flags=0x{:08x}",
        madt.lapic_count,
        madt.ioapic_count,
        madt.override_count,
        madt.flags
    );
    for index in 0..madt.lapic_count {
        let entry = madt.lapics[index];
        kprintln!(
            "FORGEFRAME: m3b madt lapic index={} processor={} apic-id={} enabled={} flags=0x{:08x}",
            index,
            entry.processor_id,
            entry.apic_id,
            yes_no(entry.enabled),
            entry.flags
        );
    }
    for index in 0..madt.ioapic_count {
        let entry = madt.ioapics[index];
        kprintln!(
            "FORGEFRAME: m3b madt ioapic index={} id={} address=0x{:08x} gsi-base={}",
            index,
            entry.id,
            entry.address,
            entry.gsi_base
        );
    }
    for index in 0..madt.override_count {
        let entry = madt.overrides[index];
        kprintln!(
            "FORGEFRAME: m3b madt override index={} bus={} source={} gsi={} flags=0x{:04x} polarity={} trigger={}",
            index,
            entry.bus,
            entry.source,
            entry.gsi,
            entry.flags,
            polarity_name(entry.flags),
            trigger_name(entry.flags)
        );
    }
    if madt.ioapic_count != 0 {
        let first = madt.ioapics[0];
        kprintln!(
            "FORGEFRAME: m3b madt summary ioapics={} lapics={} overrides={} ioapic0-id={} ioapic0-address=0x{:08x} ioapic0-gsi-base={}",
            madt.ioapic_count,
            madt.lapic_count,
            madt.override_count,
            first.id,
            first.address,
            first.gsi_base
        );
    }
}

#[cfg(feature = "m3b-gate-test")]
pub fn madt_lapic_count() -> u64 {
    MADT_LAPIC_COUNT.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn madt_ioapic_count() -> u64 {
    MADT_IOAPIC_COUNT.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn madt_override_count() -> u64 {
    MADT_OVERRIDE_COUNT.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn madt_first_ioapic_address() -> u64 {
    MADT_FIRST_IOAPIC_ADDRESS.load(Ordering::Relaxed)
}
