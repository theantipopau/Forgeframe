#!/usr/bin/env python3
"""Extract a flat binary from a linked static ELF at a fixed lower-half base.

The M2A user program is linked at a fixed address (default 0x400000) with no
writable segment and no bss. This script validates that layout and writes the
raw bytes that the kernel embeds and maps as the user code region.
"""

from __future__ import annotations

import argparse
import os
import struct
import sys

PT_LOAD = 1
PF_W = 2
PF_X = 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--elf", required=True)
    parser.add_argument("--base", default="0x400000")
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    base = int(args.base, 0)

    with open(args.elf, "rb") as handle:
        data = handle.read()
    if len(data) < 64 or data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        print(f"error: {args.elf} is not a little-endian ELF64 file", file=sys.stderr)
        return 2
    e_entry, e_phoff = struct.unpack_from("<QQ", data, 24)
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 54)
    segments = []
    for index in range(e_phnum):
        offset = e_phoff + index * e_phentsize
        p_type, p_flags, p_offset, p_vaddr, p_paddr, p_filesz, p_memsz, _align = (
            struct.unpack_from("<IIQQQQQQ", data, offset)
        )
        if p_type != PT_LOAD or p_memsz == 0:
            continue
        if p_flags & PF_W:
            print("error: user program has a writable PT_LOAD segment", file=sys.stderr)
            return 2
        if p_memsz != p_filesz:
            print("error: user program has bss (p_memsz != p_filesz)", file=sys.stderr)
            return 2
        if p_vaddr % 4096 != 0:
            print(f"error: user segment vaddr 0x{p_vaddr:x} is not page aligned", file=sys.stderr)
            return 2
        if p_vaddr + p_filesz > p_paddr + p_filesz:
            pass
        segments.append((p_vaddr, p_offset, p_filesz, p_flags))

    if not segments:
        print("error: user ELF has no PT_LOAD segments", file=sys.stderr)
        return 2
    segments.sort()
    if segments[0][0] != base:
        print(
            f"error: first user segment is 0x{segments[0][0]:x}, expected base 0x{base:x}",
            file=sys.stderr,
        )
        return 2
    if e_entry != base:
        print(
            f"error: user entry is 0x{e_entry:x}, expected linked base 0x{base:x}",
            file=sys.stderr,
        )
        return 2

    end = max(vaddr + size for vaddr, _offset, size, _flags in segments)
    image = bytearray(end - base)
    for vaddr, offset, size, _flags in segments:
        start = vaddr - base
        image[start : start + size] = data[offset : offset + size]

    out_dir = os.path.dirname(os.path.abspath(args.out))
    os.makedirs(out_dir, exist_ok=True)
    with open(args.out, "wb") as handle:
        handle.write(image)
    print(
        f"flat user binary: {args.out} bytes={len(image)} base=0x{base:x} "
        f"entry=0x{e_entry:x} segments={len(segments)} writable=no bss=no"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
