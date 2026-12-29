//! Shared read-only GPT fixtures for the NVMe and AHCI gates.
//!
//! Each fixture feeds a synthetic header and entry array to the same
//! `fat32::probe_gpt_fixture` parser the runtime mount path uses and checks
//! the expected geometry or refusal reason. The caller supplies the log
//! prefix (`nvme` or `ahci`) so the gate logs keep their backend name.

use crate::fat32::{self, BlockIo};
use crate::kprintln;

const GPT_FORGEFRAME_DATA_GUID: [u8; 16] = fat32::GPT_FORGEFRAME_DATA_GUID;
const GPT_ESP_GUID: [u8; 16] = [
    0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e, 0xc9,
    0x3b,
];
const GPT_MSR_GUID: [u8; 16] = [
    0x16, 0xe3, 0xc9, 0xe3, 0x5c, 0x0b, 0xb8, 0x4d, 0x81, 0x7d, 0xf9, 0x2d, 0xf0, 0x02, 0x15,
    0xae,
];
const GPT_NTFS_GUID: [u8; 16] = [
    0xa2, 0xa0, 0xd0, 0xeb, 0xe5, 0xb9, 0x33, 0x44, 0x87, 0xc0, 0x68, 0xb6, 0xb7, 0x26, 0x99,
    0xc7,
];
const GPT_RECOVERY_GUID: [u8; 16] = [
    0xa4, 0xbb, 0x94, 0xde, 0xd1, 0x06, 0x40, 0x4d, 0xa1, 0x6a, 0xbf, 0xd5, 0x01, 0x79, 0xd6,
    0xac,
];

fn make_entry(
    type_guid: [u8; 16],
    unique: u8,
    first_lba: u64,
    last_lba: u64,
    name: &str,
) -> [u8; 128] {
    let mut entry = [0u8; 128];
    entry[0..16].copy_from_slice(&type_guid);
    entry[16] = unique;
    entry[17] = unique.wrapping_add(1);
    write_u64(&mut entry, 32, first_lba);
    write_u64(&mut entry, 40, last_lba);
    let encoded = name.as_bytes();
    let mut i = 0usize;
    while i < encoded.len() && i < 36 {
        entry[56 + i * 2] = encoded[i];
        i += 1;
    }
    entry
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn write_u32(data: &mut [u8], offset: usize, value: u32) {
    let bytes = value.to_le_bytes();
    data[offset..offset + 4].copy_from_slice(&bytes);
}

fn write_u64(data: &mut [u8], offset: usize, value: u64) {
    let bytes = value.to_le_bytes();
    data[offset..offset + 8].copy_from_slice(&bytes);
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in data {
        crc ^= byte as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = 0xedb8_8320 ^ (crc >> 1);
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
    }
    !crc
}

fn finalize_header_crc(header: &mut [u8; 512]) {
    write_u32(header, 16, 0);
    let crc = crc32(&header[..92]);
    write_u32(header, 16, crc);
}

fn build_header(entries_crc: u32, entries_lba: u64, entry_count: u32, entry_size: u32) -> [u8; 512] {
    let mut header = [0u8; 512];
    header[0..8].copy_from_slice(b"EFI PART");
    write_u32(&mut header, 8, 0x0001_0000);
    write_u32(&mut header, 12, 92);
    write_u64(&mut header, 24, 1);
    write_u64(&mut header, 32, 63);
    write_u64(&mut header, 40, 10);
    write_u64(&mut header, 48, 50);
    let mut index = 0usize;
    while index < 16 {
        header[56 + index] = 0x10 + index as u8;
        index += 1;
    }
    write_u64(&mut header, 72, entries_lba);
    write_u32(&mut header, 80, entry_count);
    write_u32(&mut header, 84, entry_size);
    write_u32(&mut header, 88, entries_crc);
    finalize_header_crc(&mut header);
    header
}

fn base_entries(read_only: bool) -> [u8; 512] {
    let mut entries = [0u8; 512];
    entries[0..16].copy_from_slice(&GPT_FORGEFRAME_DATA_GUID);
    entries[16] = 0x22;
    entries[17] = 0x33;
    write_u64(&mut entries, 32, 12);
    write_u64(&mut entries, 40, 20);
    write_u64(&mut entries, 48, if read_only { 1u64 << 60 } else { 0 });
    entries[56..66].copy_from_slice(b"Forgeframe");
    entries
}

struct FixtureIo {
    header: [u8; 512],
    entries: [u8; 512],
    capacity: u64,
}

impl BlockIo for FixtureIo {
    fn capacity_sectors(&self) -> u64 {
        self.capacity
    }

    fn read_sector(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), &'static str> {
        if lba >= self.capacity {
            return Err("io-error");
        }
        out.fill(0);
        if lba == 1 {
            out.copy_from_slice(&self.header);
        } else if lba == 2 {
            out.copy_from_slice(&self.entries);
        }
        Ok(())
    }

    fn write_sector(&mut self, _lba: u64, _data: &[u8; 512]) -> Result<(), &'static str> {
        Err("read-only")
    }
}

fn expect_gpt(
    label: &str,
    name: &str,
    expected: &str,
    header: [u8; 512],
    entries: [u8; 512],
    capacity: u64,
    expect_read_only: bool,
    passed: &mut u32,
    total: &mut u32,
) {
    let mut io = FixtureIo {
        header,
        entries,
        capacity,
    };
    let (actual, pass) = match fat32::probe_gpt_fixture(&mut io, capacity) {
        Ok(probe) => {
            let expect_forgeframe = name == "valid"
                || name == "read-only-attribute"
                || name == "esp-and-forgeframe";
            let geometry_ok = probe.partition_lba == 12
                && probe.partition_sectors == 9
                && probe.read_only == expect_read_only
                && probe.forgeframe_type == expect_forgeframe;
            ("ok", geometry_ok)
        }
        Err(reason) => (reason, reason == expected),
    };
    *total += 1;
    if pass {
        *passed += 1;
    }
    kprintln!(
        "FORGEFRAME: {} gpt fixture name={} expected={} actual={} pass={}",
        label,
        name,
        expected,
        actual,
        yes_no(pass)
    );
}

/// Run the 20 read-only GPT fixtures. Returns `(passed, total)`.
pub fn run(label: &str) -> (u32, u32) {
    let mut passed = 0u32;
    let mut total = 0u32;
    let entries = base_entries(false);
    let entries_crc = crc32(&entries);
    let header = build_header(entries_crc, 2, 4, 128);
    expect_gpt(label, "valid", "ok", header, entries, 64, false, &mut passed, &mut total);

    let entries_ro = base_entries(true);
    let header_ro = build_header(crc32(&entries_ro), 2, 4, 128);
    expect_gpt(
        label,
        "read-only-attribute",
        "ok",
        header_ro,
        entries_ro,
        64,
        true,
        &mut passed,
        &mut total,
    );

    let mut bad = header;
    bad[0] = b'X';
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-signature", "bad-gpt-signature", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u32(&mut bad, 8, 0x0002_0000);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-revision", "bad-gpt-revision", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u32(&mut bad, 12, 64);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-header-size", "bad-gpt-header-size", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    bad[82] ^= 0x01;
    expect_gpt(label, "bad-header-crc", "bad-gpt-header-crc", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u32(&mut bad, 20, 1);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-reserved", "bad-gpt-reserved", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u64(&mut bad, 24, 2);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-current-lba", "bad-gpt-current-lba", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u64(&mut bad, 32, 0);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-backup-lba", "bad-gpt-backup-lba", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u64(&mut bad, 40, 40);
    write_u64(&mut bad, 48, 30);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-usable-range", "bad-gpt-usable-range", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u64(&mut bad, 72, 63);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-entry-lba", "bad-gpt-entry-lba", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u32(&mut bad, 80, 0);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-entry-count", "bad-gpt-entry-count", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u32(&mut bad, 84, 64);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-entry-size", "bad-gpt-entry-size", bad, entries, 64, false, &mut passed, &mut total);

    let mut bad = header;
    write_u32(&mut bad, 88, entries_crc ^ 1);
    finalize_header_crc(&mut bad);
    expect_gpt(label, "bad-entries-crc", "bad-gpt-entries-crc", bad, entries, 64, false, &mut passed, &mut total);

    let empty = [0u8; 512];
    let header_empty = build_header(crc32(&empty), 2, 4, 128);
    expect_gpt(label, "no-partition", "gpt-no-partition", header_empty, empty, 64, false, &mut passed, &mut total);

    // A Windows-style disk image: EFI System, Microsoft Reserved, NTFS basic
    // data and Recovery partitions. None has the Forgeframe type GUID, so
    // nothing may be mounted: the parser must never choose a partition only
    // because it is the single "data" entry.
    let mut windows = [0u8; 512];
    windows[0..128].copy_from_slice(&make_entry(GPT_ESP_GUID, 0x40, 10, 15, "EFI System"));
    windows[128..256].copy_from_slice(&make_entry(GPT_MSR_GUID, 0x42, 16, 17, "Microsoft reserved"));
    windows[256..384].copy_from_slice(&make_entry(GPT_NTFS_GUID, 0x44, 18, 40, "Basic data"));
    windows[384..512].copy_from_slice(&make_entry(GPT_RECOVERY_GUID, 0x46, 41, 50, "Recovery"));
    let header_windows = build_header(crc32(&windows), 2, 4, 128);
    expect_gpt(
        label,
        "windows-layout",
        "gpt-no-forgeframe-partition",
        header_windows,
        windows,
        64,
        false,
        &mut passed,
        &mut total,
    );

    // The EFI System Partition is ignored and the single Forgeframe partition
    // after it is still selected.
    let mut esp_and_forgeframe = windows;
    esp_and_forgeframe[128..256].copy_from_slice(&entries[0..128]);
    let header_esp_ff = build_header(crc32(&esp_and_forgeframe), 2, 4, 128);
    expect_gpt(
        label,
        "esp-and-forgeframe",
        "ok",
        header_esp_ff,
        esp_and_forgeframe,
        64,
        false,
        &mut passed,
        &mut total,
    );

    let mut two = entries;
    two[128..256].copy_from_slice(&entries[0..128]);
    let header_two = build_header(crc32(&two), 2, 4, 128);
    expect_gpt(label, "multiple-partitions", "gpt-multiple-partitions", header_two, two, 64, false, &mut passed, &mut total);

    let mut unsupported = entries;
    unsupported[0] ^= 0xff;
    let header_unsupported = build_header(crc32(&unsupported), 2, 4, 128);
    expect_gpt(
        label,
        "unsupported-type",
        "gpt-no-forgeframe-partition",
        header_unsupported,
        unsupported,
        64,
        false,
        &mut passed,
        &mut total,
    );

    let mut out_of_range = entries;
    write_u64(&mut out_of_range, 32, 5);
    let header_out = build_header(crc32(&out_of_range), 2, 4, 128);
    expect_gpt(
        label,
        "partition-out-of-range",
        "gpt-partition-out-of-range",
        header_out,
        out_of_range,
        64,
        false,
        &mut passed,
        &mut total,
    );

    kprintln!(
        "FORGEFRAME: {} gpt fixtures passed={} total={} all-safe={}",
        label,
        passed,
        total,
        yes_no(passed == total)
    );
    (passed, total)
}
