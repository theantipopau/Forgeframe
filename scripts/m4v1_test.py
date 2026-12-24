#!/usr/bin/env python3
"""M4V-1 UI font runtime gate: load, fallback, settled Files screenshot.

Modes:
  valid    Desktop image with desktop-disk staged including
           /disk/system/fonts/forgeframe-sans.fffont. Launches Files, requires
           the FFFONT2 loader log (`status=ok source=map-anon`), the Files
           listing, and (with --capture) an anti-aliased settled screenshot.
  missing  Same but the font file is removed from the staging disk. Requires
           `status=fallback reason=ui-font-missing source=console-font`, a
           working console-font Files window, and an optional screenshot.

Host parser and malformed-fixture checks are in scripts/ui_font_check.py.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4i_test as m4i  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = os.path.join(ROOT, "build", "user", "desktop-disk")
SCRATCH_BYTES = 64 * 1024 * 1024
MANIFEST = os.path.join(ROOT, "build", "generated", "ui_font.txt")


def font_manifest() -> tuple[int, int, int]:
    data: dict[str, str] = {}
    with open(MANIFEST, encoding="utf-8") as handle:
        for line in handle:
            if "=" in line:
                key, value = line.strip().split("=", 1)
                data[key] = value
    size = int(data["bytes"])
    pages = (size + 4095) // 4096
    return size, int(data["kerning_pairs"]), pages


def build_scratch(path: str, mode: str) -> None:
    stage = STAGE_DIR
    if not os.path.isdir(stage):
        raise RuntimeError(f"desktop staging directory missing: {stage}")
    if mode == "missing":
        stage = os.path.join(ROOT, "build", "user", "m4v1-missing-disk")
        if os.path.exists(stage):
            shutil.rmtree(stage)
        shutil.copytree(STAGE_DIR, stage)
        font_path = os.path.join(stage, "system", "fonts", "forgeframe-sans.fffont")
        if os.path.isfile(font_path):
            os.remove(font_path)
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    subprocess.run(
        [
            sys.executable,
            FAT32_IMAGE,
            "--minimal",
            "--out",
            path,
            "--add-dir",
            stage,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


def must_wait(driver: m4c.Driver, needle: str, timeout: float) -> None:
    if not driver.harness.wait_log(lambda data: needle.encode() in data, timeout):
        raise RuntimeError(f"marker not seen: {needle!r}\n--- log tail ---\n{driver.log()[-4000:]}")


def wait_regex(driver: m4c.Driver, pattern: str, timeout: float) -> re.Match:
    compiled = re.compile(pattern)
    found: list[re.Match] = []

    def check(data: bytes) -> bool:
        match = compiled.search(data.decode("utf-8", errors="replace"))
        if match:
            found.append(match)
            return True
        return False

    if not driver.harness.wait_log(check, timeout):
        raise RuntimeError(f"pattern not seen: {pattern!r}\n--- log tail ---\n{driver.log()[-4000:]}")
    return found[0]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("valid", "missing"), required=True)
    parser.add_argument("--image", default=os.path.join(ROOT, "build", "forgeframe-desktop.img"))
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default=os.path.join(ROOT, "build", "logs", "m4v1"))
    parser.add_argument("--png-prefix", default=os.path.join(ROOT, "build", "screenshots", "m4v1"))
    parser.add_argument("--scratch", default=None)
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--capture", default=None, help="optional output PNG for the Files gate view")
    parser.add_argument("--no-pixel-check", action="store_true")
    args = parser.parse_args()

    width, height = (int(x) for x in args.resolution.lower().split("x"))
    scratch = args.scratch or os.path.join(ROOT, "build", "logs", f"m4v1-{args.mode}-scratch.img")
    build_scratch(scratch, args.mode)
    log_path = f"{args.log_prefix}-{args.mode}.log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(args.png_prefix, exist_ok=True)

    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, args.png_prefix)
    stop_logger = threading.Event()

    def serial_logger() -> None:
        while not stop_logger.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    threading.Thread(target=serial_logger, daemon=True).start()
    result = 1
    try:
        must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 120.0)
        must_wait(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
        must_wait(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
        time.sleep(0.8)
        g = m4c.taskbar_geom(width, height, 0)
        pin_files = (g["pin0"][0] + 20, g["pin0"][1] + 20)
        offset = len(guest.serial_bytes)
        m4i.click_c(driver, *pin_files)
        must_wait(driver, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
        must_wait(driver, "FORGEFRAME: m4e files ui-font path=/disk/system/fonts/forgeframe-sans.fffont", 30.0)
        font_size, kerning_pairs, font_pages = font_manifest()
        if args.mode == "valid":
            wait_regex(
                driver,
                r"FORGEFRAME: m4e files ui-font path=/disk/system/fonts/forgeframe-sans\.fffont "
                rf"status=ok reason=ok source=map-anon bytes={font_size} atlases=28 glyphs=192 "
                rf"pages={font_pages} load-us=[0-9]+",
                30.0,
            )
            if f"kerning_pairs={kerning_pairs}" not in open(MANIFEST, encoding="utf-8").read():
                raise RuntimeError("kerning pair manifest mismatch")
        else:
            wait_regex(
                driver,
                r"FORGEFRAME: m4e files ui-font path=/disk/system/fonts/forgeframe-sans\.fffont "
                r"status=fallback reason=ui-font-missing source=console-font bytes=0 atlases=0 glyphs=0 "
                r"pages=0 load-us=[0-9]+",
                30.0,
            )
        must_wait(driver, "FORGEFRAME: m4e files ready window=1 w=512 h=384 title=Files", 30.0)
        data = driver.guest.serial_bytes
        if not harness.wait_log(
            lambda d: f'FORGEFRAME: m4e files listing done path="/disk" count=3'.encode() in d[offset:],
            30.0,
        ):
            raise RuntimeError("Files did not list /disk with 3 entries")
        log = driver.log()
        root = m4i.parse_listing(log, "/disk")
        if set(root) != {"bin", "docs", "system"}:
            raise RuntimeError(f"/disk root mismatch: {sorted(root)}")

        if args.capture:
            driver.park(width, height)
            png, got_w, got_h, pixels = driver.capture(
                f"files-{args.mode}", args.image, width, height
            )
            if (got_w, got_h) != (width, height):
                raise RuntimeError(f"capture size {got_w}x{got_h}")
            os.makedirs(os.path.dirname(os.path.abspath(args.capture)), exist_ok=True)
            if os.path.abspath(png) != os.path.abspath(args.capture):
                shutil.copyfile(png, args.capture)
            if args.mode == "valid" and not args.no_pixel_check:
                # Text inside the Files list is anti-aliased: the coverage
                # blender produces many intermediate shades that the console
                # bitmap font cannot produce in the same region.
                colours: set[tuple[int, int, int]] = set()
                for y in range(130, 440):
                    row = y * width * 3
                    for x in range(245, 560):
                        off = row + x * 3
                        colours.add(tuple(pixels[off : off + 3]))
                if len(colours) < 80:
                    raise RuntimeError(f"Files text area has only {len(colours)} colours (expected anti-aliased UI text)")
                print(f"pixel check: Files text area colours={len(colours)} (anti-aliased UI font)", flush=True)
            print(f"captured {args.capture}", flush=True)

        print(
            f"M4V1 RUNTIME {args.mode}: PASS path=/disk/system/fonts/forgeframe-sans.fffont "
            f"font_status={'ok' if args.mode == 'valid' else 'fallback'} "
            f"source={'map-anon' if args.mode == 'valid' else 'console-font'} "
            f"files_root=bin,docs,system image={args.image}",
            flush=True,
        )
        result = 0
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()
    return result


if __name__ == "__main__":
    raise SystemExit(main())
