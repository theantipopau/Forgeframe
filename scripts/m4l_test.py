#!/usr/bin/env python3
"""Milestone 4L Files Windows-style parity gate.

Boots the M4E gate-test kernel image three times on the same 64 MiB FAT32
scratch disk built from `build/user/m4l-disk` (bin/files, docs fixtures, work
folder). The M4E kernel image is used only as a host-driven shell harness: its
gate cleanly unmounts the FAT32 volume and exits with status 83 after the host
session. Between boot 1 and boot 2 the disk is never touched by the host.
After boot 2 the host clears the hidden and system bits on `$RECYCLE.BIN` so
boot 3 verifies Files hides it by name and sets the attributes again.

Boot 1 drives Files with real QMP mouse and keyboard input:
  * taskbar launch, root listing hides `$RECYCLE.BIN`, docs listing shows
    Windows-style day-first 12-hour Date modified values;
  * editable address bar (click, Enter, invalid path, Ctrl+L), search filter
    as you type, Enter, Backspace, Alt+Left/Right/Up and F5;
  * New menu text file, Ctrl+Shift+N new folder, Ctrl+A, Ctrl+C then Ctrl+V
    copy with progress, Ctrl+X then Ctrl+V move, F2 rename;
  * Sort by Date modified and by Name, Details/List view, item context menu
    (six items) with Properties, empty-area context menu (five items);
  * Delete of a folder and a file to the Recycle Bin, Shift+Delete permanent
    delete after a confirm, Recycle Bin view with Restore, item menu, and
    Empty; a final file is left in the bin;
  * Files closes before the kernel gate ends, the kernel clean-unmounts and
    exits 83, and the host FAT32 checker passes with the clean bit set.

Boot 2 boots the same disk image again: Files lists `/disk` without
`$RECYCLE.BIN`, the Recycle Bin still holds `$R1` for `/disk/docs/final.txt`,
and Restore brings it back. `$RECYCLE.BIN` keeps its hidden and system
attributes across the restart; the host FAT32 checker and 7-Zip see them.

Boot 3 boots the same image after the host clears the hidden and system bits
on `$RECYCLE.BIN`: Files still hides it by name, then `set_attr` restores the
attributes when the Recycle Bin is opened. Stat and readdir both report them
in the Files log, and the host FAT32 checker and 7-Zip see them again. After
the clean unmount 7-Zip also lists and extracts the expected contents.
"""

from __future__ import annotations

import argparse
import datetime as dt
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
import m4i_test as m4i  # noqa: E402
import qemu as qemu_mod  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("m4l-disk")
SCRATCH_BYTES = 64 * 1024 * 1024
GATE_EXIT = 83

W, H = 1280, 800
# M4V-1D: Files opens at 60% of the work area, centred (768x451 at 256,150 on
# 1280x800 100%). The command bar buttons stretch with the window width.
WIN_X, WIN_Y = 256, 150
WIN_W, WIN_H = 768, 451
BORDER = 2
TITLE_H = 32
OX, OY = WIN_X + BORDER, WIN_Y + BORDER + TITLE_H
ROW_X = OX + 150
ROW_Y0 = OY + 110
ROW_H = 24
FILES_CLOSE = (WIN_X + WIN_W + 4 - 18, WIN_Y + 18)
# Stretched command bar button centres at 768 px client width.
NEW_ARROW = (102, 53)
SORT_BTN = (625, 53)
SORT_MENU_X = 585
VIEW_BTN = (709, 53)
VIEW_MENU_X = 669
EMPTY_BTN = (186, 53)

REPORT = b"Quarterly report\n"
NOTES = b"Meeting notes\n"
ARCHIVE = b"Old archive\n"
ALPHA = b"alpha\n"

# Known host-patched modified times (created/accessed stay 1980-01-01).
PATCH_NAMES = {
    "ALPHA   TXT": (1990, 1, 2, 3, 4),
    "ARCHIVE TXT": (1985, 6, 7, 8, 9),
    "NOTES   TXT": (1980, 1, 1, 0, 0),
    "REPORT  TXT": (2020, 12, 22, 8, 30),
}

ENTRY_RE = re.compile(
    r'entry path="([^"]*)" kind=(dir|file) size=(\d+)'
    r'(?: human="([^"]*)")?(?: type=(\w+))?(?: stat=error)?'
    r' modified="([^"]*)"(?: stored="([^"]*)")?'
)
RECYCLE_RE = re.compile(
    r'recycle entry stored="([^"]+)" original="([^"]+)" time="([^"]+)"'
)
MENU_RE = re.compile(r'menu open kind=(\w+)(?: name="[^"]*")?(?: index=\d+)? x=(-?\d+) y=(-?\d+) items=(\d+)')
RECYCLE_BIN_LOG_RE = re.compile(
    r"FORGEFRAME: m4e files recycle-bin action=(created|existing) before=(\d+) "
    r"set-required=(yes|no) set-ret=(none|-?\d+) stat-attr=(\d+) readdir-attr=(\d+)"
)
KERNEL_STAT_BIN_RE = re.compile(
    r'FORGEFRAME: m5c fs stat pid=\d+ path="/disk/\$RECYCLE\.BIN" '
    r"[^\r\n]* attr=0x([0-9a-f]{2}) [^\r\n]*ret=0"
)


def dos_date(year: int, month: int, day: int) -> int:
    return ((year - 1980) << 9) | (month << 5) | day


def dos_time(hour: int, minute: int, second: int = 0) -> int:
    return (hour << 11) | (minute << 5) | (second // 2)


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4L staging directory missing: {STAGE_DIR}")
    if not os.path.isfile(os.path.join(STAGE_DIR, "bin", "files")):
        raise RuntimeError("M4L staged app missing: m4l-disk/bin/files")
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
    with open(path, "r+b") as handle:
        data = bytearray(handle.read())
        for short, (year, month, day, hour, minute) in PATCH_NAMES.items():
            index = data.find(short.encode("ascii"))
            if index < 0:
                raise RuntimeError(f"short entry {short!r} not found in scratch image")
            entry = index
            if entry % 32 != 0 or data[entry + 11] & 0x3F != 0x20:
                raise RuntimeError(f"short entry {short!r} is not an aligned archive entry")
            import struct

            struct.pack_into("<H", data, entry + 22, dos_time(hour, minute))
            struct.pack_into("<H", data, entry + 24, dos_date(year, month, day))
        handle.seek(0)
        handle.write(data)


def mark(driver: m4c.Driver) -> int:
    driver.log()
    return len(driver.guest.serial_bytes)


def wait_after(driver: m4c.Driver, offset: int, needle: str, timeout: float = 25.0) -> bool:
    needle_bytes = needle.encode()
    return driver.harness.wait_log(
        lambda data: data[offset:].count(needle_bytes) >= 1, timeout
    )


def must_wait_after(driver: m4c.Driver, offset: int, needle: str, timeout: float = 25.0) -> None:
    if not wait_after(driver, offset, needle, timeout):
        tail = driver.log()[-4000:]
        raise RuntimeError(f"marker not seen after offset: {needle!r}\n--- log tail ---\n{tail}")


def click(driver: m4c.Driver, x: int, y: int) -> None:
    m4i.click_c(driver, x, y)


def cclick(driver: m4c.Driver, cx: int, cy: int) -> None:
    m4i.click_c(driver, OX + cx, OY + cy)


def key(driver: m4c.Driver, qcode: str) -> None:
    m4i.tap_key(driver.guest, driver.harness, qcode)


def text(driver: m4c.Driver, value: str) -> None:
    m4i.send_text(driver.guest, driver.harness, value)


def combo(driver: m4c.Driver, mods: list[str], name: str) -> None:
    m4i.combo(driver.guest, driver.harness, mods, name)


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


def row_point(index: int) -> tuple[int, int]:
    return ROW_X, ROW_Y0 + index * ROW_H


def parse_entries_full(log: str, path: str) -> tuple[list[dict], list[dict]]:
    needle = f'listing path="{path}" source='
    start = log.rfind(needle)
    if start < 0:
        return [], []
    done = log.find(f'listing done path="{path}" count=', start)
    if done < 0:
        return [], []
    section = log[start:done]
    entries: list[dict] = []
    for match in ENTRY_RE.finditer(section):
        child = match.group(1)
        entries.append(
            {
                "path": child,
                "name": child.rsplit("/", 1)[-1],
                "kind": match.group(2),
                "size": int(match.group(3)),
                "type": match.group(5) or "",
                "modified": match.group(6),
                "stored": match.group(7),
                "index": len(entries),
            }
        )
    recycle = [
        {"stored": m.group(1), "original": m.group(2), "time": m.group(3)}
        for m in RECYCLE_RE.finditer(section)
    ]
    return entries, recycle


def wait_listing(driver: m4c.Driver, offset: int, path: str, count: int, timeout: float = 25.0) -> tuple[list[dict], list[dict]]:
    must_wait_after(driver, offset, f'listing done path="{path}" count={count}', timeout)
    log = driver.log()
    entries, recycle = parse_entries_full(log, path)
    if len(entries) != count:
        raise RuntimeError(f"listing {path}: parsed {len(entries)} entries, expected {count}")
    return entries, recycle


def by_name(entries: list[dict]) -> dict[str, dict]:
    return {entry["name"]: entry for entry in entries}


def select_row(driver: m4c.Driver, index: int, name: str) -> int:
    point = row_point(index)
    offset = mark(driver)
    click(driver, point[0], point[1])
    must_wait_after(driver, offset, f'select name="{name}"')
    return offset


def selection_index(entries: list[dict], name: str) -> int:
    for entry in entries:
        if entry["name"] == name:
            return entry["index"]
    raise RuntimeError(f"entry {name!r} not in parsed listing: {[e['name'] for e in entries]}")


def format_12h(year: int, month: int, day: int, hour: int, minute: int) -> str:
    hour12 = 12 if hour % 12 == 0 else hour % 12
    suffix = "am" if hour < 12 else "pm"
    return f"{day:02d}/{month:02d}/{year:04d} {hour12}:{minute:02d} {suffix}"


def focus_files(driver: m4c.Driver) -> None:
    click(driver, OX + 200, OY - 13)
    time.sleep(0.08)


def launch_files(driver: m4c.Driver, g: dict[str, tuple[int, int]]) -> None:
    offset = mark(driver)
    click(driver, g["pin0"][0] + 20, g["pin0"][1] + 20)
    must_wait_after(
        driver, offset, f"FORGEFRAME: m4e files ready window=1 w={WIN_W} h={WIN_H} title=Files", 25.0
    )
    must_wait_after(driver, offset, 'listing done path="/disk" count=3', 25.0)
    focus_files(driver)


def open_address(driver: m4c.Driver, path: str, mode: str) -> int:
    offset = mark(driver)
    if mode == "click":
        cclick(driver, 230, 21)
        must_wait_after(driver, offset, "address focus mode=click")
    else:
        combo(driver, ["ctrl"], "l")
        must_wait_after(driver, offset, f"address focus mode={mode}")
    text(driver, path)
    key(driver, "ret")
    must_wait_after(driver, offset, f'address commit path="{path}" result=ok')
    return offset


def menu_origin(log: str, kind: str) -> tuple[int, int]:
    matches = MENU_RE.findall(log)
    for name, x, y, items in reversed(matches):
        if name == kind:
            mx = min(int(x), WIN_W - 140)
            my = min(int(y), WIN_H - int(items) * 24)
            return max(0, mx), max(0, my)
    raise RuntimeError(f"menu kind {kind!r} not found in log")


def close_files(driver: m4c.Driver) -> None:
    offset = mark(driver)
    click(driver, *FILES_CLOSE)
    must_wait_after(driver, offset, "FORGEFRAME: m4e files close-request state=closing", 10.0)
    must_wait_after(driver, offset, "FORGEFRAME: m4e files close-now", 10.0)


def check_boot1_flow(driver: m4c.Driver, checks: m4a.Checks) -> None:
    g = m4c.taskbar_geom(W, H, 0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
    m4i.must_wait(driver, "FORGEFRAME: m4e gate phase=shell-launch", 20.0)
    launch_files(driver, g)

    log = driver.log()
    root, _ = parse_entries_full(log, "/disk")
    checks.ok(
        sorted(e["name"] for e in root) == ["bin", "docs", "work"],
        f"boot 1 root lists bin, docs, work and hides $RECYCLE.BIN ({[e['name'] for e in root]})",
    )

    # Open docs with Enter, then Backspace/Alt+Left/Alt+Right/Alt+Up/F5.
    docs_idx = selection_index(root, "docs")
    offset = mark(driver)
    select_row(driver, docs_idx, "docs")
    key(driver, "ret")
    must_wait_after(driver, offset, 'nav path="/disk/docs" source=open')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 4)
    docs_map = by_name(docs)
    checks.ok(
        sorted(docs_map) == ["alpha.txt", "archive.txt", "notes.txt", "report.txt"],
        f"boot 1 docs listing has the four fixtures ({sorted(docs_map)})",
    )
    checks.ok(
        docs_map.get("report.txt", {}).get("size") == len(REPORT)
        and docs_map.get("report.txt", {}).get("type") == "text"
        and docs_map.get("notes.txt", {}).get("size") == len(NOTES)
        and docs_map.get("archive.txt", {}).get("size") == len(ARCHIVE)
        and docs_map.get("alpha.txt", {}).get("size") == len(ALPHA),
        "docs listing reports the host fixture sizes and TXT file type",
    )
    checks.ok(
        all(re.fullmatch(r"\d{2}/\d{2}/\d{4} \d{1,2}:\d{2} (am|pm)", e["modified"]) for e in docs),
        "every Date modified value uses day-first Australian date and 12-hour clock",
    )
    checks.ok(
        docs_map["report.txt"]["modified"] == "22/12/2020 8:30 am"
        and docs_map["archive.txt"]["modified"] == "07/06/1985 8:09 am"
        and docs_map["alpha.txt"]["modified"] == "02/01/1990 3:04 am"
        and docs_map["notes.txt"]["modified"] == "01/01/1980 12:00 am",
        "Date modified values match the host FAT32 timestamps (22/12/2020 8:30 am style)",
    )

    offset = mark(driver)
    key(driver, "backspace")
    must_wait_after(driver, offset, 'nav path="/disk" source=parent')
    must_wait_after(driver, offset, 'listing done path="/disk" count=3')
    checks.ok(True, "Backspace returns to the parent folder")

    offset = mark(driver)
    combo(driver, ["alt"], "left")
    must_wait_after(driver, offset, 'nav path="/disk/docs" source=back')
    must_wait_after(driver, offset, 'listing done path="/disk/docs" count=4')
    checks.ok(True, "Alt+Left goes back in history")

    offset = mark(driver)
    combo(driver, ["alt"], "right")
    must_wait_after(driver, offset, 'nav path="/disk" source=forward')
    must_wait_after(driver, offset, 'listing done path="/disk" count=3')
    checks.ok(True, "Alt+Right goes forward in history")

    offset = mark(driver)
    combo(driver, ["alt"], "left")
    must_wait_after(driver, offset, 'nav path="/disk/docs" source=back')
    must_wait_after(driver, offset, 'listing done path="/disk/docs" count=4')
    offset = mark(driver)
    combo(driver, ["alt"], "up")
    must_wait_after(driver, offset, 'nav path="/disk" source=parent')
    must_wait_after(driver, offset, 'listing done path="/disk" count=3')
    checks.ok(True, "Alt+Up goes to the parent folder")

    offset = mark(driver)
    combo(driver, ["alt"], "left")
    must_wait_after(driver, offset, 'nav path="/disk/docs" source=back')
    must_wait_after(driver, offset, 'listing done path="/disk/docs" count=4')
    offset = mark(driver)
    key(driver, "f5")
    must_wait_after(driver, offset, 'refresh path="/disk/docs"')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 4)
    checks.ok(True, "F5 refreshes the current folder")
    docs_map = by_name(docs)

    # Search filter as you type.
    offset = mark(driver)
    cclick(driver, 430, 21)
    must_wait_after(driver, offset, "search focus")
    text(driver, "rep")
    must_wait_after(driver, offset, 'search query="rep" matches=1')
    select_row(driver, 0, "report.txt")
    checks.ok(True, "search filters the current folder as you type and row 0 is report.txt")
    offset = mark(driver)
    cclick(driver, 430, 21)
    must_wait_after(driver, offset, "search focus")
    key(driver, "esc")
    must_wait_after(driver, offset, 'search query="" matches=4')
    checks.ok(True, "Escape clears the search filter")

    # Editable address bar, invalid path, Ctrl+L, and history back.
    offset = open_address(driver, "/disk/work", "click")
    wait_listing(driver, offset, "/disk/work", 0)
    checks.ok(True, "click, type and Enter in the address bar navigates to /disk/work")

    offset = mark(driver)
    cclick(driver, 230, 21)
    must_wait_after(driver, offset, "address focus mode=click")
    text(driver, "/bad")
    key(driver, "ret")
    must_wait_after(driver, offset, 'address error path="/bad" code=-5')
    checks.ok(True, "invalid editable address reports Path not found and does not navigate")
    key(driver, "esc")

    offset = open_address(driver, "/disk/docs", "click")
    wait_listing(driver, offset, "/disk/docs", 4)
    offset = mark(driver)
    combo(driver, ["ctrl"], "l")
    must_wait_after(driver, offset, "address focus mode=shortcut")
    text(driver, "/disk/work")
    key(driver, "ret")
    must_wait_after(driver, offset, 'address commit path="/disk/work" result=ok')
    wait_listing(driver, offset, "/disk/work", 0)
    checks.ok(True, "Ctrl+L focuses the editable address bar")

    offset = mark(driver)
    combo(driver, ["alt"], "left")
    must_wait_after(driver, offset, 'nav path="/disk/docs" source=back')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 4)
    checks.ok(True, "alt-history returns from the address-bar navigation to docs")

    # New text file through the New split-button menu.
    offset = mark(driver)
    cclick(driver, *NEW_ARROW)
    must_wait_after(driver, offset, "menu open kind=new x=12 y=66 items=2")
    cclick(driver, 82, 102)
    must_wait_after(driver, offset, "menu action=new-file")
    time.sleep(0.15)
    text(driver, "zeta.txt")
    key(driver, "ret")
    must_wait_after(driver, offset, 'new-file name="zeta.txt" path="/disk/docs/zeta.txt" result=ok')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 5)
    docs_map = by_name(docs)
    checks.ok(
        docs_map.get("zeta.txt", {}).get("kind") == "file" and docs_map["zeta.txt"]["size"] == 0,
        "New menu creates an empty text file zeta.txt",
    )

    # Ctrl+Shift+N new folder.
    offset = mark(driver)
    combo(driver, ["ctrl", "shift"], "n")
    time.sleep(0.15)
    text(driver, "created")
    key(driver, "ret")
    must_wait_after(driver, offset, 'new-folder name="created" path="/disk/docs/created" result=ok')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 6)
    docs_map = by_name(docs)
    checks.ok(
        docs_map.get("created", {}).get("kind") == "dir",
        "Ctrl+Shift+N creates the folder created",
    )

    # Ctrl+A select all.
    offset = mark(driver)
    combo(driver, ["ctrl"], "a")
    must_wait_after(driver, offset, "select-all count=6")
    checks.ok(True, "Ctrl+A selects all visible items")

    # Ctrl+C then Ctrl+V copy with progress.
    report_index = selection_index(docs, "report.txt")
    select_row(driver, report_index, "report.txt")
    offset = mark(driver)
    combo(driver, ["ctrl"], "c")
    must_wait_after(driver, offset, 'clipboard action=copy name="report.txt" path="/disk/docs/report.txt"')
    combo(driver, ["ctrl"], "v")
    time.sleep(0.15)
    key(driver, "ret")
    must_wait_after(driver, offset, "copy-start src=\"report.txt\" dest=\"/disk/docs/report copy.txt\" size=17")
    must_wait_after(driver, offset, 'copy-progress dest="/disk/docs/report copy.txt" bytes=17')
    must_wait_after(driver, offset, 'copy-result dest="/disk/docs/report copy.txt" bytes=17 fsync=0 result=ok')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 7)
    docs_map = by_name(docs)
    checks.ok(
        docs_map.get("report copy.txt", {}).get("size") == len(REPORT)
        and docs_map.get("report copy.txt", {}).get("modified", "").startswith("17/12/2026 10:")
        and docs_map.get("report copy.txt", {}).get("modified", "").endswith(" am"),
        f"Ctrl+C then Ctrl+V copies report.txt with progress ({docs_map.get('report copy.txt', {}).get('modified')})",
    )

    # Ctrl+X then Ctrl+V move to /work.
    notes_index = selection_index(docs, "notes.txt")
    select_row(driver, notes_index, "notes.txt")
    offset = mark(driver)
    combo(driver, ["ctrl"], "x")
    must_wait_after(driver, offset, 'clipboard action=cut name="notes.txt" path="/disk/docs/notes.txt"')
    offset = open_address(driver, "/disk/work", "click")
    wait_listing(driver, offset, "/disk/work", 0)
    offset = mark(driver)
    combo(driver, ["ctrl"], "v")
    must_wait_after(driver, offset, 'paste mode=move src="/disk/docs/notes.txt" dest="/disk/work/notes.txt" result=ok')
    work, _ = wait_listing(driver, offset, "/disk/work", 1)
    checks.ok(
        by_name(work).get("notes.txt", {}).get("size") == len(NOTES),
        "Ctrl+X then Ctrl+V moves notes.txt to /work",
    )

    # Back to docs; notes is gone.
    offset = open_address(driver, "/disk/docs", "click")
    docs, _ = wait_listing(driver, offset, "/disk/docs", 6)
    docs_map = by_name(docs)
    checks.ok(
        "notes.txt" not in docs_map and "zeta.txt" in docs_map,
        "docs listing no longer shows the moved notes.txt and still has zeta.txt",
    )

    # F2 rename zeta.txt -> final.txt.
    zeta_index = selection_index(docs, "zeta.txt")
    select_row(driver, zeta_index, "zeta.txt")
    offset = mark(driver)
    key(driver, "f2")
    for _ in range(len("zeta.txt")):
        key(driver, "backspace")
    text(driver, "final.txt")
    key(driver, "ret")
    must_wait_after(driver, offset, 'rename old="zeta.txt" new="final.txt" result=ok')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 6)
    docs_map = by_name(docs)
    checks.ok(
        "final.txt" in docs_map and "zeta.txt" not in docs_map,
        "F2 renames zeta.txt to final.txt",
    )

    # Sort by Date modified.
    offset = mark(driver)
    cclick(driver, *SORT_BTN)
    must_wait_after(driver, offset, f"menu open kind=sort x={SORT_MENU_X} y=66 items=2")
    cclick(driver, SORT_MENU_X + 52, 102)
    must_wait_after(driver, offset, "menu action=sort-date")
    must_wait_after(driver, offset, "sort mode=date-modified order=")
    log = driver.log()
    m = re.search(r'sort mode=date-modified order="+([^"]*)"', log[offset:])
    order = m.group(1).split(",") if m and m.group(1) else []
    checks.ok(
        order[:3] == ["archive.txt", "alpha.txt", "report.txt"]
        and set(order[3:]) == {"created", "final.txt", "report copy.txt"},
        f"Sort by Date modified orders 1985/1990/2020 fixtures before 2026 items ({order})",
    )
    # The in-memory list is sorted; click the first row and confirm selection.
    sort_offset = mark(driver)
    select_row(driver, 0, "archive.txt")
    checks.ok(True, "first row after Sort by Date modified is archive.txt")

    # Sort by Name.
    offset = mark(driver)
    cclick(driver, *SORT_BTN)
    must_wait_after(driver, offset, f"menu open kind=sort x={SORT_MENU_X} y=66 items=2")
    cclick(driver, SORT_MENU_X + 52, 78)
    must_wait_after(driver, offset, "menu action=sort-name")
    must_wait_after(driver, offset, "sort mode=name order=")
    m = re.search(r'sort mode=name order="+([^"]*)"', driver.log()[offset:])
    name_order = m.group(1).split(",") if m and m.group(1) else []
    checks.ok(
        name_order == ["created", "alpha.txt", "archive.txt", "final.txt", "report copy.txt", "report.txt"],
        f"Sort by Name puts folders first then names alphabetically ({name_order})",
    )

    # Item context menu: six items, Properties at the bottom.
    report_row = name_order.index("report.txt")
    offset = mark(driver)
    right_click(driver, *row_point(report_row))
    must_wait_after(driver, offset, 'menu open kind=context name="report.txt"')
    must_wait_after(driver, offset, "items=6")
    mx, my = menu_origin(driver.log()[offset:], "context")
    offset = mark(driver)
    cclick(driver, mx + 70, my + 5 * 24 + 12)
    must_wait_after(driver, offset, "menu action=properties")
    must_wait_after(driver, offset, "properties name=")
    prop_line = re.search(r"properties name=.*", driver.log()[offset:])
    expected_props = (
        'properties name="report.txt" kind=file size=17 type="TXT file" '
        'location="/disk/docs" created="01/01/1980 12:00 am" '
        'modified="22/12/2020 8:30 am" accessed="01/01/1980"'
    )
    checks.ok(
        prop_line is not None and prop_line.group(0).strip() == expected_props,
        f"Properties shows name, type, size, location, Created, Modified and Accessed ({prop_line.group(0).strip() if prop_line else None})",
    )
    offset = mark(driver)
    key(driver, "ret")
    must_wait_after(driver, offset, "properties-close")
    checks.ok(True, "Properties dialog closes with Enter")

    # Empty-area context menu: five items; View toggles List, View menu restores Details.
    empty_row = 7
    offset = mark(driver)
    right_click(driver, OX + 150, OY + 110 + empty_row * ROW_H)
    must_wait_after(driver, offset, "menu open kind=empty")
    must_wait_after(driver, offset, "items=5")
    mx, my = menu_origin(driver.log()[offset:], "empty")
    offset = mark(driver)
    cclick(driver, mx + 70, my + 12)
    must_wait_after(driver, offset, "menu action=view")
    must_wait_after(driver, offset, "view mode=list")
    checks.ok(True, "empty-area menu View switches to List view")

    offset = mark(driver)
    cclick(driver, *VIEW_BTN)
    must_wait_after(driver, offset, f"menu open kind=view x={VIEW_MENU_X} y=66 items=2")
    cclick(driver, VIEW_MENU_X + 52, 78)
    must_wait_after(driver, offset, "menu action=view-details")
    must_wait_after(driver, offset, "view mode=details")
    checks.ok(True, "View menu switches back to Details view")

    # Shift+Delete permanent delete with cancel once then confirm.
    archive_row = name_order.index("archive.txt")
    select_row(driver, archive_row, "archive.txt")
    offset = mark(driver)
    combo(driver, ["shift"], "delete")
    time.sleep(0.1)
    key(driver, "esc")
    must_wait_after(driver, offset, 'delete-cancel name="archive.txt"')
    checks.ok(
        'delete name="archive.txt"' not in driver.log()[offset:],
        "Shift+Delete cancel keeps archive.txt",
    )
    offset = mark(driver)
    combo(driver, ["shift"], "delete")
    time.sleep(0.1)
    key(driver, "ret")
    must_wait_after(driver, offset, 'delete name="archive.txt" kind=file permanent=yes result=ok')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 5)
    docs_map = by_name(docs)
    checks.ok(
        "archive.txt" not in docs_map and not any(e["name"] == "archive.txt" for e in docs),
        "Shift+Delete permanently deletes archive.txt after confirm",
    )

    # Delete folder created -> Recycle Bin with same-volume rename.
    created_index = selection_index(docs, "created")
    select_row(driver, created_index, "created")
    offset = mark(driver)
    key(driver, "delete")
    must_wait_after(
        driver,
        offset,
        'recycle delete name="created" stored="$R1" original="/disk/docs/created"',
    )
    must_wait_after(driver, offset, 'delete name="created" kind=dir result=ok')
    docs, _ = wait_listing(driver, offset, "/disk/docs", 4)
    checks.ok("created" not in by_name(docs), "Delete moves the folder created to the Recycle Bin")

    # Delete alpha.txt -> bin, then Recycle view Restore.
    alpha_index = selection_index(docs, "alpha.txt")
    select_row(driver, alpha_index, "alpha.txt")
    offset = mark(driver)
    key(driver, "delete")
    must_wait_after(
        driver,
        offset,
        'recycle delete name="alpha.txt" stored="$R2" original="/disk/docs/alpha.txt"',
    )
    docs, _ = wait_listing(driver, offset, "/disk/docs", 3)
    checks.ok("alpha.txt" not in by_name(docs), "Delete moves alpha.txt to the Recycle Bin")

    offset = mark(driver)
    cclick(driver, 60, 187)
    must_wait_after(driver, offset, 'listing path="/disk/$RECYCLE.BIN" source=sidebar')
    recycle_entries, recycle_records = wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 2)
    orig_map = {r["original"]: r for r in recycle_records}
    checks.ok(
        set(orig_map) == {"/disk/docs/created", "/disk/docs/alpha.txt"}
        and orig_map["/disk/docs/created"]["stored"] == "$R1"
        and orig_map["/disk/docs/alpha.txt"]["stored"] == "$R2"
        and all(re.fullmatch(r"2026-12-17 10:\d{2}:\d{2}", r["time"]) for r in recycle_records),
        f"Recycle Bin view lists stored $R1/$R2 with original paths and local times ({recycle_records})",
    )
    checks.ok(
        [e["name"] for e in recycle_entries] == ["created", "alpha.txt"]
        and recycle_entries[0]["kind"] == "dir",
        "Recycle Bin rows show original names and keep the folder kind",
    )

    alpha_recycle_idx = selection_index(recycle_entries, "alpha.txt")
    select_row(driver, alpha_recycle_idx, "alpha.txt")
    offset = mark(driver)
    cclick(driver, 54, 53)
    must_wait_after(driver, offset, 'restore stored="$R2" original="/disk/docs/alpha.txt" result=ok')
    recycle_entries, _ = wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 1)
    checks.ok(
        [e["name"] for e in recycle_entries] == ["created"],
        "Restore renames alpha.txt back to /disk/docs and removes its index record",
    )

    # Recycle item menu has Restore, Delete permanently, Properties.
    offset = mark(driver)
    right_click(driver, *row_point(0))
    must_wait_after(driver, offset, "menu open kind=recycle name=\"created\"")
    must_wait_after(driver, offset, "items=3")
    key(driver, "esc")
    must_wait_after(driver, offset, "menu close reason=escape")
    checks.ok(True, "Recycle Bin item menu opens with three items and closes on Escape")

    # Regression: Recycle Bin folder move. Failing case: restoring the moved
    # folder `created` must return a directory (kind=dir), not a 0 B file, and
    # moving it to the bin again must reuse `$R1` with its original path and D
    # index kind so later Empty still removes a folder.
    select_row(driver, 0, "created")
    offset = mark(driver)
    cclick(driver, 54, 53)
    must_wait_after(driver, offset, 'restore stored="$R1" original="/disk/docs/created" result=ok')
    recycle_entries, _ = wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 0)
    checks.ok(
        len(recycle_entries) == 0,
        "Restore returns the moved folder created and clears its bin row",
    )
    offset = open_address(driver, "/disk/docs", "click")
    docs, _ = wait_listing(driver, offset, "/disk/docs", 5)
    docs_map = by_name(docs)
    checks.ok(
        docs_map.get("created", {}).get("kind") == "dir",
        "Restored folder created is a directory in /disk/docs",
    )
    created_index = selection_index(docs, "created")
    select_row(driver, created_index, "created")
    offset = mark(driver)
    key(driver, "delete")
    must_wait_after(
        driver,
        offset,
        'recycle delete name="created" stored="$R1" original="/disk/docs/created"',
    )
    docs, _ = wait_listing(driver, offset, "/disk/docs", 4)
    checks.ok(
        "created" not in by_name(docs),
        "Delete moves the restored folder back to the Recycle Bin as $R1",
    )

    # Back to docs; alpha restored. Delete report copy.txt to the bin.
    offset = open_address(driver, "/disk/docs", "click")
    docs, _ = wait_listing(driver, offset, "/disk/docs", 4)
    docs_map = by_name(docs)
    checks.ok(
        docs_map.get("alpha.txt", {}).get("size") == len(ALPHA),
        "restored alpha.txt is listed again in docs",
    )
    copy_index = selection_index(docs, "report copy.txt")
    select_row(driver, copy_index, "report copy.txt")
    offset = mark(driver)
    key(driver, "delete")
    must_wait_after(
        driver,
        offset,
        'recycle delete name="report copy.txt" stored="$R2" original="/disk/docs/report copy.txt"',
    )
    docs, _ = wait_listing(driver, offset, "/disk/docs", 3)
    checks.ok("report copy.txt" not in by_name(docs), "Delete moves report copy.txt to the Recycle Bin")

    # Recycle view Empty with confirm.
    offset = mark(driver)
    cclick(driver, 60, 187)
    must_wait_after(driver, offset, 'listing path="/disk/$RECYCLE.BIN" source=sidebar')
    wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 2)
    offset = mark(driver)
    cclick(driver, *EMPTY_BTN)
    time.sleep(0.12)
    key(driver, "ret")
    must_wait_after(driver, offset, "recycle empty removed=2 result=ok")
    recycle_entries, _ = wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 0)
    checks.ok(len(recycle_entries) == 0, "Empty permanently removes both Recycle Bin items and clears the index")

    # Leave final.txt in the bin for the restart check.
    offset = open_address(driver, "/disk/docs", "click")
    docs, _ = wait_listing(driver, offset, "/disk/docs", 3)
    final_index = selection_index(docs, "final.txt")
    select_row(driver, final_index, "final.txt")
    offset = mark(driver)
    key(driver, "delete")
    must_wait_after(
        driver,
        offset,
        'recycle delete name="final.txt" stored="$R1" original="/disk/docs/final.txt"',
    )
    docs, _ = wait_listing(driver, offset, "/disk/docs", 2)
    checks.ok(
        sorted(e["name"] for e in docs) == ["alpha.txt", "report.txt"],
        "final.txt is left in the Recycle Bin for the restart test",
    )

    close_files(driver)


def check_boot2_flow(driver: m4c.Driver, checks: m4a.Checks) -> None:
    g = m4c.taskbar_geom(W, H, 0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
    m4i.must_wait(driver, "FORGEFRAME: m4e gate phase=shell-launch", 20.0)
    launch_files(driver, g)

    root, _ = parse_entries_full(driver.log(), "/disk")
    checks.ok(
        sorted(e["name"] for e in root) == ["bin", "docs", "work"],
        "boot 2 root still hides $RECYCLE.BIN after restart",
    )

    offset = mark(driver)
    cclick(driver, 60, 187)
    must_wait_after(driver, offset, 'listing path="/disk/$RECYCLE.BIN" source=sidebar')
    recycle_entries, recycle_records = wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 1)
    checks.ok(
        len(recycle_entries) == 1
        and recycle_entries[0]["stored"] == "$R1"
        and recycle_entries[0]["name"] == "final.txt"
        and len(recycle_records) == 1
        and recycle_records[0]["stored"] == "$R1"
        and recycle_records[0]["original"] == "/disk/docs/final.txt"
        and re.fullmatch(r"2026-12-17 10:\d{2}:\d{2}", recycle_records[0]["time"]) is not None,
        f"after restart the Recycle Bin still holds $R1 for /disk/docs/final.txt ({recycle_records})",
    )

    select_row(driver, 0, "final.txt")
    offset = mark(driver)
    cclick(driver, 54, 53)
    must_wait_after(driver, offset, 'restore stored="$R1" original="/disk/docs/final.txt" result=ok')
    recycle_entries, _ = wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 0)
    checks.ok(len(recycle_entries) == 0, "Restore after restart returns final.txt and empties the bin")

    offset = open_address(driver, "/disk/docs", "click")
    docs, _ = wait_listing(driver, offset, "/disk/docs", 3)
    docs_map = by_name(docs)
    checks.ok(
        docs_map.get("final.txt", {}).get("size") == 0
        and docs_map.get("alpha.txt", {}).get("size") == len(ALPHA)
        and docs_map.get("report.txt", {}).get("size") == len(REPORT),
        "after restart docs shows the restored final.txt, alpha.txt and report.txt",
    )
    close_files(driver)


def check_boot3_flow(driver: m4c.Driver, checks: m4a.Checks) -> None:
    g = m4c.taskbar_geom(W, H, 0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
    m4i.must_wait(driver, "FORGEFRAME: m4e gate phase=shell-launch", 20.0)
    launch_files(driver, g)

    root, _ = parse_entries_full(driver.log(), "/disk")
    checks.ok(
        sorted(e["name"] for e in root) == ["bin", "docs", "work"],
        f"boot 3 root still hides $RECYCLE.BIN by name while its attributes are cleared ({[e['name'] for e in root]})",
    )

    offset = mark(driver)
    cclick(driver, 60, 187)
    must_wait_after(driver, offset, 'listing path="/disk/$RECYCLE.BIN" source=sidebar')
    wait_listing(driver, offset, "/disk/$RECYCLE.BIN", 0)
    close_files(driver)


def run_boot(
    image: str,
    memory: str,
    timeout: float,
    scratch: str,
    log_path: str,
    flow,
    checks: m4a.Checks,
    boot_label: str,
) -> str:
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    guest = m4a.Guest(
        image,
        memory,
        timeout,
        log_path,
        test_exit=True,
        resolution=(W, H),
        virtio_blk_disk=scratch,
        rtc_base=qemu_mod.GATE_RTC_BASE,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, os.path.join(os.path.dirname(log_path), "shots"))
    stop_logger = threading.Event()

    def serial_logger() -> None:
        while not stop_logger.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    thread = threading.Thread(target=serial_logger, daemon=True)
    thread.start()
    try:
        flow(driver, checks)
        unmount_ok = guest.wait_for(b"FORGEFRAME: m4e gate unmount clean=yes", 180.0)
        checks.ok(unmount_ok, f"{boot_label}: kernel clean-unmounted the FAT32 volume")
        exit_code = guest.wait_exit(timeout=90.0)
        checks.ok(
            exit_code == GATE_EXIT,
            f"{boot_label}: QEMU exited with status {GATE_EXIT} (clean M4E kernel harness pass), got {exit_code}",
        )
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()
    with open(log_path, "r", encoding="utf-8", errors="replace") as handle:
        return handle.read()


def check_fat32(checks: m4a.Checks, scratch: str, json_path: str, label: str) -> dict:
    result = subprocess.run(
        [sys.executable, FAT32_CHECK, scratch, "--json", json_path],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    checks.ok(
        result.returncode == 0,
        f"{label}: host FAT32 checker exits 0 without --allow-dirty ({result.stdout.strip().splitlines()[0] if result.stdout.strip() else 'no output'})",
    )
    try:
        with open(json_path, "r", encoding="utf-8") as handle:
            report = json.load(handle)
    except (OSError, ValueError) as error:
        checks.ok(False, f"{label}: host FAT32 report readable ({error})")
        return {}
    checks.ok(
        report.get("ok") is True
        and report.get("clean_bit") is True
        and report.get("fat_copies_match") is True
        and report.get("free_clusters") == report.get("fsinfo_free")
        and not report.get("issues"),
        f"{label}: host FAT32 checker ok, clean bit set, FAT copies match, FSInfo matches, no issues",
    )
    return {entry["path"]: entry for entry in report.get("entries", [])}


def attr_has_hidden_system_dir(attr: int) -> bool:
    return (attr & 0x16) == 0x16


def check_recycle_attr_log(
    checks: m4a.Checks,
    log: str,
    label: str,
    action: str,
    set_required: str,
    before_state: str,
) -> None:
    matches = list(RECYCLE_BIN_LOG_RE.finditer(log))
    checks.ok(bool(matches), f"{label}: Files logged Recycle Bin attribute handling")
    chosen = [m for m in matches if m.group(1) == action]
    checks.ok(bool(chosen), f"{label}: Recycle Bin attribute log action={action}")
    if not chosen:
        return
    m = chosen[0]
    before = int(m.group(2))
    required = m.group(3)
    set_ret = m.group(4)
    stat_attr = int(m.group(5))
    readdir_attr = int(m.group(6))
    ret_ok = set_ret == "none" if set_required == "no" else set_ret == "0"
    checks.ok(
        required == set_required
        and ret_ok
        and attr_has_hidden_system_dir(stat_attr)
        and attr_has_hidden_system_dir(readdir_attr),
        f"{label}: Recycle Bin {action} hidden+system in stat=0x{stat_attr:02x} and readdir=0x{readdir_attr:02x} "
        f"(set-required={required}, set-ret={set_ret}, before=0x{before:02x})",
    )
    if before_state == "lacks":
        checks.ok(
            not attr_has_hidden_system_dir(before),
            f"{label}: Recycle Bin lacked hidden+system before set_attr (before=0x{before:02x})",
        )
    else:
        checks.ok(
            attr_has_hidden_system_dir(before),
            f"{label}: Recycle Bin already had hidden+system before ensure (before=0x{before:02x})",
        )


def check_recycle_attr_lines_ok(log: str) -> bool:
    matches = list(RECYCLE_BIN_LOG_RE.finditer(log))
    return bool(matches) and all(
        attr_has_hidden_system_dir(int(m.group(5))) and attr_has_hidden_system_dir(int(m.group(6)))
        for m in matches
    )


def check_kernel_stat_bin_attr(checks: m4a.Checks, log: str, label: str) -> None:
    attrs = [int(m.group(1), 16) for m in KERNEL_STAT_BIN_RE.finditer(log)]
    checks.ok(
        any(attr_has_hidden_system_dir(attr) for attr in attrs),
        f"{label}: kernel stat reports $RECYCLE.BIN hidden+system+directory (attrs={[hex(a) for a in attrs]})",
    )


def check_bin_fat_attr(checks: m4a.Checks, entries: dict, label: str, want_hidden_system: bool) -> None:
    entry = entries.get("$RECYCLE.BIN", {})
    attr = int(entry.get("attr", 0))
    if want_hidden_system:
        checks.ok(
            entry.get("dir") is True and attr_has_hidden_system_dir(attr),
            f"{label}: host FAT32 checker shows $RECYCLE.BIN hidden+system+directory (attr=0x{attr:02x})",
        )
    else:
        checks.ok(
            entry.get("dir") is True and not attr_has_hidden_system_dir(attr) and (attr & 0x10) != 0,
            f"{label}: host FAT32 checker shows $RECYCLE.BIN hidden+system cleared for the repair boot (attr=0x{attr:02x})",
        )


def clear_host_recycle_attrs(scratch: str) -> None:
    with open(scratch, "rb") as handle:
        data = bytearray(handle.read())
    short_name = b"$RECYCLEBIN"
    patched = 0
    start = 0
    while True:
        index = data.find(short_name, start)
        if index < 0:
            break
        start = index + 1
        if index + 12 <= len(data):
            attr = data[index + 11]
            if (attr & 0x16) == 0x16:
                data[index + 11] = attr & ~0x06
                patched += 1
    if patched != 1:
        raise RuntimeError(f"expected one $RECYCLE.BIN short directory entry, cleared {patched}")
    with open(scratch, "wb") as handle:
        handle.write(data)


def file_ok(entries: dict, path: str, data: bytes) -> bool:
    entry = entries.get(path, {})
    return (
        entry.get("dir") is False
        and entry.get("size") == len(data)
        and entry.get("sha256") == hashlib.sha256(data).hexdigest()
    )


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


def check_7zip(checks: m4a.Checks, scratch: str) -> None:
    seven = find_7z()
    checks.ok(seven is not None, "7-Zip is available for the host check")
    if seven is None:
        return
    listing = subprocess.run(
        [seven, "l", "-slt", scratch],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    checks.ok(
        listing.returncode == 0
        and "docs\\report.txt" in listing.stdout.replace("/", "\\")
        and "docs\\alpha.txt" in listing.stdout.replace("/", "\\")
        and "work\\notes.txt" in listing.stdout.replace("/", "\\")
        and "docs\\final.txt" in listing.stdout.replace("/", "\\"),
        "7-Zip lists the final report, alpha, moved notes and restored final files",
    )
    entries = parse_7z_listing(listing.stdout)
    bin_attrs = entries.get("$RECYCLE.BIN", {}).get("Attributes", "")
    checks.ok(
        all(flag in bin_attrs for flag in "HSD"),
        f"7-Zip shows hidden+system+directory on $RECYCLE.BIN (got Attributes={bin_attrs!r})",
    )
    workdir = tempfile.mkdtemp(prefix="forgeframe-m4l-7z-")
    try:
        extract = subprocess.run(
            [seven, "x", "-y", f"-o{workdir}", scratch],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            errors="replace",
        )
        docs = os.path.join(workdir, "docs")
        work = os.path.join(workdir, "work")

        def read(path: str) -> bytes | None:
            try:
                with open(path, "rb") as handle:
                    return handle.read()
            except OSError:
                return None

        checks.ok(
            extract.returncode == 0
            and read(os.path.join(docs, "report.txt")) == REPORT
            and read(os.path.join(docs, "alpha.txt")) == ALPHA
            and read(os.path.join(work, "notes.txt")) == NOTES
            and read(os.path.join(docs, "final.txt")) == b""
            and not os.path.exists(os.path.join(docs, "notes.txt"))
            and not os.path.exists(os.path.join(docs, "archive.txt"))
            and not os.path.exists(os.path.join(docs, "created"))
            and not os.path.exists(os.path.join(docs, "report copy.txt")),
            "7-Zip extraction matches the final files, moved notes and absent deleted items",
        )
    finally:
        shutil.rmtree(workdir, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="build/forgeframe-test-m4e-gate.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--scratch", default="build/logs/m4l-scratch.img")
    parser.add_argument("--log-prefix", default="build/logs/m4l-gate")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    if args.memory != "256M":
        raise SystemExit("M4L gate uses 256M at 1280x800")
    checks = m4a.Checks()
    generate_scratch(args.scratch)

    boot1_log = run_boot(
        args.image,
        args.memory,
        args.timeout,
        args.scratch,
        args.log_prefix + "-boot1.log",
        check_boot1_flow,
        checks,
        "boot 1",
    )
    entries1 = check_fat32(checks, args.scratch, args.log_prefix + "-boot1-fat32.json", "boot 1")
    checks.ok(
        file_ok(entries1, "docs/report.txt", REPORT)
        and file_ok(entries1, "docs/alpha.txt", ALPHA)
        and file_ok(entries1, "work/notes.txt", NOTES)
        and file_ok(entries1, "$RECYCLE.BIN/$R1", b""),
        "boot 1 host FAT32: report, restored alpha, moved notes and stored bin file have expected bytes",
    )
    checks.ok(
        file_ok(entries1, "$RECYCLE.BIN/INDEX.TXT", b"") is False
        and "$RECYCLE.BIN/INDEX.TXT" in entries1
        and "docs/final.txt" not in entries1
        and "docs/notes.txt" not in entries1
        and "docs/archive.txt" not in entries1
        and "docs/created" not in entries1
        and "docs/report copy.txt" not in entries1,
        "boot 1 host FAT32: final.txt is in the bin; moved, permanent and emptied entries are absent",
    )
    check_recycle_attr_log(checks, boot1_log, "boot 1", "created", "yes", "lacks")
    checks.ok(
        check_recycle_attr_lines_ok(boot1_log),
        "boot 1: every Recycle Bin ensure ends with hidden+system in stat and readdir",
    )
    check_kernel_stat_bin_attr(checks, boot1_log, "boot 1")
    check_bin_fat_attr(checks, entries1, "boot 1", True)

    boot2_log = run_boot(
        args.image,
        args.memory,
        args.timeout,
        args.scratch,
        args.log_prefix + "-boot2.log",
        check_boot2_flow,
        checks,
        "boot 2",
    )
    entries2 = check_fat32(checks, args.scratch, args.log_prefix + "-boot2-fat32.json", "boot 2")
    checks.ok(
        file_ok(entries2, "docs/report.txt", REPORT)
        and file_ok(entries2, "docs/alpha.txt", ALPHA)
        and file_ok(entries2, "docs/final.txt", b"")
        and file_ok(entries2, "work/notes.txt", NOTES)
        and file_ok(entries2, "$RECYCLE.BIN/INDEX.TXT", b""),
        "boot 2 host FAT32: restored final.txt, alpha.txt, report.txt, moved notes and empty index",
    )
    checks.ok(
        "$RECYCLE.BIN/$R1" not in entries2
        and "docs/notes.txt" not in entries2
        and "docs/archive.txt" not in entries2
        and "docs/created" not in entries2
        and "docs/report copy.txt" not in entries2,
        "boot 2 host FAT32: bin is empty and all deleted or moved entries are absent",
    )
    check_recycle_attr_log(checks, boot2_log, "boot 2", "existing", "no", "has")
    checks.ok(
        check_recycle_attr_lines_ok(boot2_log),
        "boot 2: every Recycle Bin ensure reports hidden+system in stat and readdir",
    )
    check_kernel_stat_bin_attr(checks, boot2_log, "boot 2")
    check_bin_fat_attr(checks, entries2, "boot 2", True)

    clear_host_recycle_attrs(args.scratch)
    entries_cleared = check_fat32(
        checks, args.scratch, args.log_prefix + "-boot2-cleared-fat32.json", "boot 2 cleared"
    )
    check_bin_fat_attr(checks, entries_cleared, "boot 2 cleared", False)

    boot3_log = run_boot(
        args.image,
        args.memory,
        args.timeout,
        args.scratch,
        args.log_prefix + "-boot3.log",
        check_boot3_flow,
        checks,
        "boot 3",
    )
    entries3 = check_fat32(checks, args.scratch, args.log_prefix + "-boot3-fat32.json", "boot 3")
    check_recycle_attr_log(checks, boot3_log, "boot 3", "existing", "yes", "lacks")
    checks.ok(
        check_recycle_attr_lines_ok(boot3_log),
        "boot 3: every Recycle Bin ensure reports hidden+system in stat and readdir after repair",
    )
    check_kernel_stat_bin_attr(checks, boot3_log, "boot 3")
    check_bin_fat_attr(checks, entries3, "boot 3", True)
    check_7zip(checks, args.scratch)

    for label, text_log in (("boot 1", boot1_log), ("boot 2", boot2_log), ("boot 3", boot3_log)):
        checks.ok(
            "FORGEFRAME: BOOT COMPLETE" in text_log
            and "FORGEFRAME: FATAL:" not in text_log
            and "file-too-large" not in text_log,
            f"{label}: boot log has BOOT COMPLETE, no FATAL and no file-too-large refusal",
        )

    print(f"\nM4L Files parity gate: {checks.passed} passed, {checks.failures} failed", flush=True)
    if checks.failures != 0:
        print("M4L GATE: FAIL", flush=True)
        return 1
    print("ALL M4L CHECKS PASSED", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
