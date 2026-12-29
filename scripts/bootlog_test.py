#!/usr/bin/env python3
"""On-screen boot log gate (`forgeframe.bootlog=screen`).

Boots the dedicated bootlog gate image, whose Limine command line carries
`forgeframe.bootlog=screen`. The kernel halts after the `display` stage so the
framebuffer stays still. The gate requires every serial stage marker in order,
the logo-skip marker and a real QMP screendump at 1280x800 that shows the boot
log header and stage text on the documented background, with the normal boot
logo not drawn over them.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import ovmf  # noqa: E402
import qemu as qemu_mod  # noqa: E402
import screenshot  # noqa: E402
import serial_tail  # noqa: E402

DEFAULT_IMAGE = os.path.join(ROOT, "build", "forgeframe-test-bootlog-gate.img")

STAGES = (
    "limine-handoff",
    "base-revision-ok",
    "exception-tables-ready",
    "memory-map",
    "frames",
    "page-tables",
    "stack",
    "heap",
    "acpi",
    "pci",
    "disk",
    "net",
    "usb",
    "timer",
    "rtc",
    "display",
)
HALT_MARKER = (
    "FORGEFRAME: bootlog gate halt stage=display action=halt"
)
SKIP_MARKER = (
    "FORGEFRAME: boot screen skipped reason=bootlog-screen action=keep-boot-log"
)
ENABLED_MARKER = (
    "FORGEFRAME: bootlog enabled mode=screen source=cmdline target=framebuffer"
)
BACKGROUND = (0x0C, 0x0F, 0x14)
HEADER = (0x93, 0x9D, 0xAD)
TEXT = (0xE8, 0xEB, 0xF1)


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


def load_ppm(path: str) -> tuple[int, int, bytes]:
    with open(path, "rb") as handle:
        data = handle.read()
    if not data.startswith(b"P6"):
        raise SystemExit("error: screendump is not a binary PPM (P6)")
    index = 2
    fields: list[bytes] = []
    while len(fields) < 3:
        while index < len(data) and data[index : index + 1].isspace():
            index += 1
        if data[index : index + 1] == b"#":
            while index < len(data) and data[index : index + 1] != b"\n":
                index += 1
            continue
        start = index
        while index < len(data) and not data[index : index + 1].isspace():
            index += 1
        fields.append(data[start:index])
    index += 1  # single whitespace byte after maxval
    width, height, maxval = (int(field) for field in fields)
    if maxval != 255:
        raise SystemExit(f"error: unsupported PPM maxval {maxval}")
    pixels = data[index : index + width * height * 3]
    if len(pixels) < width * height * 3:
        raise SystemExit("error: truncated PPM pixel data")
    return width, height, pixels


def check_screen(checks: Checks, ppm_path: str, png_path: str) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(png_path)), exist_ok=True)
    width, height = screenshot.ppm_to_png(ppm_path, png_path)
    checks.ok(
        width == 1280 and height == 800,
        f"screendump is 1280x800 (got {width}x{height})",
    )
    width, height, pixels = load_ppm(ppm_path)

    text_count = 0
    text_rows: set[int] = set()
    header_count = 0
    band_w = min(700, width)
    band_h = min(420, height)
    for y in range(band_h):
        row = y * width * 3
        for x in range(band_w):
            offset = row + x * 3
            r, g, b = pixels[offset], pixels[offset + 1], pixels[offset + 2]
            if (r, g, b) == TEXT:
                text_count += 1
                text_rows.add(y)
            elif (r, g, b) == HEADER:
                header_count += 1
    background_count = 0
    total = width * height
    for offset in range(0, total * 3, 3):
        if (
            pixels[offset] == BACKGROUND[0]
            and pixels[offset + 1] == BACKGROUND[1]
            and pixels[offset + 2] == BACKGROUND[2]
        ):
            background_count += 1
    background_percent = background_count * 100 // total
    checks.ok(
        text_count >= 1200,
        f"boot-log stage text pixels drawn on the framebuffer (count={text_count})",
    )
    checks.ok(
        len(text_rows) >= 60,
        f"boot-log stage lines span many rows (rows={len(text_rows)})",
    )
    checks.ok(
        header_count >= 100,
        f"boot-log header drawn in the muted header colour (count={header_count})",
    )
    checks.ok(
        background_percent >= 80,
        f"normal boot logo not drawn over the log (background={background_percent}%)",
    )


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--png", required=True)
    parser.add_argument("--image", default=DEFAULT_IMAGE)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=120.0)
    args = parser.parse_args()

    checks = Checks()
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    temp_dir = tempfile.mkdtemp(prefix="forgeframe-bootlog-")
    process = None
    tail = None
    try:
        ovmf_code = ovmf.find_code(None)
        ovmf_vars = ovmf.find_vars(None)
        vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
        ovmf.prepare_vars(ovmf_vars, vars_path)
        qemu_path = qemu_mod.find_qemu(None)
        port = screenshot.free_port()
        with open(log_path, "wb"):
            pass
        stderr_path = os.path.join(temp_dir, "qemu-stderr.txt")
        command = [
            qemu_path,
            *qemu_mod.guest_arguments(
                image=args.image,
                ovmf_code=ovmf_code,
                ovmf_vars=vars_path,
                serial_path=log_path,
                qmp_port=port,
                resolution=(1280, 800),
                memory=args.memory,
                test_exit=True,
            ),
        ]
        with open(stderr_path, "w", encoding="utf-8", errors="replace") as stderr:
            process = subprocess.Popen(
                command,
                stdout=subprocess.DEVNULL,
                stderr=stderr,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            tail = serial_tail.SerialTail(log_path)
            marker = HALT_MARKER.encode("utf-8")
            deadline = time.monotonic() + args.timeout
            seen = False
            while time.monotonic() < deadline and process.poll() is None:
                if marker in tail.snapshot():
                    seen = True
                    break
                time.sleep(0.02)
            checks.ok(seen, f"serial bootlog halt marker reached: {HALT_MARKER}")
            checks.ok(process.poll() is None, "QEMU still running after kernel halt")
            if seen and process.poll() is None:
                # The kernel is halted in cli/hlt after drawing the log; let
                # QEMU refresh the display surface before the screendump.
                time.sleep(0.25)
                ppm_path = os.path.join(temp_dir, "bootlog.ppm")
                qmp = screenshot.Qmp(port, log_path=args.log_prefix + "-qmp.log")
                try:
                    qmp.command("qmp_capabilities")
                    reply = qmp.command("screendump", {"filename": ppm_path})
                    if "error" in reply:
                        checks.ok(False, f"QMP screendump accepted: {reply['error']}")
                    else:
                        for _ in range(50):
                            if os.path.isfile(ppm_path) and os.path.getsize(ppm_path) > 1024:
                                break
                            time.sleep(0.05)
                        wrote = os.path.isfile(ppm_path) and os.path.getsize(ppm_path) > 1024
                        checks.ok(wrote, "QMP screendump written")
                        if wrote:
                            check_screen(checks, ppm_path, args.png)
                    try:
                        qmp.command("quit")
                    except SystemExit:
                        pass
                finally:
                    qmp.close()
            if process.poll() is None:
                process.kill()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
    except Exception as error:  # noqa: BLE001 - gate must report, not traceback
        checks.ok(False, f"bootlog gate ran without error: {error}")
    finally:
        if process is not None and process.poll() is None:
            process.kill()
        if tail is not None:
            try:
                tail.stop()
            except Exception:  # noqa: BLE001
                pass
        shutil.rmtree(temp_dir, ignore_errors=True)

    text = (
        open(log_path, "r", encoding="utf-8", errors="replace").read()
        if os.path.exists(log_path)
        else ""
    )
    checks.ok(ENABLED_MARKER in text, "serial bootlog enabled marker present")
    position = 0
    display_offset = -1
    for stage in STAGES:
        marker_text = f"FORGEFRAME: bootlog stage={stage}"
        found = text.find(marker_text, position)
        checks.ok(found >= 0, f"serial bootlog stage present in order: {stage}")
        if found >= 0:
            position = found + len(marker_text)
            if stage == "display":
                display_offset = found
    skip_offset = text.find(SKIP_MARKER)
    checks.ok(skip_offset >= 0, "serial boot screen skip marker present")
    checks.ok(
        skip_offset >= 0 and display_offset >= 0 and skip_offset < display_offset,
        "boot screen logo skip happens before the display stage marker",
    )
    checks.ok(HALT_MARKER in text, "serial bootlog gate halt marker present")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL")
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC")
    checks.ok("FORGEFRAME: EXCEPTION!" not in text, "no ring-0 exception")
    dropped = serial_tail.serial_dropped_count(text)
    checks.ok(
        dropped is None or dropped == 0,
        f"no dropped serial bytes reported (serial-dropped={dropped})",
    )

    print(
        f"BOOTLOG RESULT: {'PASS' if checks.failures == 0 else 'FAIL'} "
        f"({checks.passed} passed, {checks.failures} failed)"
    )
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
