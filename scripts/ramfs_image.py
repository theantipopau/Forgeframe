#!/usr/bin/env python3
"""Build the M3A read-only RAM filesystem image and its malformed fixtures.

Image format (all integers little-endian):
  header, 32 bytes:
    magic          8 bytes  b"FFRAMFS1"
    version        u32      1
    file_count     u32      1..32
    entries_offset u32      32
    data_offset    u32      aligned start of the data area
    total_size     u32      exact image length
    reserved       u32      0
  file entry, 24 bytes, repeated file_count times:
    name_offset    u32      offset into the image
    name_len       u16      1..64
    flags          u16      0
    data_offset    u32      offset into the image
    data_len       u32      file length
    reserved       u64      0
  names area: UTF-8 file names without a leading slash
  padding to 8 bytes
  data area: file bytes at the recorded offsets

The same script writes a pack of deliberately broken images for the kernel's
untrusted-image validation gate. Pack format:
  magic        8 bytes  b"RAMBAD1\\x00"
  count        u32
  repeated count times:
    data_len     u32
    name_len     u8
    expected_len u8
    reserved     u16 (0)
    name         name_len bytes
    expected     expected_len bytes (stable kernel reason code)
    data         data_len bytes (the broken image)
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
from pathlib import Path

MAGIC = b"FFRAMFS1"
PACK_MAGIC = b"RAMBAD1\x00"
HEADER_SIZE = 32
ENTRY_SIZE = 24
MAX_FILES = 32
MAX_NAME = 64
FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x100000001B3


def align8(value: int) -> int:
    return (value + 7) & ~7


def fnv1a64(data: bytes) -> int:
    value = FNV_OFFSET
    for byte in data:
        value ^= byte
        value = (value * FNV_PRIME) & 0xFFFFFFFFFFFFFFFF
    return value


def u32(data: bytes, offset: int) -> int:
    return struct.unpack_from("<I", data, offset)[0]


def put_u16(data: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<H", data, offset, value & 0xFFFF)


def put_u32(data: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<I", data, offset, value & 0xFFFFFFFF)


def put_u64(data: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<Q", data, offset, value & 0xFFFFFFFFFFFFFFFF)


def build_image(files: list[tuple[str, bytes]]) -> bytes:
    if not 1 <= len(files) <= MAX_FILES:
        raise ValueError(f"file count must be 1..{MAX_FILES}")
    count = len(files)
    entries_end = HEADER_SIZE + count * ENTRY_SIZE
    name_bytes = bytearray()
    name_offsets = []
    for name, _ in files:
        raw = name.encode("utf-8")
        if not 1 <= len(raw) <= MAX_NAME or "/" in name or ".." in name or "\x00" in name:
            raise ValueError(f"invalid file name: {name!r}")
        name_offsets.append(entries_end + len(name_bytes))
        name_bytes += raw
    data_start = align8(entries_end + len(name_bytes))
    data = bytearray()
    data_offsets = []
    for _, content in files:
        if len(data) % 8:
            data += b"\x00" * (8 - (len(data) % 8))
        data_offsets.append(data_start + len(data))
        data += content
    total = data_start + len(data)
    image = bytearray(total)
    struct.pack_into(
        "<8sIIIIII",
        image,
        0,
        MAGIC,
        1,
        count,
        HEADER_SIZE,
        data_start,
        total,
        0,
    )
    for index, (name, content) in enumerate(files):
        offset = HEADER_SIZE + index * ENTRY_SIZE
        raw = name.encode("utf-8")
        struct.pack_into(
            "<IHHIIQ",
            image,
            offset,
            name_offsets[index],
            len(raw),
            0,
            data_offsets[index],
            len(content),
            0,
        )
    image[entries_end:entries_end + len(name_bytes)] = name_bytes
    image[data_start:total] = data
    return bytes(image)


def entry_offset(index: int) -> int:
    return HEADER_SIZE + index * ENTRY_SIZE


def make_broken(good: bytes) -> list[tuple[str, str, bytes]]:
    data_offset = u32(good, 20)
    count = u32(good, 12)
    entries_end = HEADER_SIZE + count * ENTRY_SIZE
    first_name_offset = u32(good, entry_offset(0))
    first_name_len = struct.unpack_from("<H", good, entry_offset(0) + 4)[0]
    first_data_offset = u32(good, entry_offset(0) + 8)
    first_data_len = u32(good, entry_offset(0) + 12)

    cases: list[tuple[str, str, bytes]] = []

    def mutate(name: str, expected: str, change) -> None:
        buf = bytearray(good)
        change(buf)
        cases.append((name, expected, bytes(buf)))

    mutate("bad-magic", "bad-magic", lambda b: b.__setitem__(0, ord("X")))
    mutate("bad-version", "bad-version", lambda b: put_u32(b, 8, 2))
    cases.append(("truncated-header", "truncated-header", good[:16]))
    mutate("reserved-nonzero", "reserved-nonzero", lambda b: put_u32(b, 28, 1))
    mutate("bad-entries-offset", "bad-entries-offset", lambda b: put_u32(b, 16, 0))
    mutate("bad-file-count", "bad-file-count", lambda b: put_u32(b, 12, 0))
    mutate(
        "bad-data-offset",
        "bad-data-offset",
        lambda b: put_u32(b, 20, entries_end - 1),
    )
    mutate("bad-total-size", "bad-total-size", lambda b: put_u32(b, 24, len(good) + 1))
    mutate(
        "entry-reserved-nonzero",
        "entry-reserved-nonzero",
        lambda b: put_u64(b, entry_offset(0) + 16, 1),
    )
    mutate(
        "flags-nonzero",
        "flags-nonzero",
        lambda b: put_u16(b, entry_offset(0) + 6, 1),
    )
    mutate("name-empty", "name-empty", lambda b: put_u16(b, entry_offset(0) + 4, 0))
    mutate(
        "name-too-long",
        "name-too-long",
        lambda b: put_u16(b, entry_offset(0) + 4, MAX_NAME + 1),
    )
    mutate(
        "name-out-of-range",
        "name-out-of-range",
        lambda b: put_u32(b, entry_offset(0), data_offset),
    )
    mutate(
        "data-before-area",
        "data-before-area",
        lambda b: put_u32(b, entry_offset(0) + 8, 0),
    )
    mutate(
        "data-out-of-range",
        "data-out-of-range",
        lambda b: put_u32(b, entry_offset(0) + 12, 0xFFFFFFFF),
    )
    mutate(
        "name-invalid-utf8",
        "name-invalid-utf8",
        lambda b: b.__setitem__(first_name_offset, 0xFF),
    )
    mutate(
        "name-slash",
        "name-slash",
        lambda b: b.__setitem__(first_name_offset, ord("/")),
    )
    mutate(
        "name-dotdot",
        "name-dotdot",
        lambda b: (
            put_u16(b, entry_offset(0) + 4, 2),
            b.__setitem__(first_name_offset, ord(".")),
            b.__setitem__(first_name_offset + 1, ord(".")),
        ),
    )
    mutate(
        "name-duplicate",
        "name-duplicate",
        lambda b: (
            put_u32(b, entry_offset(1), first_name_offset),
            put_u16(b, entry_offset(1) + 4, first_name_len),
        ),
    )
    mutate(
        "data-overlap",
        "data-overlap",
        lambda b: (
            put_u32(b, entry_offset(1) + 8, first_data_offset),
            put_u32(b, entry_offset(1) + 12, first_data_len),
        ),
    )
    mutate(
        "name-nul",
        "name-nul",
        lambda b: b.__setitem__(first_name_offset, 0),
    )
    return cases


def write_bad_pack(path: Path, manifest: Path, cases: list[tuple[str, str, bytes]]) -> None:
    out = bytearray()
    out += PACK_MAGIC
    out += struct.pack("<I", len(cases))
    lines = []
    for name, expected, data in cases:
        name_b = name.encode("ascii")
        expected_b = expected.encode("ascii")
        if len(name_b) > 255 or len(expected_b) > 255:
            raise ValueError("fixture name or expectation too long")
        out += struct.pack("<IBBH", len(data), len(name_b), len(expected_b), 0)
        out += name_b
        out += expected_b
        out += data
        lines.append(f"{name} {expected}")
    path.write_bytes(bytes(out))
    manifest.write_text("\n".join(lines) + "\n", encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--source-dir", default="user/ramfs")
    parser.add_argument("--out", default="build/user/ramfs.img")
    parser.add_argument("--hash-out", default="build/user/ramfs_hashes.txt")
    parser.add_argument("--bad-pack", default="build/user/ramfs_bad.pack")
    parser.add_argument("--bad-manifest", default="build/user/ramfs_bad_manifest.txt")
    args = parser.parse_args()

    source = Path(args.source_dir)
    if not source.is_dir():
        print(f"error: source directory not found: {source}", file=sys.stderr)
        return 2
    files = []
    for path in sorted(source.iterdir(), key=lambda p: p.name):
        if path.is_file():
            files.append((path.name, path.read_bytes()))
    if not files:
        print(f"error: no files in {source}", file=sys.stderr)
        return 2
    good = build_image(files)
    Path(args.out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out).write_bytes(good)
    lines = [f"{name} {len(content)} 0x{fnv1a64(content):016x}" for name, content in files]
    Path(args.hash_out).parent.mkdir(parents=True, exist_ok=True)
    Path(args.hash_out).write_text("\n".join(lines) + "\n", encoding="utf-8")
    cases = make_broken(good)
    write_bad_pack(Path(args.bad_pack), Path(args.bad_manifest), cases)
    print(f"ramfs image: {args.out} bytes={len(good)} files={len(files)}")
    for line in lines:
        print(f"  {line}")
    print(f"ramfs bad pack: {args.bad_pack} fixtures={len(cases)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
