#!/usr/bin/env python3
"""Generate malformed ELF64 fixtures for the Milestone 2B loader gate.

Every fixture is a copy of the valid embedded user ELF with one deliberate
defect (or a small structural change) that the kernel loader must refuse with
the expected stable reason code. The same records are written as individual
.elf files for inspection and packed into build/user/malformed.pack for the
kernel gate image.

Pack format (all integers little-endian):
  magic       8 bytes  b"M2BFIX1\\0"
  count       u32
  repeated count times:
    data_len   u32
    name_len   u8
    expected_len u8
    reserved   u16 (0)
    name       name_len bytes (ASCII reason-case name)
    expected   expected_len bytes (ASCII stable reason code)
    data       data_len bytes (the broken ELF image)
"""

from __future__ import annotations

import argparse
import os
import struct
import sys

MAGIC = b"M2BFIX1\x00"
PHDR_SIZE = 56
PT_NULL = 0
PT_LOAD = 1
PT_DYNAMIC = 2
PT_INTERP = 3
PF_X = 1
PF_W = 2
PF_R = 4
MAX_PROGRAM_HEADERS = 32
MAX_LOAD_SEGMENTS = 8


def _u16(data: bytes, offset: int) -> int:
    return struct.unpack_from("<H", data, offset)[0]


def _u32(data: bytes, offset: int) -> int:
    return struct.unpack_from("<I", data, offset)[0]


def _u64(data: bytes, offset: int) -> int:
    return struct.unpack_from("<Q", data, offset)[0]


def _put_u16(buf: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<H", buf, offset, value & 0xFFFF)


def _put_u32(buf: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<I", buf, offset, value & 0xFFFFFFFF)


def _put_u64(buf: bytearray, offset: int, value: int) -> None:
    struct.pack_into("<Q", buf, offset, value & 0xFFFFFFFFFFFFFFFF)


class BaseElf:
    """Minimal independent view of the valid base ELF used by the generator."""

    def __init__(self, data: bytes) -> None:
        if len(data) < 64 or data[:4] != b"\x7fELF":
            raise ValueError("base is not an ELF file")
        if data[4] != 2 or data[5] != 1:
            raise ValueError("base is not little-endian ELF64")
        self.data = data
        self.e_type = _u16(data, 16)
        self.e_machine = _u16(data, 18)
        self.e_phoff = _u64(data, 32)
        self.e_ehsize = _u16(data, 52)
        self.e_phentsize = _u16(data, 54)
        self.e_phnum = _u16(data, 56)
        self.e_shentsize = _u16(data, 58)
        self.e_shnum = _u16(data, 60)
        if self.e_type != 2 or self.e_machine != 62:
            raise ValueError("base must be static ET_EXEC x86_64")
        if self.e_phentsize != PHDR_SIZE:
            raise ValueError("base has an unexpected program header size")
        if self.e_phoff + self.e_phnum * PHDR_SIZE > len(data):
            raise ValueError("base program header table is outside the file")
        self.phdrs = [self.phdr(index) for index in range(self.e_phnum)]
        self.loads = [p for p in self.phdrs if p["type"] == PT_LOAD]
        if not self.loads:
            raise ValueError("base has no PT_LOAD segments")

    def phdr(self, index: int) -> dict[str, int]:
        offset = self.e_phoff + index * PHDR_SIZE
        fields = struct.unpack_from("<IIQQQQQQ", self.data, offset)
        return {
            "offset_in_file": offset,
            "type": fields[0],
            "flags": fields[1],
            "p_offset": fields[2],
            "vaddr": fields[3],
            "paddr": fields[4],
            "filesz": fields[5],
            "memsz": fields[6],
            "align": fields[7],
        }


def _set_ph_field(buf: bytearray, phoff: int, phentsize: int, index: int, field: str, value: int) -> None:
    field_offsets = {
        "type": (0, "<I"),
        "flags": (4, "<I"),
        "p_offset": (8, "<Q"),
        "vaddr": (16, "<Q"),
        "paddr": (24, "<Q"),
        "filesz": (32, "<Q"),
        "memsz": (40, "<Q"),
        "align": (48, "<Q"),
    }
    relative, fmt = field_offsets[field]
    struct.pack_into(fmt, buf, phoff + index * phentsize + relative, value)


def build_fixtures(base: bytes) -> list[tuple[str, str, bytes]]:
    elf = BaseElf(base)
    phoff = elf.e_phoff
    phent = elf.e_phentsize

    def empty() -> bytearray:
        return bytearray(base)

    def set_ph(buf: bytearray, index: int, field: str, value: int) -> None:
        _set_ph_field(buf, phoff, phent, index, field, value)

    def ph(index: int, field: str) -> int:
        return elf.phdrs[index][field]

    cases: list[tuple[str, str, bytearray]] = []

    def add(name: str, expected: str, buf: bytearray | bytes) -> None:
        cases.append((name, expected, bytearray(buf)))

    # --- ELF header identity and fixed sizes --------------------------------
    b = empty(); b[0] = 0x00
    add("bad-magic", "bad-magic", b)
    b = empty(); b[4] = 1
    add("bad-class", "bad-class", b)
    b = empty(); b[5] = 2
    add("bad-data", "bad-data", b)
    b = empty(); b[6] = 0
    add("bad-ident-version", "bad-version", b)
    b = empty(); _put_u32(b, 20, 2)
    add("bad-file-version", "bad-version", b)
    b = empty(); _put_u16(b, 18, 3)
    add("bad-machine", "bad-machine", b)
    b = empty(); _put_u16(b, 16, 3)
    add("bad-type-pie", "bad-type", b)
    b = empty(); _put_u16(b, 52, 63)
    add("bad-ehsize", "bad-ehsize", b)
    b = empty(); _put_u16(b, 54, 55)
    add("bad-phentsize", "bad-phentsize", b)
    if elf.e_shnum != 0:
        b = empty(); _put_u16(b, 58, 63)
        add("bad-shentsize", "bad-shentsize", b)
    b = empty(); _put_u16(b, 60, 0); _put_u16(b, 58, 63)
    add("bad-shentsize-noshdr", "bad-shentsize", b)
    add("file-too-small", "file-too-small", base[:32])

    # --- Program header table bounds and arithmetic -------------------------
    b = empty(); _put_u64(b, 32, len(base) - 40)
    add("phdr-table-outside", "phdr-table-out-of-file", b)
    b = empty(); _put_u64(b, 32, 0xFFFF_FFFF_FFFF_FFF0)
    add("phdr-table-overflow", "phdr-table-overflow", b)
    b = empty(); _put_u16(b, 56, MAX_PROGRAM_HEADERS + 1)
    add("too-many-phdrs", "too-many-program-headers", b)

    b = empty()
    for index in range(elf.e_phnum):
        set_ph(b, index, "type", PT_NULL)
    add("no-load-segments", "no-load-segments", b)

    # Nine valid, non-overlapping PT_LOAD headers; the ninth exceeds the limit.
    b = empty()
    appended = 0
    base_loads = len(elf.loads)
    needed = MAX_LOAD_SEGMENTS + 1 - base_loads
    if needed > 0:
        # Use the free header space before the first segment's file content.
        first_segment_offset = min(p["p_offset"] for p in elf.loads if p["p_offset"] > 0)
        if phoff + (elf.e_phnum + needed) * phent > first_segment_offset:
            raise ValueError("not enough header space for the too-many-segments fixture")
        next_vaddr = 0x0050_0000
        for extra in range(needed):
            index = elf.e_phnum + extra
            value = bytearray(phent)
            struct.pack_into(
                "<IIQQQQQQ", value, 0,
                PT_LOAD, PF_R, 0, next_vaddr + extra * 0x2000, next_vaddr + extra * 0x2000,
                0, 0x1000, 0x1000,
            )
            start = phoff + index * phent
            b[start:start + phent] = value
            appended += 1
        new_count = elf.e_phnum + appended
        _put_u16(b, 56, new_count)
    add("too-many-segments", "too-many-segments", b)

    # --- PT_LOAD segment rules ----------------------------------------------
    first = 0  # linker script puts .text first

    b = empty()
    set_ph(b, first, "p_offset", len(base) - 0x20)
    set_ph(b, first, "filesz", 0x40)
    set_ph(b, first, "memsz", max(ph(first, "memsz"), 0x40))
    add("segment-outside-file", "segment-outside-file", b)

    b = empty()
    set_ph(b, first, "p_offset", 0xFFFF_FFFF_FFFF_FFF0)
    set_ph(b, first, "filesz", 0x20)
    set_ph(b, first, "memsz", max(ph(first, "memsz"), 0x20))
    add("segment-offset-overflow", "segment-offset-overflow", b)

    b = empty()
    set_ph(b, first, "vaddr", 0xFFFF_FFFF_FFFF_FF00)
    set_ph(b, first, "p_offset", 0x1000)
    set_ph(b, first, "filesz", 0)
    set_ph(b, first, "memsz", 0x200)
    add("segment-vaddr-overflow", "segment-vaddr-overflow", b)

    b = empty()
    set_ph(b, first, "vaddr", 0x0000_7FFF_FFFF_F000)
    set_ph(b, first, "p_offset", 0)
    set_ph(b, first, "filesz", 0)
    set_ph(b, first, "memsz", 0x2000)
    set_ph(b, first, "align", 0x1000)
    add("segment-outside-user", "segment-outside-user-half", b)

    b = empty()
    set_ph(b, first, "filesz", ph(first, "memsz") + 1)
    add("segment-filesz-gt-memsz", "segment-filesz-gt-memsz", b)

    b = empty()
    set_ph(b, first, "align", 3)
    add("segment-align-not-power2", "segment-bad-alignment", b)

    b = empty()
    set_ph(b, first, "align", 0x20_0000)
    add("segment-align-mismatch", "segment-bad-alignment", b)

    b = empty()
    second = 1
    set_ph(b, second, "vaddr", ph(first, "vaddr") & ~0xFFF)
    set_ph(b, second, "p_offset", ph(second, "p_offset") & ~0xFFF)
    set_ph(b, second, "align", 0x1000)
    add("segment-overlap", "segment-overlap", b)

    b = empty()
    set_ph(b, first, "vaddr", 0x007F_0000)
    set_ph(b, first, "align", 0x1000)
    add("segment-overlaps-stack", "overlaps-user-stack", b)

    b = empty()
    set_ph(b, first, "vaddr", 0x007E_E000)
    set_ph(b, first, "align", 0x1000)
    add("segment-overlaps-arg", "overlaps-user-stack", b)

    b = empty()
    set_ph(b, first, "flags", PF_R | PF_W | PF_X)
    add("segment-wx", "segment-wx", b)

    b = empty()
    set_ph(b, first, "flags", PF_X)
    add("segment-invalid-flags", "segment-invalid-flags", b)

    b = empty()
    set_ph(b, first, "flags", PF_R | 0x10)
    add("segment-flags-extra", "segment-invalid-flags", b)

    b = empty()
    set_ph(b, first, "filesz", 0)
    set_ph(b, first, "memsz", 0)
    add("segment-empty", "segment-empty", b)

    b = empty()
    set_ph(b, first, "memsz", 0x81_000)
    add("too-many-total-bytes", "too-many-total-bytes", b)

    # --- Static-only program header types -----------------------------------
    last = elf.e_phnum - 1
    b = empty()
    set_ph(b, last, "type", PT_INTERP)
    add("pt-interp", "pt-interp", b)
    b = empty()
    set_ph(b, last, "type", PT_DYNAMIC)
    add("pt-dynamic", "pt-dynamic", b)

    # --- Entry point ---------------------------------------------------------
    non_exec = next(p for p in elf.loads if (p["flags"] & PF_X) == 0 and p["memsz"] > 0)
    b = empty()
    _put_u64(b, 24, non_exec["vaddr"])
    add("entry-not-executable", "entry-not-executable", b)
    b = empty()
    _put_u64(b, 24, 0x0070_0000)
    add("entry-outside-segments", "entry-outside-segments", b)

    return [(name, expected, bytes(data)) for name, expected, data in cases]


def write_pack(fixtures: list[tuple[str, str, bytes]], path: str) -> None:
    out = bytearray(MAGIC)
    out += struct.pack("<I", len(fixtures))
    for name, expected, data in fixtures:
        name_b = name.encode("ascii")
        expected_b = expected.encode("ascii")
        if len(name_b) > 255 or len(expected_b) > 255:
            raise ValueError("fixture name or expected code is too long")
        out += struct.pack("<IBBH", len(data), len(name_b), len(expected_b), 0)
        out += name_b
        out += expected_b
        out += data
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(out)


def parse_pack(path: str) -> list[tuple[str, str, bytes]]:
    with open(path, "rb") as handle:
        data = handle.read()
    if len(data) < 12 or data[:8] != MAGIC:
        raise ValueError("bad malformed fixture pack magic")
    count = struct.unpack_from("<I", data, 8)[0]
    pos = 12
    fixtures: list[tuple[str, str, bytes]] = []
    for _ in range(count):
        if pos + 8 > len(data):
            raise ValueError("truncated fixture record header")
        data_len, name_len, expected_len, reserved = struct.unpack_from("<IBBH", data, pos)
        pos += 8
        if reserved != 0:
            raise ValueError("nonzero fixture record reserved field")
        if pos + name_len + expected_len + data_len > len(data):
            raise ValueError("truncated fixture record payload")
        name = data[pos:pos + name_len].decode("ascii")
        pos += name_len
        expected = data[pos:pos + expected_len].decode("ascii")
        pos += expected_len
        payload = data[pos:pos + data_len]
        pos += data_len
        fixtures.append((name, expected, payload))
    if pos != len(data):
        raise ValueError("trailing bytes in fixture pack")
    return fixtures


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", required=True, help="valid embedded user ELF")
    parser.add_argument("--out-dir", required=True, help="directory for individual broken .elf files")
    parser.add_argument("--pack", required=True, help="output pack embedded in the M2B gate kernel")
    args = parser.parse_args()

    with open(args.base, "rb") as handle:
        base = handle.read()
    fixtures = build_fixtures(base)
    os.makedirs(args.out_dir, exist_ok=True)
    for index, (name, expected, data) in enumerate(fixtures):
        path = os.path.join(args.out_dir, f"{index:02d}-{name}.elf")
        with open(path, "wb") as handle:
            handle.write(data)
    write_pack(fixtures, args.pack)
    print(f"malformed ELF fixtures: {len(fixtures)} written to {args.out_dir} and {args.pack}")
    for name, expected, data in fixtures:
        print(f"  {name:28} expected={expected:28} bytes={len(data)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
