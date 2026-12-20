#!/usr/bin/env python3
"""Stage the M3E /disk/bin fixtures for host FAT32 image creation.

Builds a small staging directory with:
  bin/args                  the M3E argument/exit-status user ELF
  bin/readfile              the M3E readfile user ELF
  bin/readme.txt            a known 29-byte file for readfile
  bin/<malformed>.elf       selected M2B malformed ELF fixtures (same bytes
                            and reason codes as build/user/malformed) plus
                            segment-overlaps-arg.elf, whose first executable
                            segment is placed on the M3E argument page
  bin/oversize.elf          a 262145-byte file (one byte over MAX_SPAWN_FILE_BYTES)
  manifest.txt              fixture name, expected M2B reason, size, FNV-1a 64

The host then passes --add-dir <out-dir> to scripts/fat32_image.py. The kernel
never writes this directory; SYS_SPAWN only reads from /disk.
"""

from __future__ import annotations

import argparse
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import m2b_fixtures  # noqa: E402

README = b"forgeframe m3e readme payload"
MAX_SPAWN_FILE_BYTES = 262144
OVERSIZE_BYTES = MAX_SPAWN_FILE_BYTES + 1

# (staged file base name, exact M2B reason code)
MALFORMED_FIXTURES = [
    ("bad-magic", "bad-magic"),
    ("bad-class", "bad-class"),
    ("bad-machine", "bad-machine"),
    ("bad-type-pie", "bad-type"),
    ("file-too-small", "file-too-small"),
    ("segment-wx", "segment-wx"),
    ("pt-dynamic", "pt-dynamic"),
    ("segment-overlaps-stack", "overlaps-user-stack"),
    ("segment-overlaps-arg", "overlaps-user-stack"),
]


def fnv1a64(data: bytes) -> int:
    value = 0xCBF29CE484222325
    for byte in data:
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def write_file(path: str, data: bytes) -> None:
    with open(path, "wb") as handle:
        handle.write(data)


def segment_overlaps_arg_fixture(base: bytes) -> bytes:
    """Place the first executable PT_LOAD segment on the M3E argument page."""
    elf = m2b_fixtures.BaseElf(base)
    target = None
    for index, phdr in enumerate(elf.phdrs):
        if phdr["type"] == m2b_fixtures.PT_LOAD and (phdr["flags"] & m2b_fixtures.PF_X) != 0:
            target = index
            break
    if target is None:
        raise SystemExit("error: valid base ELF has no executable PT_LOAD segment")
    buffer = bytearray(base)
    m2b_fixtures._set_ph_field(
        buffer, elf.e_phoff, elf.e_phentsize, target, "vaddr", 0x7FD000
    )
    if m2b_fixtures._u64(buffer, elf.phdrs[target]["offset_in_file"] + 16) != 0x7FD000:
        raise SystemExit("error: could not move fixture segment to 0x7FD000")
    return bytes(buffer)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base", required=True, help="valid user ELF used to derive malformed fixtures")
    parser.add_argument("--args", required=True, help="built m3e-args.elf")
    parser.add_argument("--readfile", required=True, help="built m3e-read.elf")
    parser.add_argument("--out-dir", required=True, help="staging root; bin/ is created inside it")
    args = parser.parse_args()

    with open(args.base, "rb") as handle:
        base = handle.read()
    with open(args.args, "rb") as handle:
        args_elf = handle.read()
    with open(args.readfile, "rb") as handle:
        readfile_elf = handle.read()

    fixtures = m2b_fixtures.build_fixtures(base)
    by_name = {name: (expected, data) for name, expected, data in fixtures}
    bin_dir = os.path.join(args.out_dir, "bin")
    # The caller removes its per-run staging directory first. Refuse an
    # existing directory instead of deleting it: a shared or unexpected path
    # must fail loudly, not race another build's cleanup.
    os.makedirs(bin_dir, exist_ok=False)

    write_file(os.path.join(bin_dir, "args"), args_elf)
    write_file(os.path.join(bin_dir, "readfile"), readfile_elf)
    write_file(os.path.join(bin_dir, "readme.txt"), README)

    manifest_lines = [
        "# Forgeframe M3E /disk/bin fixture manifest",
        f"readme.txt\t{len(README)}\t{fnv1a64(README):016x}\tok",
        f"args\t{len(args_elf)}\t{fnv1a64(args_elf):016x}\tvalid-elf",
        f"readfile\t{len(readfile_elf)}\t{fnv1a64(readfile_elf):016x}\tvalid-elf",
    ]
    for base_name, expected_reason in MALFORMED_FIXTURES:
        if base_name == "segment-overlaps-arg":
            expected, data = expected_reason, segment_overlaps_arg_fixture(base)
        else:
            if base_name not in by_name:
                raise SystemExit(f"error: M2B fixture {base_name!r} not present in generator")
            expected, data = by_name[base_name]
        if expected != expected_reason:
            raise SystemExit(
                f"error: fixture {base_name!r} generated reason {expected!r}, expected {expected_reason!r}"
            )
        write_file(os.path.join(bin_dir, base_name + ".elf"), data)
        manifest_lines.append(
            f"{base_name}.elf\t{len(data)}\t{fnv1a64(data):016x}\t{expected_reason}"
        )

    oversize = base + bytes(OVERSIZE_BYTES - len(base))
    if len(oversize) != OVERSIZE_BYTES:
        raise SystemExit("error: bad oversize fixture length")
    write_file(os.path.join(bin_dir, "oversize.elf"), oversize)
    manifest_lines.append(
        f"oversize.elf\t{len(oversize)}\t{fnv1a64(oversize):016x}\tfile-too-large"
    )
    with open(os.path.join(args.out_dir, "manifest.txt"), "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(manifest_lines) + "\n")

    print(
        f"wrote M3E disk staging {bin_dir} malformed={len(MALFORMED_FIXTURES)} "
        f"oversize-bytes={OVERSIZE_BYTES} readme-bytes={len(README)}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
