#!/usr/bin/env python3
"""Independent host-side FAT32 checker for Forgeframe M3D.

Parses an MBR/superfloppy FAT32 image with no dependency on the kernel code.
It validates the BPB, FSInfo signatures, both FAT copies, every reachable
cluster chain, directory entry bounds, LFN checksums, cross-links and lost
clusters, and records every file/directory with its content SHA-256 and fixed
timestamp. Exit status 0 only when no structural issue is found.

Optional `--json PATH` writes a machine-readable report with the full listing.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import struct
import sys

SECTOR = 512
FAT_EOC_MIN = 0x0FFFFFF8
FAT_BAD = 0x0FFFFFF7
CLEAN_MASK = 0x08000000
FIXED_DATE = 0x0021
FIXED_TIME = 0x0000


def read_u16(buf: bytes, off: int) -> int:
    return struct.unpack_from("<H", buf, off)[0]


def read_u32(buf: bytes, off: int) -> int:
    return struct.unpack_from("<I", buf, off)[0]


def lfn_checksum(short11: bytes) -> int:
    total = 0
    for byte in short11:
        total = (((total & 1) << 7) + (total >> 1) + byte) & 0xFF
    return total


class CheckFailure(Exception):
    pass


class FatChecker:
    def __init__(self, path: str, allow_dirty: bool = False):
        self.path = path
        self.allow_dirty = allow_dirty
        self.issues: list[str] = []
        self.entries: list[dict] = []
        self.file_handles = open(path, "rb")
        self.image_size = os.path.getsize(path)
        self.mbr = False
        self.part_type = None
        self.part_lba = 0
        self.part_sectors = 0

    def close(self) -> None:
        self.file_handles.close()

    def issue(self, message: str) -> None:
        self.issues.append(message)

    def pread(self, offset: int, length: int) -> bytes:
        if offset < 0 or length < 0 or offset + length > self.image_size:
            raise CheckFailure(f"read outside image: off={offset} len={length} size={self.image_size}")
        self.file_handles.seek(offset)
        data = self.file_handles.read(length)
        if len(data) != length:
            raise CheckFailure("short read")
        return data

    def parse(self) -> None:
        sector0 = self.pread(0, SECTOR)
        if len(sector0) != SECTOR or sector0[510:512] != b"\x55\xAA":
            raise CheckFailure("bad LBA 0 boot/MBR signature")
        # Check GPT first.
        if any(sector0[446 + i * 16 + 4] == 0xEE for i in range(4)):
            raise CheckFailure("GPT protective partition is unsupported")
        gpt_sector = self.pread(SECTOR, SECTOR) if self.image_size >= 2 * SECTOR else b""
        if gpt_sector[:8] == b"EFI PART":
            raise CheckFailure("GPT signature is unsupported")
        partitions = []
        for i in range(4):
            entry = sector0[446 + i * 16 : 446 + (i + 1) * 16]
            ptype = entry[4]
            lba = read_u32(entry, 8)
            count = read_u32(entry, 12)
            if ptype != 0 or lba != 0 or count != 0:
                partitions.append((ptype, lba, count))
        if partitions:
            if len(partitions) != 1:
                raise CheckFailure("expected one MBR partition")
            ptype, lba, count = partitions[0]
            if ptype not in (0x0B, 0x0C):
                raise CheckFailure(f"unsupported MBR partition type 0x{ptype:02x}")
            if lba < 1 or count == 0 or (lba + count) * SECTOR > self.image_size:
                raise CheckFailure("MBR partition range outside image")
            self.mbr = True
            self.part_type = ptype
            self.part_lba = lba
            self.part_sectors = count
        else:
            self.part_lba = 0
            self.part_sectors = self.image_size // SECTOR

        self.boot_offset = self.part_lba * SECTOR
        self.boot = self.pread(self.boot_offset, SECTOR)
        if self.boot[510:512] != b"\x55\xAA":
            raise CheckFailure("bad FAT boot signature")
        self.bytes_per_sector = read_u16(self.boot, 11)
        if self.bytes_per_sector != 512:
            raise CheckFailure("unsupported bytes per sector")
        self.spc = self.boot[13]
        if self.spc == 0 or (self.spc & (self.spc - 1)) != 0:
            raise CheckFailure("bad sectors per cluster")
        self.reserved = read_u16(self.boot, 14)
        self.num_fats = self.boot[16]
        self.root_entries = read_u16(self.boot, 17)
        self.total16 = read_u16(self.boot, 19)
        self.media = self.boot[21]
        self.fat16 = read_u16(self.boot, 22)
        self.total32 = read_u32(self.boot, 32)
        self.fat_size = read_u32(self.boot, 36)
        self.ext_flags = read_u16(self.boot, 40)
        self.fs_version = read_u16(self.boot, 42)
        self.root_cluster = read_u32(self.boot, 44)
        self.fsinfo_sector = read_u16(self.boot, 48)
        if self.reserved == 0 or self.num_fats != 2 or self.root_entries != 0 or self.total16 != 0:
            raise CheckFailure("bad FAT32 BPB fields")
        if self.fat16 != 0 or self.fat_size == 0 or self.ext_flags != 0 or self.fs_version != 0:
            raise CheckFailure("bad FAT32 extended BPB fields")
        if self.fsinfo_sector == 0 or self.fsinfo_sector >= self.reserved:
            raise CheckFailure("bad FSInfo sector number")
        if self.total32 == 0 or self.total32 > self.part_sectors:
            raise CheckFailure("bad total sector count")
        self.total_sectors = self.total32
        fat_start_rel = self.reserved
        self.fat_start = self.part_lba + fat_start_rel
        self.data_start = self.part_lba + self.reserved + self.num_fats * self.fat_size
        data_sectors = self.total_sectors - self.reserved - self.num_fats * self.fat_size
        if data_sectors <= 0:
            raise CheckFailure("no data sectors")
        self.cluster_count = data_sectors // self.spc
        if self.cluster_count < 65525:
            raise CheckFailure(f"cluster count {self.cluster_count} is below FAT32 minimum 65525")
        needed = ((self.cluster_count + 2) * 4 + SECTOR - 1) // SECTOR
        if self.fat_size < needed:
            raise CheckFailure("FAT too small for cluster count")
        if not (2 <= self.root_cluster <= self.cluster_count + 1):
            raise CheckFailure("root cluster out of range")
        self.cluster_bytes = self.spc * self.bytes_per_sector

        fsinfo = self.pread((self.part_lba + self.fsinfo_sector) * SECTOR, SECTOR)
        if read_u32(fsinfo, 0) != 0x41615252 or read_u32(fsinfo, 484) != 0x61417272 or read_u32(fsinfo, 508) != 0xAA550000:
            raise CheckFailure("bad FSInfo signatures")
        self.fsinfo_free = read_u32(fsinfo, 488)
        self.fsinfo_next = read_u32(fsinfo, 492)

        fat1 = self.pread(self.fat_start * SECTOR, self.fat_size * SECTOR)
        fat2 = self.pread((self.fat_start + self.fat_size) * SECTOR, self.fat_size * SECTOR)
        self.fat_copies_match = fat1 == fat2
        if not self.fat_copies_match:
            self.issue("FAT copies differ")
        # Compare only meaningful entries for logic, plus report full mismatch.
        self.fat: list[int] = []
        for index in range(self.cluster_count + 2):
            self.fat.append(read_u32(fat1, index * 4) & 0x0FFFFFFF)
        self.clean_bit = (self.fat[1] & CLEAN_MASK) != 0
        if not self.allow_dirty and not self.clean_bit:
            self.issue("volume clean-shutdown bit is clear")
        if self.fat[0] & 0xFF != self.media:
            self.issue("FAT[0] media byte mismatch")

    def cluster_offset(self, cluster: int) -> int:
        if cluster < 2 or cluster > self.cluster_count + 1:
            raise CheckFailure(f"cluster {cluster} outside volume")
        return (self.data_start + (cluster - 2) * self.spc) * SECTOR

    def read_cluster(self, cluster: int) -> bytes:
        return self.pread(self.cluster_offset(cluster), self.cluster_bytes)

    def walk_chain(self, start: int, label: str, owned: set[int], visiting: set[int]) -> list[int] | None:
        if start == 0:
            return []
        if start < 2 or start > self.cluster_count + 1:
            self.issue(f"{label}: first cluster {start} out of range")
            return None
        chain: list[int] = []
        local: set[int] = set()
        cluster = start
        while True:
            if cluster < 2 or cluster > self.cluster_count + 1:
                self.issue(f"{label}: chain next cluster {cluster} out of range")
                return None
            if cluster in local:
                self.issue(f"{label}: cluster chain loop at {cluster}")
                return None
            if cluster in owned:
                self.issue(f"{label}: cross-linked cluster {cluster}")
                return None
            local.add(cluster)
            chain.append(cluster)
            value = self.fat[cluster]
            if value >= FAT_EOC_MIN:
                break
            if value == 0:
                self.issue(f"{label}: chain reaches free cluster after {cluster}")
                return None
            if value == FAT_BAD:
                self.issue(f"{label}: chain reaches bad cluster after {cluster}")
                return None
            if value < 2 or value > self.cluster_count + 1:
                self.issue(f"{label}: next cluster {value} out of range")
                return None
            cluster = value
        owned.update(chain)
        return chain

    @staticmethod
    def short_name_to_str(raw: bytes, ntres: int) -> str:
        base_raw = raw[0:8]
        ext_raw = raw[8:11]
        if base_raw[0] == 0x05:
            base_raw = bytes([0xE5]) + base_raw[1:]
        base = base_raw.decode("cp437", errors="replace").rstrip(" ")
        ext = ext_raw.decode("cp437", errors="replace").rstrip(" ")
        if ntres & 0x08:
            base = base.lower()
        if ntres & 0x10:
            ext = ext.lower()
        return base if not ext else f"{base}.{ext}"

    def parse_directory(self, first_cluster: int, path: str, owned: set[int], seen_dirs: set[int]) -> list[tuple[str, str, bool, int, int, int, int, bytes]]:
        """Return (name, full_path, is_dir, cluster, size, mtime, attrs, raw)."""
        label = path or "/"
        if first_cluster in seen_dirs:
            self.issue(f"{label}: directory loop or duplicate directory cluster {first_cluster}")
            return []
        seen_dirs.add(first_cluster)
        chain = self.walk_chain(first_cluster, f"directory {label}", owned, set())
        if chain is None:
            return []
        directory_entries: list[tuple[str, str, bool, int, int, int, int, bytes]] = []
        lfn_units: dict[int, list[int]] = {}
        lfn_count_expected = 0
        lfn_checksum_expected = 0
        lfn_active = False
        end = False
        for cluster in chain:
            data = self.read_cluster(cluster)
            for slot in range(len(data) // 32):
                raw = data[slot * 32 : slot * 32 + 32]
                first = raw[0]
                if first == 0x00:
                    end = True
                    break
                if first == 0xE5:
                    lfn_active = False
                    lfn_units.clear()
                    continue
                attr = raw[11]
                if attr == 0x0F:
                    order = raw[0]
                    if order & 0x80 or (order & 0x3F) == 0 or raw[12] != 0 or read_u16(raw, 26) != 0:
                        self.issue(f"{label}: malformed LFN entry order=0x{order:02x}")
                        lfn_active = False
                        continue
                    seq = order & 0x1F
                    last = (order & 0x40) != 0
                    if not lfn_active:
                        if not last:
                            self.issue(f"{label}: LFN sequence does not start with last flag")
                        lfn_active = True
                        lfn_count_expected = seq
                        lfn_checksum_expected = raw[13]
                        lfn_units = {}
                    if seq != lfn_count_expected:
                        self.issue(f"{label}: LFN sequence order mismatch got {seq} expected {lfn_count_expected}")
                    lfn_checksum_expected = raw[13]
                    units: list[int] = []
                    for pos in list(range(1, 11, 2)) + list(range(14, 26, 2)) + [28, 30]:
                        units.append(read_u16(raw, pos))
                    lfn_units[seq] = units
                    lfn_count_expected -= 1
                    continue
                # Short entry.
                if attr & 0xC0:
                    self.issue(f"{label}: reserved attribute bits 0x{attr:02x}")
                short11 = raw[0:11]
                short_attr_time_ok = (
                    raw[13] <= 199
                    and valid_dos_datetime(read_u16(raw, 14), read_u16(raw, 16))
                    and valid_dos_datetime(0, read_u16(raw, 18))
                    and valid_dos_datetime(read_u16(raw, 22), read_u16(raw, 24))
                )
                if not short_attr_time_ok:
                    self.issue(f"{label}: invalid timestamp on short entry {short11!r}")
                if attr & 0x08 and attr != 0x0F:
                    # Volume label.
                    lfn_active = False
                    lfn_units.clear()
                    continue
                if lfn_active:
                    if lfn_count_expected != 0 or not lfn_units:
                        self.issue(f"{label}: incomplete LFN set before short entry {short11!r}")
                    checksum = lfn_checksum(short11)
                    if checksum != lfn_checksum_expected:
                        self.issue(f"{label}: LFN checksum mismatch for {short11!r}")
                    collected: list[int] = []
                    max_seq = max(lfn_units) if lfn_units else 0
                    for seq in range(1, max_seq + 1):
                        collected.extend(lfn_units.get(seq, []))
                    stop = len(collected)
                    for index, unit in enumerate(collected):
                        if unit == 0x0000:
                            stop = index
                            break
                    try:
                        name = bytes().join(struct.pack("<H", unit) for unit in collected[:stop]).decode("utf-16-le")
                    except UnicodeDecodeError:
                        self.issue(f"{label}: invalid UTF-16 LFN")
                        name = self.short_name_to_str(short11, raw[12])
                else:
                    name = self.short_name_to_str(short11, raw[12])
                lfn_active = False
                lfn_units.clear()
                lfn_count_expected = 0
                if name in (".", ".."):
                    continue
                cluster = read_u16(raw, 20) << 16 | read_u16(raw, 26)
                size = read_u32(raw, 28)
                is_dir = (attr & 0x10) != 0
                full_path = f"{path}/{name}" if path else name
                directory_entries.append((name, full_path, is_dir, cluster, size, read_u32(raw, 22), attr, raw))
            if end:
                break
        if lfn_active and lfn_count_expected != 0:
            self.issue(f"{label}: dangling LFN entries at end of directory")
        return directory_entries

    def validate_tree(self) -> None:
        owned: set[int] = set()
        seen_dirs: set[int] = set()
        queue: list[tuple[int, str]] = [(self.root_cluster, "")]
        while queue:
            start, path = queue.pop(0)
            entries = self.parse_directory(start, path, owned, seen_dirs)
            for name, full_path, is_dir, cluster, size, mtime, attr, raw in entries:
                if is_dir:
                    self.entries.append({
                        "path": full_path,
                        "dir": True,
                        "size": 0,
                        "first_cluster": cluster,
                        "mtime": fmt_dos_time(read_u16(raw, 22), read_u16(raw, 24)),
                        "modified_dos": (read_u16(raw, 24) << 16) | read_u16(raw, 22),
                        "created_dos": (read_u16(raw, 16) << 16) | read_u16(raw, 14),
                        "attr": attr,
                        "sha256": None,
                    })
                    if cluster < 2 or cluster > self.cluster_count + 1 or cluster == 0:
                        self.issue(f"{full_path}: directory first cluster {cluster} out of range")
                        continue
                    queue.append((cluster, full_path))
                else:
                    if cluster == 0:
                        if size != 0:
                            self.issue(f"{full_path}: zero cluster with non-zero size {size}")
                        chain = []
                        sha = hashlib.sha256(b"").hexdigest()
                    else:
                        chain = self.walk_chain(cluster, full_path, owned, set())
                        if chain is None:
                            continue
                        capacity = len(chain) * self.cluster_bytes
                        if size > capacity:
                            self.issue(f"{full_path}: size {size} exceeds chain capacity {capacity}")
                            continue
                        sha = sha256_large(self, chain, size)
                    self.entries.append({
                        "path": full_path,
                        "dir": False,
                        "size": size,
                        "first_cluster": cluster,
                        "mtime": fmt_dos_time(read_u16(raw, 22), read_u16(raw, 24)),
                        "modified_dos": (read_u16(raw, 24) << 16) | read_u16(raw, 22),
                        "created_dos": (read_u16(raw, 16) << 16) | read_u16(raw, 14),
                        "attr": attr,
                        "sha256": sha,
                    })
        # Lost clusters and usage accounting.
        self.lost_clusters = 0
        self.bad_clusters = 0
        self.free_clusters = 0
        used_but_free = 0
        for cluster in range(2, self.cluster_count + 2):
            value = self.fat[cluster]
            if value == 0:
                self.free_clusters += 1
                if cluster in owned:
                    used_but_free += 1
            elif value == FAT_BAD:
                self.bad_clusters += 1
                if cluster not in owned:
                    self.issue(f"bad cluster marker at cluster {cluster} is not part of a file")
            elif cluster not in owned:
                self.lost_clusters += 1
        if used_but_free:
            self.issue(f"{used_but_free} owned cluster(s) are marked free in the FAT")
        if self.lost_clusters:
            self.issue(f"{self.lost_clusters} lost allocated cluster(s)")
        if self.fsinfo_free != self.free_clusters:
            self.issue(f"FSInfo free count {self.fsinfo_free} != actual {self.free_clusters}")
        if self.entries:
            self.entries.sort(key=lambda item: (item["path"].lower(), item["path"]))

    def report(self) -> dict:
        return {
            "ok": not self.issues,
            "image": self.path,
            "type": "mbr" if self.mbr else "whole-disk",
            "partition_type": self.part_type,
            "partition_lba": self.part_lba,
            "partition_sectors": self.part_sectors,
            "cluster_count": self.cluster_count,
            "bytes_per_cluster": self.cluster_bytes,
            "fat_sectors": self.fat_size,
            "fat_lba": self.fat_start,
            "data_lba": self.data_start,
            "root_cluster": self.root_cluster,
            "free_clusters": self.free_clusters,
            "fsinfo_free": self.fsinfo_free,
            "fsinfo_next_free": self.fsinfo_next,
            "fat_copies_match": self.fat_copies_match,
            "clean_bit": self.clean_bit,
            "lost_clusters": self.lost_clusters,
            "bad_clusters": self.bad_clusters,
            "issues": self.issues,
            "entries": self.entries,
        }


def valid_dos_datetime(time_word: int, date_word: int) -> bool:
    if date_word == 0:
        return False
    second = (time_word & 0x1F) * 2
    minute = (time_word >> 5) & 0x3F
    hour = (time_word >> 11) & 0x1F
    day = date_word & 0x1F
    month = (date_word >> 5) & 0x0F
    return 1 <= month <= 12 and 1 <= day <= 31 and hour < 24 and minute < 60 and second < 60


def fmt_dos_time(time_word: int, date_word: int) -> str:
    second = (time_word & 0x1F) * 2
    minute = (time_word >> 5) & 0x3F
    hour = (time_word >> 11) & 0x1F
    day = date_word & 0x1F
    month = (date_word >> 5) & 0x0F
    year = 1980 + ((date_word >> 9) & 0x7F)
    return f"{year:04d}-{month:02d}-{day:02d} {hour:02d}:{minute:02d}:{second:02d}"


def sha256_large(checker: FatChecker, chain: list[int], size: int) -> str:
    digest = hashlib.sha256()
    remaining = size
    for cluster in chain:
        if remaining <= 0:
            break
        data = checker.read_cluster(cluster)
        take = min(remaining, len(data))
        digest.update(data[:take])
        remaining -= take
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("image")
    parser.add_argument("--json", help="write the JSON report here")
    parser.add_argument("--allow-dirty", action="store_true", help="permit a clear clean-shutdown bit")
    parser.add_argument("--list", action="store_true", help="print every file and directory")
    args = parser.parse_args()
    checker = FatChecker(args.image, allow_dirty=args.allow_dirty)
    structural_error = None
    try:
        checker.parse()
        checker.validate_tree()
    except CheckFailure as error:
        checker.issue(str(error))
        structural_error = str(error)
    finally:
        checker.close()
    # Ensure attributes exist even if parse failed early.
    if not hasattr(checker, "entries"):
        checker.entries = []
    if not hasattr(checker, "issues"):
        checker.issues = []
    if structural_error is not None and not checker.issues:
        checker.issues.append(structural_error)
    try:
        report = checker.report()
    except Exception:
        report = {"ok": False, "image": args.image, "issues": checker.issues, "entries": []}
    if args.json:
        os.makedirs(os.path.dirname(os.path.abspath(args.json)), exist_ok=True)
        with open(args.json, "w", encoding="utf-8", newline="\n") as handle:
            json.dump(report, handle, indent=2, sort_keys=True)
            handle.write("\n")
    if args.list:
        for entry in report.get("entries", []):
            print(f"{entry['mtime']} {'D' if entry['dir'] else 'F'} {entry['size']:>10} {entry['path']}")
    if report.get("ok"):
        print(
            f"FAT32 CHECK: PASS type={report.get('type')} partition-type={report.get('partition_type')} "
            f"clusters={report.get('cluster_count')} free={report.get('free_clusters')} "
            f"fsinfo-free={report.get('fsinfo_free')} fat-copies-match={report.get('fat_copies_match')} "
            f"clean-bit={report.get('clean_bit')} lost={report.get('lost_clusters')} "
            f"entries={len(report.get('entries', []))}"
        )
        return 0
    print("FAT32 CHECK: FAIL")
    for issue in report.get("issues", []):
        print(f"  - {issue}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
