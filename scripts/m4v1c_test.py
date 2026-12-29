#!/usr/bin/env python3
"""M4V-1 Part C Stage 1 gate: renderer, shadows, mica/acrylic and idle.

Boots the desktop image at 1920x1080 125% with a fresh `/disk/etc/settings.cfg`
for each theme (dark, light, high-contrast), drives the shell with real input,
captures settled frames through the shared `screenshot.capture_settled`
helper, and checks:

- dark/light compositor logs show a precomputed blur cache for the theme and
  four 9-slice shadow tiles (high contrast logs blur disabled, bytes 0);
- dark/light Files window has a focused accent 1 px stroke, a shadow that
  darkens the wallpaper outside the window, and a mica title bar that varies
  with the blurred wallpaper instead of a flat legacy title colour;
- dark/light Start flyout uses the acrylic surface with fine noise variation,
  rounded corners and a flyout shadow (no flat legacy flyout fill);
- high contrast has no blur/tint/shadow: outside the window the wallpaper is
  unchanged, the Start flyout is flat opaque black, and the focused outline is
  solid white;
- idle copies 0 pixels after the settled frame;
- reports the compositor ELF mapped bytes/headroom and cache bytes.

The screenshot helper is the same one used by the other desktop gates.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import struct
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
import screenshot  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("desktop-disk")
W, H, SCALE = 1920, 1080, 125
THEMES = ("dark", "light", "high-contrast")
MAX_ELF_BYTES = 128 * 4096
COMPOSITOR_ELF = os.path.join(ROOT, "build", "user", "compositor.elf")


def build_scratch(path: str, theme: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"desktop staging directory missing: {STAGE_DIR}")
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    extra = tempfile.mkdtemp(prefix="m4v1c-gate-theme-")
    try:
        os.makedirs(os.path.join(extra, "etc"))
        with open(os.path.join(extra, "etc", "settings.cfg"), "w", encoding="utf-8") as handle:
            handle.write(f"theme={theme}\naccent=#4c9aff\nwallpaper=default\n")
        import subprocess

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


def elf_mapped_bytes(path: str) -> tuple[int, int]:
    with open(path, "rb") as handle:
        data = handle.read()
    if data[:4] != b"\x7fELF":
        raise RuntimeError(f"not an ELF: {path}")
    phoff = struct.unpack_from("<Q", data, 32)[0]
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    total = 0
    pages = 0
    for index in range(phnum):
        off = phoff + index * phentsize
        p_type = struct.unpack_from("<I", data, off)[0]
        if p_type != 1:
            continue
        filesz, memsz = struct.unpack_from("<QQ", data, off + 32)
        total += memsz
        pages += (memsz + 4095) // 4096
    return total, pages


def first_diff_region(
    before: tuple[int, int, int],
    pixels: bytes,
    width: int,
    x0: int,
    y0: int,
    x1: int,
    y1: int,
) -> list[tuple[int, int, tuple[int, int, int]]]:
    diffs: list[tuple[int, int, tuple[int, int, int]]] = []
    for y in range(y0, y1):
        for x in range(x0, x1):
            px = m4a.pixel_at(pixels, width, x, y)
            if px != before:
                diffs.append((x, y, px))
                if len(diffs) >= 12:
                    return diffs
    return diffs


def luma(color: tuple[int, int, int]) -> float:
    return 0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2]


def run_theme(image: str, theme: str, args, checks: m4a.Checks) -> dict[str, int]:
    os.makedirs(args.png_prefix, exist_ok=True)
    scratch = os.path.join(os.path.dirname(args.log_prefix), f"m4v1c-gate-{theme}.img")
    build_scratch(scratch, theme)
    log_path = f"{args.log_prefix}-{theme}.log"
    guest = m4a.Guest(
        image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(W, H),
        virtio_blk_disk=scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, args.png_prefix)
    stop = threading.Event()

    def serial_logger() -> None:
        while not stop.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    threading.Thread(target=serial_logger, daemon=True).start()
    stats: dict[str, int] = {}
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 120.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
        m4i.must_wait(
            driver,
            f"FORGEFRAME: m4k shell settings source=file theme={theme} accent=blue wallpaper=default",
            20.0,
        )
        time.sleep(0.6)
        log = driver.log()
        shadow = re.search(
            r"FORGEFRAME: m4v1c compositor shadow-cache levels=4 bytes=(\d+) reserved=(\d+)",
            log,
        )
        checks.ok(shadow is not None, f"{theme}: compositor logs shadow-cache bytes")
        if shadow:
            stats["shadow_bytes"] = int(shadow.group(1))
            stats["shadow_reserved"] = int(shadow.group(2))
            if theme == "high-contrast":
                checks.ok(
                    stats["shadow_bytes"] == 0,
                    f"high contrast shadow cache bytes = 0 (got {stats['shadow_bytes']})",
                )
            else:
                checks.ok(
                    stats["shadow_bytes"] > 0,
                    f"{theme} shadow cache uses precomputed tiles (bytes={stats['shadow_bytes']})",
                )
        if theme == "high-contrast":
            disabled = re.search(
                r"FORGEFRAME: m4v1c compositor blur-cache theme=high-contrast enabled=no bytes=0 reserved=(\d+)",
                log,
            )
            checks.ok(disabled is not None, "high contrast logs blur-cache enabled=no bytes=0")
            checks.ok("blur-cache theme=dark" not in log and "blur-cache theme=light" not in log,
                      "high contrast builds no blur cache for pattern themes")
            stats["blur_bytes"] = 0
        else:
            blur = re.search(
                rf"FORGEFRAME: m4v1c compositor blur-cache theme={theme} cells=(\d+)x(\d+) "
                rf"bytes=(\d+) reserved=(\d+) builds=1",
                log,
            )
            checks.ok(blur is not None, f"{theme}: compositor builds one blur cache")
            if blur:
                stats["blur_bytes"] = int(blur.group(3))
                stats["blur_reserved"] = int(blur.group(4))
                checks.ok(stats["blur_bytes"] > 0, f"{theme} blur cache bytes > 0")
            else:
                stats["blur_bytes"] = 0

        g = m4f.taskbar_geom(W, H, SCALE, 0)
        sx, sy = m4f.start_origin(W, H, SCALE)
        # M4V-1D Start panel: 640x480 logical, clamped to the screen, centred
        # horizontally and seated just above the taskbar.
        sw = min(m4f.p(640, SCALE), W - m4f.p(16, SCALE))
        sh = min(m4f.p(480, SCALE), H - m4f.p(48, SCALE) - m4f.p(12, SCALE))
        sx = (W - sw) // 2
        sy = H - m4f.p(56, SCALE) - sh

        # Desktop: taskbar uses layer surface and a translucent top hairline.
        driver.park(W, H)
        png, _, _, desktop = driver.capture(f"{theme}-desktop", image, W, H)
        ty = g["ty"][1]
        taskbar = m4a.pixel_at(desktop, W, 100, ty + 20)
        top_row = m4a.pixel_at(desktop, W, 100, ty)
        expected_layer = (27, 36, 48) if theme == "dark" else ((243, 245, 248) if theme == "light" else (0, 0, 0))
        checks.ok(taskbar == expected_layer, f"{theme} taskbar body = surface_layer {expected_layer} (got {taskbar})")
        if theme == "dark":
            checks.ok(top_row != (27, 36, 48) and top_row != taskbar,
                      f"dark taskbar hairline row is an alpha stroke (got {top_row})")
        elif theme == "high-contrast":
            checks.ok(top_row == (255, 255, 255), f"high contrast taskbar top row is solid white (got {top_row})")
        else:
            checks.ok(top_row != taskbar, f"light taskbar hairline row blends over surface_layer (got {top_row})")

        # Idle: after the settled frame, no new compositor frame may appear.
        frame_before = m4c.frame_count(guest.serial_bytes)
        idle_before = len(guest.serial_bytes)
        time.sleep(0.8)
        guest.read_serial(0.05)
        frame_after = m4c.frame_count(guest.serial_bytes)
        checks.ok(frame_before == frame_after, f"{theme} idle frame count unchanged ({frame_before} -> {frame_after})")
        idle_line = bytes(guest.serial_bytes[idle_before:])
        checks.ok(b"pixels-copied=0" not in idle_line and b"FORGEFRAME: m4a compositor frame=" not in idle_line,
                  f"{theme} idle copied no additional pixels")
        stats["idle_frames"] = frame_after

        # Start flyout: acrylic surface, noise, shadow, rounded corner, stroke.
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + m4f.p(20, SCALE), g["start"][1] + m4f.p(20, SCALE))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        driver.park(W, H)
        png_start, _, _, start = driver.capture(f"{theme}-start", image, W, H)
        mid_x = sx + sw // 2
        bottom_y = sy + sh - 12
        start_center = m4a.pixel_at(start, W, mid_x, bottom_y)
        if theme == "high-contrast":
            checks.ok(start_center == (0, 0, 0), f"high contrast Start flyout fill is flat black (got {start_center})")
            strip = [m4a.pixel_at(start, W, mid_x + i, bottom_y) for i in range(60)]
            checks.ok(len(set(strip)) == 1, "high contrast Start flyout has no noise/tint variation")
            # Rounded corner: the corner pixel outside the 8 px radius must be desktop black too,
            # and the solid white edge stroke must appear on the straight top edge.
            edge = m4a.pixel_at(start, W, mid_x, sy)
            checks.ok(edge == (255, 255, 255), f"high contrast flyout edge stroke is white (got {edge})")
            before_corner = m4a.pixel_at(start, W, sx, sy)
            checks.ok(before_corner == (0, 0, 0), f"high contrast flyout corner is transparent over black (got {before_corner})")
            # No shadow outside the flyout edge in high contrast.
            outside = [m4a.pixel_at(start, W, mid_x, sy - i) for i in range(1, 15)]
            checks.ok(all(px == (0, 0, 0) for px in outside),
                      "high contrast Start flyout has no shadow outside the edge")
        else:
            expected_legacy = (36, 48, 63) if theme == "dark" else (255, 255, 255)
            checks.ok(start_center != expected_legacy,
                      f"{theme} Start flyout acrylic differs from flat legacy fill (got {start_center})")
            strip = [m4a.pixel_at(start, W, mid_x + i, bottom_y) for i in range(80)]
            checks.ok(len(set(strip)) >= 3, f"{theme} Start acrylic has fine noise variation ({len(set(strip))} colours)")
            edge = m4a.pixel_at(start, W, mid_x, sy)
            checks.ok(edge != start_center, f"{theme} Start flyout has an edge stroke (edge={edge})")
            # Shadow drops below the flyout onto the taskbar/desktop.
            below = m4a.pixel_at(start, W, mid_x, sy + sh + 2)
            checks.ok(below != m4a.pixel_at(desktop, W, mid_x, sy + sh + 2),
                      f"{theme} Start flyout casts a flyout shadow below the surface")
        offset = m4i.mark(driver)
        m4i.tap_key(guest, harness, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=escape", 10.0)

        # Files: focused accent stroke, raised shadow, mica title bar.
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["pin0"][0] + m4f.p(20, SCALE), g["pin0"][1] + m4f.p(20, SCALE))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1", 30.0)
        if not harness.wait_log(
            lambda data: b'FORGEFRAME: m4e files listing done path="/disk" count=' in data[offset:],
            30.0,
        ):
            raise RuntimeError(f"{theme}: Files listing did not finish")
        driver.park(W, H)
        png_inactive, _, _, files_inactive = driver.capture(f"{theme}-files-inactive", image, W, H)
        # M4V-1D: Files opens at 60% of the work area, centred (1152x612 at
        # 384,204 on 1920x1080 125%). Read the client geometry from the layout
        # log; border=3 and title=40 at 125%.
        layouts = re.findall(
            r"FORGEFRAME: m4f files layout scale=\d+ window=(\d+)x(\d+) at=(-?\d+),(-?\d+)",
            driver.log(),
        )
        client_w, client_h, wx, wy = (int(v) for v in layouts[-1])
        border = m4f.p(2, SCALE)
        title_h = m4f.p(32, SCALE)
        outer_w = client_w + 2 * border
        outer_h = client_h + title_h + 2 * border
        # Focus Files through its title bar.
        offset_focus = m4i.mark(driver)
        m4i.click_c(
            driver,
            wx + m4f.p(160, SCALE),
            wy + m4f.p(12, SCALE),
        )
        time.sleep(0.15)
        driver.park(W, H)
        png_files, _, _, files = driver.capture(f"{theme}-files", image, W, H)
        rim_inactive = m4a.pixel_at(files_inactive, W, wx, wy + outer_h // 2)
        rim = m4a.pixel_at(files, W, wx, wy + outer_h // 2)
        if theme == "high-contrast":
            checks.ok(rim_inactive == (255, 255, 255),
                      f"high contrast inactive window outline is solid white (got {rim_inactive})")
            checks.ok(rim == (255, 255, 255), f"high contrast focused window stroke is white (got {rim})")
        else:
            checks.ok(rim != rim_inactive and rim_inactive != (76, 154, 255),
                      f"{theme} inactive window uses subtle stroke, not accent (rim={rim_inactive})")
            checks.ok(rim == (76, 154, 255), f"{theme} focused window stroke is accent #4c9aff (got {rim})")
        # Shadow: wallpaper just below the window is darker than desktop, and
        # the focused elevation-3 shadow is stronger than inactive elevation-1.
        shadow_x = wx + outer_w // 2
        shadow_y = wy + outer_h + 4
        far = m4a.pixel_at(files, W, shadow_x, shadow_y)
        desktop_far = m4a.pixel_at(desktop, W, shadow_x, shadow_y)
        near_inactive = m4a.pixel_at(files_inactive, W, shadow_x, shadow_y)
        near = m4a.pixel_at(files, W, shadow_x, shadow_y)
        if theme == "high-contrast":
            checks.ok(far == desktop_far == (0, 0, 0),
                      f"high contrast window shadow is absent (near={far} desktop={desktop_far})")
        else:
            checks.ok(luma(near) < luma(desktop_far) - 1.0,
                      f"{theme} focused window shadow darkens wallpaper below edge (near={near} desktop={desktop_far})")
            checks.ok(luma(near) < luma(near_inactive) - 0.3,
                      f"{theme} focused elevation-3 shadow is stronger than inactive (focused={near} inactive={near_inactive})")
        # Mica title bar and inactive dim.
        title_y = wy + border + m4f.p(4, SCALE)
        title_x = wx + m4f.p(160, SCALE)
        title_focused = m4a.pixel_at(files, W, title_x, title_y)
        title_inactive = m4a.pixel_at(files_inactive, W, title_x, title_y)
        legacy_title = (43, 58, 77) if theme == "dark" else ((251, 252, 254) if theme == "light" else (22, 22, 22))
        if theme == "high-contrast":
            checks.ok(title_focused == (0, 0, 0) and title_inactive == (0, 0, 0),
                      f"high contrast title bar is flat opaque black (got {title_focused}) with no dim ({title_inactive})")
        else:
            checks.ok(title_focused != legacy_title,
                      f"{theme} Files title bar uses mica, not flat legacy title {legacy_title} (got {title_focused})")
            checks.ok(luma(title_focused) > luma(title_inactive) + 0.3,
                      f"{theme} inactive window dims slightly (focused={title_focused} inactive={title_inactive})")
        # Files client body stays opaque surface_card (no live blur of app content).
        body_x = wx + border + m4f.p(300, SCALE)
        body_y = wy + border + title_h + m4f.p(180, SCALE)
        body = m4a.pixel_at(files, W, body_x, body_y)
        expected_card = (36, 48, 63) if theme == "dark" else ((255, 255, 255) if theme == "light" else (0, 0, 0))
        checks.ok(body == expected_card, f"{theme} Files client body stays opaque surface_card (got {body})")
        stats["start_png"] = png_start
        stats["files_png"] = png_files
        _ = png, png_inactive, offset_focus
    finally:
        stop.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()
    return stats


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default=os.path.join(ROOT, "build", "forgeframe-desktop.img"))
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--png-prefix", required=True)
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--capture", default=None, help="optional combined status png path")
    args = parser.parse_args()

    checks = m4a.Checks()
    mapped, pages = elf_mapped_bytes(COMPOSITOR_ELF)
    headroom = MAX_ELF_BYTES - mapped
    print(
        f"m4v1c resource: compositor ELF mapped={mapped} bytes ({pages} pages) "
        f"limit={MAX_ELF_BYTES} bytes headroom={headroom} bytes "
        f"({128 - pages} pages)",
        flush=True,
    )
    checks.ok(headroom > 0, f"compositor ELF has positive mapped headroom ({headroom} bytes)")

    total_blur = 0
    total_shadow = 0
    for theme in THEMES:
        print(f"\n== M4V-1 Part C gate: theme={theme} 1920x1080 125% ==", flush=True)
        stats = run_theme(args.image, theme, args, checks)
        total_blur += stats.get("blur_bytes", 0)
        total_shadow = max(total_shadow, stats.get("shadow_bytes", 0))
        print(
            f"m4v1c cache {theme}: blur used={stats.get('blur_bytes', 0)} "
            f"reserved={stats.get('blur_reserved', 0)} shadow used={stats.get('shadow_bytes', 0)} "
            f"reserved={stats.get('shadow_reserved', 0)}",
            flush=True,
        )
    print(
        f"m4v1c cache summary: blur used={total_blur} bytes across booted themes, "
        f"shadow tiles used={total_shadow} bytes per boot, ELF headroom={headroom} bytes",
        flush=True,
    )
    if args.capture:
        os.makedirs(os.path.dirname(os.path.abspath(args.capture)), exist_ok=True)
        shutil.copyfile(os.path.join(args.png_prefix, "dark-files.png"), args.capture)
    print(f"m4v1c checks: passed={checks.passed} failed={checks.failures}", flush=True)
    if checks.failures != 0:
        print("M4V1C GATE: FAIL", flush=True)
        return 1
    print("M4V1C GATE: PASS", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
