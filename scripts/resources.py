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
# Stripped release kernel measured at the M3B commit (163e11d), before the real
# logo boot screen was added. Used to report the logo size delta on every run.
M3B_STRIPPED_RELEASE_BYTES = 286768
LOGO_BUDGET_BYTES = 150 * 1024
# Stripped release kernel measured at 10a7110, the parent of the font kernel
# commit on design/fonts (its kernel is identical to main d10d614, before the
# font slice replaced the 5x7 renderer). Used to report the font size delta.
FONT_SLICE_BEFORE_STRIPPED_RELEASE_BYTES = 464160
FONT_SLICE_BEFORE_COMMIT = "10a7110"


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


def read_manifest(path: str) -> dict[str, int]:
    """Read the image sidecar manifest (key=value integer lines)."""
    values: dict[str, int] = {}
    for line in read_text(path).splitlines():
        if not line or line.startswith("#") or "=" not in line:
            continue
        key, value = line.split("=", 1)
        try:
            values[key.strip()] = int(value.strip())
        except ValueError:
            continue
    return values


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
    parser.add_argument("--smoke-log")
    parser.add_argument("--timestamps")
    parser.add_argument("--elf")
    parser.add_argument("--stripped-elf", default=None)
    parser.add_argument("--logo-manifest", default="build/generated/boot_logo.txt")
    parser.add_argument("--font-manifest", default="build/generated/console_font.txt")
    parser.add_argument("--image")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--out", required=True)
    parser.add_argument(
        "--update-shell-timestamps",
        default=None,
        help="update only the kernel-entry-to-shell line in an existing report",
    )
    args = parser.parse_args()

    if args.update_shell_timestamps:
        stamps = read_timestamps(args.update_shell_timestamps)
        entry = stamps.get(KERNEL_ENTRY)
        ready = stamps.get("FORGEFRAME: m3b shell ready")
        delta = None if entry is None or ready is None else ready - entry
        if delta is None:
            line = (
                "kernel-entry-to-shell-seconds=unknown approximate-under-qemu-tcg=yes "
                "basis=marker-difference markers=\"FORGEFRAME: kernel entry\"->\"FORGEFRAME: m3b shell ready\" "
                "image=normal source=shell-timestamps-missing"
            )
        else:
            line = (
                f"kernel-entry-to-shell-seconds={delta:.3f} approximate-under-qemu-tcg=yes "
                "basis=marker-difference markers=\"FORGEFRAME: kernel entry\"->\"FORGEFRAME: m3b shell ready\" "
                "image=normal source=shell-timestamps host-poll-interval-ms=20"
            )
        try:
            with open(args.out, "r", encoding="utf-8", errors="replace") as handle:
                existing = handle.read().splitlines()
        except OSError:
            existing = [
                "# Forgeframe resource report: recorded by scripts/test.sh on every run.",
                f"generated-utc={datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}",
            ]
        replaced = False
        updated = []
        for existing_line in existing:
            if existing_line.startswith("kernel-entry-to-shell-seconds="):
                updated.append(line)
                replaced = True
            else:
                updated.append(existing_line)
        if not replaced:
            updated.append(line)
        report_text = "\n".join(updated) + "\n"
        try:
            out_dir = os.path.dirname(os.path.abspath(args.out))
            os.makedirs(out_dir, exist_ok=True)
            with open(args.out, "w", encoding="utf-8") as handle:
                handle.write(report_text)
        except OSError as error:
            print(f"error: could not write {args.out}: {error}", file=sys.stderr)
            return 1
        print(line)
        return 0

    missing_required = [
        name
        for name, value in (
            ("--smoke-log", args.smoke_log),
            ("--timestamps", args.timestamps),
            ("--elf", args.elf),
            ("--image", args.image),
        )
        if not value
    ]
    if missing_required:
        parser.error("the following arguments are required: " + ", ".join(missing_required))

    log = read_text(args.smoke_log)
    # Sizes describe the build that this run booted. If the smoke boot never
    # started (empty or missing log, for example a failed build), do not
    # report sizes from an older build.
    smoke_ran = bool(log.strip())
    elf_size = file_size(args.elf) if smoke_ran else None
    image_size = file_size(args.image) if smoke_ran else None
    # The stripped ELF is a separate release build with no test features. The
    # stale file is deleted at the start of scripts/test.sh, so if it exists it
    # belongs to this run.
    stripped_size = file_size(args.stripped_elf) if args.stripped_elf else None
    manifest = read_manifest(args.image + ".manifest") if smoke_ran else {}
    logo_manifest = read_manifest(args.logo_manifest) if smoke_ran else {}
    font_manifest = read_manifest(args.font_manifest) if smoke_ran else {}
    esp_files = manifest.get("esp-files-bytes")
    esp_boot = manifest.get("esp-bootx64-efi-bytes")
    esp_config = manifest.get("esp-limine-conf-bytes")
    esp_kernel = manifest.get("esp-kernel-elf-bytes")
    frames = re.search(
        r"FORGEFRAME: resources at-boot-complete frames-allocated=(\d+) "
        r"frames-free=(\d+) frames-total=(\d+)",
        log,
    )
    heap = re.search(
        r"FORGEFRAME: resources at-boot-complete .*"
        r"heap-mapped-bytes=(\d+) heap-in-use-bytes=(\d+)",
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
        f"kernel-elf-bytes={fmt_size(elf_size)} label=test-build tests-features=qemu-test-exit",
        f"kernel-elf-stripped-release-bytes={fmt_size(stripped_size)} label=release-build tests-features=none stripped=yes",
        f"kernel-elf-stripped-release-before-logo-bytes={M3B_STRIPPED_RELEASE_BYTES} label=m3b-baseline commit=163e11d",
        f"kernel-elf-stripped-release-after-logo-bytes={fmt_size(stripped_size)} label=after-logo",
        f"boot-image-bytes={fmt_size(image_size)}",
        f"esp-files-bytes={fmt_size(esp_files)} esp-bootx64-efi-bytes={fmt_size(esp_boot)} "
        f"esp-limine-conf-bytes={fmt_size(esp_config)} esp-kernel-elf-bytes={fmt_size(esp_kernel)} "
        "label=files-on-esp",
    ]
    logo_data = logo_manifest.get("logo-data-bytes")
    logo_delta = (
        stripped_size - M3B_STRIPPED_RELEASE_BYTES
        if stripped_size is not None
        else None
    )
    logo_within = logo_delta is not None and 0 <= logo_delta <= LOGO_BUDGET_BYTES
    lines.append(
        f"logo-data-bytes={fmt_size(logo_data)} label=embedded-boot-logo "
        f"mark-bytes={fmt_size(logo_manifest.get('logo-mark-encoded-bytes'))} "
        f"wordmark-bytes={fmt_size(logo_manifest.get('logo-wordmark-encoded-bytes'))}"
    )
    lines.append(
        f"logo-stripped-release-size-delta-bytes={fmt_size(logo_delta)} "
        f"budget-bytes={LOGO_BUDGET_BYTES} within-budget="
        f"{'yes' if logo_within else 'no' if logo_delta is not None else 'unknown'}"
    )
    font_data = font_manifest.get("blob-bytes")
    font_before = FONT_SLICE_BEFORE_STRIPPED_RELEASE_BYTES
    font_delta = (
        stripped_size - font_before
        if stripped_size is not None and font_before > 0
        else None
    )
    lines.append(
        f"console-font-data-bytes={fmt_size(font_data)} label=embedded-console-font "
        f"glyphs={fmt_size(font_manifest.get('glyphs'))} "
        f"low-bitmap-bytes={fmt_size(font_manifest.get('low-bitmap-bytes'))} "
        f"high-bitmap-bytes={fmt_size(font_manifest.get('high-bitmap-bytes'))}"
    )
    lines.append(
        f"kernel-elf-stripped-release-before-font-bytes="
        f"{font_before if font_before > 0 else 'unknown'} "
        f"label=before-font-slice commit={FONT_SLICE_BEFORE_COMMIT}"
    )
    lines.append(
        f"kernel-elf-stripped-release-after-font-bytes={fmt_size(stripped_size)} "
        "label=after-font-slice"
    )
    lines.append(
        f"font-slice-stripped-release-size-delta-bytes={fmt_size(font_delta)} "
        f"before-bytes={font_before if font_before > 0 else 'unknown'} "
        f"after-bytes={fmt_size(stripped_size)}"
    )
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
    if heap is None:
        lines.append("heap-mapped-bytes=unknown source=m1g-heap")
        lines.append("heap-in-use-bytes=unknown source=m1g-heap")
    else:
        lines.append(f"heap-mapped-bytes={heap.group(1)} source=m1g-heap")
        lines.append(f"heap-in-use-bytes={heap.group(2)} source=m1g-heap")
    lines.append(f"kernel-entry-seconds={seconds(entry)} {provisional}")
    lines.append(f"boot-complete-seconds={seconds(complete)} {provisional}")
    lines.append(
        f"kernel-entry-to-boot-complete-seconds={seconds(delta)} "
        "approximate-under-qemu-tcg=yes basis=marker-difference"
    )
    lines.append(
        "kernel-entry-to-shell-seconds=unknown approximate-under-qemu-tcg=yes "
        "basis=marker-difference markers=\"FORGEFRAME: kernel entry\"->\"FORGEFRAME: m3b shell ready\" "
        "image=normal source=not-measured-yet"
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
