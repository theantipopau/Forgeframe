#!/usr/bin/env python3
"""Milestone 3D VFS/FAT32 gate.

Creates a fresh documented 64 MiB FAT32 scratch image (512-byte clusters, MBR
single partition 0x0C, fixed 1980-01-01 00:00:00 timestamps), boots the
`m3d-gate-test` image cold on it (exit 67), checks every log contract, verifies
the image with 7-Zip and an independent FAT copy/chain/FSInfo checker, boots the
same disk warm (exit 67), repeats the host checks, then boots a `--dirty` copy
to prove it mounts read-only without writes (exit 69). With `--shell-image` it
also drives the normal-build shell over /ram and /disk with a virtio-blk disk.

Usage:
    python scripts/m3d_test.py --image build/forgeframe-test-m3d-gate.img \
        --log-prefix build/logs/m3d-gate-256M --memory 256M \
        --scratch build/m3d-scratch.img --shell-image build/forgeframe.img
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m3b_test  # noqa: E402
import m3c_test  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 67  # (0x21 << 1) | 1
DIRTY_EXIT = 69  # (0x22 << 1) | 1
FAIL_EXIT = 255  # (0x7F << 1) | 1
SCRATCH_BYTES = 64 * 1024 * 1024
FIXED_TIMESTAMP = "1980-01-01 00:00:00"
FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FIXTURE_MANIFEST = os.path.join(ROOT, "build", "user", "fat32_bad_manifest.txt")
FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x00000100000001B3
FNV_MASK = (1 << 64) - 1

HOST_FILES = {
    "hello.txt": (41, "2cfa0c8100dcc33f"),
    "ReadMe-Long-File-Name-2026.txt": (165, "51a4e334ae6419c1"),
    "Mixed Case File.txt": (92, "adc8e1f85de2db79"),
    "data.bin": (272, "751d664ba786c025"),
    "empty.txt": (0, "cbf29ce484222325"),
    "README": (35, "528f8e0fe80e7497"),
    "Long Folder Name With Spaces/Inner Long File Name.dat": (106, "739b66e0396fd8af"),
    "Long Folder Name With Spaces/nested/deep-long-name-for-fat32-check.txt": (156, "5c3100bdd231da01"),
    "Release Space.bin": (1048576, "5d77c7d37ea22325"),
}
INITIAL_ENTRIES = {
    "Empty Folder",
    "Long Folder Name With Spaces",
    "Long Folder Name With Spaces/nested",
    *HOST_FILES.keys(),
    "filler.bin",
}
PERSISTED_ENTRIES = {
    "Forgeframe Created.txt": (37, b"first line\nsecond line\nappended line\n"),
    "Forgeframe Long Directory Name 2026": None,
    "Forgeframe Long Directory Name 2026/Persisted Long File Name 2026.txt": (
        24,
        b"persisted across reboot\n",
    ),
    "Parallel Alpha.bin": (4096, b"A" * 4096),
    "Parallel Beta.bin": (4096, b"B" * 4096),
    "Fault Open File.txt": (21, b"partial-before-fault\n"),
}


class Checks:
    def __init__(self) -> None:
        self.failures = 0
        self.passed = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if condition:
            self.passed += 1
        else:
            self.failures += 1


def fnv1a(data: bytes) -> int:
    value = FNV_OFFSET
    for byte in data:
        value = ((value ^ byte) * FNV_PRIME) & FNV_MASK
    return value


def find_7z() -> str | None:
    for name in ("7z", "7zz", "7z.exe"):
        path = shutil.which(name)
        if path:
            return path
    for candidate in (
        r"C:\Program Files\7-Zip\7z.exe",
        r"C:\Program Files (x86)\7-Zip\7z.exe",
        "/usr/bin/7z",
        "/usr/bin/7zz",
    ):
        if os.path.exists(candidate):
            return candidate
    return None


def generate_scratch(path: str, manifest: str | None = None, dirty: bool = False) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    command = [sys.executable, FAT32_IMAGE, "--out", path]
    if manifest:
        command += ["--manifest", manifest]
    if dirty:
        command += ["--dirty"]
    subprocess.run(command, check=True, stdout=subprocess.DEVNULL)
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


def parse_manifest(path: str) -> list[tuple[str, int, str]]:
    files: list[tuple[str, int, str]] = []
    with open(path, "r", encoding="utf-8") as handle:
        for line in handle:
            fields = line.rstrip("\n").split("\t")
            if len(fields) == 4 and fields[0] == "file":
                files.append((fields[1], int(fields[2]), fields[3]))
    return files


def run_7z(seven: str, args: list[str]) -> tuple[int, str]:
    result = subprocess.run(
        [seven, *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    return result.returncode, result.stdout


def parse_7z_listing(text: str) -> dict[str, dict[str, str]]:
    entries: dict[str, dict[str, str]] = {}
    current: dict[str, str] = {}
    blocks: list[dict[str, str]] = []
    for raw_line in text.splitlines():
        line = raw_line.rstrip("\r")
        if not line.strip():
            if current:
                blocks.append(current)
                current = {}
            continue
        if line.startswith("---"):
            if current:
                blocks.append(current)
                current = {}
            continue
        if " = " in line:
            key, value = line.split(" = ", 1)
            current[key.strip()] = value.strip()
    if current:
        blocks.append(current)
    for block in blocks:
        path = block.get("Path", "")
        if not path or "Folder" not in block and "Size" not in block:
            continue
        norm = path.replace("\\", "/")
        entries[norm] = block
    return entries


def read_host_file_checker(image: str, manifest_path: str) -> tuple[bool, list[dict]]:
    """Independent FAT copy/chain/FSInfo checker; returns (ok, stats)."""
    data = open(image, "rb").read()
    stats: list[dict] = []
    if len(data) != SCRATCH_BYTES:
        print(f"FAT checker: bad image size {len(data)}")
        return False, stats
    mbr_sig = struct.unpack_from("<H", data, 510)[0]
    if mbr_sig != 0xAA55:
        print("FAT checker: missing MBR signature")
        return False, stats
    partitions = []
    for index in range(4):
        off = 446 + index * 16
        ptype = data[off + 4]
        start = struct.unpack_from("<I", data, off + 8)[0]
        count = struct.unpack_from("<I", data, off + 12)[0]
        if ptype != 0:
            partitions.append((ptype, start, count))
    if len(partitions) != 1 or partitions[0][0] not in (0x0B, 0x0C):
        print(f"FAT checker: unexpected partitions {partitions}")
        return False, stats
    ptype, start_lba, part_sectors = partitions[0]
    base = start_lba * 512
    if base + part_sectors * 512 > len(data):
        print("FAT checker: partition past end")
        return False, stats
    bytes_per_sector = struct.unpack_from("<H", data, base + 11)[0]
    spc = data[base + 13]
    reserved = struct.unpack_from("<H", data, base + 14)[0]
    num_fats = data[base + 16]
    total32 = struct.unpack_from("<I", data, base + 32)[0]
    fat_size = struct.unpack_from("<I", data, base + 36)[0]
    root_cluster = struct.unpack_from("<I", data, base + 44)[0]
    fsinfo_sector = struct.unpack_from("<H", data, base + 48)[0]
    if (
        bytes_per_sector != 512
        or spc != 1
        or num_fats != 2
        or total32 != part_sectors
        or fat_size == 0
        or root_cluster != 2
    ):
        print(
            "FAT checker: bad BPB",
            bytes_per_sector,
            spc,
            num_fats,
            total32,
            part_sectors,
            fat_size,
            root_cluster,
        )
        return False, stats
    data_rel = reserved + num_fats * fat_size
    cluster_count = (total32 - data_rel) // spc
    if cluster_count != 126976:
        print(f"FAT checker: cluster_count {cluster_count} != 126976")
        return False, stats
    max_cluster = cluster_count + 1
    fat1_off = base + reserved * 512
    fat_bytes = fat_size * 512
    fat1 = data[fat1_off : fat1_off + fat_bytes]
    fat2 = data[fat1_off + fat_bytes : fat1_off + 2 * fat_bytes]
    copies_match = fat1 == fat2
    media = fat1[0]
    fat0 = struct.unpack_from("<I", fat1, 0)[0] & 0x0FFFFFFF
    fat1_entry = struct.unpack_from("<I", fat1, 4)[0] & 0x0FFFFFFF
    clean = (fat1_entry & 0x08000000) != 0
    fat = [
        struct.unpack_from("<I", fat1, c * 4)[0] & 0x0FFFFFFF
        for c in range(max_cluster + 1)
    ]
    allocated = {c for c in range(2, max_cluster + 1) if fat[c] != 0}
    free = cluster_count - len(allocated)
    reachable: set[int] = set()
    chain_errors: list[str] = []
    cross_links: list[str] = []

    def chain(start: int) -> list[int]:
        result: list[int] = []
        seen: set[int] = set()
        cluster = start
        while True:
            if cluster < 2 or cluster > max_cluster:
                chain_errors.append(f"out-of-range {cluster}")
                return result
            if cluster in seen:
                chain_errors.append(f"loop at {cluster}")
                return result
            seen.add(cluster)
            if cluster not in allocated:
                chain_errors.append(f"free cluster {cluster} in chain")
                return result
            result.append(cluster)
            value = fat[cluster]
            if value >= 0x0FFFFFF8:
                return result
            if value == 0 or value == 0x0FFFFFF7 or value >= 0x0FFFFFF0:
                chain_errors.append(f"bad FAT value {value} at {cluster}")
                return result
            cluster = value

    def cluster_bytes(cluster: int) -> bytes:
        lba = base + (data_rel + (cluster - 2) * spc) * 512
        return data[lba : lba + spc * 512]

    visited_dirs: set[int] = set()

    def walk_dir(start: int) -> None:
        if start in visited_dirs:
            cross_links.append(f"directory cluster {start} referenced twice")
            return
        visited_dirs.add(start)
        for cluster in chain(start):
            if cluster in reachable:
                cross_links.append(f"cluster {cluster} referenced twice")
            reachable.add(cluster)
            sec = cluster_bytes(cluster)
            for slot in range(spc * 512 // 32):
                entry = sec[slot * 32 : (slot + 1) * 32]
                first = entry[0]
                if first == 0:
                    return
                if first == 0xE5:
                    continue
                attr = entry[11]
                if attr == 0x0F:
                    continue
                if attr & 0x08:
                    continue
                short11 = entry[:11]
                if short11 == b".          " or short11 == b"..         ":
                    continue
                hi = struct.unpack_from("<H", entry, 20)[0]
                lo = struct.unpack_from("<H", entry, 26)[0]
                first_cluster = (hi << 16) | lo
                size = struct.unpack_from("<I", entry, 28)[0]
                if attr & 0x10:
                    if first_cluster < 2 or first_cluster > max_cluster:
                        chain_errors.append(f"directory cluster out of range {first_cluster}")
                        continue
                    walk_dir(first_cluster)
                elif first_cluster == 0:
                    if size != 0:
                        chain_errors.append("zero-cluster entry with nonzero size")
                else:
                    if first_cluster < 2 or first_cluster > max_cluster:
                        chain_errors.append(f"file cluster out of range {first_cluster}")
                        continue
                    file_chain = chain(first_cluster)
                    for c in file_chain:
                        if c in reachable:
                            cross_links.append(f"cluster {c} referenced twice")
                        reachable.add(c)
                    if len(file_chain) * spc * 512 < size:
                        chain_errors.append(f"file size {size} exceeds chain")

    walk_dir(root_cluster)
    leaked = sorted(allocated - reachable)
    unreachable_ok = not leaked
    # FSInfo signatures and untrusted hints: after clean unmount the kernel
    # writes the real free count and a free next hint; verify both.
    fsinfo_off = base + fsinfo_sector * 512
    fs1 = struct.unpack_from("<I", data, fsinfo_off)[0]
    fs2 = struct.unpack_from("<I", data, fsinfo_off + 484)[0]
    fs3 = struct.unpack_from("<I", data, fsinfo_off + 508)[0]
    fsinfo_free = struct.unpack_from("<I", data, fsinfo_off + 488)[0]
    fsinfo_next = struct.unpack_from("<I", data, fsinfo_off + 492)[0]
    fsinfo_ok = (
        fs1 == 0x41615252
        and fs2 == 0x61417272
        and fs3 == 0xAA550000
        and fsinfo_free == free
        and (
            fsinfo_next == 0xFFFFFFFF
            or 2 <= fsinfo_next <= max_cluster and fat[fsinfo_next] == 0
        )
    )
    stats.append(
        {
            "partition_type": ptype,
            "partition_lba": start_lba,
            "partition_sectors": part_sectors,
            "fat_lba": start_lba + reserved,
            "fat_sectors": fat_size,
            "data_lba": start_lba + data_rel,
            "cluster_count": cluster_count,
            "free": free,
            "allocated": len(allocated),
            "reachable": len(reachable),
            "leaked": len(leaked),
            "copies_match": copies_match,
            "clean": clean,
            "media": media,
            "fat0": fat0,
            "fat1": fat1_entry,
            "fsinfo_free": fsinfo_free,
            "fsinfo_next": fsinfo_next,
        }
    )
    ok = (
        copies_match
        and clean
        and media == 0xF8
        and fat0 == 0x0FFFFF00 | media
        and not chain_errors
        and not cross_links
        and unreachable_ok
        and fsinfo_ok
        and os.path.exists(manifest_path)
    )
    if not ok:
        print(
            "FAT checker details:",
            {
                "copies_match": copies_match,
                "clean": clean,
                "media": hex(media),
                "fat0": hex(fat0),
                "chain_errors": chain_errors[:5],
                "cross_links": cross_links[:5],
                "leaked": leaked[:10],
                "fsinfo_free": fsinfo_free,
                "free": free,
                "fsinfo_next": fsinfo_next,
                "fsinfo_ok": fsinfo_ok,
            },
        )
    return ok, stats


def check_host_image(
    image: str,
    phase: str,
    checks: Checks,
    manifest_path: str,
    expected_extra: dict[str, tuple[int, bytes] | None] | None = None,
    expect_clean: bool = True,
) -> None:
    seven = find_7z()
    checks.ok(seven is not None, f"{phase}: 7-Zip is available for the host check")
    if not seven:
        return
    code, listing = run_7z(seven, ["l", "-slt", image])
    checks.ok(code == 0, f"{phase}: 7-Zip lists the 64 MiB FAT32 image (exit 0)")
    entries = parse_7z_listing(listing)
    # The archive path itself and 7-Zip's internal 0.fat container are not
    # on-disk entries.
    entries.pop(os.path.basename(image).replace("\\", "/"), None)
    entries.pop("0.fat", None)
    extras = expected_extra if expected_extra is not None else PERSISTED_ENTRIES
    expected_paths = set(INITIAL_ENTRIES) | set(extras)
    root_entries = {path for path in entries if "/" not in path}
    missing = sorted(path for path in expected_paths if path not in entries)
    unexpected = sorted(set(entries) - expected_paths)
    checks.ok(not missing, f"{phase}: 7-Zip sees every expected entry (missing={missing})")
    checks.ok(not unexpected, f"{phase}: no temporary or leftover entries remain ({unexpected})")
    checks.ok(
        {"Empty Folder", "Long Folder Name With Spaces", "hello.txt", "README"}
        <= root_entries
        and ("Forgeframe Created.txt" in root_entries) == (extras is not None and "Forgeframe Created.txt" in extras),
        f"{phase}: root directory listing matches the expected state",
    )
    host_timestamps_ok = all(
        block.get("Modified") == FIXED_TIMESTAMP
        for path, block in entries.items()
        if path in INITIAL_ENTRIES
    )
    checks.ok(
        host_timestamps_ok and bool(entries),
        f"{phase}: 7-Zip keeps the original {FIXED_TIMESTAMP} timestamp for host-made entries",
    )
    new_entries = [path for path in entries if path not in INITIAL_ENTRIES]
    checks.ok(
        bool(new_entries)
        and all(entries[path].get("Modified", "").startswith("2026-12-17 10:") for path in new_entries),
        f"{phase}: every Forgeframe-created entry shows a current wall-clock timestamp ({len(new_entries)} entries)",
    )
    # Extract and verify contents with independent hashes.
    workdir = tempfile.mkdtemp(prefix="forgeframe-m3d-extract-")
    try:
        xcode, xout = run_7z(seven, ["x", "-y", f"-o{workdir}", image])
        checks.ok(xcode == 0, f"{phase}: 7-Zip extracts the image without errors")
        manifest = parse_manifest(manifest_path)
        checks.ok(len(manifest) == len(HOST_FILES), f"{phase}: manifest lists {len(manifest)} host files")
        host_ok = True
        for name, size, hash_text in manifest:
            full = os.path.join(workdir, name.replace("/", os.sep))
            if not os.path.isfile(full):
                host_ok = False
                print(f"    missing extracted host file: {name}")
                continue
            content = open(full, "rb").read()
            if len(content) != size or f"{fnv1a(content):016x}" != hash_text:
                host_ok = False
                print(f"    host file mismatch: {name} size={len(content)} hash={fnv1a(content):016x}")
        checks.ok(host_ok, f"{phase}: all 9 host files are byte-identical (FNV-1a 64 match)")
        filler = os.path.join(workdir, "filler.bin")
        checks.ok(
            os.path.isfile(filler) and os.path.getsize(filler) == 63432704,
            f"{phase}: filler.bin remains 63432704 bytes",
        )
        if extras is not None:
            extra_ok = True
            for rel_path, spec in extras.items():
                full = os.path.join(workdir, rel_path.replace("/", os.sep))
                if spec is None:
                    if not os.path.isdir(full):
                        extra_ok = False
                        print(f"    missing directory: {rel_path}")
                else:
                    size, content = spec
                    if not os.path.isfile(full):
                        extra_ok = False
                        print(f"    missing file: {rel_path}")
                        continue
                    actual = open(full, "rb").read()
                    if actual != content or len(actual) != size:
                        extra_ok = False
                        print(f"    content mismatch: {rel_path} got {len(actual)} bytes")
            checks.ok(extra_ok, f"{phase}: persisted/created file contents match exactly")
    finally:
        shutil.rmtree(workdir, ignore_errors=True)
    fat_ok, stats = read_host_file_checker(image, manifest_path)
    checks.ok(fat_ok, f"{phase}: FAT copies equal, clean bit set, FSInfo matches, all allocated clusters reachable")
    if stats:
        info = stats[0]
        checks.ok(
            info["copies_match"] and info["clean"] and info["leaked"] == 0,
            f"{phase}: host FAT audit copies=2 copies-match={info['copies_match']} clean={info['clean']} free={info['free']} allocated={info['allocated']} reachable={info['reachable']} leaked={info['leaked']} fs-info-next={info['fsinfo_next']}",
        )
    if expect_clean:
        checks.ok(
            all(s["clean"] for s in stats),
            f"{phase}: clean-shutdown bit is set in both FAT copies",
        )
    checker = os.path.join(HERE, "fat32_check.py")
    checker_result = subprocess.run(
        [sys.executable, checker, image],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    checks.ok(
        checker_result.returncode == 0 and "FAT32 CHECK: PASS" in checker_result.stdout,
        f"{phase}: independent scripts/fat32_check.py passes ({checker_result.stdout.strip().splitlines()[0] if checker_result.stdout.strip() else 'no output'})",
    )


def parse_kv(line: str) -> dict[str, str]:
    return {m.group(1): m.group(2) for m in re.finditer(r"([a-z0-9-]+)=([^\s]+)", line)}


def check_common_log(
    text: str,
    phase: str,
    checks: Checks,
    manifest_path: str,
    fixture_lines: list[tuple[str, str]],
) -> None:
    checks.ok("FORGEFRAME: BOOT COMPLETE" in text, f"{phase}: kernel boot completed")
    checks.ok("FORGEFRAME: FATAL:" not in text, f"{phase}: no FATAL line")
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"{phase}: no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )
    checks.ok("m3d gate failed" not in text, f"{phase}: no gate failure line")
    mount_match = re.search(
        r"FORGEFRAME: m3d fat mount source=mbr partition-type=0x0c partition-lba=2048 partition-sectors=129024 total-sectors=129024 bytes-per-sector=512 sectors-per-cluster=1 clusters=126976 fat-lba=2080 fat-sectors=1008 data-lba=4096 root-cluster=2 fsinfo-free-hint=\d+ fsinfo-next-hint=\d+ hints=untrusted-hints-only hints-ignored=no dirty=no write-protect=no clean-bit-set=yes action=read-write fixed-timestamp=1980-01-01 00:00:00 max-file-bytes=67108864 max-name-units=63",
        text,
    )
    checks.ok(mount_match is not None, f"{phase}: FAT32 mount log matches MBR 0x0C, 512-byte clusters, fixed timestamp")
    base = re.search(
        r"FORGEFRAME: m3d gate baseline free-frames=(\d+) heap-in-use-bytes=(\d+) frames-allocated=(\d+) mounted=yes read-only=no clusters=126976 cluster-bytes=512 root-cluster=2 max-fds=8 fd-base=3",
        text,
    )
    checks.ok(base is not None, f"{phase}: gate baseline mounted read-write with 126976 clusters and 8 fds")
    # Malformed/positive fixtures.
    fixture_rows = re.findall(
        r"FORGEFRAME: m3d fat fixture index=(\d+) name=(\S+) expected=(\S+) actual=(\S+) hints-ignored=(yes|no) dirty=(yes|no) read-only=(yes|no) pass=(yes|no)",
        text,
    )
    checks.ok(len(fixture_rows) == len(fixture_lines) == 34, f"{phase}: 34 FAT fixtures reported")
    fixture_ok = len(fixture_rows) == len(fixture_lines)
    if fixture_ok:
        for row, (expected_name, expected_result) in zip(fixture_rows, fixture_lines):
            _, name, expected, actual, hints_ignored, dirty, read_only, pass_text = row
            if (
                name != expected_name
                or expected != expected_result
                or actual != expected
                or pass_text != "yes"
            ):
                fixture_ok = False
                print(f"    fixture mismatch: {row} expected {expected_name}/{expected_result}")
            if expected_name == "fsinfo-lies" and (hints_ignored != "yes" or read_only != "yes"):
                fixture_ok = False
            if expected_name == "valid-dirty-volume" and (dirty != "yes" or read_only != "yes"):
                fixture_ok = False
    checks.ok(fixture_ok, f"{phase}: every malformed fixture was refused with its documented reason and valid fixtures mounted")
    checks.ok(
        "FORGEFRAME: m3d fat fixtures passed=34 total=34 all-refused-or-mounted=yes" in text,
        f"{phase}: fixture summary passed=34 total=34",
    )
    # Filesystem lock probe.
    blocked = re.search(
        r"FORGEFRAME: m3d fs-lock blocked pid=(\d+) nr=11 state=blocked-fs-lock lock-held=yes wait=yes",
        text,
    )
    probe = re.search(
        r"FORGEFRAME: m3d fs-lock probe state=blocked pid=(\d+) held=yes waiters=1 spinning=no pass=yes",
        text,
    )
    completed = re.search(
        r"FORGEFRAME: m3d fs-lock completed pid=(\d+) nr=11 ret=0 state=ready",
        text,
    )
    result = re.search(
        r"FORGEFRAME: m3d fs-lock probe result=completed pid=(\d+) exit=0 dir-created=yes cleanup=yes unlocked=yes blocked-count=1 pass=yes",
        text,
    )
    lock_ok = all((blocked, probe, completed, result)) and len(
        {m.group(1) for m in (blocked, probe, completed, result) if m}
    ) == 1
    if lock_ok:
        lock_ok = (
            text.index("fs-lock blocked") < text.index("fs-lock probe state=blocked")
            < text.index("fs-lock completed") < text.index("fs-lock probe result=completed")
        )
    checks.ok(lock_ok, f"{phase}: mkdir blocked in the scheduler on the kernel filesystem lock, then completed after release")
    # Host file hashes in the user log.
    host_rows = re.findall(
        r"FORGEFRAME: m3d user host-file name=(.+?) bytes=(\d+) hash=(0x[0-9a-f]{16}) expected-bytes=(\d+) expected-hash=(0x[0-9a-f]{16}) match=(yes|no)",
        text,
    )
    kernel_host = {name.strip(): (int(size), hsh.lower(), int(exp_size), exp_hash.lower(), match) for name, size, hsh, exp_size, exp_hash, match in host_rows}
    host_ok = len(host_rows) == len(HOST_FILES)
    for manifest_name, (size, hash_hex) in HOST_FILES.items():
        base_name = os.path.basename(manifest_name)
        row = kernel_host.get(base_name)
        if row is None:
            host_ok = False
            print(f"    missing host-file log: {base_name}")
            continue
        got_size, got_hash, exp_size, exp_hash, match = row
        if (got_size, got_hash, exp_size, exp_hash, match) != (size, "0x" + hash_hex, size, "0x" + hash_hex, "yes"):
            host_ok = False
            print(f"    host-file mismatch: {base_name} {row}")
    checks.ok(host_ok, f"{phase}: all 9 host files read with expected sizes and FNV-1a 64 hashes")
    checks.ok(
        "FORGEFRAME: m3d user case-insensitive-open hello=yes readme=yes mixed=yes pass=yes" in text,
        f"{phase}: case-insensitive lookup preserves host files",
    )
    checks.ok(
        "FORGEFRAME: m3d user directory-read refused=yes" in text,
        f"{phase}: read on a directory descriptor is refused with -9",
    )
    checks.ok(
        "FORGEFRAME: m3d user truncate-rename truncate=yes rename-file=yes rename-dir=yes rename-self-refused=yes rename-descendant-refused=yes rename-unchanged=yes dotdot=yes long-name=yes delete=yes mkdir-rmdir=yes pass=yes" in text,
        f"{phase}: truncate, file/directory rename (with dotdot), self/descendant refusal with an unchanged volume, delete, mkdir/rmdir and long names pass",
    )
    disk_full = re.search(
        r"FORGEFRAME: m3d user disk-full fill-bytes=(\d+) error=(-11) delete=ok rewrite=ok volume-consistent=yes pass=yes",
        text,
    )
    checks.ok(
        disk_full is not None and int(disk_full.group(1)) > 0,
        f"{phase}: disk full returns -11, delete releases space, rewrite succeeds"
        + (f" (fill-bytes={disk_full.group(1)})" if disk_full else ""),
    )
    checks.ok(
        "FORGEFRAME: m3d user case-preserving exact-found=yes pass=yes" in text,
        f"{phase}: case-insensitive match preserves the stored mixed-case name in readdir",
    )
    for needle, label in (
        ("FORGEFRAME: m3d user forbidden-reserved pass=yes", "forbidden bytes and reserved device names are refused"),
        ("FORGEFRAME: m3d user path-limits name64-refused=yes path129-refused=yes empty-utf8-nul=yes pass=yes", "name/path limits, empty/UTF-8/NUL paths are refused"),
        ("FORGEFRAME: m3d user flags-and-errors pass=yes", "open flag validation and bad-fd/error contracts pass"),
        ("FORGEFRAME: m3d user pointers-lengths-fds pass=yes", "bad pointers, oversized I/O, closed fds and read-only fd write pass"),
        ("FORGEFRAME: m3d user fsync-contract directory=-1 ram=-3 read-only=-3 closed=-1 bad=-1 pass=yes", "fsync validation: directory/bad/closed return -1 and RAM/read-only return -3"),
        ("FORGEFRAME: m3d user depth-limit max-depth=16 mkdir-refused=yes rename-parent-refused=yes rename-subtree-refused=yes pass=yes", "directory depth 16 is allowed and mkdir/rename beyond it return -12"),
        ("FORGEFRAME: m3d user read-only-cross-volume pass=yes", "/ram is read-only and cross-volume rename is -3"),
        ("FORGEFRAME: m3d user cwd-relative-normalize pass=yes", "per-process cwd, relative paths, dotdot normalization and mount switching pass"),
    ):
        checks.ok(needle in text, f"{phase}: {label}")
    # Every wave line must report zero leaks and an empty process table.
    wave_rows = re.findall(
        r"FORGEFRAME: m3d wave name=(\S+) free-frames=(\d+) free-baseline=(\d+) free-equal=(yes|no) frames-allocated=(\d+) allocated-baseline=(\d+) heap-in-use=(\d+) heap-baseline=(\d+) heap-equal=(yes|no) live=(\d+) zombies=(\d+) table-occupied=(\d+) pass=(yes|no)",
        text,
    )
    wave_names = {row[0] for row in wave_rows}
    wave_ok = len(wave_rows) == 9 and all(
        row[3] == "yes"
        and row[8] == "yes"
        and row[9] == "0"
        and row[10] == "0"
        and row[11] == "0"
        and row[12] == "yes"
        for row in wave_rows
    )
    expected_waves = {
        "fat-fixtures",
        "fs-lock",
        "host-read",
        "cold-create" if phase == "cold" else "warm-verify",
        "truncate-rename",
        "disk-full",
        "case-errors",
        "parallel-writers",
        "fault-open",
    }
    checks.ok(
        wave_ok and wave_names == expected_waves,
        f"{phase}: {len(wave_rows)} waves report equal frame/heap baselines and an empty process table (names={sorted(wave_names)})",
    )
    alpha = re.search(r"FORGEFRAME: m3d user parallel name=alpha bytes=4096 verified=yes pass=yes", text)
    beta = re.search(r"FORGEFRAME: m3d user parallel name=beta bytes=4096 verified=yes pass=yes", text)
    kparallel = re.search(
        r"FORGEFRAME: m3d parallel writers=2 alpha-pid=(\d+) beta-pid=(\d+) alpha-exit=0 beta-exit=0 alpha-syscalls=(\d+) beta-syscalls=(\d+) files=Parallel-Alpha\.bin,Parallel-Beta\.bin pass=yes",
        text,
    )
    checks.ok(
        all((alpha, beta, kparallel))
        and int(kparallel.group(3)) > 0
        and int(kparallel.group(4)) > 0,
        f"{phase}: two concurrent writers both verify 4096-byte files with no corruption",
    )
    checks.ok(
        "FORGEFRAME: m3d user fault-open fd=3 ready=yes leaving-open=yes" in text
        and re.search(r"FORGEFRAME: m3a fds-closed pid=\d+ open=1 reason=fault", text) is not None
        and "FORGEFRAME: m3d fault-open pid=" in text
        and "killed=yes reason=divide-error fds-closed=yes volume-consistent=yes leak=no pass=yes" in text,
        f"{phase}: fault with an open file closes the fd and leaves the volume consistent",
    )
    checks.ok(
        "FORGEFRAME: m3d fat copies-match=yes copies=2" in text,
        f"{phase}: both FAT copies match during the read-write session",
    )
    noleak = re.search(
        r"FORGEFRAME: m3d NO-LEAK free-frames-before=(\d+) free-frames-after=(\d+) free-frames-equal=yes frames-allocated-before=(\d+) frames-allocated-after=(\d+) heap-in-use-before=(\d+) heap-in-use-after=(\d+) heap-in-use-equal=yes table-occupied=0 live=0 zombies=0 pass=yes",
        text,
    )
    checks.ok(noleak is not None, f"{phase}: final NO-LEAK line reports equal frame/heap baselines and empty process table")
    unmount = re.search(
        r"FORGEFRAME: m3d fat unmount clean-bit=set clean-copies=2 fsinfo-free=(\d+) fsinfo-next-free=(\d+) clusters=126976 dirty=no write-protect=no action=clean",
        text,
    )
    checks.ok(
        unmount is not None and int(unmount.group(1)) > 0,
        f"{phase}: clean unmount sets the clean bit in both FAT copies and updates FSInfo",
    )
    checks.ok(
        "FORGEFRAME: m3d gate unmount clean=yes dirty-bit-cleared=yes both-fat-copies-persisted=yes action=clean pass=yes" in text,
        f"{phase}: gate clean-unmount line present",
    )
    summary = re.search(
        r"FORGEFRAME: M3D PASS checks=(\d+)/(\d+) fixtures=34/34 fixture-total=34 lock-probe=yes state=(\w+) host-read=yes create-write=yes rename-delete=yes disk-full=yes case-insensitive=yes forbidden-reserved=yes parallel=yes fault-open=yes clean-unmount=yes no-leaks=yes waves=(\d+) fixed-timestamp=1980-01-01 00:00:00 max-file-bytes=67108864 max-path-bytes=128 max-name-units=63 max-fds=8 cluster-bytes=512 clusters=126976 root-cluster=2",
        text,
    )
    checks.ok(
        summary is not None
        and summary.group(1) == summary.group(2)
        and summary.group(3) == phase
        and summary.group(4) == "7",
        f"{phase}: M3D PASS summary checks all pass (state={phase}, 7 process waves)",
    )
    exit_code = "0x22" if phase == "dirty" else "0x21"
    checks.ok(
        f"FORGEFRAME: m3d gate exit via port 0xf4 code={exit_code}" in text,
        f"{phase}: gate exited through port 0xf4 with code {exit_code}",
    )


def run_dirty_probe(image: str, log_prefix: str, memory: str, machine: str, timeout: float, checks: Checks) -> None:
    dirty_path = log_prefix + "-dirty.img"
    generate_scratch(dirty_path, dirty=True)
    before = hashlib.sha256(open(dirty_path, "rb").read()).hexdigest()
    log_path = log_prefix + "-dirty.log"
    status, timed_out, error = m3c_test.run_boot(
        image=image,
        memory=memory,
        log_path=log_path,
        timeout=timeout,
        scratch=dirty_path,
        machine=machine,
    )
    after = hashlib.sha256(open(dirty_path, "rb").read()).hexdigest()
    text = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
    checks.ok(
        status == DIRTY_EXIT and not timed_out,
        f"dirty: boot exits with the dirty-mount code {DIRTY_EXIT} (status={status}, timeout={timed_out}, error={error})",
    )
    mount_lines = [line for line in text.splitlines() if "FORGEFRAME: m3d fat mount " in line]
    mount_kv = parse_kv(mount_lines[0]) if mount_lines else {}
    checks.ok(
        mount_kv.get("dirty") == "yes"
        and mount_kv.get("write-protect") == "yes"
        and mount_kv.get("clean-bit-set") == "no"
        and mount_kv.get("action") == "read-only",
        "dirty: mount log reports dirty=yes, write-protect=yes, clean-bit-set=no, action=read-only",
    )
    checks.ok(
        "FORGEFRAME: m3d dirty-mount mounted=yes dirty=yes read-only=yes reason=dirty-volume no-fsck=yes clean-bit=unchanged write-protect=yes pass=yes"
        in text,
        "dirty: volume mounts read-only with logged reason, no fsck and unchanged clean bit",
    )
    checks.ok(before == after, "dirty: read-only mount leaves every byte of the 64 MiB scratch image unchanged")
    checks.ok(
        "FORGEFRAME: m3d gate exit via port 0xf4 code=0x22" in text and "FORGEFRAME: FATAL:" not in text,
        "dirty: dirty probe exits cleanly via port 0xf4 code 0x22",
    )
    # Keep the dirty FAT scratch image as per-run evidence.


def run_shell_checks(shell_image: str, log_prefix: str, timeout: float, checks: Checks) -> None:
    scratch = log_prefix + "-shell.img"
    log_path = log_prefix + "-shell.log"
    manifest = log_prefix + "-shell-manifest.txt"
    generate_scratch(scratch, manifest=manifest)
    guest = m3b_test.Guest(
        shell_image,
        "256M",
        timeout,
        log_path,
        virtio_disk=scratch,
    )
    try:
        guest.wait_prompt(timeout=45.0)
        hello_text = open(os.path.join(ROOT, "user", "ramfs", "hello.txt"), "r", encoding="utf-8").read()
        root_out = guest.run_command("ls /")
        checks.ok("ram" in root_out and "disk" in root_out, "shell: ls / shows the /ram and /disk mounts")
        ram_out = guest.run_command("ls /ram")
        checks.ok(
            all(name in ram_out for name in ("hello.txt", "notes.txt", "data.bin", "empty.txt")),
            "shell: ls /ram lists the four RAM files",
        )
        disk_out = guest.run_command("ls /disk")
        checks.ok(
            all(name in disk_out for name in ("hello.txt", "README", "Release Space.bin", "Empty Folder")),
            "shell: ls /disk lists the host FAT32 files and directories",
        )
        cat_ram = guest.run_command("cat /ram/hello.txt")
        checks.ok(hello_text in cat_ram, "shell: cat /ram/hello.txt prints the RAM file")
        checks.ok(not guest.run_command("mkdir /disk/shelldir").startswith("mkdir /disk/shelldir: error"), "shell: mkdir /disk/shelldir")
        write_out = guest.run_command("write /disk/shelldir/note.txt hello from shell")
        checks.ok("bytes=16" in write_out and "error" not in write_out, "shell: write creates and writes a 16-byte file")
        cat_note = guest.run_command("cat /disk/shelldir/note.txt")
        checks.ok("hello from shell" in cat_note, "shell: cat reads the file just written")
        copy_out = guest.run_command("copy /disk/shelldir/note.txt /disk/shelldir/copy.txt")
        checks.ok("error" not in copy_out, "shell: copy copies note.txt to copy.txt")
        checks.ok("hello from shell" in guest.run_command("cat /disk/shelldir/copy.txt"), "shell: copy content matches")
        ren_out = guest.run_command("ren /disk/shelldir/copy.txt /disk/shelldir/moved.txt")
        checks.ok("error" not in ren_out, "shell: ren renames copy.txt to moved.txt")
        ls_dir = guest.run_command("ls /disk/shelldir")
        checks.ok("note.txt" in ls_dir and "moved.txt" in ls_dir and "copy.txt" not in ls_dir, "shell: ls /disk/shelldir shows note.txt and moved.txt only")
        checks.ok(not guest.run_command("cd /disk/shelldir").startswith("cd /disk/shelldir: error"), "shell: cd /disk/shelldir")
        checks.ok("hello from shell" in guest.run_command("cat note.txt"), "shell: relative cat note.txt works after cd")
        rel_write = guest.run_command("write note2.txt relative ok")
        checks.ok("bytes=11" in rel_write and "error" not in rel_write, "shell: relative write note2.txt works")
        checks.ok(not guest.run_command("cd ..").startswith("cd ..: error"), "shell: cd .. returns to /disk")
        checks.ok("hello from shell" in guest.run_command("cat /disk/shelldir/moved.txt"), "shell: moved.txt readable from /disk")
        checks.ok(
            "error" not in guest.run_command("del /disk/shelldir/moved.txt")
            and "error" not in guest.run_command("rm /disk/shelldir/note.txt")
            and "error" not in guest.run_command("rm /disk/shelldir/note2.txt"),
            "shell: del/rm delete all three files",
        )
        rd_out = guest.run_command("rd /disk/shelldir")
        checks.ok("error" not in rd_out, "shell: rd removes the empty directory")
        ls_after = guest.run_command("ls /disk")
        checks.ok("shelldir" not in ls_after, "shell: /disk no longer lists shelldir")
        checks.ok("error (error -3)" in guest.run_command("write /ram/nope text"), "shell: write on /ram reports not permitted (-3)")
        checks.ok("error (error -5)" in guest.run_command("rm /disk/missing-file"), "shell: rm of a missing file reports -5")
        checks.ok("error (error -1)" in guest.run_command("mkdir /disk/CON"), "shell: mkdir of reserved CON reports invalid argument (-1)")
        checks.ok("error (error -5)" in guest.run_command("cd /disk/missing-dir"), "shell: cd to a missing directory reports -5")
        result_out = guest.run_command("write /disk/shell-result.txt written by shell")
        checks.ok("bytes=16" in result_out and "error" not in result_out, "shell: persistent shell-result.txt written for the host check")
    finally:
        guest.close()
    log_text = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
    checks.ok("FORGEFRAME: BOOT COMPLETE" in log_text and "FORGEFRAME: FATAL:" not in log_text, "shell: normal boot reached the shell without a FATAL line")
    checks.ok(
        serial_tail.serial_dropped_count(log_text) == 0,
        f"shell: no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log_text)})",
    )
    seven = find_7z()
    if seven:
        code, listing = run_7z(seven, ["l", "-slt", scratch])
        entries = parse_7z_listing(listing)
        entries.pop(os.path.basename(scratch).replace("\\", "/"), None)
        entries.pop("0.fat", None)
        checks.ok(
            code == 0 and "shell-result.txt" in entries,
            "shell: 7-Zip sees shell-result.txt (case-preserved) after the shell session",
        )
        norm_expected = set(INITIAL_ENTRIES) | {"shell-result.txt"}
        checks.ok(
            set(entries) == norm_expected,
            f"shell: only shell-result.txt was added to the host-visible image (entries={sorted(set(entries) - norm_expected)} missing={sorted(norm_expected - set(entries))})",
        )
        checks.ok(
            entries.get("shell-result.txt", {}).get("Modified", "").startswith("2026-12-17 10:"),
            "shell: shell-result.txt has a current wall-clock timestamp in 7-Zip",
        )
        workdir = tempfile.mkdtemp(prefix="forgeframe-m3d-shell-")
        try:
            xcode, _ = run_7z(seven, ["x", "-y", f"-o{workdir}", scratch])
            result_file = os.path.join(workdir, "shell-result.txt")
            checks.ok(
                xcode == 0
                and os.path.isfile(result_file)
                and open(result_file, "rb").read() == b"written by shell",
                "shell: shell-result.txt contains the text written in the shell",
            )
        finally:
            shutil.rmtree(workdir, ignore_errors=True)
    else:
        checks.ok(False, "shell: 7-Zip is available")
    # FAT copy/FSInfo/chain audit is informational only here: a normal image
    # stopped by the harness has no clean-unmount command, so the clean bit is
    # expected to stay clear (dirty) rather than being fsck-ed. The shell FAT
    # scratch image is kept as per-run evidence.


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default="q35")
    parser.add_argument("--timeout", type=float, default=240.0)
    parser.add_argument("--scratch", default=os.path.join(ROOT, "build", "m3d-scratch.img"))
    parser.add_argument("--shell-image", default=None)
    parser.add_argument("--skip-dirty", action="store_true")
    args = parser.parse_args()
    checks = Checks()
    os.makedirs(os.path.dirname(os.path.abspath(args.log_prefix)), exist_ok=True)
    manifest_path = args.log_prefix + "-manifest.txt"

    fixture_lines: list[tuple[str, str]] = []
    with open(FIXTURE_MANIFEST, "r", encoding="utf-8") as handle:
        for line in handle:
            fields = line.split()
            if len(fields) >= 2:
                fixture_lines.append((fields[0], fields[1]))
    checks.ok(len(fixture_lines) == 34, f"manifest lists 34 malformed/positive FAT fixtures")

    print(f"== M3D scratch image: 64 MiB at {args.scratch} ==")
    generate_scratch(args.scratch, manifest=manifest_path)
    size = os.path.getsize(args.scratch)
    checks.ok(size == SCRATCH_BYTES, f"scratch image is 64 MiB ({size} bytes, 512-byte clusters)")

    cold_log = f"{args.log_prefix}-cold.log"
    cold_status, cold_timeout, cold_error = m3c_test.run_boot(
        image=args.image,
        memory=args.memory,
        log_path=cold_log,
        timeout=args.timeout,
        scratch=args.scratch,
        machine=args.machine,
    )
    cold_text = open(cold_log, "r", encoding="utf-8", errors="replace").read() if os.path.exists(cold_log) else ""
    checks.ok(
        cold_status == GATE_EXIT and not cold_timeout,
        f"cold: boot exits with gate code {GATE_EXIT} (status={cold_status}, timeout={cold_timeout}, error={cold_error})",
    )
    checks.ok(
        "FORGEFRAME: m3d gate persistence-detect state=cold marker=Forgeframe Created.txt" in cold_text,
        "cold: first boot detects a cold disk",
    )
    checks.ok(
        "FORGEFRAME: m3d user persistence state=cold created=yes long-name=yes created-bytes=37 nested-bytes=24" in cold_text
        and "FORGEFRAME: m3d user wave name=cold-create pass=yes" in cold_text,
        "cold: persistent files and long-name directory created and verified",
    )
    check_common_log(cold_text, "cold", checks, manifest_path, fixture_lines)
    print("== M3D host image checks: cold ==")
    check_host_image(args.scratch, "cold", checks, manifest_path)

    warm_log = f"{args.log_prefix}-warm.log"
    warm_status, warm_timeout, warm_error = m3c_test.run_boot(
        image=args.image,
        memory=args.memory,
        log_path=warm_log,
        timeout=args.timeout,
        scratch=args.scratch,
        machine=args.machine,
    )
    warm_text = open(warm_log, "r", encoding="utf-8", errors="replace").read() if os.path.exists(warm_log) else ""
    checks.ok(
        warm_status == GATE_EXIT and not warm_timeout,
        f"warm: boot exits with gate code {GATE_EXIT} (status={warm_status}, timeout={warm_timeout}, error={warm_error})",
    )
    checks.ok(
        "FORGEFRAME: m3d gate persistence-detect state=warm marker=Forgeframe Created.txt" in warm_text,
        "warm: second boot detects a warm disk",
    )
    checks.ok(
        "FORGEFRAME: m3d user persistence state=warm persisted=yes created=yes nested=yes case-insensitive=yes created-bytes=37 nested-bytes=24" in warm_text
        and "FORGEFRAME: m3d user wave name=warm-verify pass=yes" in warm_text,
        "warm: persisted files and directories survive reboot and match case-insensitively",
    )
    check_common_log(warm_text, "warm", checks, manifest_path, fixture_lines)
    print("== M3D host image checks: warm ==")
    check_host_image(args.scratch, "warm", checks, manifest_path)

    if not args.skip_dirty:
        print("== M3D dirty-volume read-only probe ==")
        run_dirty_probe(args.image, args.log_prefix, args.memory, args.machine, min(args.timeout, 120.0), checks)

    if args.shell_image:
        print("== M3D normal-build shell checks (/ram and /disk) ==")
        run_shell_checks(args.shell_image, args.log_prefix, min(args.timeout, 120.0), checks)

    print("")
    print(f"M3D GATE: {'PASS' if checks.failures == 0 else 'FAIL'} checks={checks.passed}/{checks.passed + checks.failures} memory={args.memory} machine={args.machine}")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
