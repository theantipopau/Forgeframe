#!/usr/bin/env python3
"""Milestone 4C desktop shell gate.

Boots the dedicated `m4c-gate-test` image at 256 MiB or 512 MiB with a real
1280x800 or 800x600 display and a fresh 64 MiB FAT32 scratch disk carrying
/disk/bin/files. The kernel gate logs phase markers; this harness drives real
QMP mouse and keyboard input, captures QEMU screenshots, checks taskbar, Start
menu, Quick Settings and notification pixels and state transitions, checks
idle figures and requires QEMU exit status 81 (0x28).
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import screenshot  # noqa: E402

GATE_EXIT = 81  # (0x28 << 1) | 1
FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("m4c-disk")
SCRATCH_BYTES = 64 * 1024 * 1024

DESKTOP = m4a.DESKTOP
BORDER = m4a.BORDER
TITLE = m4a.TITLE
SURFACE = (0x24, 0x30, 0x3F)
SURFACE_ALT = (0x2B, 0x3A, 0x4D)
TEXT = (0xE8, 0xEB, 0xF1)
MUTED = (0x9A, 0xA7, 0xB8)
THEME_BORDER = (0x3A, 0x4A, 0x5E)
FIELD_BG = (0x18, 0x21, 0x2C)
BUTTON = (0x2E, 0x40, 0x55)
LIST_BG = (0x1E, 0x29, 0x37)
DISABLED = (0x4A, 0x55, 0x65)
ACCENT = (0x4C, 0x9A, 0xFF)
FOCUS = (0xFF, 0xFF, 0xFF)
SELECTION = ACCENT  # M4K: default accent drives selection

TYPE_CODES = {
    "f": "f",
    "i": "i",
    "l": "l",
    "e": "e",
    "s": "s",
    "t": "t",
    "r": "r",
    "m": "m",
    "n": "n",
    "a": "a",
    "q": "q",
}

FRAME_PREFIX = b"FORGEFRAME: m4a compositor frame="


def frame_count(data: bytes | bytearray) -> int:
    return data.count(FRAME_PREFIX)


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4C staging directory missing: {STAGE_DIR}")
    files_elf = os.path.join(STAGE_DIR, "bin", "files")
    if not os.path.isfile(files_elf):
        raise RuntimeError(f"M4C staged app missing: {files_elf}")
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    subprocess.run(
        [sys.executable, FAT32_IMAGE, "--out", path, "--add-dir", STAGE_DIR],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


def taskbar_geom(w: int, h: int, run_n: int = 4) -> dict[str, tuple[int, int]]:
    # M4K: three pinned taskbar buttons (Files, Terminal, Settings).
    pinned_w = 3 * 40 + 2 * 4
    total = 40 + 8 + 96 + 8 + pinned_w
    if run_n > 0:
        total += 8 + run_n * 40 + (run_n - 1) * 4
    qs_x_guess = w - 8 - 64 - 4 - 40 - 4 - 64
    start_x = min((w - total) // 2, qs_x_guess - 8 - total)
    ty = h - 48
    by = ty + 4
    pin_x = start_x + 40 + 8 + 96 + 8
    run_x = start_x + 40 + 8 + 96 + 8 + pinned_w + 8
    clock_x = w - 8 - 64
    notif_x = clock_x - 4 - 40
    qs_x = notif_x - 4 - 64
    geom = {
        "ty": (0, ty),
        "start": (start_x, by),
        "search": (start_x + 48, ty + 8),
        "pin0": (pin_x, by),
        "pin1": (pin_x + 44, by),
        "pin2": (pin_x + 88, by),
        "clock": (clock_x, by),
        "notif": (notif_x, by),
        "qs": (qs_x, by),
        "total": (total, 0),
    }
    for index in range(run_n):
        geom[f"run{index}"] = (run_x + index * 44, by)
    return geom


def start_geom(w: int, h: int) -> tuple[int, int]:
    # M4V-1D Windows 11 Start panel: 640x480 logical, centred above the taskbar.
    sw = min(640, w - 16)
    sh = min(480, h - 48 - 12)
    sx = (w - sw) // 2
    sy = h - 56 - sh
    return sx, sy


def qs_geom(w: int, h: int) -> tuple[int, int]:
    return w - 8 - 384, h - 56 - 196


def notif_geom(w: int, h: int) -> tuple[int, int]:
    height = min(480, h - 64)
    return w - 8 - 384, h - 56 - height


class Driver:
    def __init__(self, guest: m4a.Guest, harness: m4b.Harness, prefix: str) -> None:
        self.guest = guest
        self.harness = harness
        self.prefix = prefix
        self.shots: list[str] = []
        self.park_offset = 0

    def log(self) -> str:
        self.guest.read_serial(0.02)
        return bytes(self.guest.serial_bytes).decode("utf-8", errors="replace")

    def count(self, needle: str) -> int:
        return self.log().count(needle)

    def wait_count(self, needle: str, n: int, timeout: float = 5.0) -> bool:
        return self.harness.wait_log(lambda data: data.count(needle.encode()) >= n, timeout)

    def wait_marker(self, text: str, timeout: float = 10.0) -> bool:
        return self.harness.wait_marker(text.encode(), timeout)

    def phase(self, name: str, timeout: float = 60.0) -> bool:
        # The previous phase can run a 3600-tick (36 s) window; the host must
        # outwait that window after finishing its own input, so 25 s was too
        # tight and could fail phase files-chrome -> start-escape under load.
        return self.wait_marker(f"FORGEFRAME: m4c gate phase={name}", timeout)

    def park(self, w: int, h: int) -> None:
        # Move the pointer to the top-right corner and record the log offset
        # `capture` uses as its sync point. If the pointer already sits on the
        # corner, step one pixel off first so the move and the redraw it
        # triggers are logged again.
        self.guest.read_serial(0.02)
        x, y = w - 20, 4
        if self.harness.cursor_position() == (x, y):
            self.harness.move_cursor_to(x - 1, y, timeout=4.0)
        self.park_offset = len(self.guest.serial_bytes)
        self.harness.move_cursor_to(x, y, timeout=4.0)

    def move(self, x: int, y: int) -> bool:
        ok = self.harness.move_cursor_to(x, y, timeout=4.0)
        self.guest.read_serial(0.02)
        return ok

    def click_at(self, x: int, y: int, hold: float = 0.08) -> bool:
        moved = self.move(x, y)
        self.harness.click("left", hold)
        self.guest.read_serial(0.03)
        return moved

    def double_click_at(self, x: int, y: int) -> bool:
        moved = self.move(x, y)
        self.harness.send_events([m4b.btn_event("left", True)])
        time.sleep(0.03)
        self.harness.send_events([m4b.btn_event("left", False)])
        time.sleep(0.05)
        self.harness.send_events([m4b.btn_event("left", True)])
        time.sleep(0.03)
        self.harness.send_events([m4b.btn_event("left", False)])
        self.guest.read_serial(0.03)
        return moved

    def key(self, qcode: str, hold: float = 0.05) -> None:
        self.harness.key_tap(qcode, hold)
        self.guest.read_serial(0.02)

    def type_text(self, text: str, wait_frames: bool = True) -> bool:
        ok = True
        for ch in text:
            qcode = TYPE_CODES[ch]
            before = frame_count(self.guest.serial_bytes)
            self.key(qcode)
            if wait_frames:
                ok = self.harness.wait_log(
                    lambda data, b=before: frame_count(data) > b, timeout=5.0
                ) and ok
        return ok

    def combo(self, modifier: str, key: str) -> None:
        self.harness.send_events([m4b.key_event(modifier, True)])
        time.sleep(0.05)
        self.harness.send_events([m4b.key_event(key, True)])
        time.sleep(0.06)
        self.harness.send_events([m4b.key_event(key, False)])
        time.sleep(0.05)
        self.harness.send_events([m4b.key_event(modifier, False)])
        time.sleep(0.06)
        self.guest.read_serial(0.03)

    def win_tap(self) -> None:
        self.harness.send_events([m4b.key_event("meta_l", True)])
        time.sleep(0.06)
        self.harness.send_events([m4b.key_event("meta_l", False)])
        time.sleep(0.08)
        self.guest.read_serial(0.03)

    def capture(self, tag: str, image: str, w: int, h: int, since: int | None = None):
        png = os.path.join(self.prefix, f"{tag}.png")
        mark = self.park_offset if since is None else since
        width, height, pixels = screenshot.capture_settled(self.guest, png, since=mark)
        self.shots.append(png)
        if width != w or height != h:
            raise RuntimeError(f"capture {tag}: got {width}x{height}, expected {w}x{h}")
        return png, width, height, pixels


def count_region(pixels: bytes, width: int, rect: tuple[int, int, int, int], color: tuple[int, int, int]) -> int:
    x, y, w, h = rect
    total = 0
    for py in range(max(0, y), min(len(pixels) // (width * 3), y + h)):
        row = py * width * 3
        for px in range(max(0, x), min(width, x + w)):
            offset = row + px * 3
            if tuple(pixels[offset : offset + 3]) == color:
                total += 1
    return total


def check_taskbar_initial(checks: m4a.Checks, w: int, h: int, px: bytes) -> None:
    g = taskbar_geom(w, h, 4)
    ty = g["ty"][1]
    start = g["start"]
    search = g["search"]
    pin0 = g["pin0"]
    pin1 = g["pin1"]
    qs = g["qs"]
    notif = g["notif"]
    clock = g["clock"]

    def expect(label: str, x: int, y: int, color: tuple[int, int, int]) -> None:
        actual = m4a.pixel_at(px, w, x, y)
        checks.ok(actual == color, f"{label} ({x},{y}) = {color} (got {actual})")

    def count_drawn(rect: tuple[int, int, int, int], bg: tuple[int, int, int]) -> int:
        x, y, rw, rh = rect
        total = 0
        for py in range(max(0, y), min(h, y + rh)):
            for pxx in range(max(0, x), min(w, x + rw)):
                if m4a.pixel_at(px, w, pxx, py) != bg:
                    total += 1
        return total

    # M4V-1D: taskbar body uses surface_layer (DESKTOP) with an alpha hairline;
    # taskbar icons are pre-coloured FFICON2 artwork, not a flat tint.
    expect(f"{w}x{h} wallpaper background", 8, 8, m4a.wallpaper_colour(8, h, 8, w))
    checks.ok(
        m4a.pixel_at(px, w, 8, ty) != DESKTOP,
        "taskbar top row is a translucent hairline over surface_layer",
    )
    expect("taskbar body below border is surface_layer", 8, ty + 1, DESKTOP)
    expect("taskbar bottom row is surface_layer", 8, h - 1, DESKTOP)
    expect("taskbar left margin blank surface_layer", 8, ty + 20, DESKTOP)
    checks.ok(g["total"][0] == 460, f"centre group width is 460 px at {w}x{h} (got {g['total'][0]})")
    expect("Start button normal background", start[0] + 4, start[1] + 20, DESKTOP)
    checks.ok(
        count_drawn((start[0], start[1], 40, 40), DESKTOP) > 20,
        "Start mark draws its FFICON2 glyph (theme outline and brand accent)",
    )
    pin2 = g["pin2"]
    checks.ok(
        count_region(px, w, (pin2[0], pin2[1], 40, 40), TEXT) > 20,
        "Settings pinned button draws its glyph in color_text",
    )
    expect("Search button fill color_surface_card", search[0] + 48, search[1] + 4, SURFACE)
    near_px(checks, "Search button 1 px border", px, w, search[0] + 48, search[1], THEME_BORDER, 12)
    search_rect = (search[0], search[1], 96, 32)
    checks.ok(
        count_region(px, w, search_rect, MUTED) > 20,
        "Search label and magnifier use color_text_muted",
    )
    checks.ok(
        count_drawn((pin0[0], pin0[1], 40, 40), DESKTOP) > 20,
        "Files pinned button draws its pre-coloured glyph",
    )
    pin1_rect = (pin1[0], pin1[1], 40, 40)
    checks.ok(
        count_drawn(pin1_rect, DESKTOP) > 20,
        "Terminal pinned button draws its pre-coloured glyph",
    )
    for index in range(4):
        run = g[f"run{index}"]
        run_rect = (run[0], run[1], 40, 40)
        checks.ok(
            count_region(px, w, run_rect, TEXT) > 20,
            f"running app button {index} draws the generic 24x24 window glyph",
        )
        expect(f"running app {index} unfocused indicator 6x2 accent", run[0] + 19, h - 10, ACCENT)
        expect(f"running app {index} indicator starts at x+17", run[0] + 17, h - 10, ACCENT)
        expect(f"running app {index} indicator outside left is surface_layer", run[0] + 15, h - 10, DESKTOP)
        expect(f"running app {index} indicator ends before x+23", run[0] + 23, h - 10, DESKTOP)
    expect("Files pinned indicator absent while Files is not running", pin0[0] + 19, h - 10, DESKTOP)
    expect("Terminal pinned indicator absent while Terminal is not running", pin1[0] + 19, h - 10, DESKTOP)
    qs_rect = (qs[0], qs[1], 64, 40)
    checks.ok(
        count_drawn(qs_rect, DESKTOP) > 40,
        "Quick Settings tray button draws its glyphs",
    )
    expect("Quick Settings tray normal fill is surface_layer", qs[0] + 22, qs[1] + 20, DESKTOP)
    checks.ok(
        count_drawn((notif[0], notif[1], 40, 40), DESKTOP) > 10,
        "Notifications bell draws its glyph",
    )
    expect("Notifications tray normal fill is surface_layer", notif[0] + 5, notif[1] + 20, DESKTOP)
    clock_rect = (clock[0], clock[1], 64, 40)
    checks.ok(
        count_region(px, w, clock_rect, TEXT) > 20,
        "clock button draws the tick-derived HH:MM time in color_text",
    )
    expect("clock button left padding is surface_layer", clock[0] + 4, clock[1] + 20, DESKTOP)
    checks.ok(
        count_region(px, w, (g["run3"][0] + 40, ty, max(1, qs[0] - (g["run3"][0] + 40)), 48), ACCENT) == 0,
        "no extra running buttons or accent marks beyond the four running apps",
    )


def check_start_initial(checks: m4a.Checks, w: int, h: int, px: bytes, sx: int, sy: int, recent_empty: bool = True) -> None:
    def expect(label: str, lx: int, ly: int, color: tuple[int, int, int]) -> None:
        actual = m4a.pixel_at(px, w, sx + lx, sy + ly)
        checks.ok(actual == color, f"{label} local ({lx},{ly}) = {color} (got {actual})")

    def near(label: str, lx: int, ly: int, color: tuple[int, int, int], tol: int) -> None:
        near_px(checks, f"{label} local ({lx},{ly})", px, w, sx + lx, sy + ly, color, tol)

    # M4V-1D: Start is an acrylic flyout tinted with surface_card, with a
    # rounded edge stroke; the fill varies a few levels with the wallpaper.
    near("Start panel fill tinted surface_card", 552, 250, SURFACE, 18)
    checks.ok(
        m4a.pixel_at(px, w, sx + 280, sy) != m4a.pixel_at(px, w, sx + 280, sy + 36),
        "Start panel draws a lighter top edge stroke over the acrylic fill",
    )
    expect("search field interior surface_card", 276, 20, SURFACE)
    expect("search field caret color_cursor", 26, 28, TEXT)
    checks.ok(
        count_region(px, w, (sx + 16, sy + 16, 576, 34), FOCUS) > 60,
        "focused search field draws the 2 px color_focus ring inside",
    )
    checks.ok(
        count_region(px, w, (sx + 24, sy + 24, 200, 16), MUTED) > 20,
        "empty search field shows the muted Search apps placeholder",
    )
    # Pinned grid: 3 x 2 tiles of 192x80 at (20 + col*200, 88 + row*84).
    def non_bg(lx: int, ly: int, rw: int, rh: int, bg: tuple[int, int, int]) -> int:
        total = 0
        for yy in range(ly, ly + rh):
            for xx in range(lx, lx + rw):
                if m4a.pixel_at(px, w, sx + xx, sy + yy) != bg:
                    total += 1
        return total

    checks.ok(
        non_bg(100, 98, 32, 32, SURFACE) > 20,
        "Files pinned cell draws its pre-coloured 32x32 glyph",
    )
    checks.ok(
        count_region(px, w, (sx + 500, sy + 182, 32, 32), TEXT) > 20,
        "Settings pinned cell draws its 32x32 glyph in color_text",
    )
    checks.ok(
        count_region(px, w, (sx + 20, sy + 88, 192, 80), TEXT) > 30,
        "Files pinned cell draws its 32x32 glyph and label in color_text",
    )
    checks.ok(
        count_region(px, w, (sx + 20, sy + 88, 600, 164), TEXT) > 250,
        "all six pinned apps draw glyphs and labels in the pinned grid",
    )
    checks.ok(
        count_region(px, w, (sx + 20, sy + 264, 300, 16), MUTED) > 20,
        "Recommended label uses color_text_muted",
    )
    expect("recent Files row fill surface_card", 320, 306, SURFACE)
    checks.ok(
        count_region(px, w, (sx + 20, sy + 288, 520, 36), TEXT) > 15,
        "recent Files row draws its icon and label in color_text",
    )
    near("pinned grid gap shows panel tint", 216, 126, SURFACE, 18)
    expect("pinned cell normal background is surface_card", 60, 158, SURFACE)


def check_start_filtered(checks: m4a.Checks, w: int, h: int, px: bytes, sx: int, sy: int) -> None:
    def expect(label: str, lx: int, ly: int, color: tuple[int, int, int]) -> None:
        actual = m4a.pixel_at(px, w, sx + lx, sy + ly)
        checks.ok(actual == color, f"{label} local ({lx},{ly}) = {color} (got {actual})")

    def near(label: str, lx: int, ly: int, color: tuple[int, int, int], tol: int) -> None:
        near_px(checks, f"{label} local ({lx},{ly})", px, w, sx + lx, sy + ly, color, tol)

    # Result row: 600x38 at (20, 68), surface_card fill, 24 px icon, label at x=44.
    expect("result row fill surface_card", 320, 94, SURFACE)
    expect("result row 1 px border", 260, 68, (55, 67, 82))
    near("only one result row; row 2 area is panel tint", 320, 124, SURFACE, 20)
    checks.ok(
        count_region(px, w, (sx + 30, sy + 74, 24, 24), SURFACE) < 24 * 24 - 15,
        "result row draws its pre-coloured icon",
    )
    expect("search field text caret after 5 chars", 66, 28, TEXT)
    checks.ok(
        count_region(px, w, (sx + 26, sy + 24, 42, 16), TEXT) > 15,
        "typed query 'files' is drawn in color_text in the search field",
    )
    checks.ok(
        count_region(px, w, (sx + 20, sy + 68, 520, 38), TEXT) > 15,
        "filtered Files result row draws its label in color_text",
    )
    checks.ok(
        count_region(px, w, (sx + 20, sy + 264, 300, 16), MUTED) == 0,
        "pinned grid and Recommended are replaced while a query is active",
    )


# M4V-1D: Files opens at 60% of the work area, centred and cascaded. The
# actual x/y/size is read from the compositor window-create log after launch.
FILES_BORDER = 2
FILES_TITLE_H = 32
FILES_X, FILES_Y, FILES_W, FILES_H = 256, 150, 768, 451
FILES_OX = FILES_X + FILES_BORDER
FILES_OY = FILES_Y + FILES_BORDER + FILES_TITLE_H
FILES_OUTER_W = FILES_W + 2 * FILES_BORDER
FILES_OUTER_H = FILES_H + FILES_TITLE_H + 2 * FILES_BORDER
FILES_BTN_Y = FILES_Y + FILES_BORDER + FILES_TITLE_H // 2
FILES_MIN = (FILES_X + FILES_OUTER_W - FILES_BORDER - 3 * 32 + 16, FILES_BTN_Y)
FILES_MAX = (FILES_MIN[0] + 32, FILES_BTN_Y)
# Click the title bar just left of the window buttons. At 800x600 the centre
# of the title bar can be covered by a raised demo window.
FILES_TITLE = (FILES_X + FILES_OUTER_W - FILES_BORDER - 3 * 32 - 16, FILES_Y + FILES_BORDER + 16)


def default_window_size(w: int, h: int, percent: int = 100) -> tuple[int, int]:
    work_h = h - max(1, (48 * percent + 50) // 100)
    min_w = max(1, (512 * percent + 50) // 100)
    ww = min(max(w * 60 // 100, min_w, 1), 1600, w)
    wh = min(max(work_h * 60 // 100, 1), 960, work_h)
    return ww, wh


def set_files_geom(x: int, y: int, ww: int, wh: int) -> None:
    global FILES_X, FILES_Y, FILES_W, FILES_H, FILES_OX, FILES_OY
    global FILES_OUTER_W, FILES_OUTER_H, FILES_BTN_Y, FILES_MIN, FILES_MAX, FILES_CLOSE, FILES_TITLE
    FILES_X, FILES_Y, FILES_W, FILES_H = x, y, ww, wh
    FILES_OX = FILES_X + FILES_BORDER
    FILES_OY = FILES_Y + FILES_BORDER + FILES_TITLE_H
    FILES_OUTER_W = FILES_W + 2 * FILES_BORDER
    FILES_OUTER_H = FILES_H + FILES_TITLE_H + 2 * FILES_BORDER
    FILES_BTN_Y = FILES_Y + FILES_BORDER + FILES_TITLE_H // 2
    FILES_MIN = (FILES_X + FILES_OUTER_W - FILES_BORDER - 3 * 32 + 16, FILES_BTN_Y)
    FILES_MAX = (FILES_MIN[0] + 32, FILES_BTN_Y)
    FILES_CLOSE = (FILES_MIN[0] + 64, FILES_BTN_Y)
    FILES_TITLE = (FILES_X + FILES_OUTER_W - FILES_BORDER - 3 * 32 - 16, FILES_Y + FILES_BORDER + 16)


def discover_files_geom(driver: "Driver", w: int, h: int) -> None:
    ww, wh = default_window_size(w, h)
    log = driver.log()
    matches = re.findall(
        rf"FORGEFRAME: m4a compositor window-create owner=\d+ id=\d+ x=(-?\d+) y=(-?\d+) w={ww} h={wh} ",
        log,
    )
    if not matches:
        raise RuntimeError(f"no Files window-create line for {ww}x{wh} in log")
    x, y = (int(v) for v in matches[-1])
    set_files_geom(x, y, ww, wh)


def near_px(
    checks: m4a.Checks,
    label: str,
    px: bytes,
    w: int,
    x: int,
    y: int,
    color: tuple[int, int, int],
    tol: int,
) -> None:
    actual = m4a.pixel_at(px, w, x, y)
    ok = all(abs(a - b) <= tol for a, b in zip(actual, color))
    checks.ok(ok, f"{label} ({x},{y}) ~ {color} +/-{tol} (got {actual})")


def dim(c: tuple[int, int, int]) -> tuple[int, int, int]:
    return tuple((v * 92 + 50) // 100 for v in c)


def count_near(
    px: bytes,
    w: int,
    rect: tuple[int, int, int, int],
    color: tuple[int, int, int],
    tol: int,
) -> int:
    x, y, rw, rh = rect
    total = 0
    for yy in range(y, y + rh):
        for xx in range(x, x + rw):
            p = m4a.pixel_at(px, w, xx, yy)
            if all(abs(a - b) <= tol for a, b in zip(p, color)):
                total += 1
    return total


def count_far(px: bytes, w: int, rect: tuple[int, int, int, int], bg: tuple[int, int, int], tol: int = 16) -> int:
    x, y, rw, rh = rect
    total = 0
    for yy in range(y + 2, y + rh - 2):
        for xx in range(x + 2, x + rw - 2):
            p = m4a.pixel_at(px, w, xx, yy)
            if any(abs(a - b) > tol for a, b in zip(p, bg)):
                total += 1
    return total


INACTIVE_BORDER = (45, 54, 66)


def check_files_window(checks: m4a.Checks, w: int, h: int, px: bytes, state: str) -> None:
    def expect(label: str, x: int, y: int, color: tuple[int, int, int]) -> None:
        actual = m4a.pixel_at(px, w, x, y)
        checks.ok(actual == color, f"{label} ({x},{y}) = {color} (got {actual})")

    g = taskbar_geom(w, h, 4)
    pin0 = g["pin0"]
    # Real Files window: outer (FILES_X, FILES_Y), FILES_W x FILES_H client at
    # (FILES_OX, FILES_OY), 32 px title. Geometry comes from the layout log.
    if state in ("visible", "focused"):
        focused = state == "focused"
        border = ACCENT if focused else INACTIVE_BORDER
        expect(
            f"Files window left border {state} ({FILES_X},{FILES_Y + 250})",
            FILES_X,
            FILES_Y + 250,
            border,
        )
        expect("Files window right border", FILES_X + FILES_W + 3, FILES_Y + 250, border)
        checks.ok(
            m4a.pixel_at(px, w, FILES_X + 202, FILES_Y + 12) != TITLE,
            "Files window title bar uses mica, not the flat legacy TITLE fill",
        )
        expect("Files app toolbar background", FILES_OX + 2, FILES_OY + 2, DESKTOP if focused else dim(DESKTOP))
        checks.ok(
            FILES_X >= 0
            and FILES_X + FILES_W + 4 <= w
            and FILES_Y >= 0
            and FILES_Y + FILES_H + FILES_TITLE_H + 4 <= h - 48,
            f"Files {FILES_W}x{FILES_H} window at ({FILES_X},{FILES_Y}) fits {w}x{h} above the taskbar",
        )
        list_bg = SURFACE if focused else dim(SURFACE)
        list_area = (FILES_W - 130) * (FILES_H - 128)
        checks.ok(
            count_near(px, w, (FILES_OX + 120, FILES_OY + 78, FILES_W - 130, FILES_H - 128), list_bg, 3)
            > list_area // 2,
            "Files app draws its details list background in surface_card",
        )
        side_area = 84 * (FILES_H - 140)
        checks.ok(
            count_near(px, w, (FILES_OX + 14, FILES_OY + 80, 84, FILES_H - 140), list_bg, 3)
            > side_area // 3,
            "Files app draws its Places sidebar panel in color_surface",
        )
        checks.ok(
            count_near(px, w, (FILES_OX, FILES_OY, FILES_W, FILES_H), TEXT if focused else dim(TEXT), 8) > 100,
            "Files app draws toolbar, list and status text in color_text",
        )
        mica_bg = m4a.pixel_at(px, w, FILES_X + 202, FILES_Y + 12)
        checks.ok(
            count_far(px, w, (FILES_X + 10, FILES_Y + 10, 16, 16), mica_bg) > 5,
            "Files chrome draws the app icon at the left of the title bar",
        )
        checks.ok(
            count_near(px, w, (FILES_X + 34, FILES_Y + 10, 64, 16), TEXT if focused else dim(MUTED), 12) > 5,
            "Files chrome draws the title text left-aligned after the icon",
        )
        checks.ok(
            count_far(px, w, (FILES_CLOSE[0] - 8, FILES_BTN_Y - 8, 16, 16), mica_bg) > 1,
            "Files chrome draws the close glyph in the right-hand control tile",
        )
        if state == "visible":
            expect("Files pinned button running indicator 6 px", pin0[0] + 19, h - 10, ACCENT)
            expect("Files pinned button unfocused indicator left is surface_layer", pin0[0] + 12, h - 10, DESKTOP)
            expect("Files pinned button unfocused indicator right is surface_layer", pin0[0] + 23, h - 10, DESKTOP)
        else:
            expect("Files pinned button focused indicator 16 px starts at x+12", pin0[0] + 12, h - 10, ACCENT)
            expect("Files pinned button focused indicator includes x+19", pin0[0] + 19, h - 10, ACCENT)
            expect("Files pinned button focused indicator ends at x+27", pin0[0] + 27, h - 10, ACCENT)
            expect("Files pinned button focused indicator outside x+28 is surface_layer", pin0[0] + 28, h - 10, DESKTOP)
    elif state == "minimized":
        expect("Files window hidden; files window pixel returns to underlying demo surface", 540, 288, dim(SURFACE))
        near_px(checks, "Files window hidden; focused border replaced by underlying demo pixel", px, w, 321, 280, dim(DISABLED), 2)
        expect("Files pinned button minimized indicator 6 px", pin0[0] + 19, h - 10, ACCENT)
        expect("Files pinned button minimized indicator left is surface_layer", pin0[0] + 12, h - 10, DESKTOP)
        expect("Files pinned button minimized indicator outside is surface_layer", pin0[0] + 28, h - 10, DESKTOP)


def check_qs(checks: m4a.Checks, w: int, h: int, px: bytes, qx: int, qy: int, dnd_on: bool) -> None:
    def expect(label: str, lx: int, ly: int, color: tuple[int, int, int]) -> None:
        actual = m4a.pixel_at(px, w, qx + lx, qy + ly)
        checks.ok(actual == color, f"{label} local ({lx},{ly}) = {color} (got {actual})")

    def near(label: str, lx: int, ly: int, color: tuple[int, int, int], tol: int) -> None:
        near_px(checks, f"{label} local ({lx},{ly})", px, w, qx + lx, qy + ly, color, tol)

    # M4V-1D: Quick Settings is an acrylic flyout tinted with surface_card.
    near("Quick Settings panel fill tinted surface_card", 280, 36, SURFACE, 18)
    checks.ok(
        m4a.pixel_at(px, w, qx + 190, qy) != m4a.pixel_at(px, w, qx + 190, qy + 36),
        "Quick Settings panel draws a lighter top edge stroke over the acrylic fill",
    )
    expect("Network status tile fill surface_card", 166, 100, SURFACE)
    expect("Sound disabled tile fill color_disabled", 346, 100, DISABLED)
    expect("Power status tile fill surface_card", 166, 172, SURFACE)
    near("gap between tiles shows panel tint", 190, 70, SURFACE, 18)
    near("gap between tile rows shows panel tint", 100, 112, SURFACE, 18)
    checks.ok(
        count_region(px, w, (qx + 16, qy + 44, 172, 64), TEXT) > 20,
        "Network status tile shows the Ethernet connection name",
    )
    checks.ok(
        count_region(px, w, (qx + 16, qy + 44, 172, 64), MUTED) > 20,
        "Network status tile shows muted No link text without a network device",
    )
    checks.ok(
        count_region(px, w, (qx + 196, qy + 44, 172, 64), MUTED) > 20,
        "Sound tile shows muted Unavailable text",
    )
    checks.ok(
        count_region(px, w, (qx + 16, qy + 12, 200, 16), TEXT) > 20,
        "Quick Settings title drawn in color_text",
    )
    if dnd_on:
        expect("Do Not Disturb on tile fill color_accent", 346, 172, ACCENT)
    else:
        expect("Do Not Disturb off tile fill surface_card", 346, 172, SURFACE)
    checks.ok(
        count_region(px, w, (qx + 196, qy + 116, 172, 64), FOCUS) > 50,
        "focused Do Not Disturb tile draws the 2 px color_focus ring",
    )


def check_notifications(
    checks: m4a.Checks,
    w: int,
    h: int,
    px: bytes,
    nx: int,
    ny: int,
    rows: int,
) -> None:
    def expect(label: str, lx: int, ly: int, color: tuple[int, int, int]) -> None:
        actual = m4a.pixel_at(px, w, nx + lx, ny + ly)
        checks.ok(actual == color, f"{label} local ({lx},{ly}) = {color} (got {actual})")

    def near(label: str, lx: int, ly: int, color: tuple[int, int, int], tol: int) -> None:
        near_px(checks, f"{label} local ({lx},{ly})", px, w, nx + lx, ny + ly, color, tol)

    # M4V-1D: Notifications is an acrylic flyout tinted with surface_card.
    near("Notifications panel fill tinted surface_card", 376, 30, SURFACE, 18)
    checks.ok(
        m4a.pixel_at(px, w, nx + 192, ny) != m4a.pixel_at(px, w, nx + 192, ny + 40),
        "Notifications panel draws a lighter top edge stroke over the acrylic fill",
    )
    checks.ok(
        count_region(px, w, (nx + 16, ny + 16, 160, 24), TEXT) > 20,
        "Notifications header shows the clock time in color_text",
    )
    checks.ok(
        count_region(px, w, (nx + 16, ny + 56, 200, 16), MUTED) > 20,
        "Notifications header shows the date in color_text_muted",
    )
    checks.ok(
        count_region(px, w, (nx + 16, ny + 92, 150, 16), TEXT) > 20,
        "calendar month heading drawn in color_text",
    )
    checks.ok(
        count_region(px, w, (nx + 24, ny + 132, 336, 108), SELECTION) > 80,
        "calendar highlights the current day with color_selection",
    )
    checks.ok(
        count_region(px, w, (nx + 16, ny + 264, 120, 16), TEXT) > 20,
        "Notifications section heading drawn in color_text",
    )
    if rows > 0:
        expect("Clear all button fill surface_card", 284, 280, SURFACE)
        checks.ok(
            count_region(px, w, (nx + 280, ny + 260, 88, 24), TEXT) > 10,
            "Clear all button label drawn in color_text",
        )
        for index in range(rows):
            row_y = 292 + index * 44
            expect(f"notification row {index} fill surface_card", 316, row_y + 30, SURFACE)
            checks.ok(
                count_region(px, w, (nx + 16, ny + row_y, 352, 40), TEXT) > 20,
                f"notification row {index} draws title and body text",
            )
        checks.ok(
            count_region(px, w, (nx + 16, ny + 292, 352, 40), FOCUS) > 50,
            "focused first notification row draws the 2 px color_focus ring",
        )
        if rows == 1:
            near("second notification row is gone; list area is panel tint", 316, 366, SURFACE, 18)
        else:
            expect("second notification row fill surface_card", 316, 366, SURFACE)
    else:
        near("Clear all button absent; area is panel tint", 300, 272, SURFACE, 18)
        near("row area shows panel tint", 316, 322, SURFACE, 18)
        checks.ok(
            count_region(px, w, (nx + 24, ny + 296, 200, 16), MUTED) > 20,
            "empty notification list shows No notifications in color_text_muted",
        )
        checks.ok(
            count_region(px, w, (nx + 16, ny + 292, 352, 172), FOCUS) == 0,
            "empty list has no focus ring",
        )


def check_chrome_pixels(checks: m4a.Checks, w: int, h: int, px: bytes, tag: str) -> None:
    def expect(label: str, x: int, y: int, color: tuple[int, int, int]) -> None:
        actual = m4a.pixel_at(px, w, x, y)
        checks.ok(actual == color, f"chrome {tag}: {label} ({x},{y}) = {color} (got {actual})")

    if tag == "focus-other":
        expect("focused demo window uses accent border", 120, 250, ACCENT)
        checks.ok(
            m4a.pixel_at(px, w, FILES_X, FILES_Y + 250) != ACCENT,
            "unfocused Files window uses a subtle non-accent border",
        )
    elif tag == "focus-files":
        expect("focused Files window uses accent border", FILES_X, FILES_Y + 250, ACCENT)
        checks.ok(
            m4a.pixel_at(px, w, FILES_X + 202, FILES_Y + 12) != TITLE,
            "focused Files title bar uses mica, not the flat legacy TITLE fill",
        )
        checks.ok(
            count_region(px, w, (FILES_X + 34, FILES_Y + 10, 64, 16), TEXT) > 10,
            "focused Files title text uses color_title_text",
        )
    elif tag == "hover-min":
        expect("minimise button hover fill uses color_hover", FILES_MIN[0] - 12, FILES_MIN[1] - 4, m4a.HOVER)
    elif tag == "pressed-min":
        expect("minimise button pressed fill uses color_pressed", FILES_MIN[0] - 12, FILES_MIN[1] - 4, m4a.PRESSED)
    elif tag == "minimized":
        wx = min(FILES_X + FILES_W + 20, w - 4)
        expect(
            "Files window hidden shows wallpaper",
            wx,
            FILES_Y + 250,
            m4a.wallpaper_colour(FILES_Y + 250, h, wx, w),
        )
        near_px(checks, "unfocused demo window border still neutral", px, w, 120, 250, INACTIVE_BORDER, 2)
    elif tag == "restored":
        expect("restored Files window uses accent border", FILES_X, FILES_Y + 250, ACCENT)
        checks.ok(
            m4a.pixel_at(px, w, FILES_X + 202, FILES_Y + 12) != TITLE,
            "restored Files title bar uses mica, not the flat legacy TITLE fill",
        )
    elif tag == "maximized":
        expect("maximised window top border uses accent", w // 2, 0, ACCENT)
        expect("maximised window left border uses accent", 0, h // 2, ACCENT)
        expect("maximised window bottom border sits above taskbar", w // 2, h - 48 - 1, ACCENT)
        checks.ok(
            m4a.pixel_at(px, w, w // 2, h - 48) != DESKTOP,
            "taskbar top hairline still visible below maximised window",
        )
        checks.ok(
            m4a.pixel_at(px, w, w // 2 - 40, 16) != TITLE,
            "maximised title bar spans the screen and uses mica",
        )
        expect(
            "maximised content keeps the 2 px border and 32 px title offsets",
            2 + 2,
            34 + 2,
            DESKTOP,
        )
        expect(
            "uncovered area right of client content uses surface_layer",
            w // 2 + 200,
            h // 2,
            DESKTOP,
        )
        checks.ok(
            count_region(px, w, (34, 10, 64, 16), TEXT) > 10,
            "maximised Files title text stays at the left of the title bar",
        )
        checks.ok(
            count_region(px, w, (w - 26, 10, 16, 16), TEXT) > 5,
            "maximised close glyph moved to the right edge",
        )
        expect("taskbar still visible below maximised window", 20, h - 24, DESKTOP)
    elif tag == "restored-button":
        expect("restored Files left border uses accent", FILES_X, FILES_Y + 250, ACCENT)
        expect("restored Files right border uses accent", FILES_X + FILES_W + 3, FILES_Y + 250, ACCENT)
        checks.ok(
            m4a.pixel_at(px, w, FILES_X + 202, FILES_Y + 12) != TITLE,
            "restored Files title bar uses mica, not the flat legacy TITLE fill",
        )
        wx, wy = FILES_X + FILES_W + 30, FILES_Y + 100
        expect("wallpaper visible right of restored window", wx, wy, m4a.wallpaper_colour(wy, h, wx, w))
    elif tag == "double-max":
        expect("double-click maximised top border uses accent", w // 2, 0, ACCENT)
        expect(
            "uncovered area after double-click maximise uses surface_layer",
            w // 2 + 200,
            h // 2,
            DESKTOP,
        )
    elif tag == "double-restore":
        expect("double-click restored Files left border uses accent", FILES_X, FILES_Y + 250, ACCENT)
        checks.ok(
            m4a.pixel_at(px, w, FILES_X + 202, FILES_Y + 12) != TITLE,
            "double-click restored Files title bar uses mica, not the flat legacy TITLE fill",
        )
        wx, wy = FILES_X + FILES_W + 30, FILES_Y + 100
        expect("wallpaper visible after double-click restore", wx, wy, m4a.wallpaper_colour(wy, h, wx, w))
    elif tag == "closed":
        g = taskbar_geom(w, h, 4)
        expect("remaining demo window is unfocused with neutral border", 120, 250, INACTIVE_BORDER)
        expect(
            "old run3 taskbar slot is surface_layer after close shrinks the group",
            g["run3"][0] + 32,
            h - 24,
            DESKTOP,
        )


def check_logs(checks: m4a.Checks, log: str, w: int, h: int) -> None:
    checks.ok(
        f"FORGEFRAME: m4c shell taskbar shown w={w} h=48" in log,
        f"shell logged taskbar shown w={w} h=48",
    )
    checks.ok("FORGEFRAME: m4c shell ready pid=" in log, "shell logged ready pid")
    shell_clock = re.search(
        r"FORGEFRAME: m4c shell clock source=rtc time=(\d\d:\d\d) date=2026-12-17 tz=([+-]\d\d:\d\d)",
        log,
    )
    checks.ok(
        shell_clock is not None
        and shell_clock.group(1) == "10:00"
        and shell_clock.group(2) == "+10:00",
        "shell logged clock source=rtc with real date and default Sydney local time (+10:00)",
    )
    checks.ok(
        "FORGEFRAME: m4c shell clock-update time=10:01" in log,
        "shell advanced the clock to 10:01 from kernel ticks (default +10:00)",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell idle action=input-read") == 1,
        "shell logged idle action=input-read once on entering the idle block",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell taskbar-run state=running name=Forgeframe Toolkit") >= 4,
        "four toolkit demo windows appear as running taskbar entries",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell taskbar-run state=running name=Files") >= 1,
        "Files taskbar entry logged as running after launch",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files") >= 3,
        "Files taskbar entry logged focused on launch activation, restore and taskbar click",
    )
    checks.ok(
        "FORGEFRAME: m4c shell taskbar-run state=none name=Files" in log,
        "Files taskbar entry removed (state=none) after it exited",
    )
    checks.ok("FORGEFRAME: m4c shell start-open trigger=button" in log, "Start opened from button")
    checks.ok("FORGEFRAME: m4c shell start-open trigger=win" in log, "Start opened from Win tap")
    checks.ok(
        "FORGEFRAME: m4c shell start-close reason=launch" in log,
        "Start closed with reason launch on app activation",
    )
    checks.ok(
        "FORGEFRAME: m4c shell start-close reason=escape" in log,
        "Start closed with reason escape",
    )
    checks.ok(
        "FORGEFRAME: m4c shell start-close reason=outside" in log,
        "Start closed with reason outside on desktop click",
    )
    checks.ok(
        "FORGEFRAME: m4c shell start-close reason=switch" in log,
        "Start closed with reason switch when Quick Settings opened",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell start-close reason=shortcut") >= 1,
        "Start closed with reason shortcut on second Win tap",
    )
    checks.ok(
        "FORGEFRAME: m4c shell app-launch name=Files result=ok" in log,
        "Files launched from /disk/bin through SYS_SPAWN",
    )
    checks.ok(
        "FORGEFRAME: m4c shell app-launch name=Terminal result=-5" in log,
        "missing pinned app fails to launch with -5",
    )
    checks.ok(
        "FORGEFRAME: icons result=ok icons=29 glyphs=232 bytes=49224" in log,
        "shell and Files logged the validated FFICON1 icon set",
    )
    fw, fh = default_window_size(w, h)
    checks.ok(
        f"FORGEFRAME: m4e files ready window=1 w={fw} h={fh} title=Files" in log,
        f"real Files app ready with window {fw}x{fh} titled Files",
    )
    checks.ok(
        'FORGEFRAME: m4e files listing path="/disk" source=startup' in log
        and 'FORGEFRAME: m4e files listing done path="/disk" count=11' in log,
        "real Files app listed /disk with 11 entries (known files plus bin)",
    )
    checks.ok("FORGEFRAME: m4e files exit reason=q" in log, "real Files app exited on q key")
    checks.ok(
        f"FORGEFRAME: m4g compositor wallpaper source=svg theme=dark size={w}x{h} cached=yes" in log,
        f"compositor cached the SVG wallpaper for {w}x{h}",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m4g compositor window-action action=minimize source=button owner=\d+ id=1",
            log,
        )
        is not None,
        "minimise button sent the Files window to the taskbar",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m4g compositor window-action action=maximize source=button owner=\d+ id=1",
            log,
        )
        is not None
        and re.search(
            r"FORGEFRAME: m4g compositor window-action action=restore source=button owner=\d+ id=1",
            log,
        )
        is not None,
        "maximise/restore button toggled the Files window geometry",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m4g compositor window-action action=maximize source=title-double-click owner=\d+ id=1",
            log,
        )
        is not None
        and re.search(
            r"FORGEFRAME: m4g compositor window-action action=restore source=title-double-click owner=\d+ id=1",
            log,
        )
        is not None,
        "double-clicking the title bar toggled maximise and restore",
    )
    close_match = re.search(
        r"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner=(\d+) id=1",
        log,
    )
    checks.ok(
        close_match is not None
        and (
            f"FORGEFRAME: m4a compositor window-destroy owner={close_match.group(1)} id=1" in log
            or f"FORGEFRAME: m4v2 compositor motion-end kind=close owner={close_match.group(1)} id=1 removed=yes" in log
        )
        and "FORGEFRAME: m4c shell taskbar-run state=none name=Forgeframe Toolkit" in log,
        "close button sent the close request and the client destroyed its window",
    )
    checks.ok(
        "max-windows=64 max-compositor-handles=72 max-compositor-mappings=72" in log
        and "max-shm-objects=72" in log,
        "kernel IPC limits raised to 72 objects/handles/mappings and 64 windows",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m4c wait-nohang complete parent=\d+ child=\d+ status=0x0 result=0x0", log)
        is not None,
        "shell reaped Files child with wait_nohang returning status 0",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m2c reap pid=\d+ name=\S+ reason=wait-nohang status=0x0 ", log)
        is not None,
        "kernel reaped Files child with reason wait-nohang",
    )
    checks.ok(
        "FORGEFRAME: m4c test-client posted title=Test Client body=From test client result=ok" in log,
        "notification test client posted one notification",
    )
    checks.ok(
        "FORGEFRAME: m4c shell notification-add count=1" in log
        and "FORGEFRAME: m4c shell notification-add count=2" in log,
        "notifications queued from test client and failed launch",
    )
    checks.ok(
        "FORGEFRAME: m4c shell notification-dismiss count=1" in log,
        "dismissing the test-client row left one notification",
    )
    checks.ok(
        "FORGEFRAME: m4c shell notifications-clear count=0" in log,
        "Clear all emptied the notification queue",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray") >= 3
        and "FORGEFRAME: m4c shell panel-open name=quick-settings trigger=key" in log,
        "Quick Settings opened from tray and Win+A",
    )
    checks.ok(
        "FORGEFRAME: m4c shell quick-toggle name=dnd on=1" in log
        and "FORGEFRAME: m4c shell quick-toggle name=dnd on=0" in log,
        "Do Not Disturb toggled on by click and off by Enter key",
    )
    checks.ok(
        "quick-toggle name=network" not in log
        and "quick-toggle name=sound" not in log
        and "quick-toggle name=power" not in log,
        "disabled Network, Sound and Power tiles did not toggle",
    )
    checks.ok(
        "FORGEFRAME: m4c shell panel-close name=quick-settings reason=switch" in log
        and "FORGEFRAME: m4c shell panel-close name=quick-settings reason=shortcut" in log
        and "FORGEFRAME: m4c shell panel-close name=quick-settings reason=focus" in log
        and "FORGEFRAME: m4c shell panel-close name=quick-settings reason=taskbar" in log,
        "Quick Settings closed for switch, shortcut, focus and taskbar reasons",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell panel-open name=notifications trigger=tray") >= 1
        and log.count("FORGEFRAME: m4c shell panel-open name=notifications trigger=clock") >= 1
        and log.count("FORGEFRAME: m4c shell panel-open name=notifications trigger=key") >= 2,
        "Notifications opened from tray, clock and Win+N",
    )
    checks.ok(
        "FORGEFRAME: m4c shell panel-close name=notifications reason=button" in log
        and "FORGEFRAME: m4c shell panel-close name=notifications reason=shortcut" in log
        and "FORGEFRAME: m4c shell panel-close name=notifications reason=escape" in log
        and "FORGEFRAME: m4c shell panel-close name=notifications reason=switch" in log,
        "Notifications closed for button, shortcut, escape and switch reasons",
    )
    checks.ok(
        log.count("FORGEFRAME: m4b compositor shortcut-action name=alt-tab") >= 1,
        "Alt+Tab was handled by the compositor while a flyout was open",
    )
    idle_matches = list(
        re.finditer(
            r"FORGEFRAME: m4c gate idle-begin tag=(\w+)(.*?)FORGEFRAME: m4c gate idle tag=\1 ([^\r\n]*)",
            log,
            re.S,
        )
    )
    checks.ok(len(idle_matches) == 2, f"initial and final idle windows logged (got {len(idle_matches)})")
    for match in idle_matches:
        tag = match.group(1)
        body = match.group(2)
        info = match.group(3)
        checks.ok(
            FRAME_PREFIX.decode() not in body,
            f"idle window {tag}: zero compositor frames / zero pixels copied",
        )
        checks.ok(
            "ready-before=0 ready-after=0 input-pending=0" in info
            and "action=idle-halt" in info
            and re.search(r"halts=(\d+)", info) is not None,
            f"idle window {tag}: no runnable work and CPU halting",
        )
        halts = re.search(r"halts=(\d+)", info)
        if halts:
            # Tickless idle arms the next deadline, so a 20-tick idle window is
            # one long hlt instead of one per tick. Any positive count proves
            # the CPU halted; the M4F gate checks the reduced IRQ rate.
            checks.ok(int(halts.group(1)) >= 1, f"idle window {tag}: idle halt counted ({halts.group(1)})")
    no_leak = re.search(
        r"FORGEFRAME: m4c gate no-leak label=final [^\r\n]*free-equal=yes[^\r\n]*heap-equal=yes[^\r\n]*live=0 zombies=0 table-occupied=0 pass=yes",
        log,
    )
    checks.ok(no_leak is not None, "final frame, heap and process-table counts equal baseline (no leaks)")
    checks.ok("FORGEFRAME: M4C PASS" in log, "kernel logged M4C PASS")
    checks.ok(
        m4a.serial_tail.serial_dropped_count(log) == 0,
        f"no dropped serial bytes (serial-dropped={m4a.serial_tail.serial_dropped_count(log)})",
    )
    checks.ok(
        "FORGEFRAME: FATAL" not in log
        and "KERNEL PANIC" not in log
        and "FORGEFRAME: EXCEPTION!" not in log,
        "no kernel FATAL, panic or exception in the run",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--png-prefix", required=True)
    parser.add_argument("--timeout", type=float, default=180.0)
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")
    if "x" not in args.resolution:
        raise SystemExit("error: --resolution must look like 1280x800")
    w, h = (int(part) for part in args.resolution.split("x", 1))
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(args.png_prefix)), exist_ok=True)
    scratch = args.log_prefix + "-scratch.img"
    generate_scratch(scratch)

    checks = m4a.Checks()
    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=True,
        resolution=(w, h),
        virtio_blk_disk=scratch,
    )
    harness = m4b.Harness(guest)
    driver = Driver(guest, harness, args.png_prefix)
    sx, sy = start_geom(w, h)
    qx, qy = qs_geom(w, h)
    nx, ny = notif_geom(w, h)
    try:
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4c gate idle ", timeout=90.0),
            "gate booted compositor, shell and four demo apps",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4c shell clock source=rtc", timeout=30.0),
            "shell started with the RTC wall clock and logged source=rtc",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4c test-client posted", timeout=30.0),
            "test client posted its notification before host phases",
        )

        # Phase desktop.
        checks.ok(driver.phase("desktop"), "phase desktop")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=running name=Forgeframe Toolkit", 4),
            "taskbar metadata settled with four running demo apps",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("desktop", args.image, w, h)
        check_taskbar_initial(checks, w, h, px)

        # Phase start.
        checks.ok(driver.phase("start"), "phase start")
        g = taskbar_geom(w, h, 4)
        checks.ok(
            driver.click_at(g["start"][0] + 20, g["start"][1] + 20),
            "cursor moved to Start button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-open trigger=button", 1),
            "clicking Start opened Start with trigger=button",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("start", args.image, w, h)
        check_start_initial(checks, w, h, px, sx, sy)

        # Phase filter.
        checks.ok(driver.phase("filter"), "phase filter")
        checks.ok(driver.type_text("files"), "typed 'files' into the focused search field")
        driver.park(w, h)
        _, _, _, px = driver.capture("start-filter", args.image, w, h)
        check_start_filtered(checks, w, h, px, sx, sy)

        # Phase launch.
        checks.ok(driver.phase("launch"), "phase launch")
        fw, fh = default_window_size(w, h)
        files_frame = f"pixels-copied={fw * fh}"
        full_before = driver.count(files_frame)
        driver.key("ret")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-close reason=launch", 1),
            "Enter on the filtered Files result closed Start with reason launch",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell app-launch name=Files result=ok", 1),
            "Files launched from /disk/bin through spawn",
        )
        checks.ok(
            driver.wait_count(f"FORGEFRAME: m4e files ready window=1 w={fw} h={fh} title=Files", 1),
            "Files window created and ready",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=running name=Files", 1)
            and driver.wait_count(files_frame, full_before + 1),
            "Files window added a running taskbar entry and presented its first frame",
        )
        discover_files_geom(driver, w, h)
        driver.park(w, h)
        _, _, _, px = driver.capture("files", args.image, w, h)
        check_files_window(checks, w, h, px, "visible")
        start_btn = g["start"]
        checks.ok(
            m4a.pixel_at(px, w, start_btn[0] + 19, h - 10) == DESKTOP,
            "Start button open accent bar is gone after launch",
        )

        # Phase files-focus.
        checks.ok(driver.phase("files-focus"), "phase files-focus")
        pin0 = g["pin0"]
        before_focus = driver.count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files")
        checks.ok(
            driver.click_at(pin0[0] + 20, pin0[1] + 20),
            "cursor moved to Files pinned taskbar button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files", before_focus + 1),
            "clicking Files taskbar button activated and focused the Files window",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("files-focused", args.image, w, h)
        check_files_window(checks, w, h, px, "focused")

        # Phase files-minimize.
        checks.ok(driver.phase("files-minimize"), "phase files-minimize")
        before_run = driver.count("FORGEFRAME: m4c shell taskbar-run state=running name=Files")
        checks.ok(
            driver.click_at(pin0[0] + 20, pin0[1] + 20),
            "cursor moved to focused Files taskbar button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=running name=Files", before_run + 1),
            "clicking focused Files taskbar button minimized the window",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("files-minimized", args.image, w, h)
        check_files_window(checks, w, h, px, "minimized")

        # Phase files-restore.
        checks.ok(driver.phase("files-restore"), "phase files-restore")
        restore_idle = [0, 0]
        restore_idle[0] = driver.count("FORGEFRAME: m4v2 compositor motion-idle frame=0") + 1
        before_focus = driver.count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files")
        checks.ok(
            driver.click_at(pin0[0] + 20, pin0[1] + 20),
            "cursor moved to minimized Files taskbar button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files", before_focus + 1),
            "clicking minimized Files taskbar button restored and focused the window",
        )
        driver.wait_count("FORGEFRAME: m4v2 compositor motion-idle frame=0", restore_idle[0], 10.0)
        time.sleep(0.3)
        driver.park(w, h)
        _, _, _, px = driver.capture("files-restored", args.image, w, h)
        check_files_window(checks, w, h, px, "focused")

        # Phase files-chrome: focus border, control buttons and title double-click.
        checks.ok(driver.phase("files-chrome"), "phase files-chrome")
        cycle_before = driver.count("FORGEFRAME: m4b compositor focus-cycle")
        driver.combo("alt", "tab")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4b compositor focus-cycle", cycle_before + 1),
            "Alt+Tab focused another window for the focus-border check",
        )
        time.sleep(0.12)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-focus-other", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "focus-other")
        before_focus = driver.count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files")
        checks.ok(driver.click_at(*FILES_TITLE), "cursor moved to the Files title bar")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files", before_focus + 1),
            "clicking the Files title bar focused and raised Files",
        )
        time.sleep(0.12)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-focus-files", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "focus-files")

        hover_since = len(driver.guest.serial_bytes)
        checks.ok(driver.move(*FILES_MIN), "cursor moved to the Files minimise button")
        _, _, _, px = driver.capture("chrome-hover-min", args.image, w, h, since=hover_since)
        check_chrome_pixels(checks, w, h, px, "hover-min")
        pressed_since = len(driver.guest.serial_bytes)
        harness.send_events([m4b.btn_event("left", True)])
        _, _, _, px = driver.capture("chrome-pressed-min", args.image, w, h, since=pressed_since)
        check_chrome_pixels(checks, w, h, px, "pressed-min")
        harness.send_events([m4b.btn_event("left", False)])
        checks.ok(
            driver.wait_count(
                "FORGEFRAME: m4g compositor window-action action=minimize source=button", 1
            ),
            "minimise button minimised Files to the taskbar",
        )
        time.sleep(0.15)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-minimized", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "minimized")

        before_focus = driver.count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files")
        restore_idle[1] = driver.count("FORGEFRAME: m4v2 compositor motion-idle frame=0") + 1
        checks.ok(driver.click_at(pin0[0] + 20, pin0[1] + 20), "cursor moved to Files taskbar button")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files", before_focus + 1),
            "taskbar button restored and focused Files after minimise",
        )
        driver.wait_count("FORGEFRAME: m4v2 compositor motion-idle frame=0", restore_idle[1], 10.0)
        time.sleep(0.3)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-restored", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "restored")

        checks.ok(driver.click_at(*FILES_MAX), "cursor moved to the Files maximise button")
        checks.ok(
            driver.wait_count(
                "FORGEFRAME: m4g compositor window-action action=maximize source=button", 1
            ),
            "maximise button maximised Files to the work area",
        )
        time.sleep(0.15)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-maximized", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "maximized")

        checks.ok(
            driver.click_at(w - 2 - 32 - 16, 18),
            "cursor moved to the restore button on the maximised title bar",
        )
        checks.ok(
            driver.wait_count(
                "FORGEFRAME: m4g compositor window-action action=restore source=button", 1
            ),
            "restore button restored Files to its saved geometry",
        )
        time.sleep(0.3)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-restored-button", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "restored-button")

        checks.ok(driver.double_click_at(*FILES_TITLE), "double-clicked the Files title bar")
        checks.ok(
            driver.wait_count(
                "FORGEFRAME: m4g compositor window-action action=maximize source=title-double-click", 1
            ),
            "double-clicking the title bar maximised Files",
        )
        time.sleep(0.15)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-double-max", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "double-max")
        checks.ok(
            driver.double_click_at(300, 18),
            "double-clicked the maximised Files title bar",
        )
        checks.ok(
            driver.wait_count(
                "FORGEFRAME: m4g compositor window-action action=restore source=title-double-click", 1
            ),
            "double-clicking the title bar restored Files",
        )
        time.sleep(0.3)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-double-restore", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "double-restore")

        # Phase start-escape.
        checks.ok(driver.phase("start-escape"), "phase start-escape")
        checks.ok(driver.click_at(g["start"][0] + 20, g["start"][1] + 20), "cursor moved to Start button")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-open trigger=button", 2),
            "Start opened again from button",
        )
        driver.key("esc")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-close reason=escape", 1),
            "Escape closed Start with reason escape",
        )

        # Phase start-outside.
        checks.ok(driver.phase("start-outside"), "phase start-outside")
        checks.ok(driver.click_at(g["start"][0] + 20, g["start"][1] + 20), "cursor moved to Start button")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-open trigger=button", 3),
            "Start opened for outside-click test",
        )
        focus_none_before = driver.count("FORGEFRAME: m4b compositor focus-none")
        click_focus_before = driver.count("FORGEFRAME: m4b compositor click-focus")
        checks.ok(driver.click_at(20, 300), "cursor moved to empty desktop and clicked outside Start")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-close reason=outside", 1),
            "outside click closed Start with reason outside",
        )
        checks.ok(
            driver.count("FORGEFRAME: m4b compositor focus-none") == focus_none_before,
            "outside press was consumed and did not clear app focus",
        )
        checks.ok(
            driver.count("FORGEFRAME: m4b compositor click-focus") == click_focus_before,
            "outside press was consumed and did not also click the desktop/app behind",
        )

        # Phase win-toggle.
        checks.ok(driver.phase("win-toggle"), "phase win-toggle")
        driver.win_tap()
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-open trigger=win", 1),
            "Win tap opened Start with trigger=win",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("win-start", args.image, w, h)
        check_start_initial(checks, w, h, px, sx, sy, recent_empty=False)
        driver.win_tap()
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-close reason=shortcut", 1),
            "second Win tap closed Start with reason shortcut",
        )

        # Phase qs-open.
        checks.ok(driver.phase("qs-open"), "phase qs-open")
        checks.ok(driver.click_at(g["start"][0] + 20, g["start"][1] + 20), "cursor moved to Start button")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-open trigger=button", 4),
            "Start opened before switching to Quick Settings",
        )
        checks.ok(
            driver.click_at(g["qs"][0] + 32, g["qs"][1] + 20),
            "cursor moved to Quick Settings tray button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-close reason=switch", 1),
            "opening Quick Settings closed Start with reason switch",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 1),
            "Quick Settings opened from the tray",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("qs", args.image, w, h)
        check_qs(checks, w, h, px, qx, qy, False)
        toggles_before = driver.count("FORGEFRAME: m4c shell quick-toggle")
        checks.ok(
            driver.click_at(qx + 102, qy + 76),
            "cursor moved to disabled Network tile",
        )
        checks.ok(
            driver.click_at(qx + 282, qy + 76),
            "cursor moved to disabled Sound tile",
        )
        checks.ok(
            driver.click_at(qx + 102, qy + 148),
            "cursor moved to status-only Power tile",
        )
        time.sleep(0.1)
        guest.read_serial(0.05)
        checks.ok(
            driver.count("FORGEFRAME: m4c shell quick-toggle") == toggles_before,
            "disabled Network, Sound and Power tiles did nothing",
        )
        checks.ok(
            driver.click_at(qx + 282, qy + 148),
            "cursor moved to Do Not Disturb tile",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell quick-toggle name=dnd on=1", 1),
            "clicking Do Not Disturb toggled it on",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("qs-dnd-on", args.image, w, h)
        check_qs(checks, w, h, px, qx, qy, True)
        driver.key("ret")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell quick-toggle name=dnd on=0", 1),
            "Enter on the focused Do Not Disturb tile toggled it off",
        )

        # Phase qs-keys.
        checks.ok(driver.phase("qs-keys"), "phase qs-keys")
        driver.combo("meta_l", "a")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=quick-settings reason=shortcut", 1),
            "Win+A closed the open Quick Settings with reason shortcut",
        )
        driver.combo("meta_l", "a")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=quick-settings trigger=key", 1),
            "Win+A opened Quick Settings with trigger=key",
        )
        driver.combo("meta_l", "n")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=quick-settings reason=switch", 1),
            "Win+N closed Quick Settings with reason switch",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=notifications trigger=key", 1),
            "Win+N opened Notifications with trigger=key",
        )
        driver.key("esc")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=notifications reason=escape", 1),
            "Escape closed the Notifications panel",
        )

        # Phase launch-fail.
        checks.ok(driver.phase("launch-fail"), "phase launch-fail")
        checks.ok(driver.click_at(g["start"][0] + 20, g["start"][1] + 20), "cursor moved to Start button")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-open trigger=button", 5),
            "Start opened for pinned Terminal click",
        )
        # Terminal is pinned cell 1: local (220, 88) size 192x80.
        checks.ok(
            driver.click_at(sx + 220 + 96, sy + 88 + 40),
            "cursor moved to Terminal pinned grid cell",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell start-close reason=launch", 2),
            "clicking Terminal pinned cell closed Start with reason launch",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell app-launch name=Terminal result=-5", 1),
            "uninstalled Terminal launch failed with spawn error -5",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell notification-add count=2", 1),
            "failed launch added a notification (queue count 2)",
        )

        # Phase notif-panel.
        checks.ok(driver.phase("notif-panel"), "phase notif-panel")
        checks.ok(
            driver.click_at(g["notif"][0] + 20, g["notif"][1] + 20),
            "cursor moved to Notifications tray button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=notifications trigger=tray", 1),
            "Notifications opened from the tray button",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("notifications-2", args.image, w, h)
        check_notifications(checks, w, h, px, nx, ny, 2)
        checks.ok(
            driver.click_at(nx + 180, ny + 292 + 44 + 20),
            "cursor moved to the test-client notification row (second row)",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell notification-dismiss count=1", 1),
            "clicking the test-client notification row dismissed it (count 1)",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("notifications-1", args.image, w, h)
        check_notifications(checks, w, h, px, nx, ny, 1)
        checks.ok(
            driver.click_at(nx + 324, ny + 272),
            "cursor moved to Clear all button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell notifications-clear count=0", 1),
            "Clear all removed the remaining notification and logged count=0",
        )
        driver.park(w, h)
        _, _, _, px = driver.capture("notifications-empty", args.image, w, h)
        check_notifications(checks, w, h, px, nx, ny, 0)

        # Phase notif-keys.
        checks.ok(driver.phase("notif-keys"), "phase notif-keys")
        clock_btn = g["clock"]
        checks.ok(
            driver.click_at(clock_btn[0] + 32, clock_btn[1] + 20),
            "cursor moved to clock button while Notifications was open",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=notifications reason=button", 1),
            "clicking the clock closed the open Notifications panel with reason button",
        )
        checks.ok(
            driver.click_at(clock_btn[0] + 32, clock_btn[1] + 20),
            "cursor moved to clock button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=notifications trigger=clock", 1),
            "clicking the clock opened Notifications with trigger=clock",
        )
        driver.combo("meta_l", "n")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=notifications reason=shortcut", 1),
            "Win+N closed the open Notifications panel with reason shortcut",
        )
        driver.combo("meta_l", "n")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=notifications trigger=key", 2),
            "Win+N reopened Notifications with trigger=key",
        )
        checks.ok(
            driver.click_at(g["qs"][0] + 32, g["qs"][1] + 20),
            "cursor moved to Quick Settings tray button while Notifications was open",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=notifications reason=switch", 1),
            "opening Quick Settings closed Notifications with reason switch",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 2),
            "Quick Settings opened from tray after switching from Notifications",
        )
        driver.key("esc")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=quick-settings reason=escape", 1),
            "Escape closed the switched Quick Settings panel",
        )

        # Phase panel-focus.
        checks.ok(driver.phase("panel-focus"), "phase panel-focus")
        checks.ok(
            driver.click_at(g["qs"][0] + 32, g["qs"][1] + 20),
            "cursor moved to Quick Settings tray button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 3),
            "Quick Settings reopened for Alt+Tab focus test",
        )
        driver.combo("alt", "tab")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=quick-settings reason=focus", 1),
            "Alt+Tab closed Quick Settings with reason focus",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4b compositor shortcut-action name=alt-tab", 1),
            "compositor cycled app focus on Alt+Tab",
        )

        # Phase taskbar-action.
        checks.ok(driver.phase("taskbar-action"), "phase taskbar-action")
        checks.ok(
            driver.click_at(g["qs"][0] + 32, g["qs"][1] + 20),
            "cursor moved to Quick Settings tray button",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 4),
            "Quick Settings opened for taskbar action test",
        )
        before_focus = driver.count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files")
        checks.ok(
            driver.click_at(pin0[0] + 20, pin0[1] + 20),
            "cursor moved to Files taskbar button while Quick Settings was open",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell panel-close name=quick-settings reason=taskbar", 1),
            "taskbar app click closed Quick Settings with reason taskbar",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=focused name=Files", before_focus + 1),
            "taskbar app click also activated and focused Files",
        )

        # Phase files-quit.
        checks.ok(driver.phase("files-quit"), "phase files-quit")
        driver.key("q")
        checks.ok(
            driver.wait_count("FORGEFRAME: m4e files exit reason=q", 1),
            "Files app exited with status 0 on q",
        )
        checks.ok(
            driver.wait_count("FORGEFRAME: m4c shell taskbar-run state=none name=Files", 1),
            "Files taskbar entry removed after the window closed",
        )
        checks.ok(
            harness.wait_log(
                lambda data: b"FORGEFRAME: m2c reap pid=" in data and b"reason=wait-nohang status=0x0" in data,
                timeout=10.0,
            ),
            "shell reaped the exited Files child with wait_nohang",
        )
        checks.ok(driver.phase("final-shot"), "phase final-shot")
        driver.park(w, h)
        _, _, _, px = driver.capture("final", args.image, w, h)
        checks.ok(
            m4a.pixel_at(px, w, pin0[0] + 19, h - 10) == DESKTOP,
            "Files pinned running indicator is gone after Files exits",
        )
        checks.ok(
            count_region(px, w, (540, 282, 40, 20), LIST_BG) == 0,
            "Files window content is gone after exit",
        )

        # Phase chrome-close: close the top demo window through its close button.
        checks.ok(driver.phase("chrome-close"), "phase chrome-close")
        checks.ok(driver.click_at(586, 118), "cursor moved to the top demo close button")
        checks.ok(
            driver.wait_count(
                "FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent",
                1,
            ),
            "close button sent the close protocol request",
        )
        checks.ok(
            driver.wait_count(
                "FORGEFRAME: m4c shell taskbar-run state=none name=Forgeframe Toolkit", 1
            ),
            "closing one demo window removed its taskbar running entry",
        )
        time.sleep(0.15)
        driver.park(w, h)
        _, _, _, px = driver.capture("chrome-closed", args.image, w, h)
        check_chrome_pixels(checks, w, h, px, "closed")

        exit_code = guest.wait_exit(timeout=max(30.0, args.timeout / 2))
        checks.ok(exit_code == GATE_EXIT, f"QEMU exit status {GATE_EXIT} (got {exit_code})")
        log = driver.log()
        checks.ok(not harness.qmp_errors, f"QMP input-send-event had no errors ({harness.qmp_errors})")
        input_line = re.search(
            r"FORGEFRAME: m4c gate input pushed=(\d+) dropped=(\d+) ring-pending=(\d+) mouse-packets=(\d+) sync-errors=(\d+) overflow-errors=(\d+) wheel=(yes|no)",
            log,
        )
        checks.ok(input_line is not None, "kernel logged final input summary")
        if input_line:
            pushed, dropped, pending, packets, sync_errors, overflow = (
                int(input_line.group(i)) for i in range(1, 7)
            )
            checks.ok(
                dropped == 0 and pending == 0 and pushed > 0 and packets > 0,
                "input ring delivered every event without drops or leftovers",
            )
            checks.ok(sync_errors == 0 and overflow == 0, "PS/2 mouse decoded with no sync/overflow errors")
        check_logs(checks, log, w, h)
    finally:
        guest.close()
        print(f"  log: {log_path}")
        print(f"  scratch: {scratch}")
        for shot in driver.shots:
            print(f"  png: {shot}")
        print(f"  checks: {checks.passed} passed, {checks.failures} failed")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
