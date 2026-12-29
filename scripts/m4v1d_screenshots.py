#!/usr/bin/env python3
"""Capture M4V-1 finish scenes for the before/after review sheet.

Scenes at each resolution/theme: desktop, Start open, Files, Settings and a
Files context menu. Layout on the sheet: 1920x1080 125% dark/light and
1280x800 100% dark/light.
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
SCENES = ("desktop", "start", "files", "settings", "menu")
THEMES = ("dark", "light")
CONFIGS = ((1920, 1080, 125), (1280, 800, 100))


def px(value: int, scale: int) -> int:
    return (value * scale + 50) // 100


def build_scale_image(run_dir: str, width: int, height: int, scale: int) -> str:
    if not os.path.isfile(KERNEL):
        raise SystemExit(f"error: kernel ELF not found: {KERNEL}")
    if not os.path.isfile(LIMINE):
        raise SystemExit(f"error: limine binary not found: {LIMINE}")
    with open(DESKTOP_CONFIG, "r", encoding="utf-8") as handle:
        config_text = handle.read()
    marker = "cmdline: forgeframe.milestone=4a forgeframe.profile=desktop forgeframe.boot=limine"
    if marker not in config_text:
        raise RuntimeError("desktop cmdline not found in limine-desktop.conf")
    config_text = config_text.replace(
        "graphics: yes",
        f"graphics: yes\nresolution: {width}x{height}",
        1,
    )
    config_text = config_text.replace(
        marker,
        marker + f" forgeframe.resolution={width}x{height} forgeframe.scale={scale}",
    )
    os.makedirs(run_dir, exist_ok=True)
    tag = f"{width}x{height}-{scale}"
    config_path = os.path.join(run_dir, f"limine-{tag}.conf")
    with open(config_path, "w", encoding="utf-8") as handle:
        handle.write(config_text)
    image_path = os.path.join(run_dir, f"forgeframe-{tag}.img")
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
    extra = tempfile.mkdtemp(prefix="m4v1d-theme-")
    try:
        os.makedirs(os.path.join(extra, "etc"))
        with open(os.path.join(extra, "etc", "settings.cfg"), "w", encoding="utf-8") as handle:
            handle.write(f"theme={theme}\naccent=#4c9aff\nwallpaper=default\n")
        subprocess.run(
            [
                sys.executable,
                FAT32_IMAGE,
                "--minimal",
                "--timestamp-now",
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


def default_window(width: int, height: int, scale: int, slot: int) -> tuple[int, int, int, int]:
    sw = width
    work_h = height - px(48, scale)
    w = min(max(sw * 60 // 100, px(512, scale), 1), 1600, sw)
    h = min(max(work_h * 60 // 100, 1), 960, work_h)
    cascade = min(max(slot, 0), 8) * px(24, scale)
    x = min((sw - w) // 2 + cascade, max(sw - w, 0))
    y = min((work_h - h) // 2 + cascade, max(work_h - h, 0))
    return x, y, w, h


def capture_theme(
    image: str,
    out_dir: str,
    png_dir: str,
    log_dir: str,
    width: int,
    height: int,
    scale: int,
    theme: str,
    timeout: float,
) -> None:
    tag = f"{width}x{height}-{scale}"
    scratch = os.path.join(log_dir, f"m4v1d-{tag}-{theme}.img")
    build_scratch(scratch, theme)
    log_path = os.path.join(log_dir, f"m4v1d-{tag}-{theme}.log")
    guest = m4a.Guest(
        image,
        "256M",
        timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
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
        g = m4f.taskbar_geom(width, height, scale, 0)

        driver.park(width, height)
        png, _, _, _ = driver.capture(f"{theme}-desktop", image, width, height)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-desktop.png"))
        print(f"captured {tag} {theme}-desktop", flush=True)

        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + px(20, scale), g["start"][1] + px(20, scale))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        time.sleep(0.6)
        driver.park(width, height)
        png, _, _, _ = driver.capture(f"{theme}-start", image, width, height)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-start.png"))
        print(f"captured {tag} {theme}-start", flush=True)
        start_w = min(px(640, scale), width - px(16, scale))
        start_h = min(px(480, scale), height - px(48, scale) - px(12, scale))
        sx = (width - start_w) // 2
        sy = height - px(56, scale) - start_h

        # Launch Files from the Start Pinned grid.
        offset = m4i.mark(driver)
        m4i.click_c(
            driver,
            sx + px(20 + 96, scale),
            sy + px(88 + 40, scale),
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1", 30.0)
        if not harness.wait_log(
            lambda data: b'FORGEFRAME: m4e files listing done path="/disk" count=' in data[offset:],
            30.0,
        ):
            raise RuntimeError("Files listing did not finish")
        fx, fy, _, _ = default_window(width, height, scale, 0)
        m4i.click_c(
            driver,
            fx + px(180, scale),
            fy + px(32, scale) + px(14, scale),
        )
        time.sleep(0.8)
        driver.park(width, height)
        png, _, _, _ = driver.capture(f"{theme}-files", image, width, height)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-files.png"))
        print(f"captured {tag} {theme}-files", flush=True)

        offset = m4i.mark(driver)
        right_click(
            driver,
            fx + px(300, scale),
            fy + px(32, scale) + px(260, scale),
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu open", 10.0)
        time.sleep(0.6)
        png, _, _, _ = driver.capture(f"{theme}-menu", image, width, height)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-menu.png"))
        print(f"captured {tag} {theme}-menu", flush=True)
        m4i.tap_key(guest, harness, "esc")
        time.sleep(0.4)

        # Launch Settings from the Start Pinned grid (third column, second row).
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + px(20, scale), g["start"][1] + px(20, scale))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        time.sleep(0.4)
        offset = m4i.mark(driver)
        m4i.click_c(
            driver,
            sx + px(20 + 2 * 200 + 96, scale),
            sy + px(88 + 84 + 40, scale),
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Settings result=ok", 20.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 30.0)
        time.sleep(0.9)
        driver.park(width, height)
        png, _, _, _ = driver.capture(f"{theme}-settings", image, width, height)
        shutil.copyfile(png, os.path.join(out_dir, f"{theme}-settings.png"))
        print(f"captured {tag} {theme}-settings", flush=True)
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

    header = 58
    row_label = 36
    gap = 8
    col_w = 1920
    total_h = header
    for width, height, scale in CONFIGS:
        total_h += row_label + len(SCENES) * (height + row_label + gap)
    sheet = Image.new("RGB", (col_w * 2 + gap, total_h), (20, 28, 39))
    draw = ImageDraw.Draw(sheet)
    try:
        font = ImageFont.truetype(os.path.join(ROOT, "fonts", "ui", "Inter-SemiBold.ttf"), 24)
        label_font = ImageFont.truetype(os.path.join(ROOT, "fonts", "ui", "Inter-SemiBold.ttf"), 16)
    except OSError:
        font = ImageFont.load_default()
        label_font = font
    draw.text(
        (20, 14),
        "Forgeframe M4V-1 finish  -  Inter UI font, scaled shell, calm wallpapers, stronger elevation",
        font=font,
        fill=(232, 235, 241),
    )
    y = header
    scene_titles = {
        "desktop": "Desktop",
        "start": "Start open",
        "files": "Files",
        "settings": "Settings",
        "menu": "Context menu",
    }
    for width, height, scale in CONFIGS:
        folder = os.path.join(root_dir, f"{width}x{height}-{scale}")
        for col, theme in enumerate(THEMES):
            x = col * (col_w + gap)
            draw.text(
                (x + 20, y + 8),
                f"{width}x{height} {scale}%  -  {theme}  (M4V-1 finish)",
                font=label_font,
                fill=(154, 167, 184),
            )
        y += row_label
        for scene in SCENES:
            for col, theme in enumerate(THEMES):
                x = col * (col_w + gap)
                draw.text(
                    (x + 20, y + 6),
                    f"{scene_titles[scene]}  -  {width}x{height} {scale}% {theme}",
                    font=label_font,
                    fill=(154, 167, 184),
                )
            y += row_label
            for col, theme in enumerate(THEMES):
                x = col * (col_w + gap)
                frame = Image.open(os.path.join(folder, f"{theme}-{scene}.png")).convert("RGB")
                sheet.paste(frame, (x, y))
            y += height + gap
    os.makedirs(os.path.dirname(os.path.abspath(sheet_path)), exist_ok=True)
    sheet.save(sheet_path)
    print(f"wrote {sheet_path} ({sheet.width}x{sheet.height})", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--out-root", default=os.path.join(ROOT, "build", "screenshots", "m4v1d"))
    parser.add_argument("--sheet-out", default=os.path.join(ROOT, "fonts", "ui", "m4v1d", "before-after.png"))
    parser.add_argument("--sheet-only", action="store_true")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    if args.sheet_only:
        make_sheet(args.out_root, args.sheet_out)
        return 0
    run_dir = os.path.join(ROOT, "build", "logs", "m4v1d-screen")
    for width, height, scale in CONFIGS:
        image = build_scale_image(run_dir, width, height, scale)
        tag = f"{width}x{height}-{scale}"
        out_dir = os.path.join(args.out_root, tag)
        png_dir = os.path.join(run_dir, tag)
        log_dir = os.path.join(run_dir, tag, "logs")
        os.makedirs(out_dir, exist_ok=True)
        os.makedirs(png_dir, exist_ok=True)
        os.makedirs(log_dir, exist_ok=True)
        for theme in THEMES:
            capture_theme(image, out_dir, png_dir, log_dir, width, height, scale, theme, args.timeout)
    make_sheet(args.out_root, args.sheet_out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
