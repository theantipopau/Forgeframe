#!/usr/bin/env python3
"""Host FAT32 image builder for Forgeframe M3D.

Creates a valid 64 MiB FAT32 scratch disk (512-byte sectors and 512-byte
clusters) with an MBR single partition of type 0x0C by default, or a whole-disk
FAT32 volume with --whole-disk. The image contains known files with long and
mixed-case names, directories, a 1 MiB release file, and a filler file that
leaves exactly 512 KiB of free clusters for the Forgeframe disk-full test.

The script can also write:
  * a manifest of the known files, their sizes and FNV-1a 64 hashes,
  * a compact sparse-sector bad-fixture pack for the kernel M3D gate, with a
    manifest of each fixture's name and expected result.

All FAT short entries use the fixed timestamp 1980-01-01 00:00:00
(DOS date 0x0021, time 0x0000).
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
import time
import zlib

SECTOR = 512
TOTAL_SECTORS = 131072          # 64 MiB
MBR_START = 2048                # 1 MiB
RESERVED_SECTORS = 32
NUM_FATS = 2
FSINFO_SECTOR = 1
BACKUP_BOOT_SECTOR = 6
SPC = 1
MEDIA = 0xF8
ROOT_CLUSTER = 2
FIXED_DATE = 0x0021             # 1980-01-01
FIXED_TIME = 0x0000
ENTRY_DATE = FIXED_DATE
ENTRY_TIME = FIXED_TIME
TIMESTAMP_TEXT = "1980-01-01T00:00:00"


def set_build_timestamp() -> None:
    """Use the host build wall clock for every FAT entry timestamp."""
    global ENTRY_DATE, ENTRY_TIME, TIMESTAMP_TEXT
    now = time.localtime()
    year = max(1980, now.tm_year)
    ENTRY_DATE = ((year - 1980) << 9) | (now.tm_mon << 5) | now.tm_mday
    ENTRY_TIME = (now.tm_hour << 11) | (now.tm_min << 5) | (now.tm_sec // 2)
    TIMESTAMP_TEXT = time.strftime("%Y-%m-%dT%H:%M:%S", now)
CLEAN_SHUTDOWN_MASK = 0x08000000
FAT_EOC = 0x0FFFFFFF
FAT_DIRTY_CLEAN = 0x0FFFFFFF & ~CLEAN_SHUTDOWN_MASK

FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x100000001B3

FREE_RESERVE_CLUSTERS = 1024    # 512 KiB left free after the filler file

# GPT partition type GUIDs in on-disk mixed-endian byte order.
GPT_BASIC_DATA_GUID = bytes(
    [0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7]
)
# Forgeframe data partition: F08E6A52-4B1D-4C8E-9A37-6D2F1C5B8E40.
GPT_FORGEFRAME_DATA_GUID = bytes(
    [0x52, 0x6A, 0x8E, 0xF0, 0x1D, 0x4B, 0x8E, 0x4C, 0x9A, 0x37, 0x6D, 0x2F, 0x1C, 0x5B, 0x8E, 0x40]
)
GPT_ESP_GUID = bytes(
    [0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B]
)
GPT_MSR_GUID = bytes(
    [0x16, 0xE3, 0xC9, 0xE3, 0x5C, 0x0B, 0xB8, 0x4D, 0x81, 0x7D, 0xF9, 0x2D, 0xF0, 0x02, 0x15, 0xAE]
)
GPT_RECOVERY_GUID = bytes(
    [0xA4, 0xBB, 0x94, 0xDE, 0xD1, 0x06, 0x40, 0x4D, 0xA1, 0x6A, 0xBF, 0xD5, 0x01, 0x79, 0xD6, 0xAC]
)


def gpt_entry_bytes(type_guid: bytes, unique_low: int, first: int, last: int, attrs: int, name: str) -> bytes:
    entry = bytearray(128)
    entry[0:16] = type_guid
    entry[16] = unique_low
    entry[17] = (unique_low + 1) & 0xFF
    struct.pack_into("<QQQ", entry, 32, first, last, attrs)
    encoded = name.encode("utf-16-le")[:72]
    entry[56 : 56 + len(encoded)] = encoded
    return bytes(entry)


def fnv1a64(data: bytes) -> int:
    value = FNV_OFFSET
    for byte in data:
        value = ((value ^ byte) * FNV_PRIME) & 0xFFFFFFFFFFFFFFFF
    return value


def known_files() -> list[tuple[str, bytes]]:
    """Every readable known file, in stable order. Paths are FAT-root relative."""
    mixed = b"Mixed case and a long name must survive a round trip.\r\n" * 3
    binary = bytes(((index * 7 + 3) & 0xFF) for index in range(272))
    inner = b"Inner file inside a long directory name.\r\n" + bytes(range(64))
    deep = b"Deeply nested long file name content.\r\n" * 4
    release = bytes(((index * 29 + 11) & 0xFF) for index in range(4096))
    release = (release * (1024 * 1024 // len(release)))
    return [
        ("hello.txt", b"Hello from the Forgeframe FAT32 volume.\r\n"),
        ("ReadMe-Long-File-Name-2026.txt", mixed),
        ("Mixed Case File.txt", b"Spaces and Mixed Case.\n" * 4),
        ("data.bin", binary),
        ("empty.txt", b""),
        ("README", b"Short root name without extension.\n"),
        ("Long Folder Name With Spaces/Inner Long File Name.dat", inner),
        ("Long Folder Name With Spaces/nested/deep-long-name-for-fat32-check.txt", deep),
        ("Release Space.bin", release),
    ]


DIRECTORIES = [
    "Long Folder Name With Spaces",
    "Long Folder Name With Spaces/nested",
    "Empty Folder",
]

RESERVED_BASE = {"CON", "PRN", "AUX", "NUL"} | {
    f"{prefix}{number}" for prefix in ("COM", "LPT") for number in range(1, 10)
}
FORBIDDEN_CHARS = set('\\/:*?"<>|')


def validate_long_name(name: str) -> None:
    if not name or name in (".", ".."):
        raise ValueError(f"invalid FAT name: {name!r}")
    if any(ch in FORBIDDEN_CHARS or ord(ch) < 0x20 for ch in name):
        raise ValueError(f"forbidden character in FAT name: {name!r}")
    if name.endswith(" ") or name.endswith(".") or name.startswith(" "):
        raise ValueError(f"leading/trailing space or trailing dot: {name!r}")
    if len(name) > 63:
        raise ValueError(f"name too long: {name!r}")
    base = name.split(".", 1)[0].rstrip(" ").upper()
    if base in RESERVED_BASE:
        raise ValueError(f"reserved FAT name: {name!r}")


def short_checksum(short11: bytes) -> int:
    assert len(short11) == 11
    total = 0
    for byte in short11:
        total = (((total & 1) << 7) + (total >> 1) + byte) & 0xFF
    return total


def sanitize_short_component(text: str, limit: int) -> str:
    out = []
    for ch in text:
        upper = ch.upper()
        if ("A" <= upper <= "Z") or ("0" <= upper <= "9") or upper in "$%'-_@~`!(){}^#&":
            out.append(upper)
        elif upper in " .":
            continue
        else:
            out.append("_")
    return "".join(out)[:limit]


def make_short_entries(name: str, used: set[bytes]) -> bytes:
    """Return an 11-byte unique short name for `name` within one directory."""
    validate_long_name(name)
    if "." in name:
        base_part, ext_part = name.rsplit(".", 1)
    else:
        base_part, ext_part = name, ""
    base_raw = sanitize_short_component(base_part, 8) or "FILE"
    ext = sanitize_short_component(ext_part, 3)
    simple_base = base_raw
    simple_ext = ext
    # A numeric tail is needed when the sanitized name lost characters.
    lost = len(base_raw) < len(base_part.upper().replace(" ", "").replace(".", "")) or len(ext) < len(ext_part)
    if len(base_part) > 8 or len(ext_part) > 3 or any(ord(c) > 127 for c in name):
        lost = True
    if not lost:
        candidate = (simple_base.ljust(8)[:8] + simple_ext.ljust(3)[:3]).encode("ascii")
        base_reserved = simple_base.rstrip() in RESERVED_BASE
        if not base_reserved and candidate not in used:
            used.add(candidate)
            return candidate
    for number in range(1, 1000000):
        tail = f"~{number}"
        keep = max(1, 8 - len(tail))
        base = (base_raw[:keep].ljust(keep, "_") + tail).ljust(8)[:8]
        if base.rstrip(" ~0123456789") in RESERVED_BASE:
            continue
        candidate = (base + simple_ext.ljust(3)[:3]).encode("ascii")
        if candidate not in used:
            used.add(candidate)
            return candidate
    raise RuntimeError("short name collision space exhausted")


def lfn_entries(name: str, short11: bytes) -> list[bytes]:
    units = list(name.encode("utf-16-le"))
    utf16 = [units[i] | (units[i + 1] << 8) for i in range(0, len(units), 2)]
    count = (len(utf16) + 12) // 13
    if count == 0 or count > 5:
        raise ValueError(f"LFN length out of builder range: {name!r}")
    checksum = short_checksum(short11)
    entries: list[bytes] = []
    for seq in range(count, 0, -1):
        chunk = utf16[(seq - 1) * 13 : seq * 13]
        units13: list[int] = []
        for pos in range(13):
            if pos < len(chunk):
                units13.append(chunk[pos])
            elif pos == len(chunk):
                units13.append(0x0000)
            else:
                units13.append(0xFFFF)
        order = seq | (0x40 if seq == count else 0)
        entry = bytearray(32)
        entry[0] = order
        entry[11] = 0x0F
        entry[12] = 0
        entry[13] = checksum
        entry[26] = 0
        entry[27] = 0
        positions = list(range(1, 11, 2)) + list(range(14, 26, 2)) + [28, 30]
        for pos, unit in zip(positions, units13):
            entry[pos] = unit & 0xFF
            entry[pos + 1] = (unit >> 8) & 0xFF
        entries.append(bytes(entry))
    return entries


def short_entry(
    short11: bytes,
    attr: int,
    first_cluster: int,
    size: int,
    *,
    ntres: int = 0,
) -> bytes:
    entry = bytearray(32)
    entry[0:11] = short11
    entry[11] = attr
    entry[12] = ntres
    entry[13] = 0                       # creation tenths = 0
    struct.pack_into("<HH", entry, 14, ENTRY_TIME, ENTRY_DATE)
    struct.pack_into("<H", entry, 18, ENTRY_DATE)  # last access date
    struct.pack_into("<H", entry, 20, 0)           # high cluster
    struct.pack_into("<HH", entry, 22, ENTRY_TIME, ENTRY_DATE)
    struct.pack_into("<H", entry, 26, first_cluster & 0xFFFF)
    struct.pack_into("<I", entry, 28, size)
    return bytes(entry)


def full_entries(name: str, short11: bytes, attr: int, first_cluster: int, size: int) -> list[bytes]:
    return lfn_entries(name, short11) + [short_entry(short11, attr, first_cluster, size)]


class FatBuilder:
    def __init__(
        self,
        total_sectors: int,
        *,
        mbr: bool,
        part_type: int = 0x0C,
        dirty: bool = False,
        gpt: bool = False,
        gpt_read_only: bool = False,
        gpt_basic_data: bool = False,
        gpt_windows_layout: bool = False,
    ):
        self.total_sectors = total_sectors
        self.mbr = mbr
        self.gpt = gpt
        self.gpt_read_only = gpt_read_only
        self.gpt_basic_data = gpt_basic_data
        self.gpt_windows_layout = gpt_windows_layout
        self.part_type = 0xEE if gpt else part_type
        self.dirty = dirty
        self.part_start = MBR_START if (mbr or gpt) else 0
        if gpt:
            # LBA 1 primary header, LBA 2..33 entries, LBA total-33..total-2
            # backup entries, LBA total-1 backup header.
            self.part_sectors = total_sectors - self.part_start - 33
        else:
            self.part_sectors = total_sectors - self.part_start if mbr else total_sectors
        self.reserved = RESERVED_SECTORS
        self.fat_size = self._calculate_fat_size()
        self.data_start_rel = self.reserved + NUM_FATS * self.fat_size
        self.cluster_count = (self.part_sectors - self.data_start_rel) // SPC
        if self.cluster_count > 0x0FFFFFF5 and self.cluster_count < 65525:
            raise ValueError("bad cluster count")
        self.fat = [0] * (self.cluster_count + 2)
        self.fat[0] = 0x0FFFFF00 | MEDIA
        self.fat[1] = FAT_DIRTY_CLEAN if dirty else FAT_EOC
        self.next_cluster = ROOT_CLUSTER
        self.clusters: dict[int, bytes] = {}
        self.image = bytearray(total_sectors * SECTOR)

    def _calculate_fat_size(self) -> int:
        fat_size = 1
        while True:
            data_sectors = self.part_sectors - self.reserved - NUM_FATS * fat_size
            clusters = data_sectors // SPC
            needed = ((clusters + 2) * 4 + SECTOR - 1) // SECTOR
            if fat_size >= needed and clusters >= 65525:
                return fat_size
            fat_size = max(fat_size + 1, needed)
            if fat_size > 4096:
                raise ValueError("cannot fit FAT32 geometry in 64 MiB")

    @property
    def base_lba(self) -> int:
        return self.part_start

    def abs_lba(self, rel_lba: int) -> int:
        return self.part_start + rel_lba

    def fat_lba(self, copy: int, cluster: int) -> tuple[int, int]:
        rel = self.reserved + copy * self.fat_size + (cluster * 4) // SECTOR
        return self.abs_lba(rel), (cluster * 4) % SECTOR

    def alloc_cluster(self) -> int:
        cluster = self.next_cluster
        if cluster >= self.cluster_count + 2:
            raise RuntimeError("disk image ran out of clusters while building")
        self.next_cluster += 1
        self.fat[cluster] = FAT_EOC
        return cluster

    def alloc_chain(self, count: int) -> int:
        if count == 0:
            return 0
        first = self.alloc_cluster()
        previous = first
        for _ in range(count - 1):
            nxt = self.alloc_cluster()
            self.fat[previous] = nxt
            previous = nxt
        return first

    def write_cluster(self, cluster: int, data: bytes) -> None:
        if len(data) > SPC * SECTOR:
            raise ValueError("cluster data too large")
        self.clusters[cluster] = data.ljust(SPC * SECTOR, b"\x00")

    def allocate_directory(self, entries: list[bytes]) -> int:
        raw = b"".join(entries)
        count = max(1, (len(raw) + SPC * SECTOR - 1) // (SPC * SECTOR))
        first = self.alloc_chain(count)
        cluster = first
        offset = 0
        for _ in range(count):
            chunk = raw[offset : offset + SPC * SECTOR]
            self.write_cluster(cluster, chunk)
            offset += SPC * SECTOR
            if self.fat[cluster] >= 0x0FFFFFF8:
                break
            cluster = self.fat[cluster]
        return first

    def finalize_layout(self) -> None:
        # Fill cluster data into the image.
        for cluster, data in self.clusters.items():
            logical = self.data_start_rel + (cluster - 2) * SPC
            start = self.abs_lba(logical) * SECTOR
            self.image[start : start + len(data)] = data
        # Write both FAT copies.
        fat_bytes = bytearray(self.fat_size * SECTOR)
        for index, value in enumerate(self.fat):
            struct.pack_into("<I", fat_bytes, index * 4, value & 0xFFFFFFFF)
        for copy in range(NUM_FATS):
            start = self.abs_lba(self.reserved + copy * self.fat_size) * SECTOR
            self.image[start : start + len(fat_bytes)] = fat_bytes
        free_count = sum(1 for index in range(2, self.cluster_count + 2) if self.fat[index] == 0)
        next_free = 0xFFFFFFFF
        for index in range(2, self.cluster_count + 2):
            if self.fat[index] == 0:
                next_free = index
                break
        # Boot sector.
        boot = bytearray(SECTOR)
        boot[0:3] = b"\xEB\x58\x90"
        boot[3:11] = b"MSWIN4.1"
        struct.pack_into("<H", boot, 11, SECTOR)
        boot[13] = SPC
        struct.pack_into("<H", boot, 14, self.reserved)
        boot[16] = NUM_FATS
        struct.pack_into("<H", boot, 17, 0)
        struct.pack_into("<H", boot, 19, 0)
        boot[21] = MEDIA
        struct.pack_into("<H", boot, 22, 0)
        struct.pack_into("<H", boot, 24, 63)
        struct.pack_into("<H", boot, 26, 255)
        struct.pack_into("<I", boot, 28, self.part_start if (self.mbr or self.gpt) else 0)
        struct.pack_into("<I", boot, 32, self.part_sectors)
        struct.pack_into("<I", boot, 36, self.fat_size)
        struct.pack_into("<H", boot, 40, 0)
        struct.pack_into("<H", boot, 42, 0)
        struct.pack_into("<I", boot, 44, ROOT_CLUSTER)
        struct.pack_into("<H", boot, 48, FSINFO_SECTOR)
        struct.pack_into("<H", boot, 50, BACKUP_BOOT_SECTOR)
        boot[52:64] = bytes(12)
        boot[64] = 0x80
        boot[66] = 0x29
        struct.pack_into("<I", boot, 67, 0x4D334446)     # M3DF
        boot[71:82] = b"FORGEFRAME "
        boot[82:90] = b"FAT32   "
        boot[510:512] = b"\x55\xAA"
        self.boot_sector = bytes(boot)
        base = self.abs_lba(0)
        self.image[base * SECTOR : (base + 1) * SECTOR] = boot
        backup = self.abs_lba(BACKUP_BOOT_SECTOR)
        self.image[backup * SECTOR : (backup + 1) * SECTOR] = boot
        # FSInfo and its backup.
        fsinfo = bytearray(SECTOR)
        struct.pack_into("<I", fsinfo, 0, 0x41615252)
        struct.pack_into("<I", fsinfo, 484, 0x61417272)
        struct.pack_into("<I", fsinfo, 488, free_count)
        struct.pack_into("<I", fsinfo, 492, next_free)
        struct.pack_into("<I", fsinfo, 508, 0xAA550000)
        fsi = self.abs_lba(FSINFO_SECTOR)
        self.image[fsi * SECTOR : (fsi + 1) * SECTOR] = fsinfo
        backup_fsi = self.abs_lba(BACKUP_BOOT_SECTOR + 1)
        self.image[backup_fsi * SECTOR : (backup_fsi + 1) * SECTOR] = fsinfo
        if self.gpt:
            mbr = bytearray(SECTOR)
            entry = 446
            mbr[entry + 4] = 0xEE
            struct.pack_into("<II", mbr, entry + 8, 1, min(self.total_sectors - 1, 0xFFFFFFFF))
            mbr[510:512] = b"\x55\xAA"
            self.image[0:SECTOR] = mbr
            entries = bytearray(128 * 128)
            first_usable = 34
            last_usable = self.part_start + self.part_sectors - 1
            if self.gpt_windows_layout:
                # A Windows-style layout with no Forgeframe partition: EFI
                # System, Microsoft Reserved, NTFS basic data and Recovery.
                layout = [
                    (GPT_ESP_GUID, 0x50, first_usable, first_usable + 1023, 0, "EFI System"),
                    (GPT_MSR_GUID, 0x52, first_usable + 1024, first_usable + 1039, 0, "Microsoft reserved"),
                    (GPT_BASIC_DATA_GUID, 0x54, first_usable + 1040, last_usable - 1024, 0, "Basic data"),
                    (GPT_RECOVERY_GUID, 0x56, last_usable - 1023, last_usable, 0, "Recovery"),
                ]
                for index, (type_guid, unique, first, last, attrs, entry_name) in enumerate(layout):
                    entries[index * 128 : (index + 1) * 128] = gpt_entry_bytes(
                        type_guid, unique, first, last, attrs, entry_name
                    )
            else:
                entries[0:16] = GPT_BASIC_DATA_GUID if self.gpt_basic_data else GPT_FORGEFRAME_DATA_GUID
                entries[16:32] = bytes(range(0x20, 0x30))
                struct.pack_into("<Q", entries, 32, self.part_start)
                struct.pack_into("<Q", entries, 40, self.part_start + self.part_sectors - 1)
                struct.pack_into("<Q", entries, 48, (1 << 60) if self.gpt_read_only else 0)
                name = "Forgeframe".encode("utf-16-le")
                entries[56 : 56 + len(name)] = name
            entries_crc = zlib.crc32(entries) & 0xFFFFFFFF
            backup_lba = self.total_sectors - 1
            backup_entries_lba = backup_lba - 32
            header = bytearray(SECTOR)
            header[0:8] = b"EFI PART"
            struct.pack_into("<I", header, 8, 0x00010000)
            struct.pack_into("<I", header, 12, 92)
            struct.pack_into("<Q", header, 24, 1)
            struct.pack_into("<Q", header, 32, backup_lba)
            struct.pack_into("<Q", header, 40, 34)
            struct.pack_into("<Q", header, 48, last_usable)
            header[56:72] = b"FFGPTDISK0000001"
            struct.pack_into("<Q", header, 72, 2)
            struct.pack_into("<I", header, 80, 128)
            struct.pack_into("<I", header, 84, 128)
            struct.pack_into("<I", header, 88, entries_crc)
            struct.pack_into("<I", header, 16, zlib.crc32(header[:92]) & 0xFFFFFFFF)
            backup_header = bytearray(header)
            struct.pack_into("<Q", backup_header, 24, backup_lba)
            struct.pack_into("<Q", backup_header, 32, 1)
            struct.pack_into("<Q", backup_header, 72, backup_entries_lba)
            struct.pack_into("<I", backup_header, 16, 0)
            struct.pack_into("<I", backup_header, 16, zlib.crc32(backup_header[:92]) & 0xFFFFFFFF)
            self.image[SECTOR : 2 * SECTOR] = header
            self.image[2 * SECTOR : 34 * SECTOR] = entries
            self.image[backup_entries_lba * SECTOR : (backup_entries_lba + 32) * SECTOR] = entries
            self.image[backup_lba * SECTOR : (backup_lba + 1) * SECTOR] = backup_header
        elif self.mbr:
            mbr = bytearray(SECTOR)
            entry = 446
            mbr[entry + 0] = 0x80
            mbr[entry + 1 : entry + 4] = bytes([0x00, 0x02, 0x00])
            mbr[entry + 4] = self.part_type
            mbr[entry + 5 : entry + 8] = bytes([0xFE, 0xFF, 0xFF])
            struct.pack_into("<II", mbr, entry + 8, MBR_START, self.part_sectors)
            mbr[510:512] = b"\x55\xAA"
            self.image[0:SECTOR] = mbr
        self.free_count = free_count
        self.fsinfo_free = free_count

    def sparse_sectors(self) -> dict[int, bytes]:
        sectors: dict[int, bytes] = {}
        for lba in range(0, self.total_sectors):
            data = bytes(self.image[lba * SECTOR : (lba + 1) * SECTOR])
            if any(data):
                sectors[lba] = data
        return sectors


def build_tree(builder: FatBuilder, files: list[tuple[str, bytes]], directories: list[str]) -> dict[str, int]:
    # Build directory tree dictionaries.
    tree: dict[str, dict] = {"": {"entries": [], "children": {}}}
    for directory in directories:
        parts = directory.split("/")
        node = tree[""]
        path = ""
        for part in parts:
            path = part if not path else f"{path}/{part}"
            if path not in tree:
                tree[path] = {"entries": [], "children": {}}
                node["children"][part] = tree[path]
            node = tree[path]
    children_paths: set[str] = set()
    for path in tree:
        if path:
            children_paths.add(path)
    # Allocate directory clusters top-down first. Root always gets cluster 2.
    dir_cluster: dict[str, int] = {}

    def slots_for_dir(path: str) -> list[tuple[str, int, bytes]]:
        # Returns (name, attr, payload) in directory order.
        entries: list[tuple[str, int, bytes]] = []
        if path == "":
            entries.append(("FORGEFRAME", 0x08, b""))  # volume label, short only
        else:
            entries.append((".", 0x10, b""))
            entries.append(("..", 0x10, b""))
        used_shorts: set[bytes] = set()
        if path:
            prefix = path + "/"
            candidates = [p for p in tree if p.startswith(prefix) and "/" not in p[len(prefix):]]
        else:
            candidates = [p for p in tree if p and "/" not in p]
        for child_path in sorted(candidates):
            short11 = make_short_entries(child_path.split("/")[-1], used_shorts)
            entries.append((child_path.split("/")[-1], 0x10, short11))
        for file_path, _ in files:
            parent = file_path.rsplit("/", 1)[0] if "/" in file_path else ""
            if parent == path:
                name = file_path.split("/")[-1]
                short11 = make_short_entries(name, used_shorts)
                entries.append((name, 0x20, short11))
        return entries

    # Pre-compute short names and entry slot counts for allocation.
    dir_slots: dict[str, list[tuple[str, int, bytes]]] = {}
    for path in [""] + sorted(p for p in tree if p):
        dir_slots[path] = slots_for_dir(path)
    # Allocate root cluster first (must be cluster 2), then subdirectories.
    root_slots = dir_slots[""]
    root_bytes = 0
    for name, attr, payload in root_slots:
        if attr == 0x08:
            root_bytes += 32
        else:
            root_bytes += (len(lfn_entries(name, payload)) + 1) * 32
    root_clusters = max(1, (root_bytes + SPC * SECTOR - 1) // (SPC * SECTOR))
    first = builder.alloc_chain(root_clusters)
    assert first == ROOT_CLUSTER
    dir_cluster[""] = first

    # Allocate subdirectory chains (number of clusters based on slot bytes).
    for path in sorted(p for p in tree if p):
        slots = dir_slots[path]
        total = 0
        for name, attr, payload in slots:
            if name in (".", ".."):
                total += 32
            else:
                total += (len(lfn_entries(name, payload)) + 1) * 32
        count = max(1, (total + SPC * SECTOR - 1) // (SPC * SECTOR))
        dir_cluster[path] = builder.alloc_chain(count)

    # Allocate file data clusters and record first clusters.
    file_info: dict[str, tuple[int, int]] = {}
    for file_path, data in files:
        if data:
            count = (len(data) + SPC * SECTOR - 1) // (SPC * SECTOR)
            first_cluster = builder.alloc_chain(count)
            cluster = first_cluster
            offset = 0
            for index in range(count):
                chunk = data[offset : offset + SPC * SECTOR]
                builder.write_cluster(cluster, chunk)
                offset += SPC * SECTOR
                if index + 1 < count:
                    cluster = builder.fat[cluster]
        else:
            first_cluster = 0
        file_info[file_path] = (first_cluster, len(data))

    # Serialize each directory now that child/file clusters are known.
    def serialize_dir(path: str, first_cluster: int) -> None:
        raw = bytearray()
        for name, attr, payload in dir_slots[path]:
            if attr == 0x08:
                short11 = b"FORGEFRAME "[:11]
                raw += short_entry(short11, attr, 0, 0)
            elif name == ".":
                raw += short_entry(b".          ", 0x10, first_cluster, 0)
            elif name == "..":
                parent = path.rsplit("/", 1)[0] if "/" in path else ""
                parent_cluster = dir_cluster[parent] if parent else 0
                raw += short_entry(b"..         ", 0x10, parent_cluster, 0)
            elif name in tree[path]["children"]:
                child_path = f"{path}/{name}" if path else name
                raw += b"".join(full_entries(name, payload, 0x10, dir_cluster[child_path], 0))
            else:
                file_path = f"{path}/{name}" if path else name
                first_cl, size = file_info[file_path]
                raw += b"".join(full_entries(name, payload, 0x20, first_cl, size))
        count = 0
        cluster = first_cluster
        while True:
            count += 1
            nxt = builder.fat[cluster]
            if nxt >= 0x0FFFFFF8:
                break
            cluster = nxt
        offset = 0
        cluster = first_cluster
        for _ in range(count):
            chunk = bytes(raw[offset : offset + SPC * SECTOR])
            builder.write_cluster(cluster, chunk)
            offset += SPC * SECTOR
            if offset < len(raw):
                cluster = builder.fat[cluster]

    serialize_dir("", dir_cluster[""])
    for path in sorted(p for p in tree if p):
        serialize_dir(path, dir_cluster[path])

    result = dict(dir_cluster)
    for file_path, (first_cluster, size) in file_info.items():
        if first_cluster:
            result["file:" + file_path] = first_cluster
    return result


def collect_add_dir(root_dir: str) -> tuple[list[tuple[str, bytes]], list[str]]:
    """Walk an extra staging directory into FAT-root-relative files and dirs."""
    extra_files: list[tuple[str, bytes]] = []
    extra_dirs: list[str] = []
    seen_dirs: set[str] = set()
    if not os.path.isdir(root_dir):
        raise ValueError(f"--add-dir is not a directory: {root_dir}")
    for current, subdirs, names in os.walk(root_dir):
        subdirs.sort()
        names.sort()
        rel_dir = os.path.relpath(current, root_dir).replace("\\", "/")
        if rel_dir != ".":
            parts = rel_dir.split("/")
            for part in parts:
                validate_long_name(part)
            for index in range(1, len(parts) + 1):
                directory = "/".join(parts[:index])
                if directory not in seen_dirs:
                    seen_dirs.add(directory)
                    extra_dirs.append(directory)
        for name in names:
            validate_long_name(name)
            rel_file = name if rel_dir == "." else f"{rel_dir}/{name}"
            with open(os.path.join(current, name), "rb") as handle:
                extra_files.append((rel_file, handle.read()))
    extra_dirs.sort()
    return extra_files, extra_dirs


def build_image(
    args_mbr: bool,
    *,
    dirty: bool = False,
    with_known: bool = True,
    with_filler: bool = True,
    extra_files: list[tuple[str, bytes]] | None = None,
    extra_dirs: list[str] | None = None,
    fallback_fixtures: bool = True,
    fill_reserve: int = 0,
    gpt: bool = False,
    gpt_read_only: bool = False,
    gpt_basic_data: bool = False,
    gpt_windows_layout: bool = False,
) -> tuple[FatBuilder, dict[str, int], list[tuple[str, bytes]]]:
    builder = FatBuilder(
        TOTAL_SECTORS,
        mbr=args_mbr,
        dirty=dirty,
        gpt=gpt,
        gpt_read_only=gpt_read_only,
        gpt_basic_data=gpt_basic_data,
        gpt_windows_layout=gpt_windows_layout,
    )
    files: list[tuple[str, bytes]] = []
    directories: list[str] = []
    if with_known:
        files = known_files()
        directories = list(DIRECTORIES)
        if extra_files:
            known_names = {name for name, _ in files}
            for name, data in extra_files:
                if name in known_names:
                    raise ValueError(f"extra file collides with known file: {name!r}")
                known_names.add(name)
                files.append((name, data))
        if extra_dirs:
            for directory in extra_dirs:
                if directory not in directories:
                    directories.append(directory)
    elif extra_files or not fallback_fixtures:
        files = list(extra_files or [])
        directories = list(extra_dirs or [])
    else:
        files = [
            ("hello.txt", b"Fixture hello\n"),
            ("Long Base File.txt", b"Fixture long name\n" * 4),
            ("Release Space.bin", b"R" * 4096),
            ("sub/Inner.txt", b"Inner fixture\n"),
        ]
        directories = ["sub"]
    if fill_reserve > 0:
        if any(name == "filler/big.bin" for name, _ in files):
            raise ValueError("extra file collides with the fill-reserve filler: 'filler/big.bin'")
        directories = list(directories)
        if "filler" not in directories:
            directories.append("filler")
        probe = FatBuilder(
            TOTAL_SECTORS,
            mbr=args_mbr,
            dirty=dirty,
            gpt=gpt,
            gpt_read_only=gpt_read_only,
            gpt_basic_data=gpt_basic_data,
        )
        build_tree(probe, files + [("filler/big.bin", b"")], directories)
        used = probe.next_cluster - 2
        free_now = probe.cluster_count - used
        filler_clusters = free_now - fill_reserve
        if filler_clusters <= 0:
            raise RuntimeError(f"--fill-reserve {fill_reserve} leaves no room for the filler file")
        filler_size = filler_clusters * SPC * SECTOR
        pattern = bytes(((index * 13 + 7) & 0xFF) for index in range(SECTOR))
        filler_files = files + [("filler/big.bin", pattern * (filler_size // SECTOR))]
        builder = FatBuilder(
            TOTAL_SECTORS,
            mbr=args_mbr,
            dirty=dirty,
            gpt=gpt,
            gpt_read_only=gpt_read_only,
            gpt_basic_data=gpt_basic_data,
            gpt_windows_layout=gpt_windows_layout,
        )
        info = build_tree(builder, filler_files, directories)
        builder.finalize_layout()
        return builder, info, filler_files
    info = build_tree(builder, files, directories)
    if with_known and with_filler:
        used = builder.next_cluster - 2
        free_now = builder.cluster_count - used
        filler_clusters = free_now - FREE_RESERVE_CLUSTERS
        if filler_clusters <= 0:
            raise RuntimeError("not enough free space for filler/reserve")
        filler_size = filler_clusters * SPC * SECTOR
        pattern = bytes(((index * 13 + 7) & 0xFF) for index in range(SECTOR))
        block = pattern * (1024 * 1024 // SECTOR)
        # Allocate filler clusters and write data into the image directly later.
        filler_first = builder.alloc_chain(filler_clusters)
        # Write filler bytes into a temporary placeholder; finalize_layout keeps
        # existing image data, so write file data straight into the image now.
        for index in range(filler_clusters):
            cluster = filler_first + index
            logical = builder.data_start_rel + (cluster - 2) * SPC
            start = builder.abs_lba(logical) * SECTOR
            builder.image[start : start + SECTOR] = pattern
        # Rebuild the whole volume cleanly including filler.
        builder2, info2, _ = build_image_with_filler(
            args_mbr,
            dirty,
            files,
            directories,
            filler_size,
            pattern,
            gpt,
            gpt_read_only,
            gpt_basic_data,
            gpt_windows_layout,
        )
        return builder2, info2, files
    builder.finalize_layout()
    if with_known:
        # Add filler as an entry by rebuilding with its known size/clusters.
        pass
    return builder, info, files


def build_image_with_filler(
    mbr: bool,
    dirty: bool,
    files: list[tuple[str, bytes]],
    directories: list[str],
    filler_size: int,
    pattern: bytes,
    gpt: bool = False,
    gpt_read_only: bool = False,
    gpt_basic_data: bool = False,
    gpt_windows_layout: bool = False,
) -> tuple[FatBuilder, dict[str, int], list[tuple[str, bytes]]]:
    # Build known tree first without filler data, then allocate filler entry
    # explicitly by injecting a zero-length file entry and assigning its first
    # cluster right after tree allocation. To keep the code simple and exact,
    # build the tree with a placeholder file whose data list is supplied as the
    # filler pattern repeated to filler_size.
    filler_data = pattern * (filler_size // SECTOR)
    assert len(filler_data) == filler_size
    all_files = files + [("filler.bin", filler_data)]
    builder = FatBuilder(
        TOTAL_SECTORS,
        mbr=mbr,
        dirty=dirty,
        gpt=gpt,
        gpt_read_only=gpt_read_only,
        gpt_basic_data=gpt_basic_data,
        gpt_windows_layout=gpt_windows_layout,
    )
    info = build_tree(builder, all_files, directories)
    builder.finalize_layout()
    return builder, info, files


def write_manifest(path: str, files: list[tuple[str, bytes]], builder: FatBuilder) -> None:
    lines = [
        "# Forgeframe M3D FAT32 manifest",
        "timestamp 1980-01-01 00:00:00",
        f"free-clusters {builder.free_count}",
        f"reserve-clusters {FREE_RESERVE_CLUSTERS}",
    ]
    for name, data in files:
        lines.append(f"file\t{name}\t{len(data)}\t{fnv1a64(data):016x}")
    lines.append("filler\tfiller.bin")
    lines.append("release\tRelease Space.bin")
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(lines) + "\n")


def write_bad_pack(pack_path: str, manifest_path: str) -> None:
    # Lightweight valid sparse base with no filler.
    base_builder, base_info, _ = build_image(True, dirty=False, with_known=False, with_filler=False)
    base_builder.finalize_layout()
    base_sectors = base_builder.sparse_sectors()
    base_layout = {
        "part_start": base_builder.part_start,
        "reserved": base_builder.reserved,
        "fat_size": base_builder.fat_size,
        "cluster_count": base_builder.cluster_count,
        "fsinfo_lba": base_builder.abs_lba(FSINFO_SECTOR),
        "boot_lba": base_builder.abs_lba(0),
        "mbr_lba": 0,
        "hello_cluster": base_info["file:hello.txt"],
        "long_cluster": base_info["file:Long Base File.txt"],
        "release_cluster": base_info["file:Release Space.bin"],
        "sub_cluster": base_info["sub"],
        "inner_cluster": base_info["file:sub/Inner.txt"],
    }
    # Locate the root short entries for hello and the long file.
    root_cluster = base_builder.root_cluster if hasattr(base_builder, "root_cluster") else ROOT_CLUSTER
    data_start_rel = base_builder.data_start_rel

    def base_dir_lba(cluster: int) -> int:
        return base_builder.abs_lba(data_start_rel + (cluster - 2) * SPC)

    def get_sector(sectors: dict[int, bytes], lba: int) -> bytearray:
        return bytearray(sectors.get(lba, b"\x00" * SECTOR))

    def put_sector(sectors: dict[int, bytes], lba: int, data: bytes | bytearray) -> None:
        raw = bytes(data)
        if len(raw) != SECTOR:
            raise ValueError("sector length")
        if any(raw):
            sectors[lba] = raw
        else:
            sectors.pop(lba, None)

    def set_fat(sectors: dict[int, bytes], cluster: int, value: int, copies: tuple[int, ...] = (0, 1)) -> None:
        for copy in copies:
            lba, offset = base_builder.fat_lba(copy, cluster)
            sec = get_sector(sectors, lba)
            struct.pack_into("<I", sec, offset, value & 0xFFFFFFFF)
            put_sector(sectors, lba, sec)

    def find_root_slot(sectors: dict[int, bytes], short_prefix: bytes) -> tuple[int, int]:
        # Walk root chain, find short name starting with short_prefix.
        cluster = ROOT_CLUSTER
        fat_lba1 = base_builder.abs_lba(base_builder.reserved)
        for _ in range(16):
            lba = base_dir_lba(cluster)
            for slot in range(SECTOR // 32):
                sec = get_sector(sectors, lba)
                raw = sec[slot * 32 : slot * 32 + 32]
                if raw[0] == 0:
                    break
                if raw[0] != 0xE5 and raw[11] != 0x0F and raw[0:len(short_prefix)] == short_prefix:
                    return lba, slot * 32
            fat_sec = get_sector(sectors, fat_lba1 + (cluster * 4) // SECTOR)
            nxt = struct.unpack_from("<I", fat_sec, (cluster * 4) % SECTOR)[0] & 0x0FFFFFFF
            if nxt >= 0x0FFFFFF8:
                break
            cluster = nxt
        raise RuntimeError(f"root short entry not found: {short_prefix!r}")

    def lfn_entry_lba(sectors: dict[int, bytes], short_lba: int, short_offset: int) -> int:
        return short_lba  # all root entries happen to fit one sector in fixture base

    def clone() -> dict[int, bytes]:
        return dict(base_sectors)

    fixtures: list[tuple[str, str, dict[int, bytes], int]] = []

    def add(name: str, expected: str, sectors: dict[int, bytes], sector_count: int = TOTAL_SECTORS) -> None:
        fixtures.append((name, expected, sectors, sector_count))

    # 1. bad boot signature
    s = clone()
    sec = get_sector(s, base_layout["boot_lba"])
    sec[510] = 0
    put_sector(s, base_layout["boot_lba"], sec)
    add("bad-boot-signature", "bad-boot-signature", s)

    def mutate_bpb(name: str, expected: str, offset: int, fmt: str, value: int, boot_lba: int | None = None) -> None:
        secs = clone()
        lba = base_layout["boot_lba"] if boot_lba is None else boot_lba
        sec = get_sector(secs, lba)
        struct.pack_into(fmt, sec, offset, value)
        put_sector(secs, lba, sec)
        add(name, expected, secs)

    mutate_bpb("bad-bpb-sector-size", "unsupported-sector-size", 11, "<H", 1024)
    mutate_bpb("bad-bpb-sectors-per-cluster", "bad-sectors-per-cluster", 13, "<B", 3)
    mutate_bpb("bad-bpb-reserved-zero", "bad-reserved-sectors", 14, "<H", 0)
    mutate_bpb("bad-bpb-num-fats", "bad-num-fats", 16, "<B", 1)
    mutate_bpb("bad-bpb-root-entries", "bad-root-entries", 17, "<H", 512)
    mutate_bpb("bad-bpb-total16", "bad-total16", 19, "<H", 1)
    mutate_bpb("bad-bpb-fat16-size", "bad-fat16-size", 22, "<H", 1)
    mutate_bpb("bad-bpb-fat32-size-zero", "bad-fat-size", 36, "<I", 0)
    mutate_bpb("bad-bpb-fs-version", "bad-fs-version", 42, "<H", 1)
    mutate_bpb("bad-bpb-fsinfo-sector", "bad-fsinfo-sector", 48, "<H", 0)
    mutate_bpb("bad-bpb-root-cluster", "bad-root-cluster", 44, "<I", 1)
    mutate_bpb("bad-bpb-total-exceeds-disk", "total-exceeds-disk", 32, "<I", base_builder.part_sectors + 10)
    mutate_bpb("bad-bpb-ext-flags-mirroring", "unsupported-mirroring-disabled", 40, "<H", 0x80)

    # Too few clusters: total sectors yields cluster count well below 65525.
    secs = clone()
    sec = get_sector(secs, base_layout["boot_lba"])
    struct.pack_into("<I", sec, 32, 40000)
    put_sector(secs, base_layout["boot_lba"], sec)
    add("too-few-clusters", "not-fat32-clusters", secs)

    # Bad FSInfo signature.
    secs = clone()
    sec = get_sector(secs, base_layout["fsinfo_lba"])
    struct.pack_into("<I", sec, 484, 0x12345678)
    put_sector(secs, base_layout["fsinfo_lba"], sec)
    add("bad-fsinfo-signature", "bad-fsinfo-signature", secs)

    # FSInfo lies: valid signature, impossible hints; must mount and ignore hints.
    secs = clone()
    sec = get_sector(secs, base_layout["fsinfo_lba"])
    struct.pack_into("<I", sec, 488, 0)
    struct.pack_into("<I", sec, 492, 0xFFFFFFFE)
    put_sector(secs, base_layout["fsinfo_lba"], sec)
    add("fsinfo-lies", "ok", secs)

    # LFN checksum mismatch on the long base file's first LFN entry.
    secs = clone()
    lba, off = find_root_slot(secs, b"LONGBA~1")
    # find the LFN entry immediately before the short entry
    lfn_off = off - 32
    sec = get_sector(secs, lba)
    if sec[lfn_off + 11] != 0x0F:
        # scan backwards for last LFN
        cursor = off - 32
        while cursor >= 0 and sec[cursor + 11] == 0x0F:
            lfn_off = cursor
            cursor -= 32
    sec[lfn_off + 13] ^= 0x5A
    put_sector(secs, lba, sec)
    add("bad-lfn-checksum", "bad-lfn-checksum", secs)

    # LFN bad order byte.
    secs = clone()
    lba, off = find_root_slot(secs, b"LONGBA~1")
    sec = get_sector(secs, lba)
    cursor = off - 32
    while cursor >= 0 and sec[cursor + 11] == 0x0F:
        lfn_off = cursor
        cursor -= 32
    sec[lfn_off] = 0x80 | (sec[lfn_off] & 0x3F)
    put_sector(secs, lba, sec)
    add("bad-lfn-order", "bad-lfn-entry", secs)

    # Chain loop (hello single cluster points to itself).
    secs = clone()
    set_fat(secs, base_layout["hello_cluster"], base_layout["hello_cluster"])
    add("chain-loop", "cluster-loop", secs)

    # Chain out of range.
    secs = clone()
    set_fat(secs, base_layout["hello_cluster"], base_layout["cluster_count"] + 10)
    add("chain-out-of-range", "cluster-out-of-range", secs)

    # Chain ends in a free cluster.
    secs = clone()
    set_fat(secs, base_layout["hello_cluster"], 0)
    add("chain-to-free", "chain-not-allocated", secs)

    # Cross-linked chains: point the long file's directory entry at hello's cluster.
    secs = clone()
    lba, off = find_root_slot(secs, b"LONGBA~1")
    sec = get_sector(secs, lba)
    struct.pack_into("<H", sec, off + 26, base_layout["hello_cluster"] & 0xFFFF)
    put_sector(secs, lba, sec)
    add("cross-linked", "cross-linked-clusters", secs)

    # Directory entry cluster outside the valid data range (reserved cluster 1).
    # The 64 MiB volume has more clusters than a 16-bit field can express, so a
    # low-word value alone cannot exceed max_cluster without a nonzero high word
    # (which is covered by its own fixture). Cluster 1 is below the first valid
    # data cluster 2 and must be refused the same way.
    secs = clone()
    lba, off = find_root_slot(secs, b"HELLO   ")
    sec = get_sector(secs, lba)
    struct.pack_into("<H", sec, off + 26, 1)
    put_sector(secs, lba, sec)
    add("dirent-cluster-out-of-range", "dirent-cluster-out-of-range", secs)

    # Zero cluster with non-zero size.
    secs = clone()
    lba, off = find_root_slot(secs, b"HELLO   ")
    sec = get_sector(secs, lba)
    struct.pack_into("<H", sec, off + 26, 0)
    put_sector(secs, lba, sec)
    add("dirent-zero-cluster-nonzero-size", "file-zero-cluster-nonzero-size", secs)

    # High cluster word puts the first cluster above the volume's max cluster.
    # FAT32 combines DIR_FstClusHI (offset 20) and DIR_FstClusLO (offset 26).
    secs = clone()
    lba, off = find_root_slot(secs, b"HELLO   ")
    sec = get_sector(secs, lba)
    struct.pack_into("<H", sec, off + 20, 0x0FFF)
    put_sector(secs, lba, sec)
    add("dirent-high-cluster-out-of-range", "dirent-cluster-out-of-range", secs)

    # Subdirectory chain loop.
    secs = clone()
    set_fat(secs, base_layout["sub_cluster"], base_layout["sub_cluster"])
    add("directory-loop", "cluster-loop", secs)

    # dotdot entry points at reserved cluster 1, outside the valid data range.
    secs = clone()
    sub_lba = base_dir_lba(base_layout["sub_cluster"])
    sec = get_sector(secs, sub_lba)
    # slot 1 is ".."
    struct.pack_into("<H", sec, 32 + 26, 1)
    put_sector(secs, sub_lba, sec)
    add("dotdot-cluster-out-of-range", "dirent-cluster-out-of-range", secs)

    # GPT protective partition on LBA 0 plus GPT signature at LBA 1.
    secs = clone()
    mbr = get_sector(secs, 0)
    mbr[446 + 4] = 0xEE
    put_sector(secs, 0, mbr)
    gpt = bytearray(SECTOR)
    gpt[0:8] = b"EFI PART"
    put_sector(secs, 1, gpt)
    add("gpt-disk", "bad-gpt-revision", secs)

    # MBR with an unsupported partition type.
    secs = clone()
    mbr = get_sector(secs, 0)
    mbr[446 + 4] = 0x07
    put_sector(secs, 0, mbr)
    add("mbr-bad-type", "unsupported-partition-type", secs)

    # MBR with two partitions.
    secs = clone()
    mbr = get_sector(secs, 0)
    mbr[446 + 16 + 4] = 0x0C
    struct.pack_into("<II", mbr, 446 + 16 + 8, 5000, 1000)
    put_sector(secs, 0, mbr)
    add("mbr-multiple-partitions", "mbr-multiple-partitions", secs)

    # Positive control: MBR partition type 0x0B.
    secs = clone()
    mbr = get_sector(secs, 0)
    mbr[446 + 4] = 0x0B
    put_sector(secs, 0, mbr)
    add("valid-mbr-type-0b", "ok", secs)

    # Positive control: whole-disk (superfloppy) FAT32 without an MBR.
    sf_builder, _, _ = build_image(False, dirty=False, with_known=False, with_filler=False)
    sf_builder.finalize_layout()
    sf_sectors = sf_builder.sparse_sectors()
    add("valid-whole-disk", "ok", sf_sectors)

    # Dirty clean bit fixture would mount read-only, but write tests use a real
    # QEMU boot. Include a valid dirty fixture expected to mount as read-only.
    dirty_builder, _, _ = build_image(True, dirty=True, with_known=False, with_filler=False)
    dirty_builder.finalize_layout()
    add("valid-dirty-volume", "ok", dirty_builder.sparse_sectors())

    # Pack writer.
    pack = bytearray()
    pack += b"FATBAD1\0"
    pack += struct.pack("<I", len(fixtures))
    manifest_lines = []
    for name, expected, sectors, sector_count in fixtures:
        name_b = name.encode("ascii")
        expected_b = expected.encode("ascii")
        pack += struct.pack("<BBQ", len(name_b), len(expected_b), sector_count)
        pack += name_b + expected_b
        records = sorted((lba, data) for lba, data in sectors.items() if 0 <= lba < sector_count)
        pack += struct.pack("<I", len(records))
        for lba, data in records:
            if len(data) != SECTOR:
                raise ValueError("bad sparse sector length")
            pack += struct.pack("<Q", lba) + data
        manifest_lines.append(f"{name} {expected}")
    os.makedirs(os.path.dirname(os.path.abspath(pack_path)), exist_ok=True)
    with open(pack_path, "wb") as handle:
        handle.write(pack)
    with open(manifest_path, "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(manifest_lines) + "\n")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out", help="write a fresh 64 MiB FAT32 image here")
    parser.add_argument("--whole-disk", action="store_true", help="make --out a whole-disk FAT32 volume with no MBR")
    parser.add_argument(
        "--gpt",
        action="store_true",
        help="make --out a GPT disk with one Forgeframe-type FAT32 partition",
    )
    parser.add_argument(
        "--gpt-read-only",
        action="store_true",
        help="with --gpt, set the partition read-only attribute (bit 60)",
    )
    parser.add_argument(
        "--gpt-basic-data",
        action="store_true",
        help="with --gpt, use the Microsoft basic-data type GUID instead of the Forgeframe type GUID",
    )
    parser.add_argument(
        "--gpt-windows-layout",
        action="store_true",
        help="with --gpt, write a Windows-style layout (ESP, MSR, NTFS basic data, recovery) with no Forgeframe partition",
    )
    parser.add_argument("--dirty", action="store_true", help="leave the FAT clean-shutdown bit clear")
    parser.add_argument(
        "--timestamp-now",
        action="store_true",
        help="stamp every entry with the build wall clock instead of 1980-01-01",
    )
    parser.add_argument(
        "--minimal",
        action="store_true",
        help="omit the built-in and filler files; with --add-dir the image holds only that content",
    )
    parser.add_argument("--manifest", help="write the known-file manifest here")
    parser.add_argument(
        "--add-dir",
        action="append",
        default=[],
        help="merge extra files/directories from this host directory into the image",
    )
    parser.add_argument(
        "--fill-reserve",
        type=int,
        default=0,
        metavar="CLUSTERS",
        help="with --minimal, add filler/big.bin leaving this many free clusters",
    )
    parser.add_argument("--bad-pack", help="write the sparse malformed-fixture pack here")
    parser.add_argument("--bad-manifest", help="write the bad-fixture manifest here")
    args = parser.parse_args()
    if args.timestamp_now:
        set_build_timestamp()

    if not args.out and not args.bad_pack:
        parser.error("nothing to do: give --out and/or --bad-pack")

    if args.fill_reserve:
        if not args.minimal:
            parser.error("--fill-reserve requires --minimal")
        if args.fill_reserve < 1:
            parser.error("--fill-reserve must be at least 1")
    if args.gpt_read_only and not args.gpt:
        parser.error("--gpt-read-only requires --gpt")
    if args.gpt_basic_data and not args.gpt:
        parser.error("--gpt-basic-data requires --gpt")
    if args.gpt_windows_layout and not args.gpt:
        parser.error("--gpt-windows-layout requires --gpt")
    if args.gpt_windows_layout and (args.gpt_basic_data or args.gpt_read_only):
        parser.error("--gpt-windows-layout cannot be combined with --gpt-basic-data or --gpt-read-only")
    if args.gpt and args.whole_disk:
        parser.error("--gpt cannot be combined with --whole-disk")

    if args.out:
        extra_files: list[tuple[str, bytes]] = []
        extra_dirs: list[str] = []
        for add_dir in args.add_dir:
            try:
                files_from_dir, dirs_from_dir = collect_add_dir(add_dir)
            except (OSError, ValueError) as error:
                parser.error(str(error))
            extra_files.extend(files_from_dir)
            for directory in dirs_from_dir:
                if directory not in extra_dirs:
                    extra_dirs.append(directory)
        builder, _info, files = build_image(
            not args.whole_disk,
            dirty=args.dirty,
            with_known=not args.minimal,
            with_filler=not args.minimal,
            fallback_fixtures=not args.minimal,
            extra_files=extra_files or None,
            extra_dirs=extra_dirs or None,
            fill_reserve=args.fill_reserve if args.minimal else 0,
            gpt=args.gpt,
            gpt_read_only=args.gpt_read_only,
            gpt_basic_data=args.gpt_basic_data,
            gpt_windows_layout=args.gpt_windows_layout,
        )
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "wb") as handle:
            handle.write(builder.image)
        if args.manifest:
            write_manifest(args.manifest, files, builder)
        print(
            f"wrote {args.out} bytes={len(builder.image)} whole-disk={args.whole_disk} "
            f"gpt={args.gpt} gpt-read-only={args.gpt_read_only} gpt-basic-data={args.gpt_basic_data} "
            f"gpt-windows-layout={args.gpt_windows_layout} "
            f"clusters={builder.cluster_count} free-clusters={builder.free_count} "
            f"dirty={args.dirty} timestamp={TIMESTAMP_TEXT}"
        )
    if args.bad_pack:
        if not args.bad_manifest:
            parser.error("--bad-pack needs --bad-manifest")
        write_bad_pack(args.bad_pack, args.bad_manifest)
        with open(args.bad_manifest, "r", encoding="utf-8") as handle:
            count = sum(1 for line in handle if line.strip())
        print(f"wrote {args.bad_pack} fixtures={count}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
