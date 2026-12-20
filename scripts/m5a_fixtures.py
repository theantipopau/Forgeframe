#!/usr/bin/env python3
"""Stage the M5A gate /disk fixtures for host FAT32 image creation.

Creates a staging directory with:
  bench/f000.bin .. bench/f199.bin   200 small files for the unlink benchmark
  bin/cat, bin/bigout, ...           disk probe ELFs (when supplied)
  manifest.txt                       name, size and FNV-1a 64 for every file

The host passes --add-dir <out-dir> to scripts/fat32_image.py. The gate then
deletes the 200 bench files and uses the probe programs through spawn_stdio.
"""

from __future__ import annotations

import argparse
import os
import stat
import sys

BENCH_FILES = 200
BENCH_SIZE = 16


def fnv1a64(data: bytes) -> int:
    value = 0xCBF29CE484222325
    for byte in data:
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def bench_entry(index: int) -> bytes:
    return bytes(((index * 13 + position * 7 + 5) & 0xFF) for position in range(BENCH_SIZE))


def install_file(out_dir: str, relative: str, data: bytes, manifest: list[str]) -> None:
    path = os.path.join(out_dir, *relative.split("/"))
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)
    manifest.append(f"{relative} size={len(data)} fnv={fnv1a64(data):016x}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--cat", default=None)
    parser.add_argument("--bigout", default=None)
    parser.add_argument("--crashout", default=None)
    parser.add_argument("--killprobe", default=None)
    args = parser.parse_args()

    out_dir = args.out_dir
    if os.path.exists(out_dir):
        raise RuntimeError(f"M5A staging directory already exists: {out_dir}")
    os.makedirs(out_dir, mode=0o755)
    os.chmod(out_dir, 0o755)
    manifest: list[str] = []

    for index in range(BENCH_FILES):
        install_file(out_dir, f"bench/f{index:03d}.bin", bench_entry(index), manifest)

    for relative, source in (
        ("bin/cat", args.cat),
        ("bin/bigout", args.bigout),
        ("bin/crashout", args.crashout),
        ("bin/killprobe", args.killprobe),
    ):
        if source is None:
            continue
        if not os.path.isfile(source):
            raise RuntimeError(f"missing M5A probe ELF: {source}")
        with open(source, "rb") as handle:
            data = handle.read()
        install_file(out_dir, relative, data, manifest)

    manifest_path = os.path.join(out_dir, "manifest.txt")
    os.makedirs(os.path.dirname(manifest_path), exist_ok=True)
    with open(manifest_path, "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(manifest) + "\n")
    os.chmod(manifest_path, stat.S_IRUSR | stat.S_IWUSR | stat.S_IRGRP | stat.S_IROTH)
    print(f"M5A fixtures staged at {out_dir}: {len(manifest)} files")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
