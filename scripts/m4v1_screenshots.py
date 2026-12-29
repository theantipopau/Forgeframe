#!/usr/bin/env python3
"""Capture the M4V-1 before/after Files screenshots.

Creates a clean scratch disk matching imgs/files-disk.png (docs notes/readme/
settings/program, bin apps, pictures) plus the per-scale files
system/fonts/forgeframe-sans-{100,125,150,200}.fffont,
boots the desktop image at 1280x800, opens Files, navigates to /disk/docs and
captures a settled screenshot. Combines the existing console-font
imgs/files-disk.png (before) with the new FFFONT2 screenshot (after) into
fonts/ui/files-before-after.png using Inter labels (host-only Pillow).
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

from PIL import Image, ImageDraw, ImageFont  # noqa: E402

import m4v1_test as m4v1  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = os.path.join(ROOT, "build", "user", "m4v1-public-disk")
BEFORE = os.path.join(ROOT, "imgs", "files-disk.png")
AFTER = os.path.join(ROOT, "imgs", "files-ui-font.png")
SHEET = os.path.join(ROOT, "fonts", "ui", "files-before-after.png")
PROGRAM_BYTES = 4089446


def stage_public_disk() -> None:
    if os.path.exists(STAGE_DIR):
        shutil.rmtree(STAGE_DIR)
    os.makedirs(os.path.join(STAGE_DIR, "bin"))
    os.makedirs(os.path.join(STAGE_DIR, "docs"))
    os.makedirs(os.path.join(STAGE_DIR, "pictures"))
    os.makedirs(os.path.join(STAGE_DIR, "system", "fonts"))
    for name, source in (
        ("files", "m4c-files.elf"),
        ("editor", "editor.elf"),
        ("terminal", "terminal.elf"),
        ("settings", "settings.elf"),
    ):
        shutil.copyfile(
            os.path.join(ROOT, "build", "user", source),
            os.path.join(STAGE_DIR, "bin", name),
        )
    docs = os.path.join(STAGE_DIR, "docs")
    with open(os.path.join(docs, "notes.txt"), "wb") as handle:
        handle.write(b"alpha\nbeta\ngamma\n")
    with open(os.path.join(docs, "readme.txt"), "wb") as handle:
        handle.write(b"Forgeframe sample disk\n\nA clean demo folder for screenshots.\n")
    with open(os.path.join(docs, "settings.cfg"), "wb") as handle:
        handle.write(b"key=one\r\nkey=two\r\n")
    with open(os.path.join(ROOT, "build", "user", "m3e-args.elf"), "rb") as handle:
        program = handle.read()
    if len(program) >= PROGRAM_BYTES:
        raise RuntimeError("helper ELF too large")
    with open(os.path.join(docs, "program"), "wb") as handle:
        handle.write(program)
        handle.write(b"\x00" * (PROGRAM_BYTES - len(program)))
    for percent in (100, 125, 150, 200):
        shutil.copyfile(
            os.path.join(ROOT, "build", "generated", f"ui_font-{percent}.fffont"),
            os.path.join(STAGE_DIR, "system", "fonts", f"forgeframe-sans-{percent}.fffont"),
        )


def build_scratch(path: str) -> None:
    if os.path.exists(path):
        os.remove(path)
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    subprocess.run(
        [
            sys.executable,
            FAT32_IMAGE,
            "--minimal",
            "--out",
            path,
            "--add-dir",
            STAGE_DIR,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )


def capture_after(image: str, scratch: str, log_prefix: str, png_prefix: str) -> None:
    import threading
    import time

    import m4a_test as m4a
    import m4b_test as m4b
    import m4c_test as m4c
    import m4i_test as m4i

    width, height = 1280, 800
    log_path = f"{log_prefix}.log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(png_prefix, exist_ok=True)
    guest = m4a.Guest(
        image,
        "256M",
        300.0,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, png_prefix)
    stop = threading.Event()

    def logger() -> None:
        while not stop.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    threading.Thread(target=logger, daemon=True).start()
    try:
        m4v1.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 120.0)
        m4v1.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
        m4v1.must_wait(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
        time.sleep(0.8)
        g = m4c.taskbar_geom(width, height, 0)
        offset = len(guest.serial_bytes)
        m4i.click_c(driver, g["pin0"][0] + 20, g["pin0"][1] + 20)
        m4v1.must_wait(driver, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
        m4v1.must_wait(
            driver,
            "FORGEFRAME: m4e files ui-font path=/disk/system/fonts/forgeframe-sans-100.fffont "
            "scale=100 status=ok reason=ok source=shm-ro",
            30.0,
        )
        m4v1.must_wait(driver, "FORGEFRAME: m4e files ready window=1 w=512 h=384 title=Files", 30.0)
        if not harness.wait_log(
            lambda data: b'FORGEFRAME: m4e files listing done path="/disk" count=4' in data[offset:],
            30.0,
        ):
            raise RuntimeError("clean /disk listing not ready")
        root = m4i.parse_listing(driver.log(), "/disk")
        if set(root) != {"bin", "docs", "pictures", "system"}:
            raise RuntimeError(f"clean /disk root mismatch: {sorted(root)}")
        nav_offset = len(guest.serial_bytes)
        m4i.double_click_files(driver, root["docs"][0])
        m4v1.must_wait(driver, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
        if not harness.wait_log(
            lambda data: b'FORGEFRAME: m4e files listing done path="/disk/docs" count=4' in data[nav_offset:],
            20.0,
        ):
            raise RuntimeError("docs listing not ready")
        docs = m4i.parse_listing(driver.log(), "/disk/docs")
        if set(docs) != {"notes.txt", "program", "readme.txt", "settings.cfg"}:
            raise RuntimeError(f"docs listing mismatch: {sorted(docs)}")
        time.sleep(0.4)
        driver.park(width, height)
        png, got_w, got_h, _ = driver.capture("files-ui-font", image, width, height)
        if (got_w, got_h) != (width, height):
            raise RuntimeError(f"capture size {got_w}x{got_h}")
        shutil.copyfile(png, AFTER)
        print(f"captured {AFTER}", flush=True)
    finally:
        stop.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def make_sheet() -> None:
    before = Image.open(BEFORE).convert("RGB")
    after = Image.open(AFTER).convert("RGB")
    if before.size != after.size:
        after = after.resize(before.size, Image.Resampling.NEAREST)
    header = 54
    gap = 8
    sheet = Image.new("RGB", (before.width * 2 + gap, before.height + header), (20, 28, 39))
    draw = ImageDraw.Draw(sheet)
    try:
        font = ImageFont.truetype(os.path.join(ROOT, "fonts", "ui", "Inter-SemiBold.ttf"), 22)
    except OSError:
        font = ImageFont.load_default()
    draw.text((20, 13), "Before  -  Forgeframe Console fallback (no UI font)", font=font, fill=(232, 235, 241))
    draw.text(
        (before.width + gap + 20, 13),
        "After  -  Forgeframe Sans UI font (FFFONT2, Inter 4.1)",
        font=font,
        fill=(232, 235, 241),
    )
    sheet.paste(before, (0, header))
    sheet.paste(after, (before.width + gap, header))
    os.makedirs(os.path.dirname(SHEET), exist_ok=True)
    sheet.save(SHEET)
    print(f"wrote {SHEET} ({sheet.width}x{sheet.height})", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default=os.path.join(ROOT, "build", "forgeframe-desktop.img"))
    parser.add_argument("--log-prefix", default=os.path.join(ROOT, "build", "logs", "m4v1-screenshot"))
    parser.add_argument("--png-prefix", default=os.path.join(ROOT, "build", "screenshots", "m4v1"))
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        raise SystemExit(f"missing desktop image: {args.image}")
    if not os.path.isfile(BEFORE):
        raise SystemExit(f"missing before screenshot: {BEFORE}")
    stage_public_disk()
    scratch = os.path.join(ROOT, "build", "logs", "m4v1-public-scratch.img")
    build_scratch(scratch)
    capture_after(args.image, scratch, args.log_prefix, args.png_prefix)
    make_sheet()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
