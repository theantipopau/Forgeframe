#!/usr/bin/env python3
"""Milestone 4J desktop usability gate.

Boots the desktop image at 256 MiB with a real 1280x800 display and a fresh
64 MiB FAT32 scratch disk seeded from build/user/m4j-disk (`bin/files`,
`bin/editor`, `bin/terminal` and the docs fixtures). Real QMP mouse and
keyboard input drives Files, Editor and Terminal:

  * central file associations: .txt/.cfg open in Editor, a real ELF launches
    through the program path, a text file named .exe is not executed and an
    unknown type gets the clear unsupported message;
  * shared desktop clipboard: Editor copy -> Terminal paste, Terminal copy ->
    Editor paste, and the clipboard is cleared when the owner exits;
  * clipboard privacy: the compositor refuses reads from an unfocused probe
    window, accepts one read after a user click, refuses a read with no fresh
    input, and refuses reads from a minimised window;
  * context menus in Files, Editor and Terminal with mouse and keyboard
    navigation, Escape/outside-click close, close-request dismissal and real
    dark, light and high-contrast screenshots;
  * keyboard shortcuts: Editor Ctrl+A/C/X/V/Z/Y/S and Ctrl+Shift+S, Terminal
    Ctrl+V paste and Ctrl+C cancel-line (command semantics preserved);
  * focus and input isolation between windows;
  * no clipboard or handle leak errors.

After closing the guest, `scripts/fat32_check.py --allow-dirty` checks the
host FAT32 image and the saved files' bytes.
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
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4i_test as m4i  # noqa: E402
import desktop_layout as dl  # noqa: E402
import qemu as qemu_mod  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("m4j-disk")
SCRATCH_BYTES = 64 * 1024 * 1024

SAMPLE = b"alpha\nbeta\ngamma\n"
CRLF = b"key=one\r\nkey=two\r\n"
NOTES_EXE = b"Not a program: this text file only looks executable.\n"
UNKNOWN_BIN = b"\x00\x01\x02\x03 binary data \xff\xfe"
with open(os.path.join(ROOT, "build", "user", "m3e-args.elf"), "rb") as _helper:
    HELPER_ELF = _helper.read()

# Desktop geometry is read from the compositor/shell layout log lines.
SHELL: dl.ShellLayout | None = None
FILES: dl.FilesGeom | None = None
ED: dl.EditorGeom | None = None
TERM: dl.TerminalGeom | None = None
WALLPAPER_POINTS = ((640, 60), (100, 300), (640, 700), (1180, 400), (1200, 650))
THEMES = (
    {
        "name": "dark",
        "index": 0,
        "suffix": "",
        "border": (0x3A, 0x4A, 0x5E),
        "fill": (0x2B, 0x3A, 0x4D),
        "selection": (0x4C, 0x9A, 0xFF),
        "selection_text": (0x00, 0x00, 0x00),
        "title_bg": (0x2B, 0x3A, 0x4D),
        "surface": (0x24, 0x30, 0x3F),
        "field_bg": (0x18, 0x21, 0x2C),
        "elevation": (10, 30, 86),
    },
    {
        "name": "light",
        "index": 1,
        "suffix": "-light",
        "border": (0xC5, 0xCD, 0xEB),
        "fill": (0xE6, 0xEB, 0xF2),
        "selection": (0x4C, 0x9A, 0xFF),
        "selection_text": (0x00, 0x00, 0x00),
        "title_bg": (0xE6, 0xEB, 0xF2),
        "surface": (0xFF, 0xFF, 0xFF),
        "field_bg": (0xFF, 0xFF, 0xFF),
        "elevation": (10, 30, 86),
    },
    {
        "name": "high-contrast",
        "index": 2,
        "suffix": "-high-contrast",
        "border": (0xFF, 0xFF, 0xFF),
        "fill": (0x16, 0x16, 0x16),
        "selection": (0xFF, 0xFF, 0x00),
        "selection_text": (0x00, 0x00, 0x00),
        "title_bg": (0x16, 0x16, 0x16),
        "surface": (0x00, 0x00, 0x00),
        "field_bg": (0x00, 0x00, 0x00),
        "elevation": (0, 0, 0),
    },
)
THEME_BY_NAME = {theme["name"]: theme for theme in THEMES}
THEME_BY_INDEX = {theme["index"]: theme for theme in THEMES}
FULL_SCREEN_PIXELS = 1280 * 800
ALLOWED_SHORTCUT_ACTIONS = {
    "alt-tab",
    "win-d",
    "win-e",
    "win-a",
    "win-n",
    "win-reserved",
}


def term_cell(col: int, row: int) -> tuple[int, int]:
    return TERM.cell(col, row)


def term_right() -> tuple[int, int]:
    return TERM.at(218, 136)


def term_right2() -> tuple[int, int]:
    return TERM.at(218, 166)


def editor_cell(col: int, row: int) -> tuple[int, int]:
    return ED.cell(col, row)


def editor_right() -> tuple[int, int]:
    return ED.pt(172, 122)


def editor_right2() -> tuple[int, int]:
    return ED.pt(138, 236)


def editor_focus_point() -> tuple[int, int]:
    """A point on the Editor's client edge that stays visible beside the Files
    window when Editor is cascaded one slot below it."""
    return ED.win.client(ED.win.w - 10, 200)


def files_row_point(index: int) -> tuple[int, int]:
    return FILES.row(index)


def files_menu_rect(driver: m4c.Driver, offset: int, needle: str, width: int, rows: int) -> tuple[int, int, int, int]:
    open_x, open_y = dl.menu_open(driver.log(), needle, offset)
    return dl.context_menu_rect(FILES.win, open_x, open_y, width, 24, rows)


ISQRT = __import__("math").isqrt


def blend_rgb(fg: tuple[int, int, int], bg: tuple[int, int, int], alpha: int) -> tuple[int, int, int]:
    return tuple((f * alpha + b * (255 - alpha) + 127) // 255 for f, b in zip(fg, bg))


_SHADOW_TILES: dict[tuple[int, int, int, int], list[list[int]]] = {}


def shadow_alpha_at(
    elevation: tuple[int, int, int], px: int, py: int, win: dl.Window, radius: int = 8
) -> int:
    """Mirror of user/src/ui/surface.rs shadow_alpha_at (9-slice shadow)."""
    dy, blur, alpha = elevation
    if alpha == 0 or blur <= 0 or radius <= 0:
        return 0
    key = (dy, blur, alpha, radius)
    tile = _SHADOW_TILES.get(key)
    if tile is None:
        corner = max(1, min(blur + radius, 80))
        tile = [[0] * corner for _ in range(corner)]
        b4 = blur * 4
        r4 = radius * 4
        cx = b4 + r4
        for ty in range(corner):
            py4 = ty * 4 + 2
            for tx in range(corner):
                px4 = tx * 4 + 2
                if px4 < cx and py4 < cx:
                    dist4 = ISQRT((cx - px4) ** 2 + (cx - py4) ** 2)
                    d4 = dist4 - r4
                elif py4 < b4:
                    d4 = b4 - py4
                elif px4 < b4:
                    d4 = b4 - px4
                else:
                    d4 = -min(py4 - b4, px4 - b4)
                u = ((b4 - d4) * 256) // (2 * b4)
                u = max(0, min(256, u))
                cov = u * u * (3 * 256 - 2 * u) // 65536
                tile[ty][tx] = max(0, min(255, (cov * alpha) // 255))
        _SHADOW_TILES[key] = tile
    corner = len(tile)
    ix = win.x - blur
    iy = win.y + dy - blur
    iw = win.outer_w + 2 * blur
    ih = win.outer_h + 2 * blur
    lx = px - ix
    ly = py - iy
    if lx < 0 or ly < 0 or lx >= iw or ly >= ih:
        return 0
    tx = lx if lx < corner else (iw - 1 - lx if lx >= iw - corner else corner - 1)
    ty = ly if ly < corner else (ih - 1 - ly if ly >= ih - corner else corner - 1)
    if tx < 0 or ty < 0 or tx >= corner or ty >= corner:
        return 0
    return tile[ty][tx]


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4J staging directory missing: {STAGE_DIR}")
    for name in ("files", "editor", "terminal"):
        if not os.path.isfile(os.path.join(STAGE_DIR, "bin", name)):
            raise RuntimeError(f"M4J staged app missing: m4j-disk/bin/{name}")
    if not os.path.isfile(os.path.join(STAGE_DIR, "docs", "clip-probe")):
        raise RuntimeError("M4J staged probe missing: m4j-disk/docs/clip-probe")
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
            STAGE_DIR,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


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
        time.sleep(0.22)
        guest.read_serial(0.06)
        return
    raise RuntimeError(f"cursor did not settle at {x},{y} for right click")


def key(driver: m4c.Driver, qcode: str) -> None:
    m4i.tap_key(driver.guest, driver.harness, qcode)


def text(driver: m4c.Driver, value: str) -> None:
    m4i.send_text(driver.guest, driver.harness, value)


def combo(driver: m4c.Driver, mods: list[str], name: str) -> None:
    m4i.combo(driver.guest, driver.harness, mods, name)


def capture(driver: m4c.Driver, tag: str, w: int, h: int):
    driver.park(w, h)
    png, width, height, pixels = driver.capture(tag, tag, w, h)
    print(f"captured {png}", flush=True)
    return png, width, height, pixels


def set_theme_via_settings(
    driver: m4c.Driver,
    width: int,
    height: int,
    target_name: str,
    app_log_prefixes: tuple[str, ...] = (),
    run_n: int = 1,
) -> int:
    """Change the desktop theme through the Settings app (M4K).

    Launches Settings from its taskbar pin, clicks the theme button, waits for
    the compositor, shell and open apps to receive the change and the save
    result, then closes Settings. Returns the Settings pid.
    """
    theme = THEME_BY_NAME[target_name]
    # The M4J theme switches happen with one unpinned running group (Editor),
    # which shifts the centred taskbar by half a run slot.
    g = SHELL.taskbar(run_n)
    pin_settings = dl.center(g["pin2"])
    offset = m4i.mark(driver)
    m4i.click_c(driver, *pin_settings)
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 15.0)
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings theme theme=", 10.0)
    pid = find_pid(driver.log()[offset:], r"m4k settings ready pid=(\d+)")
    settings = dl.SettingsGeom(dl.last_window(driver.log(), offset, owner=pid, wid=1))
    click_offset = m4i.mark(driver)
    m4i.click_c(driver, *settings.theme(target_name))
    m4i.must_wait_after(
        driver,
        click_offset,
        f"FORGEFRAME: m4k compositor settings changed owner={pid} theme={target_name} accent=blue wallpaper=default",
        10.0,
    )
    m4i.must_wait_after(
        driver,
        click_offset,
        f"FORGEFRAME: m4j compositor theme index={theme['index']} name={target_name}",
        10.0,
    )
    m4i.must_wait_after(
        driver, click_offset, f"FORGEFRAME: m4c shell theme name={target_name}", 10.0
    )
    for prefix in app_log_prefixes:
        m4i.must_wait_after(
            driver, click_offset, f"{prefix}theme name={target_name}", 10.0
        )
    m4i.must_wait_after(
        driver, click_offset, "FORGEFRAME: m4k settings save result=", 10.0
    )
    close_offset = m4i.mark(driver)
    m4i.click_c(driver, *settings.win.close)
    m4i.must_wait_after(driver, close_offset, "FORGEFRAME: m4k settings closed destroy=0", 10.0)
    m4i.must_wait_after(
        driver, close_offset, f"FORGEFRAME: m4a compositor window-destroy owner={pid}", 10.0
    )
    m4i.must_wait_after(
        driver, close_offset, f"FORGEFRAME: m4a compositor peer-gone pid={pid}", 10.0
    )
    time.sleep(0.25)
    return pid


def capture_context_themes(
    driver: m4c.Driver,
    log_prefix: str,
    base: str,
    app: str,
    width: int,
    height: int,
    shots: dict[str, str],
    checks: m4a.Checks,
    win: dl.Window,
    menu_offset: int,
    menu_width: int,
    menu_rows: int,
    shared: dict[tuple[str, str], tuple[tuple[int, int, int], tuple[int, int, int]]],
    menu_open_point: tuple[int, int],
    menu_open_needle: str,
    menu_close_needle: str,
    run_n: int = 1,
) -> None:
    row_h = 24

    def menu_rect_at(offset: int) -> tuple[int, int, int, int]:
        open_x, open_y = dl.menu_open(driver.log(), menu_open_needle, offset)
        return dl.context_menu_rect(win, open_x, open_y, menu_width, row_h, menu_rows)

    menu_x, menu_y, menu_w, menu_h = menu_rect_at(menu_offset)

    def close_menu() -> None:
        offset = m4i.mark(driver)
        key(driver, "esc")
        m4i.must_wait_after(driver, offset, menu_close_needle, 10.0)
        time.sleep(0.15)

    def open_menu() -> None:
        nonlocal menu_x, menu_y, menu_w, menu_h
        offset = m4i.mark(driver)
        right_click(driver, *menu_open_point)
        m4i.must_wait_after(driver, offset, menu_open_needle, 10.0)
        time.sleep(0.15)
        menu_x, menu_y, menu_w, menu_h = menu_rect_at(offset)

    def inspect(pixels: bytes, theme: dict, focused: bool, tag: str) -> None:
        name = theme["name"]
        border_px = m4a.pixel_at(pixels, width, menu_x + menu_w - 1, menu_y + menu_h // 2)
        fill_px = m4a.pixel_at(pixels, width, menu_x + menu_w - 8, menu_y + menu_h - 6)
        checks.ok(
            border_px == theme["border"],
            f"{app} {name} {tag} menu border pixel = {theme['border']} (got {border_px})",
        )
        checks.ok(
            fill_px == theme["fill"],
            f"{app} {name} {tag} menu fill pixel = {theme['fill']} (got {fill_px})",
        )
        shared[(app, name)] = (border_px, fill_px)
        if focused:
            highlight = m4a.pixel_at(pixels, width, menu_x + menu_w - 8, menu_y + row_h // 2)
            checks.ok(
                highlight == theme["selection"],
                f"{app} {name} focused menu item fill = {theme['selection']} (got {highlight})",
            )
            label_text = m4c.count_region(
                pixels,
                width,
                (menu_x + 6, menu_y + 2, menu_w - 12, row_h - 4),
                theme["selection_text"],
            )
            checks.ok(
                label_text > 0,
                f"{app} {name} focused menu text uses selection text {theme['selection_text']}",
            )
            if name == "high-contrast":
                checks.ok(
                    highlight == (0xFF, 0xFF, 0x00) and label_text > 0,
                    f"{app} high-contrast focus is yellow with black text like list selection",
                )

    dark = THEME_BY_NAME["dark"]
    current = "dark"
    png, w, h, pixels = capture(driver, base, width, height)
    shots[base] = png
    inspect(pixels, dark, False, "unfocused")
    for name in ("light", "high-contrast", "dark"):
        theme = THEME_BY_NAME[name]
        if name != current:
            close_menu()
            set_theme_via_settings(driver, width, height, name, (log_prefix,), run_n)
            open_menu()
            current = name
        time.sleep(0.2)
        if theme["suffix"]:
            png, w, h, pixels = capture(driver, base + theme["suffix"], width, height)
            shots[base + theme["suffix"]] = png
            inspect(pixels, theme, False, "unfocused")
    # Arrow-key focus on the first item, captured in all three themes. Theme
    # changes go through Settings, so the menu is reopened for each capture.
    key(driver, "down")
    time.sleep(0.1)
    tag = base + "-focus"
    png, w, h, pixels = capture(driver, tag, width, height)
    shots[tag] = png
    inspect(pixels, dark, True, "focused")
    for name in ("light", "high-contrast", "dark"):
        theme = THEME_BY_NAME[name]
        if name != current:
            close_menu()
            set_theme_via_settings(driver, width, height, name, (log_prefix,), run_n)
            open_menu()
            current = name
            key(driver, "down")
            time.sleep(0.1)
            checks.ok(True, f"{app} {name}: theme changed through Settings and menu reopened")
        if theme["suffix"]:
            tag = base + "-focus" + theme["suffix"]
            png, w, h, pixels = capture(driver, tag, width, height)
            shots[tag] = png
            inspect(pixels, theme, True, "focused")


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


def wallpaper_expected(theme: dict, x: int, y: int, width: int, height: int) -> tuple[int, int, int]:
    if theme["index"] == 2:
        return (0, 0, 0)
    return m4a.wallpaper_pixel(x, y, width, height, theme["index"])


def corner_expected(
    theme: dict,
    kind: str,
    x: int,
    y: int,
    width: int,
    height: int,
    moved: dl.Window,
) -> tuple[int, int, int]:
    """Pixel of a rounded Files corner: the window behind (possibly dimmed as
    inactive) or the wallpaper, with the focused Files shadow blended over it."""
    if kind == "title_bg":
        color = theme["title_bg"]
    elif kind == "field_bg":
        color = theme["field_bg"]
    else:
        color = wallpaper_expected(theme, x, y, width, height)
    if kind != "wallpaper" and theme["name"] != "high-contrast":
        color = blend_rgb((0, 0, 0), color, 22)
    shadow = shadow_alpha_at(theme["elevation"], x, y, moved)
    if shadow:
        color = blend_rgb((0, 0, 0), color, shadow)
    return color


def check_theme_pixels(
    checks: m4a.Checks,
    pixels: bytes,
    width: int,
    height: int,
    theme: dict,
    corners: tuple[tuple[int, int, str], ...],
    moved: dl.Window,
) -> None:
    name = theme["name"]
    for x, y in WALLPAPER_POINTS:
        expected = wallpaper_expected(theme, x, y, width, height)
        actual = m4a.pixel_at(pixels, width, x, y)
        checks.ok(
            actual == expected,
            f"{name} wallpaper pixel ({x},{y}) = {expected} (got {actual})",
        )
    if name == "high-contrast":
        region = (20, 60, 220, 600)
        black = m4c.count_region(pixels, width, region, (0, 0, 0))
        checks.ok(
            black == region[2] * region[3],
            f"high-contrast wallpaper is a plain solid colour, no pattern (got {black} black pixels)",
        )
    labels = {
        "title_bg": "shows the Editor title behind",
        "field_bg": "shows the Editor behind",
        "wallpaper": "shows the wallpaper behind",
    }
    for (x, y), kind in corners:
        expected = corner_expected(theme, kind, x, y, width, height, moved)
        actual = m4a.pixel_at(pixels, width, x, y)
        checks.ok(
            actual == expected,
            f"{name} Files rounded corner ({x},{y}) {labels[kind]} = {expected} (got {actual})",
        )


def check_theme_and_corners(
    driver: m4c.Driver,
    guest: m4a.Guest,
    harness: m4b.Harness,
    checks: m4a.Checks,
    width: int,
    height: int,
    shots: dict[str, str],
) -> None:
    print("phase: theme wallpaper and window corners", flush=True)
    drag_pattern = re.compile(
        r"FORGEFRAME: m4b compositor window-drag owner=\d+ id=\d+ x=(-?\d+) y=(-?\d+)"
    )
    files_win = FILES.win
    # Drag Files down-right so its top-left rounded corner sits over the
    # Editor title bar (cascaded one slot below) and the other corners over
    # the wallpaper.
    delta_x, delta_y = 100, 40
    start = files_win.title(130)
    offset = m4i.mark(driver)
    m4i.drag(guest, harness, start[0], start[1], start[0] + delta_x, start[1] + delta_y)
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor window-drag owner=", 10.0)
    time.sleep(0.2)
    last = drag_pattern.findall(driver.log()[offset:])
    moved_x, moved_y = files_win.x + delta_x, files_win.y + delta_y
    checks.ok(
        bool(last) and last[-1] == (str(moved_x), str(moved_y)),
        f"Files dragged to overlapping position {moved_x},{moved_y} (got {last[-1] if last else None})",
    )
    moved = files_win.moved(delta_x, delta_y)
    corners = (
        ((moved.x, moved.y), "title_bg"),
        ((moved.right - 1, moved.y), "wallpaper"),
        ((moved.x, moved.bottom - 1), "wallpaper"),
        ((moved.right - 1, moved.bottom - 1), "wallpaper"),
    )
    driver.park(width, height)
    png, w, h, pixels = capture(driver, "theme-wallpaper-dark", width, height)
    shots["theme-wallpaper-dark"] = png
    check_theme_pixels(checks, pixels, width, height, THEME_BY_NAME["dark"], corners, moved)
    for name in ("light", "high-contrast", "dark"):
        theme = THEME_BY_NAME[name]
        theme_offset = m4i.mark(driver)
        set_theme_via_settings(
            driver,
            width,
            height,
            name,
            ("FORGEFRAME: m4e files ", "FORGEFRAME: m4i editor "),
        )
        slice_text = driver.log()[theme_offset:]
        full_frames = re.findall(
            r"FORGEFRAME: m4a compositor frame=\d+ windows=\d+ damage_rects=1 "
            r"pixels-copied=1024000",
            slice_text,
        )
        checks.ok(
            len(full_frames) == 1,
            f"{name}: redraws the whole screen exactly once on a theme switch (got {len(full_frames)})",
        )
        settle_frames(driver)
        idle_offset = m4i.mark(driver)
        time.sleep(0.5)
        after = driver.log()[idle_offset:]
        checks.ok(
            "FORGEFRAME: m4a compositor frame=" not in after,
            f"{name}: idle copies 0 pixels after the theme switch",
        )
        tag = "theme-wallpaper-" + name
        png, w, h, pixels = capture(driver, tag, width, height)
        shots[tag] = png
        check_theme_pixels(checks, pixels, width, height, theme, corners, moved)
    end = moved.title(130)
    offset = m4i.mark(driver)
    m4i.drag(guest, harness, end[0], end[1], end[0] - delta_x, end[1] - delta_y)
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor window-drag owner=", 10.0)
    time.sleep(0.2)
    last = drag_pattern.findall(driver.log()[offset:])
    checks.ok(
        bool(last) and last[-1] == (str(files_win.x), str(files_win.y)),
        f"Files dragged back to {files_win.x},{files_win.y} (got {last[-1] if last else None})",
    )
    time.sleep(0.2)


def find_pid(log: str, pattern: str) -> int:
    matches = re.findall(pattern, log)
    if not matches:
        raise RuntimeError(f"pid pattern not found: {pattern}")
    return int(matches[-1])


def check_fat32(checks: m4a.Checks, scratch: str, log_path: str) -> None:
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
    try:
        with open(report_path, "r", encoding="utf-8") as handle:
            report = json.load(handle)
    except (OSError, ValueError) as error:
        checks.ok(False, f"host FAT32 report readable ({error})")
        return
    checks.ok(report.get("ok") is True and not report.get("issues"), "host FAT32 report ok with no issues")
    entries = {entry["path"]: entry for entry in report.get("entries", [])}
    expected = {
        "docs/sample.txt": SAMPLE,
        "docs/crlf.cfg": CRLF,
        "docs/notes.exe": NOTES_EXE,
        "docs/helper": HELPER_ELF,
        "docs/binary.txt": HELPER_ELF,
        "docs/unknown.bin": UNKNOWN_BIN,
    }
    for path, data in expected.items():
        entry = entries.get(path, {})
        checks.ok(
            entry.get("dir") is False
            and entry.get("size") == len(data)
            and entry.get("sha256") == hashlib.sha256(data).hexdigest(),
            f"FAT32 checker: {path} is {len(data)} bytes with the expected SHA-256",
        )
    renamed = entries.get("docs/renamed.txt", {})
    checks.ok(
        renamed.get("dir") is False
        and renamed.get("size") == len(SAMPLE)
        and renamed.get("sha256") == hashlib.sha256(SAMPLE).hexdigest(),
        "FAT32 checker: renamed.txt holds the renamed 17-byte copy",
    )
    checks.ok(
        report.get("fsinfo_free") == report.get("free_clusters"),
        "FAT32 checker: FSInfo free count matches actual free clusters after cluster unlink",
    )
    checks.ok(
        "docs/delete-me.txt" not in entries,
        "FAT32 checker: deleted 1500-byte delete-me.txt is gone",
    )
    checks.ok(
        "docs/sample copy.txt" not in entries,
        "FAT32 checker: no leftover sample copy.txt after rename",
    )


def main() -> int:
    global SHELL, FILES, ED, TERM
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default="build/logs/m4j-gate")
    parser.add_argument("--png-prefix", default="build/screenshots/m4j-gate")
    parser.add_argument("--scratch", default="build/logs/m4j-scratch.img")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    try:
        width, height = (int(part) for part in args.resolution.lower().split("x", 1))
    except ValueError:
        raise SystemExit(f"bad --resolution {args.resolution!r}")
    if (width, height) != (1280, 800):
        raise SystemExit("M4J gate runs at 1280x800")
    if args.memory not in ("256M", "512M"):
        raise SystemExit("M4J gate uses 256M or 512M")

    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(args.png_prefix, exist_ok=True)
    generate_scratch(args.scratch)
    checks = m4a.Checks()
    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=args.scratch,
        rtc_base=qemu_mod.GATE_RTC_BASE,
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

    logger_thread = threading.Thread(target=serial_logger, daemon=True)
    logger_thread.start()
    shots: dict[str, str] = {}
    shared_menu_pixels: dict[tuple[str, str], tuple[tuple[int, int, int], tuple[int, int, int]]] = {}
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
        time.sleep(0.6)
        SHELL = dl.shell_layout(driver.log())
        g0 = SHELL.taskbar(0)
        g1 = SHELL.taskbar(1)
        pin_files = dl.center(g1["pin0"])
        pin_term = dl.center(g1["pin1"])
        pin_edit = dl.center(g1["run0"])

        # ---- Files launch and docs listing ----
        offset = m4i.mark(driver)
        m4i.click_c(driver, *dl.center(g0["pin0"]))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1", 25.0)
        FILES = dl.FilesGeom(dl.last_window(driver.log()[offset:], wid=1))
        disk_entries = m4i.wait_files_listing(driver, offset, "/disk", 2)
        checks.ok(set(disk_entries) == {"bin", "docs"}, "/disk lists bin and docs")
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, disk_entries["docs"][0])
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
        docs = m4i.wait_files_listing(driver, offset, "/disk/docs", 8)
        checks.ok(
            set(docs)
            == {
                "binary.txt",
                "clip-probe",
                "crlf.cfg",
                "delete-me.txt",
                "helper",
                "notes.exe",
                "sample.txt",
                "unknown.bin",
            },
            "/disk/docs lists the eight M4J fixtures",
        )
        log = driver.log()
        helper_line = re.search(r'entry path="/disk/docs/helper"[^\r\n]*', log)
        unknown_line = re.search(r'entry path="/disk/docs/unknown.bin"[^\r\n]*', log)
        binary_line = re.search(r'entry path="/disk/docs/binary.txt"[^\r\n]*', log)
        checks.ok(
            helper_line is not None and " type=program" in helper_line.group(0),
            "Files type column classifies valid ELF helper as Program",
        )
        checks.ok(
            unknown_line is not None and " type=file" in unknown_line.group(0),
            "Files type column classifies unknown.bin as File",
        )
        checks.ok(
            binary_line is not None
            and " type=program" not in binary_line.group(0)
            and " type=text" in binary_line.group(0),
            "plain text with .txt keeps its text association, not Program",
        )
        files_pid = find_pid(log, r"FORGEFRAME: m4b compositor click-focus owner=(\d+)")
        checks.ok(files_pid > 0, "Files window has a compositor owner pid")

        # ---- Clipboard privacy: focused, visible and user-input gated ----
        print("phase: clipboard privacy", flush=True)
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["clip-probe"][0])
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/clip-probe" result=spawned child=',
            20.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j clip-probe ready pid=", 15.0)
        probe_pid = find_pid(driver.log()[offset:], r"m4j clip-probe ready pid=(\d+)")
        probe_win = dl.last_window(driver.log(), offset, owner=probe_pid, wid=1)
        checks.ok(probe_pid > 0 and probe_pid != files_pid, "privacy probe has its own pid")
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j clipboard refused action=get requester={probe_pid} reason=unfocused",
            10.0,
        )
        checks.ok(True, "compositor refuses clipboard reads from an unfocused window")
        focus_offset = m4i.mark(driver)
        m4i.click_c(driver, *probe_win.client(128, 86))
        m4i.must_wait_after(
            driver,
            focus_offset,
            f"FORGEFRAME: m4b compositor click-focus owner={probe_pid}",
            10.0,
        )
        m4i.must_wait_after(
            driver,
            focus_offset,
            f"FORGEFRAME: m4j clipboard get owner=0 requester={probe_pid} bytes=0",
            10.0,
        )
        checks.ok(True, "clipboard read is accepted after a user click on the focused window")
        m4i.must_wait_after(
            driver,
            focus_offset,
            f"FORGEFRAME: m4j clipboard refused action=get requester={probe_pid} reason=no-input",
            10.0,
        )
        checks.ok(True, "compositor refuses clipboard reads without a fresh user input event")
        minimize_offset = m4i.mark(driver)
        m4i.click_c(driver, *probe_win.minimize)
        m4i.must_wait_after(
            driver,
            minimize_offset,
            "FORGEFRAME: m4g compositor window-action action=minimize source=button",
            10.0,
        )
        m4i.must_wait_after(
            driver,
            minimize_offset,
            f"FORGEFRAME: m4j clipboard refused action=get requester={probe_pid} reason=minimized",
            10.0,
        )
        checks.ok(True, "compositor refuses clipboard reads from a minimised window")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j clip-probe done", 20.0)
        checks.ok(True, "clipboard privacy probe exited cleanly")
        time.sleep(0.3)
        restore_offset = m4i.mark(driver)
        m4i.click_c(driver, *FILES.win.title())
        m4i.must_wait_after(
            driver,
            restore_offset,
            f"FORGEFRAME: m4b compositor click-focus owner={files_pid}",
            10.0,
        )

        # ---- Part 4: file associations ----
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["notes.exe"][0])
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/notes.exe" result=no-app status="no app for this file type yet"',
            15.0,
        )
        checks.ok(True, "text file with .exe extension shows the unsupported message")
        checks.ok(
            "open path=\"/disk/docs/notes.exe\" result=spawned" not in driver.log(),
            ".exe extension alone does not execute a text file",
        )
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["unknown.bin"][0])
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/unknown.bin" result=no-app status="no app for this file type yet"',
            15.0,
        )
        checks.ok(True, "unknown file type shows the unsupported-type message")
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["helper"][0])
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/helper" result=spawned child=',
            20.0,
        )
        checks.ok(True, "real ELF without an extension uses the program launch path")
        time.sleep(0.6)
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["binary.txt"][0])
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/binary.txt" result=launched-editor name=Editor child=',
            20.0,
        )
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4i editor open path="/disk/docs/binary.txt" bytes=', 25.0)
        checks.ok(
            'open path="/disk/docs/binary.txt" result=spawned' not in driver.log(),
            ".txt association opens the ELF file as text, not as a program",
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor ready window=1", 10.0)
        binary_win = dl.last_window(driver.log()[offset:], wid=1)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *binary_win.close)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)
        checks.ok(True, "closed the binary.txt Editor window cleanly")

        # ---- Open sample.txt in Editor ----
        print("phase: open sample.txt", flush=True)
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["sample.txt"][0])
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/sample.txt" result=launched-editor name=Editor child=',
            20.0,
        )
        m4i.must_wait(
            driver,
            f'FORGEFRAME: m4i editor open path="/disk/docs/sample.txt" bytes={len(SAMPLE)} lines=4 line-ending=lf invalid=0 readonly=no hash={m4i.fmt_hash(SAMPLE)}',
            25.0,
        )
        m4i.must_wait(driver, "FORGEFRAME: m4i editor ready window=1", 10.0)
        ED = dl.EditorGeom(dl.last_window(driver.log()[offset:], wid=1))
        open_offset = m4i.mark(driver)
        m4i.click_c(driver, *editor_cell(0, 0))
        m4i.must_wait_after(driver, open_offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
        editor_pid = find_pid(driver.log()[open_offset:], r"FORGEFRAME: m4b compositor click-focus owner=(\d+)")
        checks.ok(editor_pid != files_pid, "Editor focused after clicking its text area")

        # ---- Part 3: Editor shortcuts with shared clipboard ----
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "a")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor select-all bytes=17", 10.0)
        checks.ok(True, "Editor Ctrl+A selects all")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "c")
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4i editor copy bytes=17 hash={m4i.fmt_hash(SAMPLE)}",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j clipboard set owner=", 10.0)
        log = driver.log()
        clip = find_pid(log[offset:], r"m4j clipboard set owner=(\d+) bytes=17")
        checks.ok(clip == editor_pid, "Editor Ctrl+C publishes to the desktop clipboard with Editor as owner")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "x")
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4i editor cut bytes=17 hash={m4i.fmt_hash(SAMPLE)}",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j clipboard set owner=", 10.0)
        checks.ok(True, "Editor Ctrl+X cuts and publishes to the desktop clipboard")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "z")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor undo available=", 10.0)
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "y")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor redo available=", 10.0)
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "z")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor undo available=", 10.0)
        checks.ok(True, "Editor Ctrl+Z undo and Ctrl+Y redo work")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "v")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor paste bytes=17", 10.0)
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4j clipboard get owner={editor_pid} requester={editor_pid} bytes=17", 10.0)
        checks.ok(True, "Editor Ctrl+V pastes from the desktop clipboard")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "z")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor undo available=", 10.0)
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "s")
        m4i.must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/docs/sample.txt" bytes={len(SAMPLE)} fsync=0 result=ok line-ending=lf hash={m4i.fmt_hash(SAMPLE)}',
            15.0,
        )
        checks.ok(True, "Editor Ctrl+S saved sample.txt unchanged")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl", "shift"], "s")
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4i editor picker mode=save-as dir="/disk/docs"', 10.0)
        key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor picker-cancel mode=save-as", 10.0)
        checks.ok(True, "Editor Ctrl+Shift+S opens Save As and Escape cancels it")

        # ---- Part 2: Editor context menu, mouse and keyboard ----
        print("phase: editor context menu", flush=True)
        m4i.drag(
            guest,
            harness,
            editor_cell(0, 1)[0],
            editor_cell(0, 1)[1],
            editor_cell(4, 1)[0],
            editor_cell(4, 1)[1],
        )
        m4i.must_wait(driver, "FORGEFRAME: m4i editor select start=6 end=10 bytes=4", 10.0)
        offset = m4i.mark(driver)
        right_click(driver, *editor_right())
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4j compositor right-click owner={editor_pid}", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu open kind=context", 10.0)
        checks.ok(True, "right-click opens the Editor context menu with four items")
        capture_context_themes(
            driver,
            "FORGEFRAME: m4i editor ",
            "editor-context",
            "editor",
            width,
            height,
            shots,
            checks,
            ED.win,
            offset,
            132,
            4,
            shared_menu_pixels,
            editor_right(),
            "FORGEFRAME: m4i editor menu open kind=context",
            "FORGEFRAME: m4i editor menu close reason=escape",
        )
        offset = m4i.mark(driver)
        key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu close reason=escape", 10.0)
        checks.ok(True, "Editor context menu closes on Escape")
        offset = m4i.mark(driver)
        right_click(driver, *editor_right())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu open kind=context", 10.0)
        key(driver, "down")
        key(driver, "down")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu action=copy", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4i editor copy bytes=4 hash={m4i.fmt_hash(b'beta')}",
            10.0,
        )
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4j clipboard set owner={editor_pid} bytes=4", 10.0)
        checks.ok(True, "Editor context menu keyboard navigation copies the selection to the shared clipboard")
        offset = m4i.mark(driver)
        right_click(driver, *editor_right2())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu open kind=context", 10.0)
        menu_x, menu_y, _, _ = dl.context_menu_rect(
            ED.win,
            *dl.menu_open(driver.log(), "FORGEFRAME: m4i editor menu open kind=context", offset),
            132,
            24,
            4,
        )
        m4i.click_c(driver, menu_x + 40, menu_y + 24 + 12)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu action=copy", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4i editor copy bytes=4 hash={m4i.fmt_hash(b'beta')}",
            10.0,
        )
        checks.ok(True, "Editor context menu mouse click copies the selection")
        offset = m4i.mark(driver)
        right_click(driver, *editor_right())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu open kind=context", 10.0)
        m4i.click_c(driver, *pin_files)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j compositor popup-dismiss", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu close reason=focus-lost", 10.0)
        checks.ok(True, "Editor context menu closes when focus moves to another window")

        # ---- Focus and input isolation ----
        offset = m4i.mark(driver)
        key(driver, "down")
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files select name="unknown.bin" index=7', 10.0)
        offset = m4i.mark(driver)
        m4i.tap_key(guest, harness, "x", wait_frame=False)
        combo(driver, ["ctrl"], "a")
        time.sleep(0.35)
        driver.log()
        after = driver.log()[offset:]
        checks.ok(
            "m4i editor select-all" not in after and "m4i editor paste" not in after,
            "keys sent while Files is focused do not reach Editor",
        )
        offset = m4i.mark(driver)
        m4i.click_c(driver, *editor_focus_point())
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4b compositor click-focus owner={editor_pid}", 10.0)
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "a")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor select-all bytes=17", 10.0)
        checks.ok(True, "focus change routes keys only to the focused Editor window")

        # ---- Terminal launch, Ctrl+V paste from Editor ----
        print("phase: terminal paste", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_term)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1", 20.0)
        TERM = dl.TerminalGeom(dl.last_window(driver.log()[offset:], wid=1))
        offset = m4i.mark(driver)
        m4i.click_c(driver, *TERM.at(118, 106))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
        term_pid = find_pid(driver.log()[offset:], r"FORGEFRAME: m4b compositor click-focus owner=(\d+)")
        checks.ok(term_pid not in (files_pid, editor_pid), "Terminal has its own process pid")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "v")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal shortcut name=ctrl-v action=paste", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal paste bytes=4", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j clipboard get owner={editor_pid} requester={term_pid} bytes=4",
            10.0,
        )
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command=beta", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", 10.0)
        checks.ok(True, "Editor copy pasted into Terminal with Ctrl+V and ran as command beta")

        # Terminal Ctrl+C keeps command semantics: cancel the line, no command run.
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "c")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal shortcut name=ctrl-c action=cancel-line", 10.0)
        checks.ok(
            "m4h terminal command=" not in driver.log()[offset:],
            "Terminal Ctrl+C cancels the input line and does not interrupt a process",
        )

        # ---- Part 2: Terminal context menu Clear then copy ----
        print("phase: terminal context menu", flush=True)
        offset = m4i.mark(driver)
        right_click(driver, *term_right())
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4j compositor right-click owner={term_pid}", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu open kind=context", 10.0)
        checks.ok(True, "right-click opens the Terminal context menu with three items")
        capture_context_themes(
            driver,
            "FORGEFRAME: m4j terminal ",
            "terminal-context",
            "terminal",
            width,
            height,
            shots,
            checks,
            TERM.win,
            offset,
            120,
            3,
            shared_menu_pixels,
            term_right(),
            "FORGEFRAME: m4j terminal menu open kind=context",
            "FORGEFRAME: m4j terminal menu close reason=escape",
        )
        key(driver, "down")
        key(driver, "down")
        key(driver, "down")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu action=clear", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal cleared", 10.0)
        checks.ok(True, "Terminal context menu keyboard navigation selected Clear")

        text(driver, "type /disk/docs/sample.txt")
        key(driver, "ret")
        m4i.must_wait(driver, "FORGEFRAME: m4h terminal command=type /disk/docs/sample.txt", 10.0)
        m4i.must_wait(driver, "FORGEFRAME: m4h terminal command-done", 10.0)
        time.sleep(0.3)
        # Rows after Clear: 0 prompt+command, 1 alpha, 2 beta, 3 gamma, 4 prompt.
        m4i.drag(guest, harness, term_cell(0, 2)[0], term_cell(0, 2)[1], term_cell(3, 2)[0], term_cell(3, 2)[1])
        offset = m4i.mark(driver)
        right_click(driver, *term_right2())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu open kind=context", 10.0)
        key(driver, "down")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu action=copy", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal copy bytes=4 lines=1", 10.0)
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4j clipboard set owner={term_pid} bytes=4", 10.0)
        checks.ok(True, "Terminal context menu Copy publishes beta with Terminal as owner")

        # ---- Terminal -> Editor paste ----
        print("phase: editor paste from terminal", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_edit)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j compositor popup-dismiss owner={term_pid} id=1 reason=focus-change",
            10.0,
        )
        combo(driver, ["ctrl"], "end")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "v")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor paste bytes=4", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j clipboard get owner={term_pid} requester={editor_pid} bytes=4",
            10.0,
        )
        checks.ok(True, "Terminal copy pasted into Editor with Ctrl+V")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "z")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor undo available=", 10.0)
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "s")
        m4i.must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/docs/sample.txt" bytes={len(SAMPLE)} fsync=0 result=ok line-ending=lf hash={m4i.fmt_hash(SAMPLE)}',
            15.0,
        )
        checks.ok(True, "Editor undid the cross-app paste and saved sample.txt back to 17 bytes")

        # ---- Clipboard owner termination ----
        print("phase: clipboard owner exit", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_term)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j compositor popup-dismiss owner={editor_pid} id=1 reason=focus-change",
            10.0,
        )
        offset = m4i.mark(driver)
        right_click(driver, *term_right())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu open kind=context", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *TERM.win.close)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu close reason=close", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal close-request window=1", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal window-destroy ret=0", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j clipboard clear reason=owner-exit owner={term_pid}",
            15.0,
        )
        checks.ok(True, "closing Terminal clears its clipboard ownership")
        offset = m4i.mark(driver)
        m4i.click_c(driver, *editor_focus_point())
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4b compositor click-focus owner={editor_pid}", 10.0)
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "v")
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j clipboard get owner=0 requester={editor_pid} bytes=0",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor paste bytes=0", 10.0)
        checks.ok(
            f"clipboard get owner={term_pid}" not in driver.log()[offset:],
            "no stale clipboard reference remains after the owner exits",
        )

        # ---- Part 2: Files context menu ----
        print("phase: files context menu", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_files)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j compositor popup-dismiss owner={editor_pid} id=1 reason=focus-change",
            10.0,
        )
        check_theme_and_corners(driver, guest, harness, checks, width, height, shots)
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(docs["sample.txt"][0]))
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4j compositor right-click owner={files_pid}", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files menu open kind=context name="sample.txt"',
            10.0,
        )
        m4i.must_wait_after(driver, offset, "items=6", 5.0)
        checks.ok(True, "right-click opens the Files context menu with six items")
        capture_context_themes(
            driver,
            "FORGEFRAME: m4e files ",
            "files-context",
            "files",
            width,
            height,
            shots,
            checks,
            FILES.win,
            offset,
            140,
            6,
            shared_menu_pixels,
            files_row_point(docs["sample.txt"][0]),
            'FORGEFRAME: m4e files menu open kind=context name="sample.txt"',
            "FORGEFRAME: m4e files menu close reason=escape",
        )
        offset = m4i.mark(driver)
        for _ in range(6):
            key(driver, "down")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu action=properties", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files properties name="sample.txt" kind=file size=17',
            10.0,
        )
        checks.ok(True, "Files context menu keyboard navigation opened Properties")
        offset = m4i.mark(driver)
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files properties-close", 10.0)
        checks.ok(True, "Properties dialog closes with Enter")

        # Escape and outside click close.
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(docs["helper"][0]))
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files menu open kind=context name="helper"', 10.0)
        offset = m4i.mark(driver)
        key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu close reason=escape", 10.0)
        checks.ok(True, "Files context menu closes on Escape")
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(docs["crlf.cfg"][0]))
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files menu open kind=context name="crlf.cfg"', 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, FILES.win.right + 60, 300)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j compositor popup-dismiss owner=", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu close reason=focus-lost", 10.0)
        checks.ok(True, "Files context menu closes on an outside click")

        # Open action (keyboard): notes.exe shows the unsupported message.
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(docs["notes.exe"][0]))
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files menu open kind=context name="notes.exe"', 10.0)
        for _ in range(5):
            key(driver, "down")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu action=open", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/notes.exe" result=no-app status="no app for this file type yet"',
            10.0,
        )
        checks.ok(True, "Files context menu Open uses the shared association table")

        # Copy action (mouse): sample.txt -> sample copy.txt.
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(docs["sample.txt"][0]))
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files menu open kind=context name="sample.txt"', 10.0)
        menu_x, menu_y, _, _ = files_menu_rect(
            driver,
            offset,
            'FORGEFRAME: m4e files menu open kind=context name="sample.txt"',
            140,
            6,
        )
        m4i.click_c(driver, menu_x + 40, menu_y + 24 + 12)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu action=copy", 10.0)
        time.sleep(0.2)
        m4i.click_c(driver, *FILES.paste)
        time.sleep(0.2)
        m4i.click_c(driver, *FILES.confirm)
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files copy-start src="sample.txt" dest="/disk/docs/sample copy.txt" size=17',
            10.0,
        )
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files copy-result dest="/disk/docs/sample copy.txt" bytes=17 fsync=0 result=ok',
            15.0,
        )
        entries = m4i.wait_files_listing(driver, offset, "/disk/docs", 9)
        checks.ok("sample copy.txt" in entries, "Files context menu Copy created sample copy.txt")

        # Rename the copy via context menu and keyboard rename prompt.
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(entries["sample copy.txt"][0]))
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files menu open kind=context name="sample copy.txt"',
            10.0,
        )
        for _ in range(3):
            key(driver, "down")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu action=rename", 10.0)
        m4i.click_c(driver, *FILES.rename_field)
        for _ in range(len("sample copy.txt")):
            key(driver, "backspace")
        text(driver, "renamed.txt")
        offset = m4i.mark(driver)
        m4i.click_c(driver, *FILES.confirm)
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files rename old="sample copy.txt" new="renamed.txt" result=ok',
            15.0,
        )
        entries = m4i.wait_files_listing(driver, offset, "/disk/docs", 9)
        checks.ok("renamed.txt" in entries, "Files context menu Rename renamed the copy")

        # Delete delete-me.txt (1500 bytes, three 512-byte clusters) via the
        # context menu. Agent 1's unlink flush updates FSInfo; the host checker
        # must pass and report fsinfo_free == free_clusters.
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(entries["delete-me.txt"][0]))
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files menu open kind=context name="delete-me.txt"',
            10.0,
        )
        for _ in range(4):
            key(driver, "down")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu action=delete", 10.0)
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files delete name="delete-me.txt" kind=file result=ok',
            15.0,
        )
        entries = m4i.wait_files_listing(driver, offset, "/disk/docs", 8)
        checks.ok("delete-me.txt" not in entries, "Files context menu Delete removed delete-me.txt")

        # ---- Close windows cleanly ----
        print("phase: close windows", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_edit)
        m4i.must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4j compositor popup-dismiss owner={files_pid} id=1 reason=focus-change",
            10.0,
        )
        offset = m4i.mark(driver)
        right_click(driver, *editor_right())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu open kind=context", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *ED.win.close)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu close reason=close", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=closing dirty=no", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)
        checks.ok(True, "Editor closed cleanly")
        time.sleep(0.3)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *dl.center(g0["pin0"]))
        time.sleep(0.5)
        offset = m4i.mark(driver)
        right_click(driver, *files_row_point(entries["sample.txt"][0]))
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files menu open kind=context name="sample.txt"',
            10.0,
        )
        offset = m4i.mark(driver)
        m4i.click_c(driver, *FILES.win.close)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu close reason=close", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files close-request state=closing", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files window-destroy ret=0", 10.0)
        checks.ok(True, "Files closed cleanly")
        time.sleep(0.4)

        # ---- No leaks / no refused clipboard or handle operations ----
        log = driver.log()
        forbidden = [
            "reason=no-buffer",
            "reason=handle-table-full",
            "reason=handle-pass",
            "reason=mapping-limit",
            "reason=shm create refused",
            "reason=queue-full",
            "copy-error",
        ]
        for needle in forbidden:
            checks.ok(needle not in log, f"log has no {needle!r} failure")
        refusals = re.findall(
            r"FORGEFRAME: m4j clipboard refused action=get requester=(\d+) reason=([a-z-]+)", log
        )
        checks.ok(
            all(int(pid) == probe_pid for pid, _ in refusals),
            "clipboard refusals occur only for the privacy probe",
        )
        reasons = {reason for _, reason in refusals}
        checks.ok(
            {"unfocused", "no-input", "minimized"} <= reasons,
            "clipboard refusals cover unfocused, no-input and minimized requests",
        )
        checks.ok(
            f"m4j clipboard clear reason=owner-exit owner={term_pid}" in log,
            "Terminal clipboard owner exit was cleared",
        )
        checks.ok(
            "m4j clipboard set owner=" in log and "m4j clipboard get owner=" in log,
            "compositor logged clipboard ownership for set and get",
        )

        for name in ("dark", "light", "high-contrast"):
            pixels_by_app = [shared_menu_pixels.get((app, name)) for app in ("files", "editor", "terminal")]
            checks.ok(
                all(pixels_by_app) and len(set(pixels_by_app)) == 1,
                f"{name}: Files, Editor and Terminal menus share border and fill tokens ({pixels_by_app})",
            )
        actions = set(
            re.findall(r"FORGEFRAME: m4[bcj] compositor shortcut-action name=([a-z-]+)", log)
        )
        checks.ok(
            actions <= ALLOWED_SHORTCUT_ACTIONS,
            f"compositor claims no undocumented shortcuts (got {sorted(actions)})",
        )
        checks.ok(
            "alt-t" not in actions
            and "FORGEFRAME: m4g compositor shortcut-action name=alt-t" not in log,
            "compositor no longer handles the removed Alt+T shortcut",
        )
        checks.ok(
            "FORGEFRAME: m4k compositor settings changed owner=" in log,
            "desktop themes changed live through the Settings app",
        )
        print("guest flow complete", flush=True)
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()

    check_fat32(checks, args.scratch, log_path)
    print(
        f"\nM4J Desktop usability gate: {checks.passed} passed, {checks.failures} failed",
        flush=True,
    )
    if checks.failures != 0:
        print("M4J GATE: FAIL", flush=True)
        return 1
    print("ALL M4J CHECKS PASSED", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
