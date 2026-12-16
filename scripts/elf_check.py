#!/usr/bin/env python3
"""Independent host-side ELF64 parser and kernel-log checker for Milestone 2B.

This script does not use any kernel code. It parses each supplied embedded ELF
on its own from disk, derives its PT_LOAD page ranges and permissions, and
compares every `FORGEFRAME: m2b load` / `m2b segment` line in a serial log with
the parsed file: entry, file size, segment count, total pages, and each
segment's offset, vaddr, page range, sizes, flags and permission string.

With `--static-elf PATH` it checks static user ELFs instead: no PT_DYNAMIC
program header or dynamic/relocation sections, and every `.got` entry points
into a mapped PT_LOAD segment of the same ELF while `.got` itself stays in a
read-only PT_LOAD segment.
"""

from __future__ import annotations

import argparse
import os
import re
import struct
import sys
from dataclasses import dataclass, field

PT_LOAD = 1
PT_DYNAMIC = 2
SHT_RELA = 4
SHT_DYNAMIC = 6
SHT_REL = 9
PF_X = 1
PF_W = 2
PF_R = 4
PAGE_SIZE = 4096


@dataclass
class ExpectedSegment:
    index: int
    flags: int
    perms: str
    offset: int
    vaddr: int
    filesz: int
    memsz: int
    page_start: int
    page_end: int
    pages: int


@dataclass
class ExpectedElf:
    label: str
    path: str
    data_len: int
    entry: int
    segments: list[ExpectedSegment] = field(default_factory=list)
    sections: dict[str, dict[str, int]] = field(default_factory=dict)
    program_types: list[int] = field(default_factory=list)


def _cstring(blob: bytes, offset: int) -> str:
    if offset < 0 or offset >= len(blob):
        return ""
    end = blob.find(b"\x00", offset)
    if end < 0:
        end = len(blob)
    return blob[offset:end].decode("utf-8", errors="replace")


def _parse_sections(data: bytes) -> dict[str, dict[str, int]]:
    if len(data) < 64:
        return {}
    shoff = struct.unpack_from("<Q", data, 40)[0]
    shentsize = struct.unpack_from("<H", data, 58)[0]
    shnum = struct.unpack_from("<H", data, 60)[0]
    shstrndx = struct.unpack_from("<H", data, 62)[0]
    if shoff == 0 or shnum == 0 or shentsize != 64:
        return {}
    if shoff + shnum * 64 > len(data) or shstrndx >= shnum:
        return {}
    shstr_header = shoff + shstrndx * 64
    shstr_offset = struct.unpack_from("<Q", data, shstr_header + 24)[0]
    shstr_size = struct.unpack_from("<Q", data, shstr_header + 32)[0]
    if shstr_offset + shstr_size > len(data):
        return {}
    names = data[shstr_offset:shstr_offset + shstr_size]
    sections: dict[str, dict[str, int]] = {}
    for index in range(shnum):
        header = shoff + index * 64
        name_index, section_type, flags, addr, offset, size = struct.unpack_from(
            "<IIQQQQ", data, header
        )
        name = _cstring(names, name_index)
        if name:
            sections[name] = {
                "addr": addr,
                "offset": offset,
                "size": size,
                "flags": flags,
                "type": section_type,
            }
    return sections


def load_elf(label: str, path: str) -> ExpectedElf:
    with open(path, "rb") as handle:
        data = handle.read()
    if len(data) < 64 or data[:4] != b"\x7fELF":
        raise ValueError(f"{path}: not an ELF file")
    if data[4] != 2 or data[5] != 1 or data[6] != 1:
        raise ValueError(f"{path}: not little-endian ELF64 version 1")
    e_type, e_machine, e_version = struct.unpack_from("<HHI", data, 16)
    if (e_type, e_machine, e_version) != (2, 62, 1):
        raise ValueError(f"{path}: not static ET_EXEC x86_64 version 1")
    e_entry, e_phoff = struct.unpack_from("<QQ", data, 24)
    e_ehsize, e_phentsize, e_phnum = struct.unpack_from("<HHH", data, 52)
    if e_ehsize != 64 or e_phentsize != 56:
        raise ValueError(f"{path}: unexpected ELF64 header sizes")
    if e_phoff + e_phnum * e_phentsize > len(data):
        raise ValueError(f"{path}: program header table outside file")
    segments: list[ExpectedSegment] = []
    program_types: list[int] = []
    for index in range(e_phnum):
        fields = struct.unpack_from(
            "<IIQQQQQQ", data, e_phoff + index * e_phentsize
        )
        p_type, p_flags, p_offset, p_vaddr, _p_paddr, p_filesz, p_memsz, _p_align = fields
        program_types.append(p_type)
        if p_type != PT_LOAD:
            continue
        write = bool(p_flags & PF_W)
        execute = bool(p_flags & PF_X)
        if write and execute:
            raise ValueError(f"{path}: writable and executable PT_LOAD segment")
        if not (p_flags & PF_R):
            raise ValueError(f"{path}: PT_LOAD segment is not readable")
        perms = (
            ("r" if p_flags & PF_R else "-")
            + ("w" if write else "-")
            + ("x" if execute else "-")
        )
        end = p_vaddr + p_memsz
        page_start = p_vaddr & ~(PAGE_SIZE - 1)
        page_end = (end + PAGE_SIZE - 1) & ~(PAGE_SIZE - 1)
        pages = (page_end - page_start) // PAGE_SIZE
        segments.append(
            ExpectedSegment(
                index=len(segments),
                flags=p_flags,
                perms=perms,
                offset=p_offset,
                vaddr=p_vaddr,
                filesz=p_filesz,
                memsz=p_memsz,
                page_start=page_start,
                page_end=page_end,
                pages=pages,
            )
        )
    if not segments:
        raise ValueError(f"{path}: no PT_LOAD segments")
    return ExpectedElf(
        label=label,
        path=path,
        data_len=len(data),
        entry=e_entry,
        segments=segments,
        sections=_parse_sections(data),
        program_types=program_types,
    )


def check_static_user_elf(label: str, path: str) -> tuple[list[str], int]:
    """Return failures and GOT-entry count for one static user ELF."""
    try:
        elf = load_elf(label, path)
    except (OSError, ValueError) as error:
        return [f"{label}: {error}"], 0
    try:
        with open(path, "rb") as handle:
            data = handle.read()
    except OSError as error:
        return [f"{label}: {error}"], 0
    prefix = f"{label}"
    failures: list[str] = []
    if PT_DYNAMIC in elf.program_types:
        failures.append(f"{prefix}: has a PT_DYNAMIC program header")
    dynamic_names = {
        ".dynamic",
        ".dynsym",
        ".dynstr",
        ".rel.dyn",
        ".rel.plt",
        ".rela.dyn",
        ".rela.plt",
    }
    for name, section in elf.sections.items():
        if section["type"] in (SHT_DYNAMIC, SHT_REL, SHT_RELA):
            failures.append(
                f"{prefix}: has dynamic/relocation section {name} "
                f"(type={section['type']})"
            )
        elif name in dynamic_names or name.startswith((".rel.", ".rela.")):
            failures.append(f"{prefix}: has dynamic/relocation section {name}")
    got = elf.sections.get(".got")
    entries = 0
    if got is not None:
        addr = got["addr"]
        offset = got["offset"]
        size = got["size"]
        if size == 0 or size % 8 != 0:
            failures.append(
                f"{prefix}: .got size {size} is not a positive multiple of 8"
            )
        if offset + size > len(data):
            failures.append(f"{prefix}: .got extends past the end of the file")
        else:
            hosts = [
                segment
                for segment in elf.segments
                if segment.vaddr <= addr and addr + size <= segment.vaddr + segment.filesz
            ]
            if not hosts:
                failures.append(
                    f"{prefix}: .got [0x{addr:x}, 0x{addr + size:x}) is not wholly "
                    "inside a file-backed PT_LOAD segment"
                )
            elif not any(
                (segment.flags & PF_R)
                and not (segment.flags & PF_W)
                and not (segment.flags & PF_X)
                for segment in hosts
            ):
                failures.append(
                    f"{prefix}: .got is not in a read-only, non-executable PT_LOAD segment"
                )
            usable = size - (size % 8)
            for index in range(0, usable, 8):
                entry = struct.unpack_from("<Q", data, offset + index)[0]
                entries += 1
                if entry == 0:
                    failures.append(f"{prefix}: .got[{index // 8}] is zero")
                elif not any(
                    segment.vaddr <= entry < segment.vaddr + segment.memsz
                    for segment in elf.segments
                ):
                    failures.append(
                        f"{prefix}: .got[{index // 8}]=0x{entry:016x} is outside "
                        "every mapped PT_LOAD segment of the same ELF"
                    )
    return failures, entries


LOAD_RE = re.compile(
    r"^FORGEFRAME: m2b load pid=(\d+) name=([a-z0-9-]+) elf=([a-z0-9.-]+) "
    r"entry=0x([0-9a-f]{16}) bytes=(\d+) segments=(\d+) pages=(\d+)$"
)
SEGMENT_RE = re.compile(
    r"^FORGEFRAME: m2b segment pid=(\d+) elf=([a-z0-9.-]+) index=(\d+) "
    r"flags=0x([0-9a-f]+) perms=([r-][w-][x-]) offset=0x([0-9a-f]+) "
    r"vaddr=0x([0-9a-f]{16}) map-start=0x([0-9a-f]{16}) "
    r"map-end=0x([0-9a-f]{16}) filesz=(\d+) memsz=(\d+) pages=(\d+)$"
)


def check_log_text(
    text: str, specs: dict[str, str]
) -> tuple[list[str], dict[str, int], dict[str, int]]:
    """Return failures, summary counts, and per-ELF load counts."""
    failures: list[str] = []
    expected = {label: load_elf(label, path) for label, path in specs.items()}
    loads: list[dict[str, object]] = []
    segments_by_key: dict[tuple[int, str], list[dict[str, object]]] = {}

    for line_number, line in enumerate(text.splitlines(), start=1):
        line = line.rstrip("\r")
        match = LOAD_RE.match(line)
        if match:
            loads.append(
                {
                    "line": line_number,
                    "pid": int(match.group(1)),
                    "name": match.group(2),
                    "elf": match.group(3),
                    "entry": int(match.group(4), 16),
                    "bytes": int(match.group(5)),
                    "segments": int(match.group(6)),
                    "pages": int(match.group(7)),
                }
            )
            continue
        match = SEGMENT_RE.match(line)
        if match:
            pid = int(match.group(1))
            elf = match.group(2)
            segments_by_key.setdefault((pid, elf), []).append(
                {
                    "line": line_number,
                    "pid": pid,
                    "elf": elf,
                    "index": int(match.group(3)),
                    "flags": int(match.group(4), 16),
                    "perms": match.group(5),
                    "offset": int(match.group(6), 16),
                    "vaddr": int(match.group(7), 16),
                    "map_start": int(match.group(8), 16),
                    "map_end": int(match.group(9), 16),
                    "filesz": int(match.group(10)),
                    "memsz": int(match.group(11)),
                    "pages": int(match.group(12)),
                }
            )

    used_keys: set[tuple[int, str]] = set()
    loaded_labels: set[str] = set()
    load_counts: dict[str, int] = {label: 0 for label in specs}
    checked_segments = 0
    for load in loads:
        pid = int(load["pid"])
        label = str(load["elf"])
        key = (pid, label)
        if label not in expected:
            failures.append(f"line {load['line']}: load of unknown embedded ELF {label}")
            continue
        if key in used_keys:
            failures.append(f"line {load['line']}: duplicate load for pid={pid} elf={label}")
            continue
        used_keys.add(key)
        loaded_labels.add(label)
        load_counts[label] += 1
        elf = expected[label]
        if int(load["entry"]) != elf.entry:
            failures.append(
                f"line {load['line']}: pid={pid} entry 0x{int(load['entry']):x} != ELF 0x{elf.entry:x}"
            )
        if int(load["bytes"]) != elf.data_len:
            failures.append(
                f"line {load['line']}: pid={pid} bytes {load['bytes']} != ELF file {elf.data_len}"
            )
        expected_pages = sum(segment.pages for segment in elf.segments)
        if int(load["pages"]) != expected_pages:
            failures.append(
                f"line {load['line']}: pid={pid} total pages {load['pages']} != ELF {expected_pages}"
            )
        if int(load["segments"]) != len(elf.segments):
            failures.append(
                f"line {load['line']}: pid={pid} segments {load['segments']} != ELF {len(elf.segments)}"
            )
        got_segments = sorted(
            segments_by_key.get(key, []), key=lambda item: int(item["index"])
        )
        if len(got_segments) != len(elf.segments):
            failures.append(
                f"line {load['line']}: pid={pid} logged {len(got_segments)} segment line(s), "
                f"ELF has {len(elf.segments)}"
            )
            continue
        for expected_segment, got in zip(elf.segments, got_segments):
            checked_segments += 1
            comparisons = (
                ("index", expected_segment.index, int(got["index"])),
                ("flags", expected_segment.flags, int(got["flags"])),
                ("offset", expected_segment.offset, int(got["offset"])),
                ("vaddr", expected_segment.vaddr, int(got["vaddr"])),
                ("map-start", expected_segment.page_start, int(got["map_start"])),
                ("map-end", expected_segment.page_end, int(got["map_end"])),
                ("filesz", expected_segment.filesz, int(got["filesz"])),
                ("memsz", expected_segment.memsz, int(got["memsz"])),
                ("pages", expected_segment.pages, int(got["pages"])),
            )
            for name, want, have in comparisons:
                if want != have:
                    fmt = (lambda value: f"0x{value:x}") if isinstance(want, int) and name in {
                        "offset", "vaddr", "map-start", "map-end", "flags"
                    } else str
                    failures.append(
                        f"pid={pid} elf={label} segment={expected_segment.index}: "
                        f"{name} logged {fmt(have)} != ELF {fmt(want)}"
                    )
            if got["perms"] != expected_segment.perms:
                failures.append(
                    f"pid={pid} elf={label} segment={expected_segment.index}: "
                    f"perms logged {got['perms']} != ELF {expected_segment.perms}"
                )

    for key, segments in segments_by_key.items():
        if key not in used_keys:
            failures.append(
                f"line {segments[0]['line']}: segment line(s) without a load line for pid={key[0]} elf={key[1]}"
            )
    for label, elf in expected.items():
        if label not in loaded_labels:
            failures.append(f"embedded ELF {label} ({elf.path}) was never loaded in the log")
        elif load_counts.get(label, 0) == 0:
            failures.append(f"embedded ELF {label} was never loaded")

    summary = {
        "loads": len(loads),
        "segments": checked_segments,
        "elfs": len(expected),
    }
    return failures, summary, load_counts


def check_static_elfs(paths: list[str]) -> int:
    print("host static ELF check")
    failures: list[str] = []
    total_entries = 0
    got_elfs = 0
    for path in paths:
        label = os.path.basename(path)
        problems, entries = check_static_user_elf(label, path)
        total_entries += entries
        if entries:
            got_elfs += 1
        if problems:
            failures.extend(problems)
            for problem in problems:
                print(f"  [FAIL] {problem}")
        else:
            print(
                f"  ok     {path}: static ET_EXEC, no dynamic relocations, "
                f"got_entries={entries}"
            )
    if failures:
        print(f"HOST STATIC ELF CHECK: FAIL ({len(failures)} failed check(s))")
        return 1
    print(
        f"HOST STATIC ELF CHECK: PASS (elfs={len(paths)}, "
        f"got_elfs={got_elfs}, got_entries={total_entries})"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--log")
    parser.add_argument(
        "--elf",
        action="append",
        default=[],
        metavar="LABEL=PATH",
        help="embedded ELF label used in kernel logs and its host file path",
    )
    parser.add_argument(
        "--static-elf",
        action="append",
        default=[],
        metavar="PATH",
        help="check one static user ELF for dynamic relocations and mapped GOT entries",
    )
    args = parser.parse_args()
    status = 0
    if args.static_elf:
        status = check_static_elfs(args.static_elf)
        if status != 0:
            return status
    if not args.log and not args.elf:
        if args.static_elf:
            return 0
        print(
            "error: --log and --elf are required unless --static-elf is used",
            file=sys.stderr,
        )
        return 2
    if not args.log or not args.elf:
        print("error: --log and --elf must be given together", file=sys.stderr)
        return 2
    specs: dict[str, str] = {}
    for item in args.elf:
        if "=" not in item:
            print(f"error: --elf expects LABEL=PATH, got {item!r}", file=sys.stderr)
            return 2
        label, path = item.split("=", 1)
        if not label or not os.path.isfile(path):
            print(f"error: invalid ELF spec {item!r}", file=sys.stderr)
            return 2
        specs[label] = path
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: log not found: {args.log}", file=sys.stderr)
        return 2
    try:
        parsed = {label: load_elf(label, path) for label, path in specs.items()}
    except ValueError as error:
        print(f"[FAIL] {error}")
        print("HOST ELF CHECK: FAIL")
        return 1
    print("host ELF check")
    for label, elf in parsed.items():
        print(
            f"  parsed  {label}: file={elf.path} bytes={elf.data_len} "
            f"entry=0x{elf.entry:x} segments={len(elf.segments)} "
            f"pages={sum(segment.pages for segment in elf.segments)}"
        )
    failures, summary, load_counts = check_log_text(text, specs)
    for label, count in load_counts.items():
        print(f"  loads   {label}: {count}")
    for failure in failures:
        print(f"  [FAIL] {failure}")
    print(
        f"  checked loads={summary['loads']} segments={summary['segments']} "
        f"elfs={summary['elfs']}"
    )
    if failures:
        print(f"HOST ELF CHECK: FAIL ({len(failures)} failed check(s))")
        return 1
    print(
        f"HOST ELF CHECK: PASS (loads={summary['loads']} "
        f"segments={summary['segments']} elfs={summary['elfs']})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
