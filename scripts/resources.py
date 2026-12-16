#!/usr/bin/env python3
"""Record resource baseline values for one Forgeframe test run.

This is a recording step, not a gate. It reads the smoke log, the marker
timestamp file written by smoke_test.py, the kernel ELF, and the test image,
then writes a small key=value report. Missing inputs become `unknown`; the only
failure is an error while writing the report file.

Exit status: 0 report written, 1 report could not be written.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
from datetime import datetime, timezone

KERNEL_ENTRY = "FORGEFRAME: kernel entry"
BOOT_COMPLETE = "FORGEFRAME: BOOT COMPLETE"


def read_text(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            return handle.read()
    except OSError:
        return ""


def file_size(path: str) -> int | None:
    try:
        return os.path.getsize(path)
    except OSError:
        return None


def fmt_size(value: int | None) -> str:
    return "unknown" if value is None else str(value)


def read_timestamps(path: str) -> dict[str, float]:
    stamps: dict[str, float] = {}
    for line in read_text(path).splitlines():
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t", 1)
        if len(parts) != 2:
            continue
        try:
            stamps[parts[1].strip()] = float(parts[0])
        except ValueError:
            continue
    return stamps


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--smoke-log", required=True)
    parser.add_argument("--timestamps", required=True)
    parser.add_argument("--elf", required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--out", required=True)
    args = parser.parse_args()

    log = read_text(args.smoke_log)
    # Sizes describe the build that this run booted. If the smoke boot never
    # started (empty or missing log, for example a failed build), do not
    # report sizes from an older build.
    smoke_ran = bool(log.strip())
    elf_size = file_size(args.elf) if smoke_ran else None
    image_size = file_size(args.image) if smoke_ran else None
    frames = re.search(
        r"FORGEFRAME: resources at-boot-complete frames-allocated=(\d+) "
        r"frames-free=(\d+) frames-total=(\d+)",
        log,
    )
    stamps = read_timestamps(args.timestamps)
    entry = stamps.get(KERNEL_ENTRY)
    complete = stamps.get(BOOT_COMPLETE)
    delta = None if entry is None or complete is None else complete - entry

    def seconds(value: float | None) -> str:
        return "unknown" if value is None else f"{value:.3f}"

    provisional = "approximate-under-qemu-tcg=yes basis=host-wall-from-qemu-launch"
    provisional += " host-poll-interval-ms=50 includes-ovmf-boot=yes"

    lines = [
        "# Forgeframe resource report: recorded by scripts/test.sh on every run.",
        "# These numbers are not a pass/fail gate and do not verify a charter target.",
        f"# elf={args.elf} (test build with qemu-test-exit); image={args.image}",
        f"generated-utc={datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}",
        f"memory={args.memory}",
        f"kernel-elf-bytes={fmt_size(elf_size)}",
        f"boot-image-bytes={fmt_size(image_size)}",
    ]
    if frames is None:
        lines.append(
            "frames-allocated-at-boot-complete=unknown source=m1b-allocator"
        )
    else:
        lines.append(
            "frames-allocated-at-boot-complete="
            f"{frames.group(1)} frames-free={frames.group(2)} "
            f"frames-total={frames.group(3)} source=m1b-allocator"
        )
    lines.append(f"kernel-entry-seconds={seconds(entry)} {provisional}")
    lines.append(f"boot-complete-seconds={seconds(complete)} {provisional}")
    lines.append(
        f"kernel-entry-to-boot-complete-seconds={seconds(delta)} "
        "approximate-under-qemu-tcg=yes basis=marker-difference"
    )

    report = "\n".join(lines) + "\n"
    try:
        out_dir = os.path.dirname(os.path.abspath(args.out))
        os.makedirs(out_dir, exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as handle:
            handle.write(report)
    except OSError as error:
        print(f"error: could not write {args.out}: {error}", file=sys.stderr)
        return 1

    print(report, end="")
    return 0


if __name__ == "__main__":
    sys.exit(main())
