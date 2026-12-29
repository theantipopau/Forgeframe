#!/usr/bin/env python3
"""Milestone 4K Settings app gate.

Boots the desktop image at 256 MiB with a real 1280x800 display and QMP
mouse/keyboard input. Covers:

  * Settings launches from Start, the three-button taskbar pin and the Quick
    Settings link;
  * live theme, accent and wallpaper changes with pixel checks in every state:
    dark, light, high contrast (ignores accent), dark with orange accent,
    solid wallpaper, and back to default;
  * accent reaches focus borders, selection (Files row), primary buttons and
    the Start mark tint;
  * authorisation refusals from the settings probe (unfocused, no input,
    minimised) and acceptance after a fresh click;
  * save to /disk/etc/settings.cfg, warm reboot persistence on the same image,
    wiped file defaults, malformed fixtures (bad UTF-8, oversize, unknown keys,
    bad colours), and a dirty/read-only volume that applies live and shows
    `Settings will not be saved: volume is read-only`;
  * host FAT32 check, idle 0 pixels after a change settles, no leaks.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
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
import m4e_test as m4e  # noqa: E402
import m4i_test as m4i  # noqa: E402
import qemu as qemu_mod  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("m4k-disk")
W, H = 1280, 800

# M4V-1D Settings draws a rounded surface_card panel over color_bg.
DARK_BG = (0x24, 0x30, 0x3F)
LIGHT_BG = (0xFF, 0xFF, 0xFF)
TEXT_DARK = (0xE8, 0xEB, 0xF1)
TEXT_LIGHT = (0x1B, 0x24, 0x30)
ACCENT_BLUE = (0x4C, 0x9A, 0xFF)
ORANGE = (0xFF, 0x8A, 0x3D)
SOLID0 = (0x24, 0x50, 0x6E)
# M4V-1D calm native wallpaper at (800,700) on 1280x800, below the
# 768x451 Settings window (256,150..1024,637) and above the taskbar.
WALL_POINT = (800, 700)
WALL_DARK = (28, 47, 71)
WALL_LIGHT = (213, 226, 241)
WALL_HC = (0, 0, 0)

# M4V-1D: Settings opens at 60% of the work area, centred (768x451 at
# 256,150 on 1280x800 100%). Its 600x480 logical content is centred inside.
WIN_X, WIN_Y = 256, 150
WIN_W, WIN_H = 768, 451
CONTENT_OX = max((WIN_W - 600) // 2, 0)
CONTENT_OY = max((WIN_H - 480) // 2, 0)
CX = WIN_X + 2 + CONTENT_OX
CY = WIN_Y + 2 + 32 + CONTENT_OY
SETTINGS_CLOSE = (WIN_X + WIN_W + 4 - 18, WIN_Y + 18)
# Files opens in the same slot after Settings closes.
FILES_X, FILES_Y = 256, 150
FILES_W, FILES_H = 768, 451
FILES_OX = FILES_X + 2
FILES_OY = FILES_Y + 2 + 32
FILES_CLOSE = (FILES_X + FILES_W + 4 - 18, FILES_Y + 18)

FINAL_CFG = b"theme=light\naccent=#ff8a3d\nwallpaper=#24506e\n"
FINAL_CFG_HASH = hashlib.sha256(FINAL_CFG).hexdigest()

FIXTURES = {
    "bad-utf8": b"theme=light\naccent=\xff\xfe\n",
    "oversize": b"theme=light\n" + (b"x" * 400) + b"\n",
    "unknown-keys": b"theme=light\nfoo=bar\nbaz=qux\n",
    "bad-colours": b"theme=light\naccent=#123456\nwallpaper=#12\n",
}


def ctl(x: int, y: int) -> tuple[int, int]:
    return (CX + x, CY + y)


THEME_DARK = ctl(138, 58)
THEME_LIGHT = ctl(230, 58)
THEME_HC = ctl(340, 58)
WP_DEFAULT = ctl(140, 162)
SETTINGS_BG_POINT = ctl(560, 224)
FOCUS_BORDER = (WIN_X, WIN_Y + 250)


def accent_pt(index: int) -> tuple[int, int]:
    return ctl(96 + index * 44 + 18, 94)


def solid_pt(index: int) -> tuple[int, int]:
    return ctl(210 + index * 44, 162)


def primary_pt(which: str) -> tuple[int, int]:
    # Interior fill pixels clear of the focus ring and button label.
    return {"dark": ctl(102, 58), "light": ctl(194, 58), "high-contrast": ctl(286, 58)}[which]


def build_image(path: str, extra: dict[str, bytes] | None = None, dirty: bool = False) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4K staging directory missing: {STAGE_DIR}")
    for name in ("files", "settings", "terminal", "editor"):
        if not os.path.isfile(os.path.join(STAGE_DIR, "bin", name)):
            raise RuntimeError(f"M4K staged app missing: m4k-disk/bin/{name}")
    if not os.path.isfile(os.path.join(STAGE_DIR, "docs", "settings-probe")):
        raise RuntimeError("M4K staged probe missing: m4k-disk/docs/settings-probe")
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    args = [sys.executable, FAT32_IMAGE, "--minimal", "--out", path]
    if dirty:
        args.append("--dirty")
    args += ["--add-dir", STAGE_DIR]
    temp_dir = None
    if extra:
        temp_dir = tempfile.mkdtemp(prefix="m4k-fixture-")
        for rel, data in extra.items():
            full = os.path.join(temp_dir, rel)
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, "wb") as handle:
                handle.write(data)
        args += ["--add-dir", temp_dir]
    try:
        subprocess.run(args, check=True, stdout=subprocess.DEVNULL)
    finally:
        if temp_dir:
            shutil.rmtree(temp_dir, ignore_errors=True)


def boot(image: str, scratch: str, log_path: str, png_prefix: str, timeout: float):
    guest = m4a.Guest(
        image,
        "256M",
        timeout,
        log_path,
        test_exit=False,
        resolution=(W, H),
        virtio_blk_disk=scratch,
        rtc_base=qemu_mod.GATE_RTC_BASE,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, png_prefix)
    return guest, harness, driver


def start_logger(guest: m4a.Guest, log_path: str, stop: threading.Event) -> None:
    def run() -> None:
        while not stop.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    threading.Thread(target=run, daemon=True).start()


def capture(driver: m4c.Driver, tag: str, image: str):
    driver.park(W, H)
    png, width, height, pixels = driver.capture(tag, image, W, H)
    print(f"captured {png}", flush=True)
    return png, pixels


def expect_px(checks: m4a.Checks, pixels: bytes, label: str, point: tuple[int, int], color) -> None:
    actual = m4a.pixel_at(pixels, W, point[0], point[1])
    checks.ok(actual == color, f"{label} at {point} = {color} (got {actual})")


def expect_point(checks: m4a.Checks, pixels: bytes, label: str, point: tuple[int, int], color) -> None:
    expect_px(checks, pixels, label, point, color)


def settle_frames(driver: m4c.Driver, quiet: float = 0.35, timeout: float = 4.0) -> None:
    deadline = time.monotonic() + timeout
    last = -1
    stable_since = time.monotonic()
    while time.monotonic() < deadline:
        count = driver.log().count("FORGEFRAME: m4a compositor frame=")
        if count != last:
            last = count
            stable_since = time.monotonic()
        elif time.monotonic() - stable_since >= quiet:
            return
        time.sleep(0.08)


def find_pid(log: str, pattern: str) -> int:
    matches = re.findall(pattern, log)
    if not matches:
        raise RuntimeError(f"pid pattern not found: {pattern}")
    return int(matches[-1])


def wait_warning_region(checks: m4a.Checks, pixels: bytes, theme_name: str) -> None:
    color = TEXT_DARK if theme_name == "dark" else TEXT_LIGHT
    region = (CX + 16, CY + 420, 460, 16)
    count = m4c.count_region(pixels, W, region, color)
    checks.ok(count > 30, f"read-only warning line draws text pixels (got {count})")


def check_fat32(checks: m4a.Checks, scratch: str, log_path: str) -> dict:
    report_path = (
        log_path[:-4] + "-fat32.json" if log_path.endswith(".log") else log_path + "-fat32.json"
    )
    result = subprocess.run(
        [sys.executable, FAT32_CHECK, scratch, "--json", report_path, "--allow-dirty"],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    checks.ok(
        result.returncode == 0,
        f"host FAT32 checker exits 0 with --allow-dirty ({result.stdout.strip().splitlines()[0] if result.stdout.strip() else 'no output'})",
    )
    with open(report_path, "r", encoding="utf-8") as handle:
        report = json.load(handle)
    checks.ok(report.get("ok") is True and not report.get("issues"), "host FAT32 report ok with no issues")
    entries = {entry["path"]: entry for entry in report.get("entries", [])}
    entry = entries.get("etc/settings.cfg", {})
    checks.ok(
        entry.get("dir") is False
        and entry.get("size") == len(FINAL_CFG)
        and entry.get("sha256") == FINAL_CFG_HASH,
        "FAT32 checker: etc/settings.cfg holds the saved theme, accent and solid wallpaper",
    )
    checks.ok(
        "etc" in entries and entries["etc"].get("dir") is True,
        "FAT32 checker: etc folder was created for settings.cfg",
    )
    return report


def main_flow(
    args: argparse.Namespace,
    checks: m4a.Checks,
    image: str,
    scratch: str,
    log_path: str,
    png_prefix: str,
    shots: dict[str, str],
) -> None:
    print("phase: main Settings flow", flush=True)
    guest, harness, driver = boot(image, scratch, log_path, png_prefix, args.timeout)
    stop = threading.Event()
    start_logger(guest, log_path, stop)
    g = m4c.taskbar_geom(W, H, 0)
    sx, sy = m4c.start_geom(W, H)
    qs_x, qs_y = m4c.qs_geom(W, H)
    pin_files = (g["pin0"][0] + 20, g["pin0"][1] + 20)
    pin_settings = (g["pin2"][0] + 20, g["pin2"][1] + 20)
    # M4V-1D Start mark follows the active accent (brand-orange when orange,
    # color_text white in high contrast) at local (22,22).
    start_mark = (g["start"][0] + 22, g["start"][1] + 22)
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(driver, "FORGEFRAME: m4k compositor settings source=defaults", 10.0)
        m4i.must_wait(driver, "FORGEFRAME: m4k shell settings source=defaults", 10.0)
        checks.ok(True, "compositor and shell load defaults when /disk/etc/settings.cfg is missing")
        time.sleep(0.5)

        # Launch Settings from Start.
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + 20, g["start"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        m4i.click_c(driver, sx + 420 + 96, sy + 172 + 40)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Settings result=ok", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=launch", 10.0)
        pid_start = find_pid(driver.log()[offset:], r"m4k settings ready pid=(\d+)")
        checks.ok(True, f"Settings launched from Start (pid {pid_start})")
        time.sleep(0.25)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *SETTINGS_CLOSE)
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4k settings closed destroy=0", 10.0)
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={pid_start}", 10.0)
        time.sleep(0.25)

        # Launch Settings from the taskbar pin.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_settings)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Settings result=ok", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 15.0)
        settings_pid = find_pid(driver.log()[offset:], r"m4k settings ready pid=(\d+)")
        checks.ok(settings_pid != pid_start, "Settings launched from the taskbar pin")
        time.sleep(0.25)

        # Focus Settings by clicking the selected Dark button (no change request).
        offset = m4i.mark(driver)
        m4i.click_c(driver, *THEME_DARK)
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4b compositor click-focus owner={settings_pid}", 10.0)
        time.sleep(0.15)
        png, pixels = capture(driver, "m4k-settings-dark", image)
        shots["settings-dark"] = png
        expect_px(checks, pixels, "dark wallpaper", WALL_POINT, WALL_DARK)
        expect_px(checks, pixels, "dark Settings background", SETTINGS_BG_POINT, DARK_BG)
        expect_px(checks, pixels, "dark Settings focused border", FOCUS_BORDER, ACCENT_BLUE)
        expect_px(checks, pixels, "dark primary Dark button", primary_pt("dark"), ACCENT_BLUE)
        expect_px(checks, pixels, "dark Start mark accent dot", start_mark, ACCENT_BLUE)

        # Light theme.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *THEME_LIGHT)
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=light accent=blue wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell theme name=light accent=blue", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings theme theme=light accent=blue wallpaper=default", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        time.sleep(0.25)
        png, pixels = capture(driver, "m4k-settings-light", image)
        shots["settings-light"] = png
        expect_px(checks, pixels, "light wallpaper", WALL_POINT, WALL_LIGHT)
        expect_px(checks, pixels, "light Settings background", SETTINGS_BG_POINT, LIGHT_BG)
        expect_px(checks, pixels, "light Settings focused border", FOCUS_BORDER, ACCENT_BLUE)
        expect_px(checks, pixels, "light primary Light button", primary_pt("light"), ACCENT_BLUE)
        expect_px(checks, pixels, "light Start mark accent dot", start_mark, ACCENT_BLUE)

        # High contrast ignores the accent.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *THEME_HC)
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=high-contrast accent=blue wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell theme name=high-contrast accent=blue", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        time.sleep(0.25)
        png, pixels = capture(driver, "m4k-settings-high-contrast", image)
        shots["settings-high-contrast"] = png
        expect_px(checks, pixels, "high-contrast wallpaper", WALL_POINT, WALL_HC)
        expect_px(checks, pixels, "high-contrast Settings background", SETTINGS_BG_POINT, (0, 0, 0))
        expect_px(checks, pixels, "high-contrast focused border", FOCUS_BORDER, (0xFF, 0xFF, 0xFF))
        expect_px(checks, pixels, "high-contrast primary button", primary_pt("high-contrast"), ACCENT_BLUE)
        expect_px(checks, pixels, "high-contrast Start mark uses color_text", start_mark, (0xFF, 0xFF, 0xFF))

        offset = m4i.mark(driver)
        m4i.click_c(driver, *accent_pt(4))
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=high-contrast accent=orange wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        time.sleep(0.25)
        png, pixels = capture(driver, "m4k-settings-hc-orange", image)
        expect_px(checks, pixels, "high contrast ignores orange accent on focus border", FOCUS_BORDER, (0xFF, 0xFF, 0xFF))
        expect_px(checks, pixels, "high contrast ignores orange accent on primary button", primary_pt("high-contrast"), ACCENT_BLUE)
        expect_px(checks, pixels, "high contrast Start mark stays color_text", start_mark, (0xFF, 0xFF, 0xFF))

        # Dark theme with orange accent.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *THEME_DARK)
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=dark accent=orange wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell theme name=dark accent=orange", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        time.sleep(0.25)
        png, pixels = capture(driver, "m4k-dark-orange", image)
        expect_px(checks, pixels, "dark wallpaper with orange accent", WALL_POINT, WALL_DARK)
        expect_px(checks, pixels, "dark orange Settings focus border", FOCUS_BORDER, ORANGE)
        expect_px(checks, pixels, "dark orange primary button", primary_pt("dark"), ORANGE)
        expect_px(checks, pixels, "dark orange Start mark tint", start_mark, ORANGE)
        expect_px(checks, pixels, "orange accent swatch fill", ctl(96 + 4 * 44 + 6, 80 + 14), ORANGE)
        expect_px(checks, pixels, "selected accent swatch ring uses color_text", ctl(96 + 4 * 44, 80 + 14), TEXT_DARK)

        # Solid wallpaper.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *solid_pt(0))
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=dark accent=orange wallpaper=#24506e",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        time.sleep(0.25)
        png, pixels = capture(driver, "m4k-solid-wallpaper", image)
        shots["desktop-accent"] = png
        expect_px(checks, pixels, "solid wallpaper pixel", WALL_POINT, SOLID0)
        expect_px(checks, pixels, "solid wallpaper keeps dark Settings background", SETTINGS_BG_POINT, DARK_BG)
        expect_px(checks, pixels, "solid wallpaper keeps orange focus border", FOCUS_BORDER, ORANGE)
        expect_px(checks, pixels, "solid wallpaper keeps orange primary button", primary_pt("dark"), ORANGE)
        expect_px(checks, pixels, "solid wallpaper keeps orange Start mark", start_mark, ORANGE)

        # Back to default wallpaper.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *WP_DEFAULT)
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=dark accent=orange wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        time.sleep(0.25)
        _, pixels = capture(driver, "m4k-wallpaper-default", image)
        expect_px(checks, pixels, "default wallpaper restored", WALL_POINT, WALL_DARK)

        # Close Settings.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *SETTINGS_CLOSE)
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={settings_pid}", 10.0)
        time.sleep(0.3)

        # Files: accent reaches selection and focus border.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_files)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1", 20.0)
        root = m4i.wait_files_listing(driver, offset, "/disk", 3)
        checks.ok(set(root) == {"bin", "docs", "etc"}, f"Files sees /disk/bin, docs and etc (got {sorted(root)})")
        offset = m4i.mark(driver)
        m4e.select_row(driver, root["docs"][0])
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files select name="docs"', 10.0)
        time.sleep(0.2)
        png, pixels = capture(driver, "m4k-files-accent", image)
        docs_index = root["docs"][0]
        row_pixel = (FILES_OX + 200, FILES_OY + 99 + docs_index * 24 + 12)
        expect_px(checks, pixels, "Files selected row uses orange accent selection", row_pixel, ORANGE)
        expect_px(checks, pixels, "Files focused window border uses orange accent", (FILES_X, FILES_Y + 250), ORANGE)
        expect_px(checks, pixels, "Start mark stays orange with Files focused", start_mark, ORANGE)

        # Settings probe: authorisation refusals and acceptance.
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs_index)
        docs = m4i.wait_files_listing(driver, offset, "/disk/docs", 2)
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["settings-probe"][0])
        m4i.must_wait_after(
            driver, offset,
            'FORGEFRAME: m4e files open path="/disk/docs/settings-probe" result=spawned child=',
            20.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings-probe ready pid=", 15.0)
        probe_pid = find_pid(driver.log()[offset:], r"m4k settings-probe ready pid=(\d+)")
        m4i.must_wait_after(
            driver,
            offset,
            "FORGEFRAME: m4k sysinfo-compat len104=104 len152=152 len240=240 "
            "len_current=336 len512=336 short8=-1 short103=-1 content=yes tail=yes pass=yes",
            10.0,
        )
        checks.ok(
            True,
            "sysinfo accepts 104..512-byte buffers, copies min(len, struct size), returns bytes written and refuses short buffers",
        )
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings refused requester={probe_pid} reason=unfocused",
            10.0,
        )
        checks.ok(True, "compositor refuses settings changes from an unfocused window")
        focus_offset = m4i.mark(driver)
        m4i.click_c(driver, 830, 420)
        m4i.must_wait_after(
            driver, focus_offset,
            f"FORGEFRAME: m4b compositor click-focus owner={probe_pid}",
            10.0,
        )
        m4i.must_wait_after(
            driver, focus_offset,
            f"FORGEFRAME: m4k compositor settings changed owner={probe_pid} theme=light accent=teal wallpaper=default",
            10.0,
        )
        checks.ok(True, "settings change accepted after a fresh click on the focused window")
        m4i.must_wait_after(
            driver, focus_offset,
            f"FORGEFRAME: m4k compositor settings refused requester={probe_pid} reason=no-input",
            10.0,
        )
        checks.ok(True, "compositor refuses settings changes without a fresh user input event")
        minimize_offset = m4i.mark(driver)
        m4i.click_c(driver, 882, 318)
        m4i.must_wait_after(
            driver, minimize_offset,
            "FORGEFRAME: m4g compositor window-action action=minimize source=button",
            10.0,
        )
        m4i.must_wait_after(
            driver, minimize_offset,
            f"FORGEFRAME: m4k compositor settings refused requester={probe_pid} reason=minimized",
            10.0,
        )
        checks.ok(True, "compositor refuses settings changes from a minimised window")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings-probe done", 25.0)
        checks.ok(True, "settings probe exited cleanly")
        time.sleep(0.3)

        # Close Files cleanly.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *FILES_CLOSE)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files close-request state=closing", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files window-destroy ret=0", 10.0)
        time.sleep(0.3)

        # Quick Settings link launches Settings; set the final persisted state.
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["qs"][0] + 32, g["qs"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 10.0)
        qs_settings = (qs_x + 280 + 44, qs_y + 8 + 12)
        m4i.click_c(driver, *qs_settings)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-close name=quick-settings reason=link", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Settings result=ok", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 15.0)
        pid_link = find_pid(driver.log()[offset:], r"m4k settings ready pid=(\d+)")
        checks.ok(pid_link not in (pid_start, settings_pid), "Quick Settings link launched Settings")
        m4i.must_wait_after(
            driver, offset,
            "FORGEFRAME: m4k settings theme theme=light accent=teal wallpaper=default",
            10.0,
        )
        time.sleep(0.25)
        # Session state after the probe is light/teal/default. Choose orange accent
        # and the first solid wallpaper, then make sure the theme is light.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *accent_pt(4))
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={pid_link} theme=light accent=orange wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *solid_pt(0))
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={pid_link} theme=light accent=orange wallpaper=#24506e",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=ok", 10.0)
        time.sleep(0.25)
        png, pixels = capture(driver, "m4k-final-light", image)
        expect_px(checks, pixels, "final light solid wallpaper pixel", WALL_POINT, SOLID0)
        expect_px(checks, pixels, "final light Settings background", SETTINGS_BG_POINT, LIGHT_BG)
        expect_px(checks, pixels, "final light orange focus border", FOCUS_BORDER, ORANGE)
        expect_px(checks, pixels, "final light orange primary button", primary_pt("light"), ORANGE)
        expect_px(checks, pixels, "final light orange Start mark", start_mark, ORANGE)

        offset = m4i.mark(driver)
        m4i.click_c(driver, *SETTINGS_CLOSE)
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={pid_link}", 10.0)
        time.sleep(0.25)

        # Idle copies 0 pixels after the change settles.
        settle_frames(driver)
        idle_offset = m4i.mark(driver)
        time.sleep(0.6)
        after = driver.log()[idle_offset:]
        checks.ok("FORGEFRAME: m4a compositor frame=" not in after, "idle copies 0 pixels after the settings change settles")

        log = driver.log()
        forbidden = [
            "reason=no-buffer",
            "reason=handle-table-full",
            "reason=handle-pass",
            "reason=mapping-limit",
            "reason=shm create refused",
            "reason=queue-full",
            "copy-error",
            "create-failed",
            "request-failed",
            "recv-error",
            "kernel panic",
        ]
        for needle in forbidden:
            checks.ok(needle not in log, f"log has no {needle!r} failure")
        refusals = re.findall(
            r"FORGEFRAME: m4k compositor settings refused requester=(\d+) reason=([a-z-]+)", log
        )
        checks.ok(
            all(int(pid) == probe_pid for pid, _ in refusals),
            "settings refusals occur only for the authorisation probe",
        )
        reasons = {reason for _, reason in refusals}
        checks.ok(
            {"unfocused", "no-input", "minimized"} <= reasons,
            "settings refusals cover unfocused, no-input and minimized requests",
        )
    finally:
        stop.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def boot_and_check_pixels(
    checks: m4a.Checks,
    image: str,
    scratch: str,
    log_path: str,
    png_prefix: str,
    tag: str,
    expected_logs: list[str],
    wallpaper: tuple[int, int, int],
    start_mark: tuple[int, int, int],
    timeout: float = 80.0,
) -> None:
    guest, harness, driver = boot(image, scratch, log_path, png_prefix, timeout)
    stop = threading.Event()
    start_logger(guest, log_path, stop)
    g = m4c.taskbar_geom(W, H, 0)
    start_mark_pt = (g["start"][0] + 22, g["start"][1] + 22)
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        log = driver.log()
        for needle in expected_logs:
            checks.ok(needle in log, f"{tag}: log has {needle}")
        driver.park(W, H)
        _, pixels = capture(driver, tag, image)
        expect_point(checks, pixels, f"{tag} wallpaper", WALL_POINT, wallpaper)
        expect_point(checks, pixels, f"{tag} Start mark", start_mark_pt, start_mark)
    finally:
        stop.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def readonly_flow(
    args: argparse.Namespace,
    checks: m4a.Checks,
    image: str,
    scratch: str,
    log_path: str,
    png_prefix: str,
) -> None:
    guest, harness, driver = boot(image, scratch, log_path, png_prefix, 90.0)
    stop = threading.Event()
    start_logger(guest, log_path, stop)
    g = m4c.taskbar_geom(W, H, 0)
    pin_settings = (g["pin2"][0] + 20, g["pin2"][1] + 20)
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(driver, "FORGEFRAME: m4k compositor settings source=defaults", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_settings)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 15.0)
        settings_pid = find_pid(driver.log()[offset:], r"m4k settings ready pid=(\d+)")
        time.sleep(0.25)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *THEME_LIGHT)
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=light accent=blue wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell theme name=light accent=blue", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=failed reason=volume is read-only", 10.0)
        m4i.must_wait_after(
            driver, offset,
            "FORGEFRAME: m4k settings warning text=\"Settings will not be saved: volume is read-only\"",
            10.0,
        )
        checks.ok(True, "read-only volume warns Settings will not be saved: volume is read-only")
        time.sleep(0.3)
        _, pixels = capture(driver, "m4k-readonly-light", image)
        expect_px(checks, pixels, "read-only volume still applies light wallpaper live", WALL_POINT, WALL_LIGHT)
        expect_px(checks, pixels, "read-only volume still applies light theme live", SETTINGS_BG_POINT, LIGHT_BG)
        wait_warning_region(checks, pixels, "light")
    finally:
        stop.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, help="desktop kernel image")
    parser.add_argument("--memory", default="256M", help="QEMU memory (256M)")
    parser.add_argument("--timeout", type=float, default=90.0, help="timeout for the main boot")
    parser.add_argument("--log-prefix", required=True, help="log path prefix")
    parser.add_argument("--png-prefix", required=True, help="screenshot directory prefix")
    parser.add_argument("--scratch", required=True, help="main scratch image path")
    args = parser.parse_args()
    if args.memory != "256M":
        raise SystemExit("M4K gate runs at 256M")
    os.makedirs(os.path.dirname(os.path.abspath(args.log_prefix)), exist_ok=True)
    os.makedirs(args.png_prefix, exist_ok=True)
    checks = m4a.Checks()
    shots: dict[str, str] = {}
    # Keep m4e row helpers (select_row) on the M4V-1D default Files geometry.
    m4e.set_geometry(W, H)

    build_image(args.scratch)

    # Boot 1: full Settings flow and save.
    main_flow(args, checks, args.image, args.scratch, args.log_prefix + ".log", args.png_prefix, shots)
    if checks.failures:
        print(f"m4k main flow: {checks.failures} check(s) failed", flush=True)
        return 1
    check_fat32(checks, args.scratch, args.log_prefix + ".log")

    # Boot 2: warm reboot on the same image loads the persisted settings.
    persist_scratch = os.path.splitext(args.scratch)[0] + "-persist.img"
    shutil.copyfile(args.scratch, persist_scratch)
    boot_and_check_pixels(
        checks,
        args.image,
        persist_scratch,
        args.log_prefix + "-persist.log",
        args.png_prefix,
        "m4k-persist",
        [
            "FORGEFRAME: m4k compositor settings source=file theme=light accent=orange wallpaper=#24506e",
            "FORGEFRAME: m4k shell settings source=file theme=light accent=orange wallpaper=#24506e",
        ],
        SOLID0,
        ORANGE,
    )

    # Wipe: the same staged content with no etc/settings.cfg gives defaults.
    wipe_scratch = os.path.splitext(args.scratch)[0] + "-wipe.img"
    build_image(wipe_scratch)
    boot_and_check_pixels(
        checks,
        args.image,
        wipe_scratch,
        args.log_prefix + "-wipe.log",
        args.png_prefix,
        "m4k-wipe",
        [
            "FORGEFRAME: m4k compositor settings source=defaults",
            "FORGEFRAME: m4k shell settings source=defaults",
        ],
        WALL_DARK,
        ACCENT_BLUE,
    )

    # Malformed fixtures: bad UTF-8, oversize, unknown keys, bad colour values.
    fixture_expectations = {
        "bad-utf8": (
            [
                "FORGEFRAME: m4k compositor settings rejected reason=not-utf8 action=defaults",
                "FORGEFRAME: m4k compositor settings source=defaults theme=dark accent=blue wallpaper=default",
            ],
            WALL_DARK,
            ACCENT_BLUE,
        ),
        "oversize": (
            [
                "FORGEFRAME: m4k compositor settings rejected reason=too-large action=defaults",
                "FORGEFRAME: m4k compositor settings source=defaults theme=dark accent=blue wallpaper=default",
            ],
            WALL_DARK,
            ACCENT_BLUE,
        ),
        "unknown-keys": (
            [
                "FORGEFRAME: m4k compositor settings unknown key=foo action=ignore",
                "FORGEFRAME: m4k compositor settings unknown key=baz action=ignore",
                "FORGEFRAME: m4k compositor settings source=file theme=light accent=blue wallpaper=default",
            ],
            WALL_LIGHT,
            ACCENT_BLUE,
        ),
        "bad-colours": (
            [
                "FORGEFRAME: m4k compositor settings invalid key=accent reason=not-in-palette action=default",
                "FORGEFRAME: m4k compositor settings invalid key=wallpaper reason=bad-value action=default",
                "FORGEFRAME: m4k compositor settings source=file theme=light accent=blue wallpaper=default",
            ],
            WALL_LIGHT,
            ACCENT_BLUE,
        ),
    }
    for name, data in FIXTURES.items():
        scratch = os.path.splitext(args.scratch)[0] + f"-{name}.img"
        build_image(scratch, extra={"etc/settings.cfg": data})
        expected_logs, wallpaper, mark = fixture_expectations[name]
        boot_and_check_pixels(
            checks,
            args.image,
            scratch,
            args.log_prefix + f"-{name}.log",
            args.png_prefix,
            f"m4k-{name}",
            expected_logs,
            wallpaper,
            mark,
        )

    # Read-only volume: dirty image mounts read-only, changes still apply live.
    dirty_scratch = os.path.splitext(args.scratch)[0] + "-dirty.img"
    build_image(dirty_scratch, dirty=True)
    readonly_flow(
        args,
        checks,
        args.image,
        dirty_scratch,
        args.log_prefix + "-readonly.log",
        args.png_prefix,
    )

    print(f"checks: {checks.passed} passed, {checks.failures} failed", flush=True)
    print(f"shots: {shots}", flush=True)
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
