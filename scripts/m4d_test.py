#!/usr/bin/env python3
"""Milestone 4D-core shared toolkit and text gate.

Boots the dedicated `m4d-gate-test` image at 256 MiB or 512 MiB. The kernel
gate logs phase markers; this harness drives the toolkit demo through QMP
`input-send-event` (hover, press, click, typing, Tab, Enter, list click and
wheel), captures real QEMU screenshots, checks known widget and text pixels,
checks idle figures and the malformed-font fallback probe, and requires QEMU
exit status 79 (0x27).
"""

from __future__ import annotations

import argparse
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import screenshot  # noqa: E402

GATE_EXIT = 79  # (0x27 << 1) | 1
DESKTOP = m4a.DESKTOP
BORDER = m4a.BORDER
TITLE = m4a.TITLE
SURFACE = (0x24, 0x30, 0x3F)
TEXT = (0xE8, 0xEB, 0xF1)
MUTED = (0x9A, 0xA7, 0xB8)
FIELD_BG = (0x18, 0x21, 0x2C)
BUTTON = (0x2E, 0x40, 0x55)
HOVER = (0x34, 0x46, 0x5C)
PRESSED = (0x1F, 0x5F, 0xA8)
DISABLED = (0x4A, 0x55, 0x65)
SELECTION = (0x4C, 0x9A, 0xFF)  # M4K: default accent drives selection
FOCUS = (0xFF, 0xFF, 0xFF)
SELECTION_TEXT = (0x00, 0x00, 0x00)
THEME_BORDER = (0x3A, 0x4A, 0x5E)
LIST_BG = (0x1E, 0x29, 0x37)

CONTENT_X = 122
CONTENT_Y = 134

# Screen coordinates of known widget points (content origin + layout).
APPLY_CENTER = (198, 288)
FIELD_CENTER = (200, 238)
LIST_ROW2 = (162, 406)
LIST_CENTER = (262, 392)

def content(cx: int, cy: int) -> tuple[int, int]:
    return CONTENT_X + cx, CONTENT_Y + cy


def marker_end(harness: m4b.Harness, marker: bytes, start: int = 0) -> int:
    """Return the offset just past `marker`, or -1 when it is not in the log."""
    data = bytes(harness.guest.serial_bytes)
    position = data.find(marker, start)
    return position + len(marker) if position >= 0 else -1


def wait_flush_settled(harness: m4b.Harness, offset: int, timeout: float = 10.0) -> bool:
    """Wait until the compositor has drawn every frame queued after `offset`
    and logged that it blocked idle with an empty input ring."""
    if offset < 0:
        return False
    return screenshot.wait_compositor_idle(harness.guest, offset, timeout)


def count_region(pixels: bytes, width: int, x: int, y: int, w: int, h: int, color: tuple[int, int, int]) -> int:
    total = 0
    for py in range(y, y + h):
        for px in range(x, x + w):
            if m4a.pixel_at(pixels, width, px, py) == color:
                total += 1
    return total


def check_initial_pixels(checks: m4a.Checks, width: int, height: int, pixels: bytes) -> None:
    checks.ok(width == 1280 and height == 800, f"screenshot is 1280x800 (got {width}x{height})")
    if width != 1280 or height != 800:
        return
    # M4V-1D: the toolkit window is not focused until the first click, so its
    # content is dimmed (black at alpha 22) and its stroke is the inactive
    # hairline. The title bar is mica, not the flat legacy TITLE fill.
    dim = m4a.inactive_dim
    points = [
        ("wallpaper background (10,10)", 10, 10, m4a.wallpaper_colour(10, height)),
        ("window left hairline stroke (120,120)", 120, 120, m4a.INACTIVE_BORDER),
        ("window left border (121,120)", 121, 120, dim(DESKTOP)),
        ("window content surface (130,142)", 130, 142, dim(SURFACE)),
        ("heading text pixel (140,156)", 140, 156, dim(TEXT)),
        ("sub-label text pixel (139,193)", 139, 193, dim(MUTED)),
        ("text field background (142,226)", 142, 226, dim(FIELD_BG)),
        ("Apply button normal fill (142,274)", 142, 274, dim(BUTTON)),
        ("Disabled button fill (278,274)", 278, 274, dim(DISABLED)),
        ("list background (142,330)", 142, 330, dim(LIST_BG)),
    ]
    for label, x, y, expected in points:
        actual = m4a.pixel_at(pixels, width, x, y)
        checks.ok(actual == expected, f"{label} = {expected} (got {actual})")
    title = m4a.pixel_at(pixels, width, 200, 110)
    checks.ok(
        title != TITLE
        and title != m4a.wallpaper_colour(110, height, 200, width)
        and all(abs(a - b) <= 8 for a, b in zip(title, dim(DESKTOP))),
        f"window title bar uses mica, not flat legacy TITLE (got {title})",
    )
    title_text = m4a.count_colour(pixels, width, height, dim(TEXT))
    checks.ok(title_text > 200, f"title, heading and status text drawn in dimmed text colour ({title_text} pixels)")
    title_pixels = count_region(pixels, width, 154, 108, 160, 20, dim(MUTED))
    checks.ok(title_pixels > 20, f"title text left-aligned after the app icon ({title_pixels} pixels)")
    muted = m4a.count_colour(pixels, width, height, dim(MUTED))
    checks.ok(muted > 40, f"sub-label and disabled text drawn in dimmed muted colour ({muted} pixels)")
    text_pixels = m4a.count_colour(pixels, width, height, dim(TEXT))
    checks.ok(text_pixels > 200, f"heading, title and status text drawn in dimmed text colour ({text_pixels} pixels)")


def check_hover_pixels(checks: m4a.Checks, width: int, height: int, pixels: bytes) -> None:
    if width != 1280 or height != 800:
        return
    expected = m4a.inactive_dim(HOVER)
    actual = m4a.pixel_at(pixels, width, 142, 274)
    checks.ok(actual == expected, f"Apply button hover fill (142,274) = {expected} (got {actual})")


def check_pressed_pixels(checks: m4a.Checks, width: int, height: int, pixels: bytes) -> None:
    if width != 1280 or height != 800:
        return
    actual = m4a.pixel_at(pixels, width, 142, 274)
    checks.ok(actual == PRESSED, f"Apply button pressed fill (142,274) = {PRESSED} (got {actual})")


def check_focused_pixels(checks: m4a.Checks, width: int, height: int, pixels: bytes) -> None:
    if width != 1280 or height != 800:
        return
    actual = m4a.pixel_at(pixels, width, 142, 270)
    checks.ok(actual == FOCUS, f"Apply button focused border (142,270) = {FOCUS} (got {actual})")
    field_border = m4a.pixel_at(pixels, width, 142, 222)
    checks.ok(
        field_border == THEME_BORDER,
        f"text field unfocused border (142,222) = {THEME_BORDER} (got {field_border})",
    )


def check_final_pixels(checks: m4a.Checks, width: int, height: int, pixels: bytes) -> None:
    checks.ok(width == 1280 and height == 800, f"final screenshot is 1280x800 (got {width}x{height})")
    if width != 1280 or height != 800:
        return
    checks.ok(
        count_region(pixels, width, 154, 108, 160, 20, TEXT) > 20,
        "window title text is left-aligned after the app icon",
    )
    points = [
        ("wallpaper background (10,10)", 10, 10, m4a.wallpaper_colour(10, height)),
        ("heading text pixel (140,156)", 140, 156, TEXT),
        ("typed text pixel 'a' (148,236)", 148, 236, TEXT),
        ("Apply button normal fill after focus moved (142,274)", 142, 274, BUTTON),
        ("Disabled button fill (278,274)", 278, 274, DISABLED),
        ("selected list row fill (146,362)", 146, 362, SELECTION),
        ("selected list item text pixel 'C' (153,369)", 153, 369, SELECTION_TEXT),
        ("focused list border (142,322)", 142, 322, FOCUS),
        ("status text pixel (436,249)", 436, 249, TEXT),
    ]
    for label, x, y, expected in points:
        actual = m4a.pixel_at(pixels, width, x, y)
        checks.ok(actual == expected, f"{label} = {expected} (got {actual})")
    selection_pixels = m4a.count_colour(pixels, width, height, SELECTION)
    checks.ok(selection_pixels > 1000, f"selected list row drawn in selection colour ({selection_pixels} pixels)")
    text_pixels = m4a.count_colour(pixels, width, height, TEXT)
    checks.ok(text_pixels > 300, f"typed and status text drawn in text colour ({text_pixels} pixels)")


def check_logs(checks: m4a.Checks, log: str) -> None:
    checks.ok(
        "FORGEFRAME: m4d demo ready window=1 w=480 h=360 title=Forgeframe Toolkit" in log,
        "toolkit demo created its window and title",
    )
    checks.ok(
        "FORGEFRAME: m4d compositor title-set" in log
        and "len=18" in log,
        "compositor stored the toolkit window title",
    )
    checks.ok(
        "FORGEFRAME: m4d compositor font valid=yes reason=ok" in log
        and "FORGEFRAME: m4d demo font valid=yes reason=ok" in log,
        "compositor and demo parsed the embedded font blob",
    )
    checks.ok(
        "FORGEFRAME: m4d demo idle action=channel-recv-block" in log,
        "toolkit demo blocked in channel_recv when idle",
    )
    idle_begin = log.find("FORGEFRAME: m4d gate idle-begin")
    idle_end = log.find("FORGEFRAME: m4d gate idle ", idle_begin)
    idle_segment = log[idle_begin:idle_end] if idle_begin >= 0 and idle_end > idle_begin else ""
    idle_frames = re.findall(
        r"FORGEFRAME: m4a compositor frame=[^\r\n]*pixels-copied=(\d+)", idle_segment
    )
    idle_pixels = sum(int(value) for value in idle_frames)
    idle_match = re.search(
        r"FORGEFRAME: m4d gate idle ticks-before=(\d+) ticks-after=(\d+) halts=(\d+) "
        r"idle-halts-before=(\d+) idle-halts-after=(\d+) ready-before=(\d+) ready-after=(\d+) "
        r"input-pending=(\d+) action=idle-halt",
        log,
    )
    checks.ok(
        idle_match is not None
        and int(idle_match.group(2)) > int(idle_match.group(1))
        and int(idle_match.group(3)) > 0
        and int(idle_match.group(5)) > int(idle_match.group(4))
        and int(idle_match.group(6)) == 0
        and int(idle_match.group(7)) == 0
        and int(idle_match.group(8)) == 0
        and idle_begin >= 0
        and idle_end > idle_begin
        and len(idle_frames) == 0
        and idle_pixels == 0,
        f"idle window measured 0 pixels copied ({len(idle_frames)} compositor frames) with no runnable work and CPU halting",
    )
    checks.ok(
        "FORGEFRAME: m4d demo hover widget=Apply" in log,
        "pointer hover reached the Apply button",
    )
    checks.ok(
        "FORGEFRAME: m4d demo button-state name=Apply state=pressed" in log
        and "FORGEFRAME: m4d demo button-activate name=Apply source=click" in log,
        "mouse press and release activated the Apply button",
    )
    checks.ok(
        "FORGEFRAME: m4d demo text value=abc len=3" in log
        and log.count("FORGEFRAME: m4d demo text value=abc len=3") >= 2,
        "typing through QMP reached the text field",
    )
    checks.ok(
        "FORGEFRAME: m4d demo text value=ab len=2" in log,
        "backspace removed the last character",
    )
    checks.ok(
        "FORGEFRAME: m4d demo damage rects=1 x=16 y=88 w=280 h=32" in log,
        "typing reported only the text field damage rectangle",
    )
    checks.ok(
        "FORGEFRAME: m4d demo focus widget=Apply index=1" in log
        and log.count("FORGEFRAME: m4d demo focus widget=Apply index=1") >= 3,
        "Tab moved keyboard focus to the Apply button",
    )
    checks.ok(
        log.count("FORGEFRAME: m4d demo focus widget=TextField index=0") >= 2,
        "Shift+Tab moved focus back to the text field",
    )
    checks.ok(
        "FORGEFRAME: m4d demo button-activate name=Apply source=key" in log,
        "Enter activated the focused Apply button",
    )
    checks.ok(
        "FORGEFRAME: m4d demo button-activate name=Apply source=space" in log,
        "Space activated the focused Apply button",
    )
    checks.ok(
        "FORGEFRAME: m4d demo focus widget=List index=2" in log
        and "FORGEFRAME: m4d demo list-select index=2 item=Charlie" in log,
        "clicking the list selected Charlie and focused the list",
    )
    checks.ok(
        "FORGEFRAME: m4d demo list-scroll offset=1" in log,
        "mouse wheel scrolled the list",
    )
    checks.ok(
        "FORGEFRAME: m4d demo status value=Selected: Charlie" in log,
        "status label updated from the list selection",
    )
    checks.ok(
        "FORGEFRAME: m4d font-probe valid glyphs=352 fallback=U+FFFD pass=yes" in log
        and "FORGEFRAME: m4d font-probe PASS fixtures=13/13 valid=yes" in log,
        "malformed font blobs fell back safely in the toolkit probe",
    )
    checks.ok(
        "FORGEFRAME: m4d gate no-leak label=final" in log
        and "free-equal=yes" in log
        and "heap-equal=yes" in log
        and "live=0 zombies=0 table-occupied=0 pass=yes" in log,
        "frames, heap and process table returned to baseline (no leaks)",
    )
    checks.ok("FORGEFRAME: M4D PASS" in log, "kernel logged M4D PASS")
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
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--png", default=None)
    parser.add_argument("--timeout", type=float, default=180.0)
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")
    log_path = args.log_prefix + ".log"
    png_path = args.png or (args.log_prefix + ".png")
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(png_path)), exist_ok=True)
    base_png = png_path[:-4] if png_path.lower().endswith(".png") else png_path

    checks = m4a.Checks()
    guest = m4a.Guest(args.image, args.memory, args.timeout, log_path, test_exit=True)
    harness = m4b.Harness(guest)
    try:
        ready = harness.wait_marker(b"FORGEFRAME: m4d gate idle ", timeout=90.0)
        checks.ok(ready, "gate booted and reached idle desktop")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo idle action=channel-recv-block", timeout=30.0),
            "toolkit demo blocked in channel_recv",
        )
        width, height, pixels = screenshot.capture_settled(guest, base_png + "-initial.png", since=0)
        check_initial_pixels(checks, width, height, pixels)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=hover"), "phase hover")
        moved = harness.move_cursor_to(*APPLY_CENTER)
        checks.ok(moved, f"cursor moved to Apply button centre {APPLY_CENTER}")
        hover_marker = b"FORGEFRAME: m4d demo hover widget=Apply"
        checks.ok(
            harness.wait_marker(hover_marker, timeout=10.0),
            "demo reported Apply hover",
        )
        checks.ok(
            wait_flush_settled(harness, marker_end(harness, hover_marker)),
            "compositor drew the hover flush and blocked idle before capture",
        )
        width, height, pixels = guest.capture(base_png + "-hover.png")
        check_hover_pixels(checks, width, height, pixels)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=press"), "phase press")
        harness.send_events([m4b.btn_event("left", True)])
        pressed_marker = b"FORGEFRAME: m4d demo button-state name=Apply state=pressed"
        checks.ok(
            harness.wait_marker(pressed_marker, timeout=10.0),
            "demo reported Apply pressed",
        )
        checks.ok(
            wait_flush_settled(harness, marker_end(harness, pressed_marker)),
            "compositor drew the pressed flush and blocked idle before capture",
        )
        width, height, pixels = guest.capture(base_png + "-pressed.png")
        check_pressed_pixels(checks, width, height, pixels)
        harness.send_events([m4b.btn_event("left", False)])
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo button-activate name=Apply source=click", timeout=10.0),
            "mouse release activated Apply",
        )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=type"), "phase type")
        moved = harness.move_cursor_to(*FIELD_CENTER)
        checks.ok(moved, f"cursor moved to text field centre {FIELD_CENTER}")
        harness.click("left")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo pointer-down widget=TextField", timeout=10.0),
            "click focused the text field",
        )
        for qcode in ("a", "b", "c"):
            harness.key_tap(qcode)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo text value=abc len=3", timeout=10.0),
            "typed text reached the text field",
        )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=backspace"), "phase backspace")
        harness.key_tap("backspace")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo text value=ab len=2", timeout=10.0),
            "backspace removed the last character",
        )
        harness.key_tap("c")
        checks.ok(
            harness.wait_log(
                lambda data: data.count(b"FORGEFRAME: m4d demo text value=abc len=3") >= 2,
                timeout=10.0,
            ),
            "typing after backspace restored abc",
        )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=tab"), "phase tab")
        tab_start = len(harness.guest.serial_bytes)
        harness.key_tap("tab")
        focus_marker = b"FORGEFRAME: m4d demo focus widget=Apply index=1"
        checks.ok(
            harness.wait_log(
                lambda data: focus_marker in bytes(data[tab_start:]),
                timeout=10.0,
            ),
            "Tab moved focus to Apply",
        )
        checks.ok(
            wait_flush_settled(harness, marker_end(harness, focus_marker, tab_start)),
            "compositor drew the focused flush and blocked idle before capture",
        )
        width, height, pixels = guest.capture(base_png + "-focused.png")
        check_focused_pixels(checks, width, height, pixels)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=shift-tab"), "phase shift-tab")
        harness.send_events([m4b.key_event("shift", True)])
        harness.key_tap("tab")
        harness.send_events([m4b.key_event("shift", False)])
        checks.ok(
            harness.wait_log(
                lambda data: data.count(b"FORGEFRAME: m4d demo focus widget=TextField index=0") >= 2,
                timeout=10.0,
            ),
            "Shift+Tab moved focus back to the text field",
        )
        harness.key_tap("tab")
        checks.ok(
            harness.wait_log(
                lambda data: data.count(b"FORGEFRAME: m4d demo focus widget=Apply index=1") >= 3,
                timeout=10.0,
            ),
            "Tab moved focus to Apply again",
        )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=enter"), "phase enter")
        harness.key_tap("ret")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo button-activate name=Apply source=key", timeout=10.0),
            "Enter activated the focused Apply button",
        )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=space"), "phase space")
        harness.key_tap("spc")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo button-activate name=Apply source=space", timeout=10.0),
            "Space activated the focused Apply button",
        )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=list"), "phase list")
        moved = harness.move_cursor_to(*LIST_ROW2)
        checks.ok(moved, f"cursor moved to list row 2 {LIST_ROW2}")
        harness.click("left")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo list-select index=2 item=Charlie", timeout=10.0),
            "click selected Charlie in the list",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo focus widget=List index=2", timeout=10.0),
            "click focused the list",
        )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4d gate phase=wheel"), "phase wheel")
        moved = harness.move_cursor_to(*LIST_CENTER)
        checks.ok(moved, f"cursor moved to list centre {LIST_CENTER}")
        harness.click("wheel-down", hold=0.05)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4d demo list-scroll offset=1", timeout=10.0),
            "wheel scrolled the list",
        )

        scroll_marker = b"FORGEFRAME: m4d demo list-scroll offset=1"
        ready_shot = harness.wait_marker(b"FORGEFRAME: m4d gate screenshot-ready", timeout=30.0)
        checks.ok(ready_shot, "gate reached screenshot-ready")
        checks.ok(
            wait_flush_settled(harness, marker_end(harness, scroll_marker)),
            "compositor drew the final list-scroll flush and blocked idle before capture",
        )
        width, height, pixels = guest.capture(png_path)
        check_final_pixels(checks, width, height, pixels)
        exit_code = guest.wait_exit()
        checks.ok(exit_code == GATE_EXIT, f"QEMU exit status {GATE_EXIT} (got {exit_code})")
        log = harness.text()
        checks.ok(not harness.qmp_errors, f"QMP input-send-event had no errors ({harness.qmp_errors})")
        check_logs(checks, log)
    finally:
        guest.close()
        print(f"  log: {log_path}")
        print(f"  png: {png_path}")
        print(f"  checks: {checks.passed} passed, {checks.failures} failed")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
