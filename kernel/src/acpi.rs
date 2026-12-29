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

/// Documented maximum ACPI table size accepted by the bounded loader (1 MiB).
/// The loader reads a table header first, then maps and reads its full declared
/// length only when it is at least the 36-byte header, at most this maximum and
/// inside the mapped physical window.
pub const MAX_ACPI_TABLE_BYTES: usize = 1024 * 1024;
/// RSDP is tiny (20 or 36 bytes); a small stack buffer is enough and keeps the
/// 1 MiB table buffers static instead of on the 64 KiB kernel stack.
const RSDP_MAX_BYTES: usize = 4096;
/// Highest physical address accepted for ACPI tables (4 GiB). The PC firmware
/// places these tables below 4 GiB; anything else is treated as malformed.
const MAX_ACPI_PHYSICAL: u64 = 0x1_0000_0000;
/// Higher-half scratch window for ACPI table pages. Distinct from the LAPIC
/// (`a000_0000`) and IOAPIC (`a100_0000`) MMIO windows and the heap.
const ACPI_SCRATCH_VIRT_BASE: u64 = 0xffff_ffff_a200_0000;
/// Enough scratch pages for a 1 MiB table plus headers and other tables.
const MAX_ACPI_SCRATCH_PAGES: u64 = 1024;
/// Reusable bounded table buffers. Single-core boot code uses them only while
/// ACPI discovery/fixture checks run with interrupts disabled, never nested.
static mut SDT_SCRATCH: [u8; MAX_ACPI_TABLE_BYTES] = [0u8; MAX_ACPI_TABLE_BYTES];
static mut TABLE_SCRATCH: [u8; MAX_ACPI_TABLE_BYTES] = [0u8; MAX_ACPI_TABLE_BYTES];

pub const MAX_LAPICS: usize = 32;
pub const MAX_IOAPICS: usize = 8;
pub const MAX_OVERRIDES: usize = 16;

static SCRATCH_NEXT: AtomicU64 = AtomicU64::new(0);

static MADT_LAPIC_COUNT: AtomicU64 = AtomicU64::new(0);
static MADT_IOAPIC_COUNT: AtomicU64 = AtomicU64::new(0);
static MADT_OVERRIDE_COUNT: AtomicU64 = AtomicU64::new(0);
static MADT_FIRST_IOAPIC_ADDRESS: AtomicU64 = AtomicU64::new(0);
static MADT_FIRST_IOAPIC_GSI_BASE: AtomicU64 = AtomicU64::new(0);

/// FADT (FACP) fields used for shutdown and reset. Parsed as untrusted input:
/// the caller checks the table signature, declared length, available slice
/// length, checksum and every field offset before reading.
#[derive(Clone, Copy)]
pub struct GenericAddress {
    pub space: u8,
    #[allow(dead_code)]
    pub bit_width: u8,
    #[allow(dead_code)]
    pub bit_offset: u8,
    #[allow(dead_code)]
    pub access_width: u8,
    pub address: u64,
}

impl GenericAddress {
    const EMPTY: Self = Self {
        space: 0,
        bit_width: 0,
        bit_offset: 0,
        access_width: 0,
        address: 0,
    };
}

#[derive(Clone, Copy)]
pub struct Facp {
    pub pm1a_cnt: u32,
    pub pm1b_cnt: u32,
    pub pm1_cnt_len: u8,
    pub reset_reg: GenericAddress,
    pub reset_value: u8,
    pub dsdt_address: u64,
    pub revision: u8,
}

impl Facp {
    pub const EMPTY: Self = Self {
        pm1a_cnt: 0,
        pm1b_cnt: 0,
        pm1_cnt_len: 0,
        reset_reg: GenericAddress::EMPTY,
        reset_value: 0,
        dsdt_address: 0,
        revision: 0,
    };
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    if end > bytes.len() {
        return None;
    }
    Some(
        bytes[offset] as u32
            | (bytes[offset + 1] as u32) << 8
            | (bytes[offset + 2] as u32) << 16
            | (bytes[offset + 3] as u32) << 24,
    )
}

fn read_u64_le(bytes: &[u8], offset: usize) -> Option<u64> {
    let low = read_u32_le(bytes, offset)? as u64;
    let high = read_u32_le(bytes, offset + 4)? as u64;
    Some(low | (high << 32))
}

fn parse_gas(bytes: &[u8], offset: usize) -> Option<GenericAddress> {
    let end = offset.checked_add(12)?;
    if end > bytes.len() {
        return None;
    }
    Some(GenericAddress {
        space: bytes[offset],
        bit_width: bytes[offset + 1],
        bit_offset: bytes[offset + 2],
        access_width: bytes[offset + 3],
        address: read_u64_le(bytes, offset + 4)?,
    })
}

/// Parse an ACPI FADT (FACP) table as untrusted bytes.
pub fn parse_facp(bytes: &[u8]) -> Result<Facp, &'static str> {
    if bytes.len() < 36 {
        return Err("facp-truncated");
    }
    if &bytes[0..4] != b"FACP" {
        return Err("facp-bad-signature");
    }
    let length = le32(bytes, 4) as usize;
    if length < 116 || length > bytes.len() {
        return Err("facp-bad-length");
    }
    if byte_sum(&bytes[..length]) != 0 {
        return Err("facp-bad-checksum");
    }
    let pm1a_cnt = read_u32_le(bytes, 64).ok_or("facp-bad-length")?;
    let pm1b_cnt = read_u32_le(bytes, 68).ok_or("facp-bad-length")?;
    let pm1_cnt_len = bytes[89];
    if pm1a_cnt != 0 && pm1_cnt_len == 0 {
        return Err("facp-bad-pm1-length");
    }
    let mut facp = Facp::EMPTY;
    facp.revision = bytes[8];
    facp.pm1a_cnt = pm1a_cnt;
    facp.pm1b_cnt = pm1b_cnt;
    facp.pm1_cnt_len = pm1_cnt_len;
    if length >= 132 {
        facp.reset_reg = parse_gas(bytes, 116).ok_or("facp-bad-reset")?;
        facp.reset_value = bytes[128];
        if facp.reset_reg.space > 1 {
            return Err("facp-bad-reset-space");
        }
    }
    if length >= 148 {
        let x_dsdt = read_u64_le(bytes, 140).ok_or("facp-bad-dsdt")?;
        let dsdt = read_u32_le(bytes, 40).ok_or("facp-bad-dsdt")? as u64;
        facp.dsdt_address = if x_dsdt != 0 { x_dsdt } else { dsdt };
    } else if length >= 44 {
        facp.dsdt_address = read_u32_le(bytes, 40).ok_or("facp-bad-dsdt")? as u64;
    }
    if facp.dsdt_address >= MAX_ACPI_PHYSICAL {
        return Err("facp-bad-dsdt-address");
    }
    Ok(facp)
}

/// Validate a table's header, declared length and checksum against a byte
/// slice, without dereferencing anything else. Returns the declared length.
pub fn validate_table_bytes(bytes: &[u8]) -> Result<usize, &'static str> {
    if bytes.len() < 36 {
        return Err("sdt-truncated");
    }
    let length = le32(bytes, 4) as usize;
    if length < 36 {
        return Err("sdt-bad-length");
    }
    if length > MAX_ACPI_TABLE_BYTES {
        return Err("sdt-too-large");
    }
    if length > bytes.len() {
        return Err("sdt-truncated");
    }
    if byte_sum(&bytes[..length]) != 0 {
        return Err("sdt-bad-checksum");
    }
    Ok(length)
}

/// Validate a table's physical span before mapping any page: length must be at
/// least the header, at most the documented maximum, and `[physical, end)`
/// must stay below the 4 GiB mapped physical window.
pub fn validate_table_span(physical: u64, length: usize) -> Result<(), &'static str> {
    if length < 36 {
        return Err("sdt-bad-length");
    }
    if length > MAX_ACPI_TABLE_BYTES {
        return Err("sdt-too-large");
    }
    let end = physical
        .checked_add(length as u64)
        .ok_or("sdt-past-mapped-memory")?;
    if physical >= MAX_ACPI_PHYSICAL || end > MAX_ACPI_PHYSICAL {
        return Err("sdt-past-mapped-memory");
    }
    Ok(())
}

/// Decode an AML PkgLength starting at `start` within `limit`. Returns
/// `(pkg_length_bytes, package_end)`. The encoded length counts from the first
/// PkgLength byte through the end of the package.
fn decode_pkg_length(aml: &[u8], start: usize, limit: usize) -> Result<(usize, usize), &'static str> {
    if start >= limit {
        return Err("s5-truncated");
    }
    let lead = aml[start];
    let extra = (lead >> 6) as usize;
    let bytes = extra + 1;
    if start + bytes > limit {
        return Err("s5-truncated");
    }
    let value = if extra == 0 {
        (lead & 0x3F) as usize
    } else {
        let mut value = (lead & 0x0F) as usize;
        let mut index = 1usize;
        while index < bytes {
            value |= (aml[start + index] as usize) << (4 + 8 * (index - 1));
            index += 1;
        }
        value
    };
    if value < bytes + 1 {
        return Err("s5-truncated");
    }
    let end = start.checked_add(value).ok_or("s5-truncated")?;
    if end > limit {
        return Err("s5-truncated");
    }
    Ok((bytes, end))
}

/// Decode one AML integer element inside `[cursor, end)`. Only the small
/// integer opcodes used by `_S5` package entries are accepted; the result must
/// fit in the 16-bit SLP_TYP field.
fn decode_s5_integer(aml: &[u8], cursor: usize, end: usize) -> Result<(u16, usize), &'static str> {
    if cursor >= end {
        return Err("s5-truncated");
    }
    match aml[cursor] {
        0x00 => Ok((0, cursor + 1)),
        0x01 => Ok((1, cursor + 1)),
        0x0A => {
            if cursor + 2 > end {
                Err("s5-truncated")
            } else {
                Ok((aml[cursor + 1] as u16, cursor + 2))
            }
        }
        0x0B => {
            if cursor + 3 > end {
                Err("s5-truncated")
            } else {
                let value = aml[cursor + 1] as u16 | ((aml[cursor + 2] as u16) << 8);
                Ok((value, cursor + 3))
            }
        }
        0x0C => {
            if cursor + 5 > end {
                Err("s5-truncated")
            } else {
                let raw = aml[cursor + 1] as u32
                    | (aml[cursor + 2] as u32) << 8
                    | (aml[cursor + 3] as u32) << 16
                    | (aml[cursor + 4] as u32) << 24;
                if raw > 0xFFFF {
                    Err("s5-value-range")
                } else {
                    Ok((raw as u16, cursor + 5))
                }
            }
        }
        _ => Err("s5-element"),
    }
}

/// Scan a validated DSDT or SSDT for the `_S5_` name and decode the package
/// directly after it (`SLP_TYPa`, `SLP_TYPb`). Every byte index is
/// bounds-checked against the table length; the AML is treated as untrusted and
/// no interpreter is used. Returns a reason code when the name is absent or the
/// package is bad.
fn scan_s5_aml(table: &[u8]) -> Result<(u16, u16), &'static str> {
    let mut search = 36usize;
    while search + 4 <= table.len() {
        if &table[search..search + 4] == b"_S5_" {
            // Accept NameOp before the segment, with an optional root/parent
            // prefix (0x5C '\\' or 0x5E '^'). Other occurrences are ignored.
            let mut before = search;
            if before > 36 && (table[before - 1] == 0x5C || table[before - 1] == 0x5E) {
                before -= 1;
            }
            let name_op = before > 36 && table[before - 1] == 0x08;
            let after = search + 4;
            if after >= table.len() || table[after] != 0x12 {
                if name_op {
                    return Err("s5-package-missing");
                }
                search += 1;
                continue;
            }
            let pkg_start = after + 1;
            let (pkg_bytes, pkg_end) = decode_pkg_length(table, pkg_start, table.len())?;
            let mut cursor = pkg_start + pkg_bytes;
            if cursor >= pkg_end {
                return Err("s5-truncated");
            }
            let elements = table[cursor] as usize;
            cursor += 1;
            if elements < 2 {
                return Err("s5-package-short");
            }
            let (slp_a, next) = decode_s5_integer(table, cursor, pkg_end)?;
            let (slp_b, _) = decode_s5_integer(table, next, pkg_end)?;
            return Ok((slp_a, slp_b));
        }
        search += 1;
    }
    Err("s5-absent")
}

/// Validate a DSDT byte slice (header, declared length, full checksum) and
/// parse `\_S5` SLP_TYPa/SLP_TYPb with bounds checks. Used both by live ACPI
/// discovery and by the malformed-table fixtures.
pub fn parse_s5_from_aml(dsdt: &[u8]) -> Result<(u16, u16), &'static str> {
    if dsdt.len() < 36 {
        return Err("sdt-truncated");
    }
    if &dsdt[0..4] != b"DSDT" {
        return Err("dsdt-bad-signature");
    }
    let length = validate_table_bytes(dsdt)?;
    scan_s5_aml(&dsdt[..length])
}

/// Validate an SSDT byte slice (header, declared length, full checksum) and
/// parse `\_S5` SLP_TYPa/SLP_TYPb with the same bounds-checked, untrusted scan
/// used for the DSDT. A valid table with no `\_S5` returns `s5-absent`.
pub fn parse_s5_from_ssdt(ssdt: &[u8]) -> Result<(u16, u16), &'static str> {
    if ssdt.len() < 36 {
        return Err("sdt-truncated");
    }
    if &ssdt[0..4] != b"SSDT" {
        return Err("ssdt-bad-signature");
    }
    let length = validate_table_bytes(ssdt)?;
    scan_s5_aml(&ssdt[..length])
}

/// Which ACPI table supplied `_S5`: the DSDT, an SSDT at its index among the
/// SSDTs listed by the SDT, or none (QEMU fallback).
#[derive(Clone, Copy, PartialEq, Eq)]
enum S5Origin {
    Dsdt,
    Ssdt(usize),
    None,
}

/// Choose `_S5`: the DSDT result first, then each SSDT result in SDT order. A
/// malformed SSDT is skipped; its reason is kept when no table supplies `_S5`.
#[cfg(feature = "m5p-gate-test")]
fn select_s5(
    dsdt: Result<(u16, u16), &'static str>,
    ssdts: &[Result<(u16, u16), &'static str>],
) -> (Result<(u16, u16), &'static str>, S5Origin) {
    match dsdt {
        Ok(value) => return (Ok(value), S5Origin::Dsdt),
        Err(dsdt_reason) => {
            let mut fallback_reason = dsdt_reason;
            for (index, result) in ssdts.iter().enumerate() {
                match result {
                    Ok(value) => return (Ok(*value), S5Origin::Ssdt(index)),
                    Err("s5-absent") => {}
                    Err(reason) => fallback_reason = *reason,
                }
            }
            (Err(fallback_reason), S5Origin::None)
        }
    }
}

#[cfg(feature = "m5p-gate-test")]
fn s5_origin_label(origin: S5Origin) -> &'static str {
    match origin {
        S5Origin::Dsdt => "dsdt",
        S5Origin::Ssdt(0) => "ssdt-0",
        S5Origin::Ssdt(1) => "ssdt-1",
        S5Origin::Ssdt(_) => "ssdt-other",
        S5Origin::None => "none",
    }
}

static POWER_VALID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static PM1A_CNT: AtomicU64 = AtomicU64::new(0);
static PM1B_CNT: AtomicU64 = AtomicU64::new(0);
static SLP_TYPA: AtomicU64 = AtomicU64::new(0);
static SLP_TYPB: AtomicU64 = AtomicU64::new(0);
static RESET_ADDR: AtomicU64 = AtomicU64::new(0);
static RESET_VALUE: AtomicU64 = AtomicU64::new(0);
static RESET_VALID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
const S5_SOURCE_NONE: u64 = 0;
const S5_SOURCE_DSDT: u64 = 1;
const S5_SOURCE_SSDT: u64 = 2;
static S5_SOURCE: AtomicU64 = AtomicU64::new(S5_SOURCE_NONE);
static S5_SSDT_INDEX: AtomicU64 = AtomicU64::new(0);
static S5_SSDT_ADDRESS: AtomicU64 = AtomicU64::new(0);
static mut FALLBACK_REASON: &str = "fadt-or-s5-unavailable";

fn set_fallback_reason(reason: &'static str) {
    // SAFETY: single-core ACPI discovery before shutdown; written once.
    unsafe {
        *core::ptr::addr_of_mut!(FALLBACK_REASON) = reason;
    }
}

fn fallback_reason() -> &'static str {
    // SAFETY: read-only after ACPI discovery.
    unsafe { *core::ptr::addr_of!(FALLBACK_REASON) }
}

/// M5C: parse/build a valid minimal FACP fixture for the malformed-table gate.
#[cfg(feature = "m5c-gate-test")]
pub fn facp_fixture() -> ([u8; 156], usize) {
    let mut table = [0u8; 156];
    table[0..4].copy_from_slice(b"FACP");
    table[4..8].copy_from_slice(&(156u32).to_le_bytes());
    table[8] = 6;
    table[40..44].copy_from_slice(&0x1000u32.to_le_bytes());
    table[64..68].copy_from_slice(&0x0604u32.to_le_bytes());
    table[89] = 2;
    table[116] = 1; // system I/O reset register
    table[117] = 8;
    table[120] = 1; // byte access
    table[120..128].copy_from_slice(&0x0cf9u64.to_le_bytes());
    table[128] = 0x06;
    table[140..148].copy_from_slice(&0x0000_0000_0000_1000u64.to_le_bytes());
    let mut sum = 0u8;
    for byte in table.iter() {
        sum = sum.wrapping_add(*byte);
    }
    table[9] = 0u8.wrapping_sub(sum);
    (table, 156)
}

/// M5C gate: malformed FADT fixtures must be rejected without a fault. Returns
/// the number of cases that passed (6 expected) and logs each.
#[cfg(feature = "m5c-gate-test")]
pub fn facp_selfcheck() -> u64 {
    let (valid, _len) = facp_fixture();
    let mut passed = 0u64;
    let mut cases = [(0u8, "valid"), (1, "bad-signature"), (2, "bad-length"), (3, "truncated"), (4, "bad-checksum"), (5, "bad-reset-space")];
    for case in cases.iter_mut() {
        let mut table = valid;
        let result = match case.0 {
            0 => parse_facp(&table),
            1 => {
                table[0] = b'X';
                parse_facp(&table)
            }
            2 => {
                table[4..8].copy_from_slice(&0u32.to_le_bytes());
                parse_facp(&table)
            }
            3 => parse_facp(&table[..40]),
            4 => {
                table[9] = table[9].wrapping_add(1);
                parse_facp(&table)
            }
            _ => {
                table[116] = 9;
                table[9] = 0;
                let mut sum = 0u8;
                for byte in table.iter() {
                    sum = sum.wrapping_add(*byte);
                }
                table[9] = 0u8.wrapping_sub(sum);
                parse_facp(&table)
            }
        };
        let ok = if case.0 == 0 { result.is_ok() } else { result.is_err() };
        if ok {
            passed += 1;
        }
        kprintln!(
            "FORGEFRAME: m5c acpi facp-fixture case={} expect={} result={} pass={}",
            case.1,
            if case.0 == 0 { "accept" } else { "reject" },
            match result {
                Ok(_) => "accept",
                Err(reason) => reason,
            },
            yes_no(ok)
        );
    }
    passed
}

/// M5P gate: DSDT/ACPI table fixtures. Builds tables in the bounded static
/// scratch buffer and checks the untrusted parsers never fault: a 200 KiB
/// DSDT with `_S5` near the end is accepted; no `_S5`, a truncated package,
/// a bad checksum, an overlong length, a short length and a span past mapped
/// memory are rejected or fall back with the named reason.
#[cfg(feature = "m5p-gate-test")]
pub fn dsdt_selfcheck() -> u64 {
    const SIZE: usize = 200 * 1024;
    let mut passed = 0u64;
    let names = [
        "200k-accept",
        "no-s5",
        "truncated-package",
        "bad-checksum",
        "overlong-length",
        "short-length",
        "past-mapped",
    ];
    for (case, name) in names.iter().enumerate() {
        let buffer = unsafe { &mut *core::ptr::addr_of_mut!(TABLE_SCRATCH) };
        for byte in buffer[..SIZE].iter_mut() {
            *byte = 0;
        }
        buffer[0..4].copy_from_slice(b"DSDT");
        buffer[4..8].copy_from_slice(&(SIZE as u32).to_le_bytes());
        buffer[8] = 2;
        let result: Result<(u16, u16), &'static str> = match case {
            0 => {
                let offset = 180 * 1024;
                let seq = [
                    0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x02, 0x0A, 0x05, 0x0A, 0x07,
                ];
                buffer[offset..offset + seq.len()].copy_from_slice(&seq);
                buffer[9] = 0;
                let sum = byte_sum(&buffer[..SIZE]);
                buffer[9] = 0u8.wrapping_sub(sum);
                parse_s5_from_aml(&buffer[..SIZE])
            }
            1 => {
                buffer[9] = 0;
                let sum = byte_sum(&buffer[..SIZE]);
                buffer[9] = 0u8.wrapping_sub(sum);
                parse_s5_from_aml(&buffer[..SIZE])
            }
            2 => {
                let offset = SIZE - 10;
                // NameOp + _S5_ + PackageOp + PkgLength(4) + NumElements(2) +
                // one integer only: the second integer starts past the package.
                let seq = [
                    0x08, b'_', b'S', b'5', b'_', 0x12, 0x04, 0x02, 0x0A, 0x05,
                ];
                buffer[offset..offset + seq.len()].copy_from_slice(&seq);
                buffer[9] = 0;
                let sum = byte_sum(&buffer[..SIZE]);
                buffer[9] = 0u8.wrapping_sub(sum);
                parse_s5_from_aml(&buffer[..SIZE])
            }
            3 => {
                let offset = 180 * 1024;
                let seq = [
                    0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x02, 0x0A, 0x05, 0x0A, 0x05,
                ];
                buffer[offset..offset + seq.len()].copy_from_slice(&seq);
                buffer[9] = 0;
                let sum = byte_sum(&buffer[..SIZE]);
                buffer[9] = 0u8.wrapping_sub(sum);
                buffer[100_000] = buffer[100_000].wrapping_add(1);
                parse_s5_from_aml(&buffer[..SIZE])
            }
            4 => {
                buffer[4..8]
                    .copy_from_slice(&((MAX_ACPI_TABLE_BYTES as u32) + 1).to_le_bytes());
                parse_s5_from_aml(&buffer[..SIZE])
            }
            5 => {
                buffer[4..8].copy_from_slice(&20u32.to_le_bytes());
                parse_s5_from_aml(&buffer[..SIZE])
            }
            _ => validate_table_span(MAX_ACPI_PHYSICAL - 64, 256).map(|_| (0, 0)),
        };
        let ok = if case == 0 {
            result == Ok((5, 7))
        } else {
            result.is_err()
        };
        if ok {
            passed += 1;
        }
        let result_text = match result {
            Ok(_) => "accept",
            Err(reason) => reason,
        };
        kprintln!(
            "FORGEFRAME: m5p acpi dsdt-fixture case={} expect={} result={} pass={}",
            name,
            if case == 0 { "accept" } else { "reject-or-fallback" },
            result_text,
            yes_no(ok)
        );
    }
    passed
}

/// M5P gate: SSDT `_S5` fixtures. Uses the pure selection and parsing paths
/// with valid minimal DSDT/SSDT tables: `_S5` only in an SSDT, in a later SSDT,
/// in neither (falls back with a reason), malformed SSDT, malformed SSDT then
/// a valid one, malformed package, and DSDT precedence over an SSDT.
#[cfg(feature = "m5p-gate-test")]
fn fixture_table(table: &mut [u8], signature: &[u8; 4], with_s5: bool) {
    for byte in table.iter_mut() {
        *byte = 0;
    }
    let length = table.len();
    table[0..4].copy_from_slice(signature);
    table[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    table[8] = 2;
    if with_s5 {
        let offset = length - 16;
        let seq = [
            0x08, b'_', b'S', b'5', b'_', 0x12, 0x06, 0x02, 0x0A, 0x05, 0x0A, 0x07,
        ];
        table[offset..offset + seq.len()].copy_from_slice(&seq);
    }
    table[9] = 0;
    table[9] = 0u8.wrapping_sub(byte_sum(table));
}

#[cfg(feature = "m5p-gate-test")]
pub fn ssdt_selfcheck() -> u64 {
    let mut dsdt_no = [0u8; 64];
    let mut dsdt_yes = [0u8; 64];
    let mut ssdt_none_buf = [0u8; 64];
    let mut ssdt_s5_buf = [0u8; 64];
    let mut ssdt_bad_buf = [0u8; 64];
    let mut ssdt_pkg_buf = [0u8; 64];
    fixture_table(&mut dsdt_no, b"DSDT", false);
    fixture_table(&mut dsdt_yes, b"DSDT", true);
    fixture_table(&mut ssdt_none_buf, b"SSDT", false);
    fixture_table(&mut ssdt_s5_buf, b"SSDT", true);
    fixture_table(&mut ssdt_bad_buf, b"SSDT", true);
    ssdt_bad_buf[9] = ssdt_bad_buf[9].wrapping_add(1);
    fixture_table(&mut ssdt_pkg_buf, b"SSDT", false);
    // NameOp + _S5_ + PackageOp + PkgLength(4) + NumElements(2) + one integer.
    let offset = 48;
    let seq = [0x08, b'_', b'S', b'5', b'_', 0x12, 0x04, 0x02, 0x0A, 0x05];
    ssdt_pkg_buf[offset..offset + seq.len()].copy_from_slice(&seq);
    ssdt_pkg_buf[9] = 0;
    ssdt_pkg_buf[9] = 0u8.wrapping_sub(byte_sum(&ssdt_pkg_buf));

    let dsdt_absent = parse_s5_from_aml(&dsdt_no);
    let dsdt_present = parse_s5_from_aml(&dsdt_yes);
    let ssdt_absent = parse_s5_from_ssdt(&ssdt_none_buf);
    let ssdt_present = parse_s5_from_ssdt(&ssdt_s5_buf);
    let ssdt_bad = parse_s5_from_ssdt(&ssdt_bad_buf);
    let ssdt_pkg = parse_s5_from_ssdt(&ssdt_pkg_buf);
    let cases: [(&str, Result<(u16, u16), &'static str>, &[Result<(u16, u16), &'static str>], &str, &str); 7] = [
        ("ssdt-only", dsdt_absent, &[ssdt_present], "accept", "ssdt-0"),
        ("ssdt-second", dsdt_absent, &[ssdt_absent, ssdt_present], "accept", "ssdt-1"),
        ("neither", dsdt_absent, &[ssdt_absent], "s5-absent", "none"),
        ("malformed-ssdt", dsdt_absent, &[ssdt_bad], "sdt-bad-checksum", "none"),
        ("malformed-then-valid", dsdt_absent, &[ssdt_bad, ssdt_present], "accept", "ssdt-1"),
        ("malformed-package", dsdt_absent, &[ssdt_pkg], "s5-truncated", "none"),
        ("dsdt-wins", dsdt_present, &[ssdt_present], "accept", "dsdt"),
    ];
    let mut passed = 0u64;
    for (name, dsdt_result, ssdt_results, expect_result, expect_origin) in cases.iter() {
        let (result, origin) = select_s5(*dsdt_result, *ssdt_results);
        let result_text = match result {
            Ok(_) => "accept",
            Err(reason) => reason,
        };
        let origin_text = s5_origin_label(origin);
        let ok = result_text == *expect_result && origin_text == *expect_origin;
        if ok {
            passed += 1;
        }
        kprintln!(
            "FORGEFRAME: m5p acpi ssdt-fixture case={} expect={} result={} origin={} pass={}",
            name,
            expect_result,
            result_text,
            origin_text,
            yes_no(ok)
        );
    }
    passed
}

fn publish_power(
    facp: &Facp,
    s5: Result<(u16, u16), &'static str>,
    origin: S5Origin,
    ssdt_address: u64,
) {
    let mut slp_valid = false;
    let mut slp_a = 0u16;
    let mut slp_b = 0u16;
    let s5_reason: &'static str;
    match s5 {
        Ok((a, b)) => {
            slp_a = a;
            slp_b = b;
            slp_valid = true;
            s5_reason = "ok";
        }
        Err(reason) => {
            s5_reason = reason;
            set_fallback_reason(reason);
        }
    }
    let pm1a = facp.pm1a_cnt as u64;
    let pm1b = facp.pm1b_cnt as u64;
    PM1A_CNT.store(pm1a, Ordering::SeqCst);
    PM1B_CNT.store(pm1b, Ordering::SeqCst);
    SLP_TYPA.store(slp_a as u64, Ordering::SeqCst);
    SLP_TYPB.store(slp_b as u64, Ordering::SeqCst);
    let reset_ok = facp.reset_reg.address != 0
        && facp.reset_reg.address < 0x1_0000
        && facp.reset_reg.space == 1;
    RESET_ADDR.store(facp.reset_reg.address, Ordering::SeqCst);
    RESET_VALUE.store(facp.reset_value as u64, Ordering::SeqCst);
    RESET_VALID.store(reset_ok, Ordering::SeqCst);
    let shutdown_ok = pm1a != 0 && slp_valid;
    POWER_VALID.store(shutdown_ok, Ordering::SeqCst);
    let (kind, source, table) = match origin {
        S5Origin::Dsdt => (
            S5_SOURCE_DSDT,
            if shutdown_ok { "dsdt-s5" } else { "qemu-fallback" },
            "dsdt",
        ),
        S5Origin::Ssdt(_) => (
            S5_SOURCE_SSDT,
            if shutdown_ok { "ssdt-s5" } else { "qemu-fallback" },
            "ssdt",
        ),
        S5Origin::None => (S5_SOURCE_NONE, "qemu-fallback", "none"),
    };
    S5_SOURCE.store(if shutdown_ok { kind } else { S5_SOURCE_NONE }, Ordering::SeqCst);
    if let S5Origin::Ssdt(index) = origin {
        S5_SSDT_INDEX.store(index as u64, Ordering::SeqCst);
        S5_SSDT_ADDRESS.store(ssdt_address, Ordering::SeqCst);
    }
    kprintln!(
        "FORGEFRAME: m5c acpi fadt revision={} pm1a-cnt=0x{:04x} pm1b-cnt=0x{:04x} pm1-cnt-len={} s5={} s5-reason={} slp-typa=0x{:04x} slp-typb=0x{:04x} reset-reg=0x{:04x} reset-valid={} reset-value=0x{:02x} shutdown-path={} source={} s5-table={}",
        facp.revision,
        facp.pm1a_cnt,
        facp.pm1b_cnt,
        facp.pm1_cnt_len,
        if slp_valid { "parsed" } else { "absent" },
        s5_reason,
        slp_a,
        slp_b,
        facp.reset_reg.address,
        yes_no(reset_ok),
        facp.reset_value,
        if shutdown_ok { "pm1" } else { "qemu-fallback" },
        source,
        table
    );
    if let S5Origin::Ssdt(index) = origin {
        kprintln!(
            "FORGEFRAME: m5p acpi s5-supplier source=ssdt index={} address=0x{:x} slp-typa=0x{:04x} slp-typb=0x{:04x}",
            index, ssdt_address, slp_a, slp_b
        );
    }
}

/// M5C power off: ACPI PM1a/PM1b with SLP_TYPa/b from the DSDT or an SSDT; if
/// that is not available, use the documented QEMU shutdown port (0x604, value
/// 0x2000).
pub fn power_off() -> ! {
    if POWER_VALID.load(Ordering::SeqCst) {
        let pm1a = PM1A_CNT.load(Ordering::SeqCst) as u16;
        let pm1b = PM1B_CNT.load(Ordering::SeqCst) as u16;
        let slp_a = (SLP_TYPA.load(Ordering::SeqCst) as u16) << 10;
        let slp_b = (SLP_TYPB.load(Ordering::SeqCst) as u16) << 10;
        if S5_SOURCE.load(Ordering::SeqCst) == S5_SOURCE_SSDT {
            kprintln!(
                "FORGEFRAME: m5c shutdown acpi path=pm1 source=ssdt-s5 port-a=0x{:04x} port-b=0x{:04x} value-a=0x{:04x} value-b=0x{:04x} s5-table=ssdt index={} address=0x{:x}",
                pm1a,
                pm1b,
                slp_a | 0x2000,
                slp_b | 0x2000,
                S5_SSDT_INDEX.load(Ordering::SeqCst),
                S5_SSDT_ADDRESS.load(Ordering::SeqCst)
            );
        } else {
            kprintln!(
                "FORGEFRAME: m5c shutdown acpi path=pm1 source=dsdt-s5 port-a=0x{:04x} port-b=0x{:04x} value-a=0x{:04x} value-b=0x{:04x}",
                pm1a, pm1b, slp_a | 0x2000, slp_b | 0x2000
            );
        }
        // SAFETY: PM1 control block ports come from the validated FADT.
        unsafe {
            crate::arch::x86_64::outw(pm1a, slp_a | 0x2000);
            if pm1b != 0 {
                crate::arch::x86_64::outw(pm1b, slp_b | 0x2000);
            }
        }
    } else {
        kprintln!(
            "FORGEFRAME: m5c shutdown acpi path=qemu-fallback source=qemu-fallback reason={} port=0x604 value=0x2000",
            fallback_reason()
        );
        // SAFETY: documented QEMU/Bochs ACPI shutdown port fallback.
        unsafe {
            crate::arch::x86_64::outw(0x0604, 0x2000);
        }
    }
    // Some chipsets only act once the write is followed by a delay; retry both
    // the generic QEMU port and the older Bochs port before halting forever.
    for port in [0x0604u16, 0x0b004u16, 0x04004u16] {
        // SAFETY: fallback ACPI shutdown ports; no memory access.
        unsafe {
            crate::arch::x86_64::outw(port, 0x2000);
        }
        for _ in 0..100_000u32 {
            core::hint::spin_loop();
        }
    }
    loop {
        // SAFETY: nothing left to run; halt until power is removed.
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

/// M5C restart: FADT reset register first, then keyboard-controller reset.
pub fn restart() -> ! {
    if RESET_VALID.load(Ordering::SeqCst) {
        let port = RESET_ADDR.load(Ordering::SeqCst) as u16;
        let value = RESET_VALUE.load(Ordering::SeqCst) as u8;
        kprintln!(
            "FORGEFRAME: m5c restart acpi path=fadt-reset port=0x{:04x} value=0x{:02x}",
            port, value
        );
        // SAFETY: reset register address comes from the validated FADT.
        unsafe {
            crate::arch::x86_64::outb(port, value);
            crate::arch::x86_64::inb(0x80);
        }
    } else {
        kprintln!("FORGEFRAME: m5c restart acpi path=fadt-reset-unavailable");
    }
    kprintln!("FORGEFRAME: m5c restart acpi path=keyboard-controller port=0x64 value=0xfe");
    for _ in 0..100_000u32 {
        // SAFETY: standard 8042 status port.
        let status = unsafe { crate::arch::x86_64::inb(0x64) };
        if status & 0x02 == 0 {
            break;
        }
    }
    // SAFETY: standard 8042 reset command.
    unsafe {
        crate::arch::x86_64::outb(0x64, 0xfe);
    }
    // Last-resort PCI reset control.
    kprintln!("FORGEFRAME: m5c restart acpi path=pci-reset port=0xcf9 value=0x06");
    // SAFETY: reset control port fallback.
    unsafe {
        crate::arch::x86_64::outb(0xcf9, 0x06);
    }
    loop {
        // SAFETY: waiting for reset; halt until it arrives.
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}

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
    not(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5b-gate-test")),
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

/// Read a table's 36-byte header first, validate its declared length and
/// physical span against the documented 1 MiB/4 GiB bounds, then map and read
/// the full table and verify the checksum over every declared byte.
fn load_table(physical: u64, buffer: &mut [u8], hhdm: u64) -> Result<usize, &'static str> {
    let header_end = physical
        .checked_add(36)
        .ok_or("sdt-past-mapped-memory")?;
    if physical >= MAX_ACPI_PHYSICAL || header_end > MAX_ACPI_PHYSICAL {
        return Err("sdt-past-mapped-memory");
    }
    let mut header = [0u8; 36];
    read_phys_into(physical, &mut header, hhdm)?;
    let length = le32(&header, 4) as usize;
    validate_table_span(physical, length)?;
    if length > buffer.len() {
        return Err("sdt-too-large");
    }
    read_phys_into(physical, &mut buffer[..length], hhdm)?;
    if byte_sum(&buffer[..length]) != 0 {
        return Err("sdt-bad-checksum");
    }
    Ok(length)
}

/// Scan every SSDT listed by the SDT for `_S5`, using the bounded loader and
/// the same untrusted AML scan as the DSDT. A malformed table is logged and
/// skipped; scanning stops at the first SSDT that supplies `_S5`. Returns the
/// result, plus the SSDT index and physical address when one supplied it.
fn scan_s5_ssdts(
    use_xsdt: bool,
    sdt_buffer: &[u8],
    sdt_length: usize,
    entry_size: usize,
    table_buffer: &mut [u8],
    hhdm: u64,
) -> (Result<(u16, u16), &'static str>, Option<(u64, u64)>) {
    let mut table_index = 0u64;
    let mut malformed_reason: Option<&'static str> = None;
    let mut offset = 36usize;
    while offset + entry_size <= sdt_length {
        let Some(entry_physical) = sdt_entry(use_xsdt, sdt_buffer, offset) else {
            break;
        };
        offset += entry_size;
        if entry_physical == 0 {
            continue;
        }
        let mut signature = [0u8; 4];
        if read_phys_into(entry_physical, &mut signature, hhdm).is_err() {
            kprintln!(
                "FORGEFRAME: m5c acpi sdt-entry-invalid address=0x{:x} action=continue",
                entry_physical
            );
            continue;
        }
        if &signature != b"SSDT" {
            continue;
        }
        let index = table_index;
        table_index += 1;
        match load_table(entry_physical, table_buffer, hhdm) {
            Ok(length) if &table_buffer[0..4] == b"SSDT" => {
                match parse_s5_from_ssdt(&table_buffer[..length]) {
                    Ok((a, b)) => {
                        kprintln!(
                            "FORGEFRAME: m5p acpi ssdt index={} address=0x{:x} length={} max-bytes={} checksum=ok s5=parsed slp-typa=0x{:04x} slp-typb=0x{:04x} pass=yes source=ssdt-s5",
                            index,
                            entry_physical,
                            length,
                            MAX_ACPI_TABLE_BYTES,
                            a,
                            b
                        );
                        return (Ok((a, b)), Some((index, entry_physical)));
                    }
                    Err("s5-absent") => {
                        kprintln!(
                            "FORGEFRAME: m5p acpi ssdt index={} address=0x{:x} length={} checksum=ok s5=absent action=continue",
                            index, entry_physical, length
                        );
                    }
                    Err(reason) => {
                        kprintln!(
                            "FORGEFRAME: m5c acpi ssdt-invalid index={} address=0x{:x} length={} reason={} action=continue",
                            index, entry_physical, length, reason
                        );
                        malformed_reason = Some(reason);
                    }
                }
            }
            Ok(length) => {
                kprintln!(
                    "FORGEFRAME: m5c acpi ssdt-invalid index={} address=0x{:x} length={} reason=ssdt-bad-signature action=continue",
                    index, entry_physical, length
                );
                malformed_reason = Some("ssdt-bad-signature");
            }
            Err(reason) => {
                kprintln!(
                    "FORGEFRAME: m5c acpi ssdt-invalid index={} address=0x{:x} reason={} action=continue",
                    index, entry_physical, reason
                );
                malformed_reason = Some(reason);
            }
        }
    }
    let reason = malformed_reason.unwrap_or("s5-absent");
    kprintln!(
        "FORGEFRAME: m5c acpi ssdt-scan tables={} result=absent reason={}",
        table_index, reason
    );
    (Err(reason), None)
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
    let mut rsdp_buffer = [0u8; RSDP_MAX_BYTES];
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
        if length < 36 || length > RSDP_MAX_BYTES {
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
    let sdt_buffer = unsafe { &mut *core::ptr::addr_of_mut!(SDT_SCRATCH) };
    let sdt_length = load_table(sdt_physical, sdt_buffer, hhdm)?;
    if &sdt_buffer[0..4] != sdt_signature {
        return Err("sdt-bad-signature");
    }
    let entry_size = if use_xsdt { 8usize } else { 4usize };
    if (sdt_length - 36) % entry_size != 0 {
        return Err("sdt-length-misaligned");
    }

    let table_buffer = unsafe { &mut *core::ptr::addr_of_mut!(TABLE_SCRATCH) };
    let mut offset = 36usize;
    let mut found_madt: Option<(Madt, u64, usize)> = None;
    let mut found_mcfg: Option<(u64, usize, Mcfg)> = None;
    let mut mcfg_error: Option<&'static str> = None;
    let mut found_facp: Option<Facp> = None;
    let mut facp_error: Option<&'static str> = None;
    while offset + entry_size <= sdt_length {
        let Some(entry_physical) = sdt_entry(use_xsdt, sdt_buffer, offset) else {
            break;
        };
        offset += entry_size;
        if entry_physical == 0 {
            continue;
        }
        let mut signature = [0u8; 4];
        read_phys_into(entry_physical, &mut signature, hhdm).map_err(|_| "sdt-entry-unmapped")?;
        if &signature == b"APIC" && found_madt.is_none() {
            let madt_length = load_table(entry_physical, table_buffer, hhdm)?;
            let madt = parse_madt(&table_buffer[..madt_length])?;
            found_madt = Some((madt, entry_physical, madt_length));
            continue;
        }
        if &signature == b"FACP" && found_facp.is_none() && facp_error.is_none() {
            match load_table(entry_physical, table_buffer, hhdm) {
                Ok(facp_length) => match parse_facp(&table_buffer[..facp_length]) {
                    Ok(facp) => found_facp = Some(facp),
                    Err(reason) => facp_error = Some(reason),
                },
                Err(reason) => facp_error = Some(reason),
            }
            continue;
        }
        if &signature == b"MCFG" && found_mcfg.is_none() && mcfg_error.is_none() {
            match load_table(entry_physical, table_buffer, hhdm) {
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

    if let Some(facp) = found_facp {
        let dsdt_result: Result<(u16, u16), &'static str>;
        if facp.dsdt_address == 0 {
            dsdt_result = Err("dsdt-absent");
            kprintln!("FORGEFRAME: m5c acpi dsdt-invalid reason=dsdt-absent action=fallback");
        } else {
            match load_table(facp.dsdt_address, table_buffer, hhdm) {
                Ok(length) if &table_buffer[0..4] == b"DSDT" => {
                    match parse_s5_from_aml(&table_buffer[..length]) {
                        Ok((a, b)) => {
                            dsdt_result = Ok((a, b));
                            kprintln!(
                                "FORGEFRAME: m5p acpi dsdt address=0x{:x} length={} max-bytes={} checksum=ok s5=parsed slp-typa=0x{:04x} slp-typb=0x{:04x} pass=yes",
                                facp.dsdt_address,
                                length,
                                MAX_ACPI_TABLE_BYTES,
                                a,
                                b
                            );
                        }
                        Err(reason) => {
                            dsdt_result = Err(reason);
                            kprintln!(
                                "FORGEFRAME: m5c acpi dsdt-invalid reason={} action=fallback",
                                reason
                            );
                        }
                    }
                }
                Ok(length) => {
                    dsdt_result = Err("dsdt-bad-signature");
                    kprintln!(
                        "FORGEFRAME: m5c acpi dsdt-invalid reason=dsdt-bad-signature length={} action=fallback",
                        length
                    );
                }
                Err(reason) => {
                    dsdt_result = Err(reason);
                    kprintln!(
                        "FORGEFRAME: m5c acpi dsdt-invalid reason={} action=fallback",
                        reason
                    );
                }
            }
        }
        let mut s5_result = dsdt_result;
        let mut s5_origin = if s5_result.is_ok() {
            S5Origin::Dsdt
        } else {
            S5Origin::None
        };
        let mut ssdt_address = 0u64;
        if s5_result.is_err() {
            let (ssdt_result, located) = scan_s5_ssdts(
                use_xsdt,
                sdt_buffer,
                sdt_length,
                entry_size,
                table_buffer,
                hhdm,
            );
            match ssdt_result {
                Ok(value) => {
                    s5_result = Ok(value);
                    if let Some((index, address)) = located {
                        s5_origin = S5Origin::Ssdt(index as usize);
                        ssdt_address = address;
                    }
                }
                Err(reason) => s5_result = Err(reason),
            }
        }
        publish_power(&facp, s5_result, s5_origin, ssdt_address);
    } else {
        let reason = facp_error.unwrap_or("fadt-absent");
        set_fallback_reason(reason);
        kprintln!(
            "FORGEFRAME: m5c acpi fadt-invalid reason={} action=qemu-fallback source=qemu-fallback",
            reason
        );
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
