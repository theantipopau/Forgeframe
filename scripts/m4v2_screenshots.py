#!/usr/bin/env python3
"""Capture M4V-2 before/after frames at 1920x1080 125%.

Scenes: desktop, Start open, Files focused and a Files context menu. Use
`--tag before` before the M4V-2 visual change and `--tag after` afterwards;
`--sheet` combines the dark before/after frames into
`fonts/ui/m4v2/before-after.png`.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4f_test as m4f  # noqa: E402
import m4i_test as m4i  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
MKIMAGE = os.path.join(HERE, "mkimage.py")
KERNEL = os.path.join(ROOT, "kernel", "target", "x86_64-unknown-none", "release", "forgeframe-kernel")
LIMINE = os.path.join(ROOT, "tools", "limine-binary", "limine-binary", "BOOTX64.EFI")
DESKTOP_CONFIG = os.path.join(ROOT, "boot", "limine-desktop.conf")
STAGE_DIR = evidence.staging_dir("desktop-disk")
W, H, SCALE = 1920, 1080, 125
THEMES = ("dark",)
SCENES = ("desktop", "start", "files", "menu")


def build_scale_image(run_dir: str) -> str:
    if not os.path.isfile(KERNEL):
        raise SystemExit(f"error: kernel ELF not found: {KERNEL}")
    if not os.path.isfile(LIMINE):
        raise SystemExit(f"error: limine binary not found: {LIMINE}")
    with open(DESKTOP_CONFIG, "r", encoding="utf-8") as handle:
        config_text = handle.read()
    marker = "cmdline: forgeframe.milestone=4a forgeframe.profile=desktop forgeframe.boot=limine"
    if marker not in config_text:
        raise RuntimeError("desktop cmdline not found in limine-desktop.conf")
    config_text = config_text.replace(marker, marker + f" forgeframe.scale={SCALE}")
    os.makedirs(run_dir, exist_ok=True)
    config_path = os.path.join(run_dir, "limine-desktop-125.conf")
    with open(config_path, "w", encoding="utf-8") as handle:
        handle.write(config_text)
    image_path = os.path.join(run_dir, "forgeframe-desktop-125.img")
    subprocess.run(
        [
            sys.executable,
            MKIMAGE,
            "--output",
            image_path,
            "--kernel",
            KERNEL,
            "--limine",
            LIMINE,
            "--config",
            config_path,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    return image_path


def build_scratch(path: str, theme: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"desktop staging directory missing: {STAGE_DIR}")
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    extra = tempfile.mkdtemp(prefix="m4v2-theme-")
    try:
        os.makedirs(os.path.join(extra, "etc"))
        with open(os.path.join(extra, "etc", "settings.cfg"), "w", encoding="utf-8") as handle:
            handle.write(f"theme={theme}\naccent=#4c9aff\nwallpaper=default\n")
        subprocess.run(
            [
                sys.executable,
                FAT32_IMAGE,
                "--minimal",
                "--out",
                path,
                "--add-dir",
                STAGE_DIR,
                "--add-dir",
                extra,
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
    finally:
        shutil.rmtree(extra, ignore_errors=True)


def right_click(driver: m4c.Driver, x: int, y: int) -> None:
    harness = driver.harness
    guest = driver.guest
    for _ in range(6):
        driver.move(x, y)
        time.sleep(0.18)
        guest.read_serial(0.04)
        if harness.cursor_position() != (x, y):
            continue
        time.sleep(0.12)
        guest.read_serial(0.03)
        if harness.cursor_position() != (x, y):
            continue
        harness.click("right", 0.08)
        time.sleep(0.30)
        guest.read_serial(0.06)
        return
    raise RuntimeError(f"cursor did not settle at {x},{y} for right click")


def capture_theme(image: str, out_dir: str, png_dir: str, log_dir: str, theme: str, timeout: float) -> None:
    scratch = os.path.join(log_dir, f"m4v2-{theme}.img")
    build_scratch(scratch, theme)
    log_path = os.path.join(log_dir, f"m4v2-{theme}.log")
    guest = m4a.Guest(
        image,
        "256M",
        timeout,
        log_path,
        test_exit=False,
        resolution=(W, H),
        virtio_blk_disk=scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, png_dir)
    stop = threading.Event()

    def serial_logger() -> None:
        while not stop.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    threading.Thread(target=serial_logger, daemon=True).start()
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 120.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
        m4i.must_wait(
            driver,
            f"FORGEFRAME: m4k shell settings source=file theme={theme} accent=blue wallpaper=default",
            20.0,
        )
        time.sleep(1.5)
        g = m4f.taskbar_geom(W, H, SCALE, 0)

        driver.park(W, H)
        png, _, _, _ = driver.capture(f"{theme}-desktop", image, W, H)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-desktop.png"))
        print(f"captured {theme}-desktop", flush=True)

        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + m4f.p(20, SCALE), g["start"][1] + m4f.p(20, SCALE))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        time.sleep(0.6)
        driver.park(W, H)
        png, _, _, _ = driver.capture(f"{theme}-start", image, W, H)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-start.png"))
        print(f"captured {theme}-start", flush=True)
        offset = m4i.mark(driver)
        m4i.tap_key(guest, harness, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=escape", 10.0)
        time.sleep(0.5)

        offset = m4i.mark(driver)
        m4i.click_c(
            driver,
            g["pin0"][0] + m4f.p(20, SCALE),
            g["pin0"][1] + m4f.p(20, SCALE),
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1", 30.0)
        if not harness.wait_log(
            lambda data: b'FORGEFRAME: m4e files listing done path="/disk" count=' in data[offset:],
            30.0,
        ):
            raise RuntimeError("Files listing did not finish")
        # Focus Files through its title bar so focused chrome is visible.
        m4i.click_c(
            driver,
            m4f.p(80, SCALE) + m4f.p(160, SCALE),
            m4f.p(48, SCALE) + m4f.p(12, SCALE),
        )
        time.sleep(0.8)
        driver.park(W, H)
        png, _, _, _ = driver.capture(f"{theme}-files", image, W, H)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-files.png"))
        print(f"captured {theme}-files", flush=True)

        # Open a Files context menu over the file area, then move the pointer
        # away so the menu is shown hovered on its default/first row.
        offset = m4i.mark(driver)
        right_click(driver, m4f.p(80, SCALE) + m4f.p(300, SCALE), m4f.p(48, SCALE) + m4f.p(300, SCALE))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu open", 10.0)
        time.sleep(0.6)
        png, _, _, _ = driver.capture(f"{theme}-menu", image, W, H)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-menu.png"))
        print(f"captured {theme}-menu", flush=True)
    finally:
        stop.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def make_sheet(root_dir: str, sheet_path: str) -> None:
    from PIL import Image, ImageDraw, ImageFont

    header = 54
    row_label = 36
    gap = 8
    before = Image.open(os.path.join(root_dir, "before", "dark-desktop.png")).convert("RGB")
    sheet = Image.new(
        "RGB",
        (before.width * 2 + gap, header + len(SCENES) * (before.height + row_label + gap)),
        (20, 28, 39),
    )
    draw = ImageDraw.Draw(sheet)
    try:
        font = ImageFont.truetype(os.path.join(ROOT, "fonts", "ui", "Inter-SemiBold.ttf"), 22)
        label_font = ImageFont.truetype(os.path.join(ROOT, "fonts", "ui", "Inter-SemiBold.ttf"), 16)
    except OSError:
        font = ImageFont.load_default()
        label_font = font
    draw.text((20, 13), "Before  -  M4V-1 Part C (flat icons, hard cursor, 1600px wallpaper)", font=font, fill=(232, 235, 241))
    draw.text(
        (before.width + gap + 20, 13),
        "After  -  M4V-2 (motion, FFICON2 icons, AA cursor, native wallpapers)",
        font=font,
        fill=(232, 235, 241),
    )
    y = header
    labels = {
        "desktop": "Desktop 1920x1080 125%  -  wallpaper and taskbar",
        "start": "Start open  -  slide-in, acrylic and full-colour icons",
        "files": "Files focused  -  window animation and chrome",
        "menu": "Files context menu  -  menu fade/opacity",
    }
    for scene in SCENES:
        draw.text((20, y + 8), labels[scene], font=label_font, fill=(154, 167, 184))
        y += row_label
        left = Image.open(os.path.join(root_dir, "before", f"dark-{scene}.png")).convert("RGB")
        right = Image.open(os.path.join(root_dir, "after", f"dark-{scene}.png")).convert("RGB")
        sheet.paste(left, (0, y))
        sheet.paste(right, (before.width + gap, y))
        y += before.height + gap
    os.makedirs(os.path.dirname(os.path.abspath(sheet_path)), exist_ok=True)
    sheet.save(sheet_path)
    print(f"wrote {sheet_path} ({sheet.width}x{sheet.height})", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--tag", choices=("before", "after"), default=None)
    parser.add_argument("--out-root", default=os.path.join(ROOT, "build", "screenshots", "m4v2"))
    parser.add_argument("--sheet", default=None, help="combine before/after dark frames")
    parser.add_argument("--sheet-out", default=os.path.join(ROOT, "fonts", "ui", "m4v2", "before-after.png"))
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    if args.sheet:
        make_sheet(args.sheet, args.sheet_out)
        return 0
    if not args.tag:
        raise SystemExit("--tag before|after or --sheet required")
    run_dir = os.path.join(ROOT, "build", "logs", "m4v2-screen")
    image = build_scale_image(run_dir)
    out_dir = os.path.join(args.out_root, args.tag)
    png_dir = os.path.join(run_dir, args.tag)
    log_dir = os.path.join(run_dir, args.tag, "logs")
    os.makedirs(out_dir, exist_ok=True)
    os.makedirs(png_dir, exist_ok=True)
    os.makedirs(log_dir, exist_ok=True)
    for theme in THEMES:
        capture_theme(image, out_dir, png_dir, log_dir, theme, args.timeout)
    if args.tag == "after":
        make_sheet(args.out_root, args.sheet_out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
