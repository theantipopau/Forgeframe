#!/usr/bin/env python3
"""Milestone 4E Files app and compositor window-cap gate.

Boots the dedicated `m4e-gate-test` image at 256 MiB (or another size) with a
real 1280x800 or 800x600 display and a fresh 64 MiB FAT32 scratch disk seeded
from build/user/m4e-disk. The kernel gate first runs the compositor window-cap
probe to 64 windows (3 refusals with -11, one recovery, full cleanup), then
logs phase markers while this harness drives real QMP mouse and keyboard input
through Files: launch from Start, Win+E and the taskbar; navigation and history;
copy, duplicate-name error, rename, new folder, FAT32 reserved-name validation,
delete cancel/confirm, copy progress cancellation, read-only /ram, and running
/disk/bin/files which spawns a second Files window that is switched with
Alt+Tab and reaped by the first. After Files closes, the kernel unmounts the
FAT32 volume cleanly and exits 83 (0x29). Host checks then run the independent
FAT32 checker and 7-Zip against the scratch image to confirm the copy, rename,
delete, new folder and absence of every partial file.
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
import shutil
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 83  # (0x29 << 1) | 1
FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
MKIMAGE = os.path.join(HERE, "mkimage.py")
KERNEL = os.path.join(ROOT, "kernel", "target", "x86_64-unknown-none", "release", "forgeframe-kernel")
LIMINE = os.path.join(ROOT, "tools", "limine-binary", "limine-binary", "BOOTX64.EFI")
BASE_CONFIG = os.path.join(ROOT, "boot", "limine.conf")
COPY_MILESTONE_BYTES = 65536
STAGE_DIR = evidence.staging_dir("m4e-disk")
SCRATCH_BYTES = 64 * 1024 * 1024
FILL_RESERVE = 1024
TOO_BIG_DATA = b"too-big\n" * 262144
README_DATA = b"Not a program\n"

# Files window geometry: outer window at (80,48), 32 px title bar plus the
# 2 px border, so the 512x384 client content origin is (82,82).
WIN_X, WIN_Y = 80, 48
WIN_W, WIN_H = 512, 384
BORDER = 2
TITLE_H = 32
OX, OY = WIN_X + BORDER, WIN_Y + BORDER + TITLE_H

BACK = (OX + 22, OY + 21)
FORWARD = (OX + 54, OY + 21)
UP = (OX + 90, OY + 21)
NEW_FOLDER = (OX + 34, OY + 53)
PASTE = (OX + 213, OY + 53)
COPY = (OX + 153, OY + 53)
RENAME = (OX + 281, OY + 53)
DELETE = (OX + 353, OY + 53)
DISK_SIDE = (OX + 60, OY + 119)
RAM_SIDE = (OX + 60, OY + 153)
CONFIRM = (OX + 244, OY + 240)
CANCEL = (OX + 352, OY + 240)
ROW_X = OX + 150
ROW_Y0 = OY + 110
ROW_H = 24


def set_geometry(screen_w: int, screen_h: int, percent: int = 100, slot: int = 0) -> None:
    """M4V-1D default window geometry: 60% of the work area, centred and
    cascaded, with at least 512 logical px of width. Sets the Files test
    coordinates for this resolution."""
    global WIN_X, WIN_Y, WIN_W, WIN_H, OX, OY
    global BACK, FORWARD, UP, NEW_FOLDER, PASTE, COPY, RENAME, DELETE
    global DISK_SIDE, RAM_SIDE, CONFIRM, CANCEL, ROW_X, ROW_Y0

    def sc(value: int) -> int:
        return max(1, (value * percent + 50) // 100) if value > 0 else 0

    work_h = screen_h - sc(48)
    ww = min(max(screen_w * 60 // 100, sc(512), 1), 1600, screen_w)
    wh = min(max(work_h * 60 // 100, 1), 960, work_h)
    cascade = min(max(slot, 0), 8) * sc(24)
    wx = min(max((screen_w - ww) // 2 + cascade, 0), max(screen_w - ww, 0))
    wy = min(max((work_h - wh) // 2 + cascade, 0), max(work_h - wh, 0))
    WIN_X, WIN_Y, WIN_W, WIN_H = wx, wy, ww, wh
    OX, OY = wx + BORDER, wy + BORDER + TITLE_H

    base_w = sc(512)
    extra = max(ww - base_w, 0)

    def action_point(base: tuple[int, int, int, int]) -> tuple[int, int]:
        bx, by, bw, bh = base
        x = sc(bx) + (extra * sc(bx)) // base_w
        w = max(sc(bw) + (extra * sc(bw)) // base_w, sc(16))
        return (OX + x + w // 2, OY + sc(by) + sc(bh) // 2)

    BACK = (OX + sc(22), OY + sc(21))
    FORWARD = (OX + sc(54), OY + sc(21))
    UP = (OX + sc(90), OY + sc(21))
    NEW_FOLDER = action_point((8, 40, 52, 26))
    PASTE = action_point((182, 40, 62, 26))
    COPY = action_point((126, 40, 54, 26))
    RENAME = action_point((246, 40, 70, 26))
    DELETE = action_point((318, 40, 70, 26))
    DISK_SIDE = (OX + sc(60), OY + sc(119))
    RAM_SIDE = (OX + sc(60), OY + sc(153))
    CONFIRM = (OX + sc(244), OY + sc(240))
    CANCEL = (OX + sc(352), OY + sc(240))
    ROW_X = OX + sc(150)
    ROW_Y0 = OY + sc(110)

# Client-local control rectangles from user/src/m4c_files.rs.
CONTROL_RECTS = (
    ("back", 8, 8, 28, 26),
    ("forward", 40, 8, 28, 26),
    ("up", 72, 8, 36, 26),
    ("crumb", 116, 8, 236, 26),
    ("search", 356, 8, 148, 26),
    ("new-folder", 8, 40, 52, 26),
    ("new-arrow", 60, 40, 16, 26),
    ("cut", 78, 40, 46, 26),
    ("copy", 126, 40, 54, 26),
    ("paste", 182, 40, 62, 26),
    ("rename", 246, 40, 70, 26),
    ("delete", 318, 40, 70, 26),
    ("sort", 390, 40, 54, 26),
    ("view", 446, 40, 54, 26),
    ("disk", 12, 104, 88, 30),
    ("ram", 12, 138, 88, 30),
    ("recycle", 12, 172, 88, 30),
    ("list", 112, 74, 392, 264),
    ("status", 8, 344, 496, 32),
    ("modal", 76, 106, 360, 172),
    ("props", 52, 58, 408, 228),
    ("modal-field", 96, 178, 320, 28),
    ("modal-confirm", 196, 226, 96, 28),
    ("modal-cancel", 304, 226, 96, 28),
)

TYPE_CODES = {ch: ch for ch in "abcdefghijklmnopqrstuvwxyz0123456789"}
TYPE_CODES.update({" ": "spc", ".": "dot", "-": "minus"})

ENTRY_RE = re.compile(r'entry path="([^"]*)" kind=(dir|file) size=(\d+)')
NAV_RE = re.compile(r'nav path="([^"]*)" source=(\w+)')
FOCUS_CYCLE_RE = re.compile(r"FORGEFRAME: m4b compositor focus-cycle owner=(\d+) id=\d+")


def generate_scratch(path: str, reduced_motion: bool = False) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4E staging directory missing: {STAGE_DIR}")
    if not os.path.isfile(os.path.join(STAGE_DIR, "bin", "files")):
        raise RuntimeError("M4E staged app missing: build/user/m4e-disk/bin/files")
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    extra = None
    try:
        args = [
            sys.executable,
            FAT32_IMAGE,
            "--minimal",
            "--fill-reserve",
            str(FILL_RESERVE),
            "--out",
            path,
            "--add-dir",
            STAGE_DIR,
        ]
        if reduced_motion:
            extra = tempfile.mkdtemp(prefix="m4e-reduced-")
            os.makedirs(os.path.join(extra, "etc"))
            with open(os.path.join(extra, "etc", "settings.cfg"), "w", encoding="utf-8") as handle:
                handle.write("theme=dark\naccent=#4c9aff\nwallpaper=default\nreduced-motion=on\n")
            args.extend(["--add-dir", extra])
        subprocess.run(args, check=True, stdout=subprocess.DEVNULL)
    finally:
        if extra:
            shutil.rmtree(extra, ignore_errors=True)
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


def mark(driver: m4c.Driver) -> int:
    driver.log()
    return len(driver.guest.serial_bytes)


def wait_after(
    driver: m4c.Driver, offset: int, needle: str, count: int = 1, timeout: float = 45.0
) -> bool:
    needle_bytes = needle.encode()
    return driver.harness.wait_log(
        lambda data: data[offset:].count(needle_bytes) >= count, timeout
    )


def wait_phase(driver: m4c.Driver, name: str, timeout: float = 60.0) -> bool:
    return driver.wait_marker(f"FORGEFRAME: m4e gate phase={name}", timeout)


def wait_copy_progress(
    driver: m4c.Driver, offset: int, dest: str, min_bytes: int, timeout: float = 45.0
) -> int:
    """Wait until a copy-progress line reports at least min_bytes for dest."""
    pattern = re.compile(
        r'FORGEFRAME: m4e files copy-progress dest="' + re.escape(dest) + r'" bytes=(\d+)'
    )
    deadline = time.time() + timeout
    while time.time() < deadline:
        text = text_after(driver, offset)
        progress = [int(match.group(1)) for match in pattern.finditer(text)]
        reached = [value for value in progress if value >= min_bytes]
        if reached:
            return reached[0]
        time.sleep(0.02)
    return 0


def parse_copy_milestone(log: str, dest: str, min_bytes: int) -> tuple[int, int] | None:
    start = re.search(
        r'FORGEFRAME: m4e files copy-start src="large\.bin" dest="' + re.escape(dest)
        + r'" size=1048576 tick=(\d+)',
        log,
    )
    if start is None:
        return None
    pattern = re.compile(
        r'FORGEFRAME: m4e files copy-progress dest="' + re.escape(dest)
        + r'" bytes=(\d+) tick=\d+ elapsed-ticks=(\d+)'
    )
    start_tick = int(start.group(1))
    for match in pattern.finditer(log):
        bytes_done = int(match.group(1))
        if bytes_done >= min_bytes:
            elapsed = int(match.group(2))
            if elapsed <= 0:
                elapsed = 1
            return bytes_done, elapsed
    return None


def parse_blk_stats(log: str, label: str) -> dict[str, int | str] | None:
    pattern = re.compile(
        r"FORGEFRAME: m5a blk stats label=" + re.escape(label)
        + r" completion=(\w+) polled=(yes|no) irq-count=(\d+) irq-generation=(\d+) "
        r"blocked-waits=(\d+) irq-wakeups=(\d+) timeout-wakeups=(\d+) idle-wait-halts=(\d+) "
        r"polled-ops=(\d+) fallback-polls=(\d+) completed-requests=(\d+) "
        r"completed-sectors=(\d+) msix-entries=(\d+) intx-line=(\d+)"
    )
    match = pattern.search(log)
    if match is None:
        return None
    return {
        "completion": match.group(1),
        "polled": match.group(2),
        "irq-count": int(match.group(3)),
        "blocked-waits": int(match.group(5)),
        "irq-wakeups": int(match.group(6)),
        "timeout-wakeups": int(match.group(7)),
        "idle-wait-halts": int(match.group(8)),
        "polled-ops": int(match.group(9)),
        "fallback-polls": int(match.group(10)),
        "completed-requests": int(match.group(11)),
        "completed-sectors": int(match.group(12)),
    }


def text_after(driver: m4c.Driver, offset: int) -> str:
    return driver.log()[offset:]


def tap(driver: m4c.Driver, qcode: str) -> None:
    driver.harness.key_tap(qcode, 0.06)
    driver.guest.read_serial(0.02)


def type_text(driver: m4c.Driver, text: str) -> None:
    for ch in text:
        qcode = TYPE_CODES[ch]
        before = m4c.frame_count(driver.guest.serial_bytes)
        tap(driver, qcode)
        driver.harness.wait_log(
            lambda data, b=before: m4c.frame_count(data) > b, timeout=5.0
        )


def click(driver: m4c.Driver, point: tuple[int, int], pause: float = 0.06) -> bool:
    ok = driver.click_at(point[0], point[1])
    time.sleep(pause)
    return ok


def row_point(index: int) -> tuple[int, int]:
    return ROW_X, ROW_Y0 + index * ROW_H


def select_row(driver: m4c.Driver, index: int) -> bool:
    return click(driver, row_point(index))


def double_click_row(driver: m4c.Driver, index: int) -> bool:
    point = row_point(index)
    first = click(driver, point, 0.04)
    second = click(driver, point, 0.06)
    return first and second


def parse_entries(log: str, path: str) -> dict[str, tuple[int, str, int, str]]:
    needle = f'listing path="{path}" source='
    start = log.rfind(needle)
    if start < 0:
        return {}
    section = log[start:]
    done = section.find(f'listing done path="{path}" count=')
    if done < 0:
        return {}
    entries: dict[str, tuple[int, str, int, str]] = {}
    for match in ENTRY_RE.finditer(section[:done]):
        child = match.group(1)
        base = child.rsplit("/", 1)[-1]
        entries[base] = (len(entries), match.group(2), int(match.group(3)), child)
    return entries


def wait_listing(
    driver: m4c.Driver, offset: int, path: str, count: int, timeout: float = 60.0
) -> dict[str, tuple[int, str, int, str]]:
    needle = f'listing done path="{path}" count={count}'
    ok = wait_after(driver, offset, needle, 1, timeout)
    entries = parse_entries(text_after(driver, offset), path)
    driver.log()
    return entries if ok else {}


def focus_files(driver: m4c.Driver) -> bool:
    ok = click(driver, (OX + 200, OY - 13), 0.08)
    return ok


def parse_navs(log: str) -> list[tuple[str, str]]:
    return NAV_RE.findall(log)


def find_7z() -> str | None:
    for name in ("7z", "7zz", "7z.exe"):
        path = shutil.which(name)
        if path:
            return path
    for candidate in (
        r"C:\Program Files\7-Zip\7z.exe",
        r"C:\Program Files (x86)\7-Zip\7z.exe",
        "/usr/bin/7z",
        "/usr/bin/7zz",
    ):
        if os.path.exists(candidate):
            return candidate
    return None


def parse_7z_listing(text: str) -> dict[str, dict[str, str]]:
    entries: dict[str, dict[str, str]] = {}
    current: dict[str, str] = {}
    blocks: list[dict[str, str]] = []
    for raw_line in text.splitlines():
        line = raw_line.rstrip("\r")
        if not line.strip() or line.startswith("---"):
            if current:
                blocks.append(current)
                current = {}
            continue
        if " = " in line:
            key, value = line.split(" = ", 1)
            current[key.strip()] = value.strip()
    if current:
        blocks.append(current)
    for block in blocks:
        path = block.get("Path", "")
        if not path or ("Folder" not in block and "Size" not in block):
            continue
        entries[path.replace("\\", "/")] = block
    return entries


def run_7z(seven: str, args: list[str]) -> tuple[int, str]:
    result = subprocess.run(
        [seven, *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    return result.returncode, result.stdout


def check_log(
    checks: m4a.Checks, log: str, w: int, h: int, sx: int, sy: int
) -> None:
    checks.ok(
        WIN_X >= 0
        and WIN_X + WIN_W + 2 * BORDER <= w
        and WIN_Y >= 0
        and WIN_Y + WIN_H + TITLE_H + 2 * BORDER <= h - 48,
        f"Files window {WIN_W}x{WIN_H} at ({WIN_X},{WIN_Y}) fits {w}x{h} above the 48 px taskbar",
    )
    # The status and list rects follow the client height/width; the command
    # bar buttons stretch with client width from their base 512 px rects.
    expected_rects = []
    base_w = 512
    extra = max(WIN_W - base_w, 0)
    stretched = {
        "new-folder": (8, 40, 52, 26),
        "new-arrow": (60, 40, 16, 26),
        "cut": (78, 40, 46, 26),
        "copy": (126, 40, 54, 26),
        "paste": (182, 40, 62, 26),
        "rename": (246, 40, 70, 26),
        "delete": (318, 40, 70, 26),
        "sort": (390, 40, 54, 26),
        "view": (446, 40, 54, 26),
    }
    for name, x, y, rw, rh in CONTROL_RECTS:
        if name == "status":
            expected_rects.append((name, 8, WIN_H - 40, WIN_W - 16, 32))
        elif name == "list":
            expected_rects.append(
                (name, 112, 74, max(WIN_W - 116, 392), max(WIN_H - 120, 80))
            )
        elif name in stretched:
            bx, by, bw, bh = stretched[name]
            sx = bx + (extra * bx) // base_w
            sw = max(bw + (extra * bw) // base_w, 16)
            expected_rects.append((name, sx, by, sw, bh))
        else:
            expected_rects.append((name, x, y, rw, rh))
    checks.ok(
        all(
            x >= 0 and y >= 0 and x + rw <= WIN_W and y + rh <= WIN_H
            for _, x, y, rw, rh in expected_rects
        ),
        f"every Files control fits inside the {WIN_W}x{WIN_H} client area (no clipped controls)",
    )
    checks.ok(
        "max-windows=64 max-compositor-handles=72 max-compositor-mappings=72" in log,
        "kernel IPC init logged max-windows=64 and compositor handle/mapping caps 72",
    )
    checks.ok(
        "FORGEFRAME: m4e probe opened count=59 app-windows total-windows=64 cap=64" in log,
        "cap probe opened 59 app windows to reach the 64-window cap",
    )
    refused_ok = all(
        f"FORGEFRAME: m4e probe window-refused id={wid} code=-11" in log
        for wid in (60, 61, 62)
    )
    checks.ok(refused_ok, "cap probe saw three window refusals with code -11")
    checks.ok(
        log.count("reason=window-limit max=64 ret=-11") >= 3,
        "compositor refused over-cap windows with reason window-limit max=64 ret=-11",
    )
    checks.ok(
        'FORGEFRAME: m4e probe window-recover id=63 code=0' in log,
        "cap probe recovered one window after destroying one at the cap",
    )
    checks.ok(
        "FORGEFRAME: m4e probe closed count=60 destroyed=60" in log
        and "FORGEFRAME: m4e probe result=PASS created=59 refused=3 recovered=1 destroyed=60" in log,
        "cap probe destroyed all 60 windows and reported PASS",
    )
    checks.ok(
        "FORGEFRAME: m4e gate cap cleanup shm-objects=5 compositor-handles=5 compositor-mappings=5"
        in log,
        "cap refusal and teardown left no compositor handles, mappings or shared-memory objects",
    )
    checks.ok(
        "FORGEFRAME: m4e gate cap result=PASS app-windows=59 refused=3 recovered=1 destroyed=60" in log,
        "kernel gate recorded cap probe PASS",
    )
    checks.ok(
        "FORGEFRAME: m4e gate cap-probe pid=" in log
        and "FORGEFRAME: FATAL:" not in log,
        "cap probe ran as a user process without a kernel FATAL",
    )

    checks.ok(
        log.count(f"FORGEFRAME: m4e files ready window=1 w={WIN_W} h={WIN_H} title=Files") == 6,
        "Files logged ready exactly six times (five shell launches plus the spawned run child)",
    )
    checks.ok(
        "FORGEFRAME: m4c shell shortcut-action name=win-e action=launch owner=0" in log,
        "shell Win+E launched Files when none was running",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell shortcut-action name=win-e action=launch owner=0") >= 2,
        "shell Win+E launched Files again after the previous copy closed",
    )
    checks.ok(
        "FORGEFRAME: m4c shell shortcut-action name=win-e action=focus" in log
        and "FORGEFRAME: m4c shell taskbar-run state=focused name=Files" in log,
        "second Win+E focused the existing Files window instead of launching another",
    )
    checks.ok(
        "FORGEFRAME: m4b compositor shortcut-action name=win-e" in log,
        "compositor routed the Win+E shortcut log",
    )
    checks.ok(
        log.count("FORGEFRAME: m4c shell app-launch name=Files result=") == 5,
        "shell launched Files five times (Start, three Win+E launches, taskbar pin)",
    )

    navs = parse_navs(log)
    sources = {source for _, source in navs}
    checks.ok(
        {"/disk", "/disk/docs", "/disk/bin"}.issubset({path for path, _ in navs}),
        "Files navigated /disk, /disk/docs and /disk/bin",
    )
    checks.ok(
        {"open", "parent", "back", "forward", "sidebar"}.issubset(sources),
        "Files exercised open, parent, back, forward and sidebar navigation",
    )
    checks.ok(
        ('/disk', 'back') in navs and ('/disk/docs', 'forward') in navs,
        "Files history moved back to /disk and forward to /disk/docs",
    )
    checks.ok(
        ('/ram', 'sidebar') in navs and ('/disk', 'sidebar') in navs,
        "Files sidebar switched to read-only /ram and back to /disk",
    )

    checks.ok(
        'FORGEFRAME: m4e files nav path="/disk/docs" source=open' in log,
        "Files opened the docs folder",
    )
    checks.ok(
        'FORGEFRAME: m4e files open path="/disk/docs/notes.txt" result=editor-error code=-5 status="Could not start Editor"'
        in log,
        "opening notes.txt attempted to launch Editor and reported the missing Editor",
    )
    checks.ok(
        'FORGEFRAME: m4e files listing done path="/disk" count=3' in log
        and 'entry path="/disk/filler" kind=dir size=0' in log,
        "/disk listed bin, docs and the filler directory",
    )
    checks.ok(
        'FORGEFRAME: m4e files nav path="/disk" source=parent' in log
        and 'FORGEFRAME: m4e files nav path="/disk/docs" source=open' in log,
        "Backspace/Up returned to the parent and Enter reopened docs",
    )

    copy_src = 'FORGEFRAME: m4e files copy-start src="copy-me.txt" dest="/disk/docs/copy-me copy.txt" size=8'
    copy_ok = 'FORGEFRAME: m4e files copy-result dest="/disk/docs/copy-me copy.txt" bytes=8 fsync=0 result=ok'
    checks.ok(copy_src in log and copy_ok in log, "copy of copy-me.txt completed with fsync=0")
    checks.ok(
        'entry path="/disk/docs/copy-me copy.txt" kind=file size=8 human="8 B"' in log,
        "listing refresh logged copy-me copy.txt as an 8-byte file with a readable size",
    )
    checks.ok(
        'size=1048576 human="1.0 MB"' in log
        and 'size=2097152 human="2.0 MB"' in log
        and 'size=0 human="0 B"' in log
        and 'size=272 human="272 B"' in log,
        "Files logs human-readable B and MB sizes with one decimal",
    )
    checks.ok(
        'FORGEFRAME: m4e files copy-error dest="/disk/docs/copy-me copy.txt" reason=exists' in log
        and 'status="Name already exists"' in log,
        "copying onto an existing name reported Name already exists",
    )
    checks.ok(
        'FORGEFRAME: m4e files copy-error dest="/disk/docs/too-big copy.bin" reason=disk-full code=-11 status="Disk full"'
        in log
        and 'FORGEFRAME: m4e files copy-cleanup dest="/disk/docs/too-big copy.bin" removed=yes code=0'
        in log
        and 'copy-result dest="/disk/docs/too-big copy.bin"' not in log,
        "disk-full copy reported Disk full and removed its partial file",
    )
    checks.ok(
        'FORGEFRAME: m4e files rename old="rename-me.txt" new="renamed.txt" result=ok' in log,
        "rename of rename-me.txt to renamed.txt succeeded",
    )
    checks.ok(
        'FORGEFRAME: m4e files new-folder name="newfolder" path="/disk/docs/newfolder" result=ok' in log,
        "new folder newfolder was created in docs",
    )
    checks.ok(
        'FORGEFRAME: m4e files invalid-name name="con" reason=reserved-name' in log
        and 'FORGEFRAME: m4e files new-folder name="con"' not in log,
        "FAT32 reserved name con was rejected and not created",
    )
    checks.ok(
        'FORGEFRAME: m4e files recycle delete name="delete-me.txt" stored="$R1" original="/disk/docs/delete-me.txt"' in log
        and 'FORGEFRAME: m4e files delete name="delete-me.txt" kind=file result=ok' in log,
        "Delete moved delete-me.txt to the Recycle Bin without a confirmation",
    )
    checks.ok(
        'FORGEFRAME: m4e files delete-cancel name="delete-me.txt"' not in log,
        "normal Delete did not show a confirmation dialog",
    )

    checks.ok(
        'FORGEFRAME: m4e files copy-start src="large.bin" dest="/disk/docs/large copy.bin" size=1048576' in log
        and 'FORGEFRAME: m4e files copy-progress dest="/disk/docs/large copy.bin"' in log,
        "large.bin copy started and reported progress",
    )
    checks.ok(
        'FORGEFRAME: m4e files copy-cancel dest="/disk/docs/large copy.bin"' in log
        and "result=cancelled" in log,
        "large copy was cancelled",
    )
    checks.ok(
        'FORGEFRAME: m4e files copy-cleanup dest="/disk/docs/large copy.bin" removed=yes code=0' in log,
        "cancelled copy unlinked its partial file (removed=yes code=0)",
    )
    checks.ok(
        'FORGEFRAME: m4e files copy-result dest="/disk/docs/large copy.bin"' not in log,
        "cancelled large copy never reported completion",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a clock source=rtc valid=yes time=\d\d:\d\d:\d\d "
            r"date=2026-12-17 epoch=\d+ boot-tick=\d+ timezone-minutes=600 ",
            log,
        )
        is not None,
        "boot wall clock came from the CMOS RTC with the default +10:00 (Sydney) offset",
    )
    checks.ok(
        "FORGEFRAME: m5a rtc fixtures pass=yes bcd=yes binary=yes 12h=yes 24h=yes "
        "uip-read-twice=yes invalid-date-rejected=yes timezone-parser=yes" in log,
        "RTC decoder fixtures cover BCD/binary/12h/24h, double read, invalid dates and timezone parsing",
    )
    before_stats = parse_blk_stats(log, "before-cancel")
    after_stats = parse_blk_stats(log, "after-cancel")
    end_stats = parse_blk_stats(log, "gate-end")
    checks.ok(
        before_stats is not None and after_stats is not None and end_stats is not None,
        "kernel logged m5a blk stats around the Files large-copy phase",
    )
    if before_stats and after_stats and end_stats:
        delta_blocked = int(after_stats["blocked-waits"]) - int(before_stats["blocked-waits"])
        delta_wakeups = int(after_stats["irq-wakeups"]) - int(before_stats["irq-wakeups"])
        delta_timeouts = int(after_stats["timeout-wakeups"]) - int(before_stats["timeout-wakeups"])
        delta_halts = int(after_stats["idle-wait-halts"]) - int(before_stats["idle-wait-halts"])
        delta_polled = int(after_stats["polled-ops"]) - int(before_stats["polled-ops"])
        delta_sectors = int(after_stats["completed-sectors"]) - int(before_stats["completed-sectors"])
        delta_fallbacks = int(after_stats["fallback-polls"]) - int(before_stats["fallback-polls"])
        polled_boot = end_stats["polled"] == "yes"
        if polled_boot:
            checks.ok(
                end_stats["completion"] == "polled" and delta_blocked == 0
                and delta_wakeups == 0 and delta_halts == 0 and delta_polled > 0
                and delta_sectors > 0,
                f"polling fallback boot completed the large copy with polled ops (blocked={delta_blocked} halts={delta_halts} polled-ops={delta_polled} sectors={delta_sectors})",
            )
        else:
            checks.ok(
                end_stats["completion"] in ("msix", "intx") and end_stats["polled"] == "no",
                f"virtio-blk completed through {end_stats['completion']} interrupts during the Files copy",
            )
            checks.ok(
                delta_blocked > 0 and delta_wakeups > 0 and delta_halts > 0
                and delta_sectors > 0 and delta_fallbacks == 0,
                f"Files large copy blocked on disk I/O with CPU idle halts in flight (blocked={delta_blocked} irq-wakeups={delta_wakeups} idle-halts={delta_halts} sectors={delta_sectors} timeouts={delta_timeouts} fallbacks={delta_fallbacks})",
            )
    milestone = parse_copy_milestone(log, "/disk/docs/large copy.bin", COPY_MILESTONE_BYTES)
    checks.ok(
        milestone is not None and milestone[1] > 0,
        f"large copy logged a {COPY_MILESTONE_BYTES}-byte throughput milestone with elapsed ticks",
    )

    checks.ok(
        'entry path="/ram/hello.txt" kind=file size=52' in log
        and 'entry path="/ram/data.bin" kind=file size=272' in log
        and 'listing done path="/ram" count=4' in log,
        "/ram listed its four read-only files with sizes",
    )
    checks.ok(
        all(
            f'FORGEFRAME: m4e files action-refused action={action} reason=read-only path="/ram"' in log
            for action in ("new-folder", "copy", "rename", "delete")
        ),
        "all /ram actions were refused with reason read-only",
    )
    checks.ok(
        'FORGEFRAME: m4e files open path="/ram/hello.txt" result=editor-error code=-5 status="Could not start Editor"'
        in log,
        "opening /ram/hello.txt attempted to launch Editor",
    )

    checks.ok(
        'FORGEFRAME: m4e files open path="/disk/bin/readme.txt" result=editor-error code=-5 status="Could not start Editor"'
        in log
        and 'open path="/disk/bin/readme.txt" result=spawned' not in log,
                    "non-ELF /disk/bin/readme.txt showed the missing-Editor message and spawned nothing",
    )
    spawn_match = re.search(
        r'FORGEFRAME: m4e files open path="/disk/bin/files" result=spawned child=(\d+)', log
    )
    checks.ok(spawn_match is not None, "opening /disk/bin/files spawned it as a child program")
    if spawn_match:
        child_pid = spawn_match.group(1)
        checks.ok(
            f"FORGEFRAME: m4e files reap child={child_pid} status=0 result=ok" in log,
            f"first Files reaped the spawned Files child pid {child_pid}",
        )
    cycles = FOCUS_CYCLE_RE.findall(log)
    checks.ok(
        len(cycles) >= 2 and cycles[-1] != cycles[-2],
        "Alt+Tab focus-cycle switched between the two Files windows",
    )
    files_window_creates = len(
        re.findall(
            rf"FORGEFRAME: m4a compositor window-create owner=\d+ id=1 x=\d+ y=\d+ w={WIN_W} h={WIN_H} ",
            log,
        )
    )
    checks.ok(
        files_window_creates >= 6 and log.count("windows-removed=1") >= 6,
        f"compositor created and reaped all six Files windows (creates={files_window_creates})",
    )

    checks.ok(
        "FORGEFRAME: m4e gate idle tag=final" in log
        and "ready-before=0 ready-after=0" in log,
        "shell and compositor were idle with no runnable work at the end",
    )
    checks.ok(
        "FORGEFRAME: m4e gate idle tag=final" in log
        and "FORGEFRAME: m4e gate input" in log
        and "dropped=0" in log.split("FORGEFRAME: m4e gate input", 1)[1].splitlines()[0],
        "compositor input ring recorded no dropped events",
    )
    route_lines = re.findall(
        r"FORGEFRAME: m4b compositor key-route owner=(\d+) id=(\d+) kind=\d+ code=\d+ mods=\d+ result=(-?\d+) key-drops=(\d+)",
        log,
    )
    total_routes = log.count("FORGEFRAME: m4b compositor key-route ")
    counts = [int(entry[3]) for entry in route_lines]
    route_drops = sum(1 for entry in route_lines if int(entry[2]) == -4)
    dropped_windows = {(entry[0], entry[1]) for entry in route_lines if int(entry[2]) == -4}
    first_drop_lines = re.findall(
        r"FORGEFRAME: m4b compositor key-drop owner=(\d+) id=(\d+) kind=\d+ code=\d+ mods=\d+ result=-4 total=(\d+)",
        log,
    )
    first_windows = {(owner, wid) for owner, wid, _ in first_drop_lines}
    checks.ok(
        bool(route_lines)
        and len(route_lines) == total_routes
        and counts == sorted(counts)
        and counts[-1] == route_drops,
        f"every key-route line exposes the dropped-route count (routes={len(route_lines)}, drops={route_drops}, total={counts[-1] if counts else None})",
    )
    checks.ok(
        first_windows == dropped_windows and len(first_drop_lines) == len(dropped_windows),
        f"compositor logs the first key-route drop for each affected window (windows={sorted(first_windows)})",
    )
    checks.ok(
        "FORGEFRAME: m4e gate no-leak label=final" in log
        and "pass=yes" in log.split("FORGEFRAME: m4e gate no-leak label=final", 1)[1].splitlines()[0]
        and "live=0 zombies=0 table-occupied=0" in log,
        "no frame, heap or process-table leaks after terminating the GUI sessions",
    )
    checks.ok(
        "FORGEFRAME: m4e gate unmount clean=yes" in log,
        "kernel clean-unmounted the FAT32 volume before exit",
    )
    checks.ok(
        "FORGEFRAME: M4E PASS" in log,
        "kernel gate logged M4E PASS",
    )


def check_fat32(checks: m4a.Checks, scratch: str, log_path: str) -> None:
    report_path = log_path[:-4] + "-fat32.json" if log_path.endswith(".log") else log_path + "-fat32.json"
    result = subprocess.run(
        [sys.executable, FAT32_CHECK, scratch, "--json", report_path],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    checks.ok(
        result.returncode == 0,
        f"host FAT32 checker exits 0 ({result.stdout.strip().splitlines()[0] if result.stdout.strip() else 'no output'})",
    )
    report: dict = {}
    try:
        with open(report_path, "r", encoding="utf-8") as handle:
            report = json.load(handle)
    except (OSError, ValueError) as error:
        checks.ok(False, f"host FAT32 checker JSON report readable ({error})")
        return
    entries = {entry["path"]: entry for entry in report.get("entries", [])}
    expected = {
        "bin",
        "bin/files",
        "bin/readme.txt",
        "docs",
        "docs/copy-me copy.txt",
        "docs/copy-me.txt",
        "docs/large.bin",
        "docs/newfolder",
        "docs/notes.txt",
        "docs/renamed.txt",
        "docs/too-big.bin",
        "filler",
        "filler/big.bin",
        "$RECYCLE.BIN",
        "$RECYCLE.BIN/INDEX.TXT",
        "$RECYCLE.BIN/$R1",
    }
    checks.ok(
        bool(report.get("ok"))
        and bool(report.get("clean_bit"))
        and bool(report.get("fat_copies_match"))
        and report.get("free_clusters") == report.get("fsinfo_free")
        and report.get("lost_clusters") == 0,
        "FAT32 checker: ok, clean bit set, FAT copies match, FSInfo free matches, no lost clusters",
    )
    checks.ok(
        set(entries) == expected,
        f"FAT32 checker sees exactly the expected 16 entries (extra={sorted(set(entries) - expected)} missing={sorted(expected - set(entries))})",
    )
    checks.ok(
        isinstance(report.get("free_clusters"), int)
        and 0 < report["free_clusters"] <= FILL_RESERVE,
        f"the filler volume is near full: {report.get('free_clusters')} free clusters <= reserve {FILL_RESERVE}",
    )
    copy_entry = entries.get("docs/copy-me copy.txt", {})
    checks.ok(
        copy_entry.get("dir") is False
        and copy_entry.get("size") == 8
        and copy_entry.get("sha256") == hashlib.sha256(b"copy me\n").hexdigest(),
        "FAT32 checker: docs/copy-me copy.txt has size 8 and SHA-256 of 'copy me\\n'",
    )
    rename_entry = entries.get("docs/renamed.txt", {})
    checks.ok(
        rename_entry.get("dir") is False
        and rename_entry.get("size") == 10
        and rename_entry.get("sha256") == hashlib.sha256(b"rename me\n").hexdigest(),
        "FAT32 checker: docs/renamed.txt has size 10 and SHA-256 of 'rename me\\n'",
    )
    checks.ok(
        entries.get("docs/newfolder", {}).get("dir") is True
        and "docs/rename-me.txt" not in entries
        and "docs/delete-me.txt" not in entries
        and "docs/large copy.bin" not in entries
        and "docs/too-big copy.bin" not in entries
        and not any("con" == path.rsplit("/", 1)[-1].lower() for path in entries),
        "FAT32 checker: newfolder is a directory; old/renamed, deleted, partial and reserved entries are absent",
    )
    large_entry = entries.get("docs/large.bin", {})
    large_sha = hashlib.sha256(
        (b"0123456789abcdef" * 256) * 256
    ).hexdigest()
    checks.ok(
        large_entry.get("dir") is False
        and large_entry.get("size") == 1048576
        and large_entry.get("sha256") == large_sha,
        "FAT32 checker: docs/large.bin is intact at 1048576 bytes",
    )
    readme_entry = entries.get("bin/readme.txt", {})
    checks.ok(
        readme_entry.get("dir") is False
        and readme_entry.get("size") == len(README_DATA)
        and readme_entry.get("sha256") == hashlib.sha256(README_DATA).hexdigest(),
        "FAT32 checker: bin/readme.txt is the non-ELF fixture",
    )
    too_big_entry = entries.get("docs/too-big.bin", {})
    checks.ok(
        too_big_entry.get("dir") is False
        and too_big_entry.get("size") == len(TOO_BIG_DATA)
        and too_big_entry.get("sha256") == hashlib.sha256(TOO_BIG_DATA).hexdigest(),
        "FAT32 checker: docs/too-big.bin is intact at 2097152 bytes",
    )
    filler_entry = entries.get("filler/big.bin", {})
    checks.ok(
        entries.get("filler", {}).get("dir") is True
        and filler_entry.get("dir") is False
        and filler_entry.get("size", 0) > 58 * 1024 * 1024,
        "FAT32 checker: filler/big.bin holds the bulk of the 64 MiB volume",
    )


def check_7zip(checks: m4a.Checks, scratch: str) -> None:
    seven = find_7z()
    checks.ok(seven is not None, "7-Zip is available for the host check")
    if not seven:
        return
    code, listing = run_7z(seven, ["l", "-slt", scratch])
    checks.ok(code == 0, "7-Zip lists the 64 MiB FAT32 scratch image (exit 0)")
    entries = parse_7z_listing(listing)
    entries.pop(os.path.basename(scratch).replace("\\", "/"), None)
    entries.pop("0.fat", None)
    checks.ok(
        code == 0
        and entries.get("docs/copy-me copy.txt", {}).get("Size") == "8"
        and entries.get("docs/renamed.txt", {}).get("Size") == "10"
        and entries.get("docs/too-big.bin", {}).get("Size") == str(len(TOO_BIG_DATA))
        and entries.get("bin/readme.txt", {}).get("Size") == str(len(README_DATA))
        and (
            "docs/newfolder" in entries
            or "docs/newfolder/" in entries
        )
        and "filler/big.bin" in entries
        and "docs/rename-me.txt" not in entries
        and "docs/delete-me.txt" not in entries
        and "docs/large copy.bin" not in entries
        and "docs/too-big copy.bin" not in entries
        and "docs/con" not in entries,
        "7-Zip sees the new copy, renamed file, too-big source, readme and newfolder; old and partial names are absent",
    )
    workdir = tempfile.mkdtemp(prefix="forgeframe-m4e-7z-")
    try:
        xcode, _ = run_7z(seven, ["x", "-y", f"-o{workdir}", scratch])
        copy_file = os.path.join(workdir, "docs", "copy-me copy.txt")
        renamed_file = os.path.join(workdir, "docs", "renamed.txt")
        newfolder = os.path.join(workdir, "docs", "newfolder")
        checks.ok(
            xcode == 0
            and os.path.isfile(copy_file)
            and open(copy_file, "rb").read() == b"copy me\n",
            "7-Zip extraction: docs/copy-me copy.txt contains 'copy me\\n'",
        )
        checks.ok(
            os.path.isfile(renamed_file)
            and open(renamed_file, "rb").read() == b"rename me\n",
            "7-Zip extraction: docs/renamed.txt contains 'rename me\\n'",
        )
        readme_file = os.path.join(workdir, "bin", "readme.txt")
        too_big_file = os.path.join(workdir, "docs", "too-big.bin")
        checks.ok(
            os.path.isfile(readme_file)
            and open(readme_file, "rb").read() == README_DATA
            and os.path.isfile(too_big_file)
            and open(too_big_file, "rb").read() == TOO_BIG_DATA,
            "7-Zip extraction: bin/readme.txt and docs/too-big.bin have the expected contents",
        )
        checks.ok(
            os.path.isdir(newfolder)
            and not os.path.exists(os.path.join(workdir, "docs", "delete-me.txt"))
            and not os.path.exists(os.path.join(workdir, "docs", "rename-me.txt"))
            and not os.path.exists(os.path.join(workdir, "docs", "large copy.bin"))
            and not os.path.exists(os.path.join(workdir, "docs", "too-big copy.bin"))
            and not os.path.exists(os.path.join(workdir, "docs", "con")),
            "7-Zip extraction: newfolder is a directory and deleted/partial/reserved files are absent",
        )
    finally:
        shutil.rmtree(workdir, ignore_errors=True)


def make_poll_image(log_prefix: str) -> str:
    """Build a copy of the M4E gate image with `forgeframe.blk=poll`."""
    for path in (KERNEL, LIMINE, BASE_CONFIG):
        if not os.path.isfile(path):
            raise SystemExit(f"error: missing poll-comparison input: {path}")
    with open(BASE_CONFIG, "r", encoding="utf-8") as handle:
        config_text = handle.read()
    anchor = "cmdline: forgeframe.milestone=0 forgeframe.boot=limine"
    replaced = config_text.replace(anchor, anchor + " forgeframe.blk=poll")
    if replaced == config_text:
        raise RuntimeError("could not append forgeframe.blk=poll to limine.conf")
    run_dir = os.path.dirname(os.path.abspath(log_prefix))
    os.makedirs(run_dir, exist_ok=True)
    config_path = log_prefix + "-poll.conf"
    with open(config_path, "w", encoding="utf-8") as handle:
        handle.write(replaced)
    image_path = log_prefix + "-poll.img"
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


def run_poll_comparison(args, interrupt_log_path: str) -> int:
    """Run the same Files flow with polling forced and compare throughput."""
    print()
    print("M5A polling comparison: booting the same M4E flow with forgeframe.blk=poll")
    poll_image = make_poll_image(args.log_prefix)
    poll_prefix = args.log_prefix + "-poll"
    command = [
        sys.executable,
        os.path.abspath(__file__),
        "--image",
        poll_image,
        "--memory",
        args.memory,
        "--resolution",
        args.resolution,
        "--log-prefix",
        poll_prefix,
        "--png-prefix",
        args.png_prefix + "-poll",
        "--timeout",
        str(args.timeout),
    ]
    result = subprocess.run(command)
    failures = 0
    if result.returncode != 0:
        print(f"M5A POLL COMPARE: FAIL polled run exited {result.returncode}")
        failures += 1
    poll_log_path = poll_prefix + ".log"
    with open(interrupt_log_path, "r", encoding="utf-8", errors="replace") as handle:
        interrupt_log = handle.read()
    with open(poll_log_path, "r", encoding="utf-8", errors="replace") as handle:
        poll_log = handle.read()
    interrupt_stats = parse_blk_stats(interrupt_log, "gate-end")
    poll_stats = parse_blk_stats(poll_log, "gate-end")
    if (
        interrupt_stats is None
        or poll_stats is None
        or interrupt_stats["polled"] != "no"
        or poll_stats["completion"] != "polled"
        or poll_stats["polled"] != "yes"
    ):
        print("M5A POLL COMPARE: FAIL completion modes not interrupt vs polled")
        failures += 1
    else:
        print(
            f"M5A POLL COMPARE: interrupt completion={interrupt_stats['completion']} "
            f"polled completion={poll_stats['completion']}"
        )
    int_milestone = parse_copy_milestone(interrupt_log, "/disk/docs/large copy.bin", COPY_MILESTONE_BYTES)
    poll_milestone = parse_copy_milestone(poll_log, "/disk/docs/large copy.bin", COPY_MILESTONE_BYTES)
    if int_milestone is None or poll_milestone is None:
        print("M5A POLL COMPARE: FAIL throughput milestone missing in one log")
        failures += 1
    else:
        int_bytes, int_ticks = int_milestone
        poll_bytes, poll_ticks = poll_milestone
        int_rate = int_bytes / int_ticks
        poll_rate = poll_bytes / poll_ticks
        ok = int_rate >= poll_rate and int_bytes >= COPY_MILESTONE_BYTES and poll_bytes >= COPY_MILESTONE_BYTES
        # Each elapsed count is the difference of two 100 Hz tick samples and
        # is quantised by up to one tick; two independent boots can therefore
        # differ by two ticks with identical throughput. Allow that measured
        # quantisation bound while still rejecting a real interrupt slowdown.
        if not ok and int_ticks <= poll_ticks + 2 and int_bytes >= poll_bytes:
            ok = True
        label = "PASS" if ok else "FAIL"
        print(
            f"M5A POLL COMPARE: {label} interrupt={int_bytes}B/{int_ticks}ticks "
            f"({int_rate:.0f} B/tick) polled={poll_bytes}B/{poll_ticks}ticks "
            f"({poll_rate:.0f} B/tick) rule=interrupt-no-worse-than-polling"
        )
        if not ok:
            failures += 1
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--png-prefix", required=True)
    parser.add_argument("--timeout", type=float, default=240.0)
    parser.add_argument("--compare-poll", action="store_true")
    parser.add_argument(
        "--reduced-motion",
        action="store_true",
        help="seed etc/settings.cfg with reduced-motion=on for the cap probe gate",
    )
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")
    if "x" not in args.resolution:
        raise SystemExit("error: --resolution must look like 1280x800")
    w, h = (int(part) for part in args.resolution.split("x", 1))
    set_geometry(w, h)
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(args.png_prefix)), exist_ok=True)
    scratch = args.log_prefix + "-scratch.img"
    generate_scratch(scratch, args.reduced_motion)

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
    driver = m4c.Driver(guest, harness, args.png_prefix)
    sx, sy = m4c.start_geom(w, h)
    g0 = m4c.taskbar_geom(w, h, 0)
    files_ready = f"FORGEFRAME: m4e files ready window=1 w={WIN_W} h={WIN_H} title=Files"
    try:
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4e gate idle ", timeout=100.0),
            "gate booted compositor, shell and ran the compositor cap probe",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4e gate cap result=PASS", timeout=30.0),
            "cap probe result PASS logged before host phases",
        )
        if args.reduced_motion:
            # Focused cap gate with reduced motion on: the probe fills to the
            # 64-window cap, destroys one, creates one with no sleep, and the
            # compositor releases every closed window with no snapshot motion.
            reduced_text = driver.log()
            checks.ok(
                "FORGEFRAME: m4v2 compositor motion mode=reduced" in reduced_text
                and "reduced-motion=on" in reduced_text,
                "reduced motion setting reached the compositor for the cap probe",
            )
            start = reduced_text.find("FORGEFRAME: m4e probe start")
            end = reduced_text.find("FORGEFRAME: m4e gate cap result=PASS", start)
            probe_text = reduced_text[start:end] if start >= 0 and end > start else ""
            checks.ok(
                "FORGEFRAME: m4e probe opened count=59 app-windows total-windows=64 cap=64"
                in probe_text,
                "reduced motion cap probe filled to the 64-window cap",
            )
            checks.ok(
                all(
                    f"FORGEFRAME: m4e probe window-refused id={refused_id} code=-11"
                    in probe_text
                    for refused_id in (60, 61, 62)
                ),
                "reduced motion cap probe saw three window refusals with code -11",
            )
            checks.ok(
                "FORGEFRAME: m4e probe window-recover id=63 code=0" in probe_text
                and "FORGEFRAME: m4e probe closed count=60 destroyed=60" in probe_text,
                "reduced motion cap probe destroyed one window and created one immediately with no sleep",
            )
            checks.ok(
                "FORGEFRAME: m4e gate cap cleanup shm-objects=5 compositor-handles=5 compositor-mappings=5"
                in reduced_text,
                "reduced motion cap probe released closed window slots, handles and mappings immediately",
            )
            checks.ok(
                bool(probe_text)
                and "motion-start" not in probe_text
                and "motion-end" not in probe_text
                and "motion-present" not in probe_text,
                "reduced motion skips close snapshot animation during the cap probe",
            )
            checks.ok(
                "FORGEFRAME: FATAL:" not in reduced_text,
                "no kernel FATAL up to the reduced-motion cap probe result",
            )
            print()
            print(f"M4E reduced-motion cap probe: {checks.passed} passed, {checks.failures} failed")
            print(f"Log: {log_path}")
            return 1 if checks.failures else 0

        # Phase shell-launch: Start menu, Win+E launch/focus, taskbar pin.
        checks.ok(wait_phase(driver, "shell-launch"), "phase shell-launch")
        offset = mark(driver)
        checks.ok(
            click(driver, (g0["start"][0] + 20, g0["start"][1] + 20)),
            "cursor moved to Start button",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button"),
            "Start opened from the taskbar button",
        )
        checks.ok(
            click(driver, (sx + 20 + 96, sy + 88 + 40)),
            "cursor moved to the Files pinned Start cell",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=launch"),
            "Start closed with reason launch for Files",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result="),
            "shell launched Files from Start",
        )
        checks.ok(wait_after(driver, offset, files_ready), "Files logged ready after Start launch")
        checks.ok(
            bool(wait_listing(driver, offset, "/disk", 3)),
            "Files listed /disk with 3 entries after Start launch",
        )
        checks.ok(focus_files(driver), "cursor clicked Files title bar to focus it")
        close_mark = mark(driver)
        tap(driver, "q")
        checks.ok(
            wait_after(driver, close_mark, "FORGEFRAME: m4e files exit reason=q"),
            "q exited Files after Start launch",
        )
        checks.ok(
            wait_after(driver, close_mark, "taskbar-run state=none name=Files"),
            "taskbar group for Files cleared after Start launch",
        )

        offset = mark(driver)
        driver.combo("meta_l", "e")
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4b compositor shortcut-action name=win-e"),
            "compositor handled Win+E",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                "FORGEFRAME: m4c shell shortcut-action name=win-e action=launch owner=0",
            ),
            "Win+E launched Files when none was running",
        )
        checks.ok(wait_after(driver, offset, files_ready), "Files logged ready after Win+E launch")
        checks.ok(
            bool(wait_listing(driver, offset, "/disk", 3)),
            "Files listed /disk after Win+E launch",
        )
        checks.ok(focus_files(driver), "cursor clicked Files title bar after Win+E launch")
        close_mark = mark(driver)
        tap(driver, "q")
        checks.ok(
            wait_after(driver, close_mark, "taskbar-run state=none name=Files"),
            "taskbar group cleared after Win+E launch closed",
        )

        offset = mark(driver)
        driver.combo("meta_l", "e")
        checks.ok(
            wait_after(
                driver,
                offset,
                "FORGEFRAME: m4c shell shortcut-action name=win-e action=launch owner=0",
            ),
            "second Win+E launched Files again",
        )
        checks.ok(wait_after(driver, offset, files_ready), "Files logged ready after second Win+E launch")
        checks.ok(
            bool(wait_listing(driver, offset, "/disk", 3)),
            "Files listed /disk after second Win+E launch",
        )
        offset = mark(driver)
        driver.combo("meta_l", "e")
        checks.ok(
            wait_after(
                driver,
                offset,
                "FORGEFRAME: m4c shell shortcut-action name=win-e action=focus",
            ),
            "Win+E focused the existing Files window",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Files"),
            "existing Files window became focused (taskbar state focused)",
        )
        time.sleep(0.35)
        driver.log()
        focus_window_text = text_after(driver, offset)
        checks.ok(
            files_ready not in focus_window_text
            and "FORGEFRAME: m4c shell app-launch name=Files" not in focus_window_text,
            "Win+E focus did not launch a second Files process",
        )
        close_mark = mark(driver)
        tap(driver, "q")
        checks.ok(
            wait_after(driver, close_mark, "FORGEFRAME: m4e files exit reason=q"),
            "q closed the Win+E focused Files window",
        )
        checks.ok(
            wait_after(driver, close_mark, "taskbar-run state=none name=Files"),
            "existing Files window closed after focus test",
        )

        offset = mark(driver)
        checks.ok(
            click(driver, (g0["pin0"][0] + 20, g0["pin0"][1] + 20)),
            "cursor moved to pinned Files button on the taskbar",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result="),
            "taskbar pinned Files button launched Files",
        )
        checks.ok(
            wait_after(driver, offset, files_ready) is True
            and bool(wait_listing(driver, offset, "/disk", 3)),
            "Files logged ready and listed /disk after taskbar launch",
        )
        checks.ok(focus_files(driver), "cursor clicked Files title bar after taskbar launch")
        close_mark = mark(driver)
        tap(driver, "q")
        checks.ok(
            wait_after(driver, close_mark, "FORGEFRAME: m4e files exit reason=q"),
            "q closed the taskbar-launched Files window",
        )
        checks.ok(
            wait_after(driver, close_mark, "taskbar-run state=none name=Files"),
            "taskbar Files closed before navigation phase",
        )

        # Phase files-nav: folders, Enter, Backspace/Up, history, no-app.
        checks.ok(wait_phase(driver, "files-nav"), "phase files-nav")
        offset = mark(driver)
        driver.combo("meta_l", "e")
        checks.ok(
            wait_after(driver, offset, files_ready)
            and bool(wait_listing(driver, offset, "/disk", 3)),
            "Files relaunched for the navigation phase and listed /disk",
        )
        root_entries = parse_entries(text_after(driver, offset), "/disk")
        checks.ok(
            set(root_entries) == {"bin", "docs", "filler"}
            and root_entries.get("bin", (0, ""))[1] == "dir"
            and root_entries.get("docs", (0, ""))[1] == "dir"
            and root_entries.get("filler", (0, ""))[1] == "dir",
            "/disk root lists bin, docs and the filler directory as directories",
        )
        offset = mark(driver)
        checks.ok(
            bool(root_entries) and double_click_row(driver, root_entries["docs"][0]),
            "cursor double-clicked docs folder",
        )
        docs_entries = wait_listing(driver, offset, "/disk/docs", 6)
        checks.ok(
            bool(wait_after(driver, offset, 'nav path="/disk/docs" source=open')),
            "double-click opened docs",
        )
        checks.ok(
            set(docs_entries)
            == {"copy-me.txt", "delete-me.txt", "large.bin", "notes.txt", "rename-me.txt", "too-big.bin"}
            and docs_entries.get("copy-me.txt", (0, "", 0))[2] == 8
            and docs_entries.get("delete-me.txt", (0, "", 0))[2] == 10
            and docs_entries.get("large.bin", (0, "", 0))[2] == 1048576
            and docs_entries.get("notes.txt", (0, "", 0))[2] == 17
            and docs_entries.get("rename-me.txt", (0, "", 0))[2] == 10
            and docs_entries.get("too-big.bin", (0, "", 0))[2] == len(TOO_BIG_DATA),
            "docs listing shows all six files with correct kinds and sizes",
        )
        driver.park(w, h)
        driver.capture("files-docs", args.image, w, h)

        offset = mark(driver)
        checks.ok(
            bool(docs_entries) and double_click_row(driver, docs_entries["notes.txt"][0]),
            "cursor double-clicked notes.txt",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files open path="/disk/docs/notes.txt" result=editor-error code=-5 status="Could not start Editor"',
            ),
            "opening notes.txt attempted to launch Editor",
        )

        offset = mark(driver)
        tap(driver, "backspace")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk" source=parent'),
            "Backspace went to the parent /disk",
        )
        root_entries = wait_listing(driver, offset, "/disk", 3)
        checks.ok(bool(root_entries), "/disk listed after Backspace")

        offset = mark(driver)
        checks.ok(
            bool(root_entries) and double_click_row(driver, root_entries["docs"][0]),
            "cursor double-clicked docs again to seed history",
        )
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open')
            and bool(wait_listing(driver, offset, "/disk/docs", 6)),
            "docs reopened before testing Back and Forward",
        )

        offset = mark(driver)
        checks.ok(click(driver, BACK), "cursor moved to Back button")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk" source=back'),
            "Back button returned to /disk",
        )
        root_entries = wait_listing(driver, offset, "/disk", 3)
        checks.ok(bool(root_entries), "/disk listed after Back button")

        offset = mark(driver)
        checks.ok(click(driver, FORWARD), "cursor moved to Forward button")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=forward'),
            "Forward returned to docs",
        )
        checks.ok(bool(wait_listing(driver, offset, "/disk/docs", 6)), "docs listed after Forward")

        offset = mark(driver)
        checks.ok(click(driver, UP), "cursor moved to Up button")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk" source=parent'),
            "Up button went to the parent /disk",
        )
        root_entries = wait_listing(driver, offset, "/disk", 3)
        checks.ok(bool(root_entries), "/disk listed after Up button")

        offset = mark(driver)
        checks.ok(click(driver, BACK), "cursor moved to Back button again")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=back'),
            "Back button returned to docs",
        )
        checks.ok(bool(wait_listing(driver, offset, "/disk/docs", 6)), "docs listed after Back button")

        offset = mark(driver)
        checks.ok(click(driver, BACK), "cursor moved to Back button a third time")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk" source=back'),
            "Back button returned to /disk",
        )
        root_entries = wait_listing(driver, offset, "/disk", 3)
        checks.ok(bool(root_entries), "/disk listing ready for Enter open")

        offset = mark(driver)
        checks.ok(
            bool(root_entries) and select_row(driver, root_entries["docs"][0]),
            "cursor selected docs folder",
        )
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files select name="docs"'),
            "docs row was selected",
        )
        driver.key("ret")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open'),
            "Enter opened the selected docs folder",
        )
        checks.ok(
            bool(wait_listing(driver, offset, "/disk/docs", 6)),
            "docs listed after Enter open",
        )

        # Phase files-copy: copy, exists error, rename, new folder, validation,
        # delete cancel/confirm.
        checks.ok(wait_phase(driver, "files-copy"), "phase files-copy")
        docs_entries = parse_entries(driver.log(), "/disk/docs")
        checks.ok(
            set(docs_entries)
            == {"copy-me.txt", "delete-me.txt", "large.bin", "notes.txt", "rename-me.txt", "too-big.bin"},
            "docs listing ready for copy operations",
        )
        offset = mark(driver)
        checks.ok(
            bool(docs_entries) and select_row(driver, docs_entries["copy-me.txt"][0]),
            "cursor selected copy-me.txt",
        )
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files select name="copy-me.txt"'),
            "copy-me.txt selected",
        )
        checks.ok(click(driver, COPY), "cursor moved to Copy button")
        time.sleep(0.1)
        checks.ok(click(driver, PASTE), "cursor moved to Paste button")
        time.sleep(0.1)
        checks.ok(click(driver, CONFIRM), "cursor moved to copy Confirm button")
        checks.ok(
            wait_after(driver, offset, copy_src := 'FORGEFRAME: m4e files copy-start src="copy-me.txt" dest="/disk/docs/copy-me copy.txt" size=8'),
            "copy prompt accepted and started copy of copy-me.txt",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4e files copy-result dest=\"/disk/docs/copy-me copy.txt\" bytes=8 fsync=0 result=ok"),
            "copy completed with fsync=0",
        )
        copy_entries = wait_listing(driver, offset, "/disk/docs", 7)
        checks.ok(
            "copy-me copy.txt" in copy_entries
            and copy_entries.get("copy-me copy.txt", (0, "", 0))[2] == 8
            and 'entry path="/disk/docs/copy-me copy.txt" kind=file size=8' in text_after(driver, offset),
            "copy-me copy.txt appears in the refreshed details list at 8 bytes",
        )

        offset = mark(driver)
        checks.ok(
            bool(copy_entries) and select_row(driver, copy_entries["copy-me.txt"][0]),
            "cursor selected copy-me.txt again",
        )
        wait_after(driver, offset, 'FORGEFRAME: m4e files select name="copy-me.txt"')
        checks.ok(click(driver, COPY), "cursor moved to Copy button for duplicate")
        time.sleep(0.1)
        checks.ok(click(driver, PASTE), "cursor moved to Paste button for duplicate")
        time.sleep(0.1)
        checks.ok(click(driver, CONFIRM), "cursor moved to Confirm for duplicate")
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files copy-error dest="/disk/docs/copy-me copy.txt" reason=exists',
            ),
            "duplicate destination copy reported reason=exists",
        )
        checks.ok(
            'status="Name already exists"' in text_after(driver, offset)
            and "copy-start" not in text_after(driver, offset),
            "existing-name error was shown clearly and no second copy started",
        )

        offset = mark(driver)
        checks.ok(
            bool(copy_entries) and select_row(driver, copy_entries["rename-me.txt"][0]),
            "cursor selected rename-me.txt",
        )
        wait_after(driver, offset, 'FORGEFRAME: m4e files select name="rename-me.txt"')
        checks.ok(click(driver, RENAME), "cursor moved to Rename button")
        time.sleep(0.12)
        for _ in range(16):
            tap(driver, "backspace")
        type_text(driver, "renamed.txt")
        time.sleep(0.06)
        checks.ok(click(driver, CONFIRM), "cursor moved to rename Confirm button")
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files rename old="rename-me.txt" new="renamed.txt" result=ok',
            ),
            "rename prompt renamed rename-me.txt to renamed.txt",
        )
        renamed_entries = wait_listing(driver, offset, "/disk/docs", 7)
        checks.ok(
            "renamed.txt" in renamed_entries
            and "rename-me.txt" not in renamed_entries
            and renamed_entries.get("renamed.txt", (0, "", 0))[2] == 10,
            "refreshed list shows renamed.txt and no rename-me.txt",
        )

        offset = mark(driver)
        checks.ok(click(driver, NEW_FOLDER), "cursor moved to New Folder button")
        time.sleep(0.1)
        type_text(driver, "newfolder")
        time.sleep(0.06)
        checks.ok(click(driver, CONFIRM), "cursor moved to new-folder Confirm button")
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files new-folder name="newfolder" path="/disk/docs/newfolder" result=ok',
            ),
            "new folder prompt created /disk/docs/newfolder",
        )
        folder_entries = wait_listing(driver, offset, "/disk/docs", 8)
        checks.ok(
            "newfolder" in folder_entries
            and folder_entries.get("newfolder", (0, "", -1))[1] == "dir"
            and folder_entries.get("newfolder", (0, "", -1))[2] == 0,
            "refreshed list shows newfolder as a directory",
        )

        offset = mark(driver)
        checks.ok(click(driver, NEW_FOLDER), "cursor moved to New Folder button for reserved name")
        time.sleep(0.1)
        type_text(driver, "con")
        time.sleep(0.06)
        checks.ok(click(driver, CONFIRM), "cursor moved to Confirm for reserved name con")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files invalid-name name="con" reason=reserved-name'),
            "FAT32 validation rejected con with reason=reserved-name",
        )
        checks.ok(
            "new-folder name=" not in text_after(driver, offset),
            "rejected name con was not created",
        )
        tap(driver, "esc")
        time.sleep(0.12)

        offset = mark(driver)
        checks.ok(
            bool(folder_entries) and select_row(driver, folder_entries["delete-me.txt"][0]),
            "cursor selected delete-me.txt",
        )
        wait_after(driver, offset, 'FORGEFRAME: m4e files select name="delete-me.txt"')
        checks.ok(click(driver, DELETE), "cursor moved to Delete button")
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files recycle delete name="delete-me.txt" stored="$R1" original="/disk/docs/delete-me.txt"',
            ),
            "Delete moved delete-me.txt to the Recycle Bin without a confirmation",
        )
        checks.ok(
            'FORGEFRAME: m4e files delete-cancel name="delete-me.txt"' not in text_after(driver, offset),
            "normal Delete had no confirmation dialog",
        )
        after_delete = wait_listing(driver, offset, "/disk/docs", 7)
        checks.ok(
            set(after_delete)
            == {
                "copy-me.txt",
                "copy-me copy.txt",
                "large.bin",
                "newfolder",
                "notes.txt",
                "renamed.txt",
                "too-big.bin",
            },
            "refreshed list after delete has the expected seven entries",
        )

        # Phase files-cancel: copy large.bin and cancel mid-progress.
        checks.ok(wait_phase(driver, "files-cancel"), "phase files-cancel")
        docs_entries = parse_entries(driver.log(), "/disk/docs")
        offset = mark(driver)
        checks.ok(
            bool(docs_entries) and select_row(driver, docs_entries["large.bin"][0]),
            "cursor selected large.bin",
        )
        wait_after(driver, offset, 'FORGEFRAME: m4e files select name="large.bin"')
        checks.ok(click(driver, COPY), "cursor moved to Copy button for large.bin")
        time.sleep(0.1)
        checks.ok(click(driver, PASTE), "cursor moved to Paste button for large.bin")
        time.sleep(0.1)
        checks.ok(click(driver, CONFIRM), "cursor moved to copy Confirm button for large.bin")
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files copy-start src="large.bin" dest="/disk/docs/large copy.bin" size=1048576',
            ),
            "large.bin copy started to large copy.bin with size 1048576",
        )
        progress_bytes = wait_copy_progress(
            driver, offset, "/disk/docs/large copy.bin", COPY_MILESTONE_BYTES
        )
        checks.ok(
            progress_bytes >= COPY_MILESTONE_BYTES,
            f"large copy reported at least {COPY_MILESTONE_BYTES} bytes of progress while running (got {progress_bytes})",
        )
        checks.ok(
            'copy-result dest="/disk/docs/large copy.bin"' not in text_after(driver, offset),
            "large copy was still in progress when Cancel was clicked",
        )
        checks.ok(click(driver, CANCEL, 0.04), "cursor moved to copy Cancel button")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files copy-cancel dest="/disk/docs/large copy.bin"'),
            "copy Cancel stopped the in-progress copy",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files copy-cleanup dest="/disk/docs/large copy.bin" removed=yes code=0',
            ),
            "cancelled copy logged cleanup removed=yes code=0",
        )
        cancelled_entries = wait_listing(driver, offset, "/disk/docs", 7)
        checks.ok(
            bool(cancelled_entries) and "large copy.bin" not in cancelled_entries,
            "refreshed list after cancel has no large copy.bin",
        )
        checks.ok(
            'copy-result dest="/disk/docs/large copy.bin"' not in text_after(driver, offset),
            "cancelled copy never logged a completed result",
        )

        # Phase files-diskfull: the filler leaves 512 KiB free; copying the 2 MiB
        # too-big.bin fills the volume mid-copy and must fail cleanly.
        checks.ok(wait_phase(driver, "files-diskfull"), "phase files-diskfull")
        docs_entries = parse_entries(driver.log(), "/disk/docs")
        checks.ok(
            bool(docs_entries)
            and docs_entries.get("too-big.bin", (0, "", 0))[2] == len(TOO_BIG_DATA),
            "docs listing has too-big.bin at 2097152 bytes before the disk-full copy",
        )
        offset = mark(driver)
        checks.ok(
            bool(docs_entries) and select_row(driver, docs_entries["too-big.bin"][0]),
            "cursor selected too-big.bin",
        )
        wait_after(driver, offset, 'FORGEFRAME: m4e files select name="too-big.bin"')
        checks.ok(click(driver, COPY), "cursor moved to Copy button for too-big.bin")
        time.sleep(0.1)
        checks.ok(click(driver, PASTE), "cursor moved to Paste button for too-big.bin")
        time.sleep(0.1)
        checks.ok(click(driver, CONFIRM), "cursor moved to copy Confirm button for too-big.bin")
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files copy-start src="too-big.bin" dest="/disk/docs/too-big copy.bin" size=2097152',
            ),
            "too-big.bin copy started to too-big copy.bin with size 2097152",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files copy-error dest="/disk/docs/too-big copy.bin" reason=disk-full code=-11 status="Disk full"',
            ),
            "copy on the filled volume reported reason=disk-full code=-11 status=Disk full",
        )
        fail_text = text_after(driver, offset)
        checks.ok(
            'FORGEFRAME: m4e files copy-cancel dest="/disk/docs/too-big copy.bin"' in fail_text
            and "result=error" in fail_text,
            "disk-full copy logged copy-cancel result=error",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files copy-cleanup dest="/disk/docs/too-big copy.bin" removed=yes code=0',
            ),
            "disk-full copy unlinked its partial file (removed=yes code=0)",
        )
        bytes_match = re.search(
            r'copy-cancel dest="/disk/docs/too-big copy\.bin" bytes=(\d+) result=error',
            fail_text,
        )
        checks.ok(
            bytes_match is not None and int(bytes_match.group(1)) > 0,
            "disk-full copy wrote a partial file before the volume filled",
        )
        checks.ok(
            "reason=no-space" in fail_text and "ret=-11" in fail_text,
            "kernel refused the partial write with reason=no-space ret=-11",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files listing done path="/disk/docs" count=7',
            ),
            "refreshed listing after the disk-full error has seven entries",
        )
        after_full = parse_entries(text_after(driver, offset), "/disk/docs")
        checks.ok(
            bool(after_full)
            and set(after_full)
            == {
                "copy-me.txt",
                "copy-me copy.txt",
                "large.bin",
                "newfolder",
                "notes.txt",
                "renamed.txt",
                "too-big.bin",
            },
            "refreshed list after the disk-full error has no too-big copy.bin",
        )
        checks.ok(
            'copy-result dest="/disk/docs/too-big copy.bin"' not in text_after(driver, offset),
            "disk-full copy never logged a completed result",
        )

        # Phase files-ram: read-only disk with disabled actions and reason.
        checks.ok(wait_phase(driver, "files-ram"), "phase files-ram")
        offset = mark(driver)
        checks.ok(click(driver, RAM_SIDE), "cursor moved to /ram sidebar item")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/ram" source=sidebar'),
            "sidebar switched to /ram",
        )
        ram_entries = wait_listing(driver, offset, "/ram", 4)
        checks.ok(
            set(ram_entries) == {"data.bin", "empty.txt", "hello.txt", "notes.txt"}
            and ram_entries.get("hello.txt", (0, "", 0))[2] == 52
            and ram_entries.get("notes.txt", (0, "", 0))[2] == 221
            and ram_entries.get("empty.txt", (0, "", 0))[2] == 0
            and ram_entries.get("data.bin", (0, "", 0))[2] == 272,
            "/ram listed its four files with expected sizes",
        )
        for action, point in (
            ("new-folder", NEW_FOLDER),
            ("copy", COPY),
            ("rename", RENAME),
            ("delete", DELETE),
        ):
            action_mark = mark(driver)
            checks.ok(click(driver, point), f"cursor clicked {action} action on /ram")
            checks.ok(
                wait_after(
                    driver,
                    action_mark,
                    f'FORGEFRAME: m4e files action-refused action={action} reason=read-only path="/ram"',
                ),
                f"/ram {action} action was refused with reason read-only",
            )
            checks.ok(
                'status="Read-only: /ram actions disabled"' in text_after(driver, action_mark),
                f"/ram {action} refusal shows the read-only reason in the status bar",
            )
        offset = mark(driver)
        checks.ok(
            bool(ram_entries) and double_click_row(driver, ram_entries["hello.txt"][0]),
            "cursor double-clicked /ram/hello.txt",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files open path="/ram/hello.txt" result=editor-error code=-5 status="Could not start Editor"',
            ),
            "opening /ram/hello.txt attempted to launch Editor",
        )
        offset = mark(driver)
        checks.ok(click(driver, DISK_SIDE), "cursor moved to /disk sidebar item")
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk" source=sidebar'),
            "sidebar returned to /disk",
        )
        disk_entries = wait_listing(driver, offset, "/disk", 3)
        checks.ok(
            set(disk_entries) == {"bin", "docs", "filler"},
            "/disk listed bin, docs and filler after returning from /ram",
        )

        # Phase files-run: open /disk/bin, run files, switch windows, reap.
        checks.ok(wait_phase(driver, "files-run"), "phase files-run")
        offset = mark(driver)
        checks.ok(
            bool(disk_entries) and double_click_row(driver, disk_entries["bin"][0]),
            "cursor double-clicked /disk/bin",
        )
        bin_entries = wait_listing(driver, offset, "/disk/bin", 2)
        checks.ok(
            'nav path="/disk/bin" source=open' in text_after(driver, offset)
            and set(bin_entries) == {"files", "readme.txt"}
            and bin_entries.get("files", (0, "", 0))[1] == "file"
            and bin_entries.get("files", (0, "", 0))[2] > 0
            and bin_entries.get("readme.txt", (0, "", 0))[1] == "file"
            and bin_entries.get("readme.txt", (0, "", 0))[2] == len(README_DATA),
            "/disk/bin lists the files program and the non-ELF readme.txt",
        )
        offset = mark(driver)
        checks.ok(
            bool(bin_entries) and double_click_row(driver, bin_entries["readme.txt"][0]),
            "cursor double-clicked /disk/bin/readme.txt",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                'FORGEFRAME: m4e files open path="/disk/bin/readme.txt" result=editor-error code=-5 status="Could not start Editor"',
            ),
            "opening non-ELF /disk/bin/readme.txt attempted to launch Editor",
        )
        readme_text = text_after(driver, offset)
        checks.ok(
            'open path="/disk/bin/readme.txt" result=spawned' not in readme_text
            and "bin/files" not in readme_text
            and "m2c spawn" not in readme_text
            and "m4e files ready" not in readme_text,
            "non-ELF /disk/bin/readme.txt did not spawn a program and opened no window",
        )
        offset = mark(driver)
        checks.ok(
            bool(bin_entries) and double_click_row(driver, bin_entries["files"][0]),
            "cursor double-clicked /disk/bin/files",
        )
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files open path="/disk/bin/files" result=spawned child='),
            "opening /disk/bin/files spawned a child Files process",
        )
        spawn_text = text_after(driver, offset)
        spawn_match = re.search(
            r'open path="/disk/bin/files" result=spawned child=(\d+)', spawn_text
        )
        child_pid = spawn_match.group(1) if spawn_match else ""
        checks.ok(
            wait_after(driver, offset, files_ready),
            "second Files process logged ready (window overlaps the first)",
        )
        checks.ok(
            bool(wait_listing(driver, offset, "/disk", 3)),
            "second Files process listed /disk",
        )
        time.sleep(0.2)
        # The child Files window cascades by one slot (24 px) from the first,
        # so click its own title bar, not the first window's.
        child_geom = (
            re.findall(
                rf"FORGEFRAME: m4a compositor window-create owner={child_pid} id=\d+ x=(-?\d+) y=(-?\d+)",
                driver.log(),
            )
            if child_pid
            else []
        )
        if child_geom:
            cx, cy = (int(v) for v in child_geom[-1])
            child_title = (cx + 2 + 200, cy + 2 + 32 - 13)
        else:
            child_title = (OX + 200, OY - 13)
        checks.ok(
            click(driver, child_title, 0.08),
            "cursor clicked the topmost child Files title bar to focus it",
        )
        time.sleep(0.12)
        cycle_before = len(FOCUS_CYCLE_RE.findall(driver.log()))
        offset = mark(driver)
        driver.combo("alt", "tab")
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4b compositor focus-cycle owner="),
            "Alt+Tab performed the first focus switch",
        )
        first_owner_matches = FOCUS_CYCLE_RE.findall(text_after(driver, offset))
        first_owner = first_owner_matches[-1] if first_owner_matches else ""
        time.sleep(0.15)
        offset = mark(driver)
        driver.combo("alt", "tab")
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4b compositor focus-cycle owner="),
            "Alt+Tab performed the second focus switch back to the child window",
        )
        second_owner_matches = FOCUS_CYCLE_RE.findall(text_after(driver, offset))
        second_owner = second_owner_matches[-1] if second_owner_matches else ""
        checks.ok(
            first_owner != "" and second_owner != "" and first_owner != second_owner,
            f"Alt+Tab switched focus between the two Files owners ({first_owner} <-> {second_owner})",
        )
        checks.ok(
            len(FOCUS_CYCLE_RE.findall(driver.log())) >= cycle_before + 2,
            "both Alt+Tab switches logged focus-cycle owners",
        )
        time.sleep(0.15)
        offset = mark(driver)
        tap(driver, "q")
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4e files exit reason=q"),
            "q closed the focused child Files window",
        )
        checks.ok(
            wait_after(
                driver,
                offset,
                f"FORGEFRAME: m4a compositor peer-gone pid={child_pid}" if child_pid else "FORGEFRAME: m4a compositor peer-gone pid=",
            ),
            "compositor removed the child Files window when its process exited",
        )
        offset = mark(driver)
        checks.ok(
            click(driver, row_point(0)),
            "cursor clicked the first Files window's files row to focus and wake it",
        )
        checks.ok(
            wait_after(driver, offset, f'FORGEFRAME: m4e files reap child={child_pid} status=0 result=ok')
            if child_pid
            else False,
            f"first Files reaped its exited child pid {child_pid}",
        )
        checks.ok(
            wait_after(driver, offset, 'FORGEFRAME: m4e files select name="files"'),
            "clicking the first Files window selected the files row",
        )
        offset = mark(driver)
        tap(driver, "q")
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4e files exit reason=q"),
            "q closed the first Files window",
        )
        checks.ok(
            wait_after(driver, offset, "taskbar-run state=none name=Files"),
            "taskbar groups for Files cleared after both windows closed",
        )

        # Phase final-shot: desktop has no Files window; kernel exits 83.
        checks.ok(wait_phase(driver, "final-shot", 30.0), "phase final-shot")
        driver.park(w, h)
        _, _, _, px = driver.capture("desktop-final", args.image, w, h)
        checks.ok(
            m4a.pixel_at(px, w, OX + 100, OY + 100) == m4a.wallpaper_colour(OY + 100, h, OX + 100, w)
            and m4a.pixel_at(px, w, OX + 300, OY + 300) == m4a.wallpaper_colour(OY + 300, h, OX + 300, w),
            "final screenshot shows the wallpaper where the Files window was",
        )
        exit_code = guest.wait_exit(timeout=90.0)
        checks.ok(
            exit_code == GATE_EXIT,
            f"QEMU exited with status {GATE_EXIT} (0x29 clean M4E kernel gate pass), got {exit_code}",
        )
    finally:
        guest.close()

    log_text = ""
    if os.path.exists(log_path):
        with open(log_path, "r", encoding="utf-8", errors="replace") as handle:
            log_text = handle.read()
    checks.ok(
        "FORGEFRAME: BOOT COMPLETE" in log_text and "FORGEFRAME: FATAL:" not in log_text,
        "boot log has BOOT COMPLETE and no FATAL line",
    )
    checks.ok(
        serial_tail.serial_dropped_count(log_text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log_text)})",
    )
    check_log(checks, log_text, w, h, sx, sy)
    check_fat32(checks, scratch, log_path)
    check_7zip(checks, scratch)
    print()
    print(f"M4E summary: {checks.passed} passed, {checks.failures} failed")
    print(f"Log: {log_path}")
    print(f"Screenshots: {args.png_prefix}-*.png")
    poll_failures = 0
    if args.compare_poll:
        poll_failures = run_poll_comparison(args, log_path)
    return 1 if checks.failures or poll_failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
