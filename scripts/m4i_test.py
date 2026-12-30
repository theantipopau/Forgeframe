#!/usr/bin/env python3
"""Milestone 4I Editor app gate.

Boots the desktop image at 256 MiB with a real 1280x800 display and a fresh
64 MiB FAT32 scratch disk seeded from build/user/m4i-disk (`bin/files`,
`bin/editor`, and the docs fixtures). The harness drives real QMP mouse and
keyboard input through Files and Editor:

  * Files launches Editor for /disk/docs/sample.txt;
  * typing, Enter/newline insertion, Ctrl+Home/End, arrows, Home/End,
    PageUp/PageDown, mouse drag selection, Ctrl+X cut, Ctrl+V paste, Ctrl+Z
    undo, Ctrl+Y redo, word wrap toggle, Ctrl+S save and Save As with the
    file picker;
  * close and reopen saved.txt from the Start menu Editor with File > Open,
    capturing screenshots of the file open and the unsaved-changes prompt;
  * the prompt Cancel keeps the window, and Save writes and closes;
  * opening /disk/docs/crlf.cfg from Files keeps CRLF line endings on save,
    and Don't save discards unsaved edits;
  * /disk/docs/invalid.txt shows invalid bytes as U+FFFD and saves the
    original bytes unchanged;
  * /disk/docs/big.txt (65,537 bytes) is refused with the size-limit message;
  * /ram/hello.txt opens read-only, edit is refused, and Save offers Save As
    to /disk/ramcopy.txt.

After closing the guest, `scripts/fat32_check.py --allow-dirty` checks the
host FAT32 image structurally and compares every saved file's size and
SHA-256 against the expected bytes.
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
import m4e_test as m4e  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("m4i-disk")
SCRATCH_BYTES = 64 * 1024 * 1024

SAMPLE_INITIAL = b"alpha\nbeta\ngamma\n"
SAMPLE_EDITED = b"alpha one\n//  ok\nbetagamma\ndelta\nline2"
SAMPLE_FINAL = SAMPLE_EDITED + b" end"
CRLF_INITIAL = b"key=one\r\nkey=two\r\n"
CRLF_FINAL = b"key=one\r\nkey=two\r\nkey=three\r\n"
INVALID_INITIAL = b"ok \xff\xfe end\n"
BIG_INITIAL = b"x" * 65537
HELLO_PATH = os.path.join(ROOT, "user", "ramfs", "hello.txt")
with open(HELLO_PATH, "rb") as _hello:
    HELLO_INITIAL = _hello.read()

# Editor window at 100 percent: 2 px border and 32 px title bar. M4V-1D opens
# every app at 60% of the work area, so the actual window x/y/size is read
# from the compositor window-create log and the click points follow it.
# The defaults below describe a 720x480 client at (60, 30).
EX, EY = 62, 64
EDITOR_CLOSE = (60 + 724 - 18, 30 + 2 + 16)  # (766, 48)
FILE_BTN = (EX + 26, EY + 14)
EDIT_BTN = (EX + 74, EY + 14)
WRAP_BTN = (EX + 144, EY + 14)
FILE_ITEMS = {
    "New": (EX + 20, EY + 41),
    "Open": (EX + 20, EY + 67),
    "Save": (EX + 20, EY + 93),
    "Save As": (EX + 20, EY + 119),
}
PROMPT_SAVE = (EX + 239, EY + 288)
PROMPT_DISCARD = (EX + 367, EY + 288)
PROMPT_CANCEL = (EX + 488, EY + 288)
PICKER_ROW_X = EX + 300
PICKER_ROW_Y0 = EY + 148
PICKER_ROW_H = 24
PICKER_FIELD = (EX + 360, EY + 356)
PICKER_PRIMARY = (EX + 586, EY + 412)
PICKER_CANCEL = (EX + 482, EY + 412)


def set_editor_geom(x: int, y: int, w: int, h: int) -> None:
    """Set the Editor click points for an outer window at (x, y) with a w x h client."""
    global EX, EY, EDITOR_CLOSE, FILE_BTN, EDIT_BTN, WRAP_BTN, FILE_ITEMS
    global PROMPT_SAVE, PROMPT_DISCARD, PROMPT_CANCEL
    global PICKER_ROW_X, PICKER_ROW_Y0, PICKER_FIELD, PICKER_PRIMARY, PICKER_CANCEL
    EX, EY = x + 2, y + 2 + 32
    EDITOR_CLOSE = (x + w + 4 - 18, y + 18)
    FILE_BTN = (EX + 26, EY + 14)
    EDIT_BTN = (EX + 74, EY + 14)
    WRAP_BTN = (EX + 144, EY + 14)
    FILE_ITEMS = {
        "New": (EX + 20, EY + 41),
        "Open": (EX + 20, EY + 67),
        "Save": (EX + 20, EY + 93),
        "Save As": (EX + 20, EY + 119),
    }
    PROMPT_SAVE = (EX + 239, EY + 288)
    PROMPT_DISCARD = (EX + 367, EY + 288)
    PROMPT_CANCEL = (EX + 488, EY + 288)
    PICKER_ROW_X = EX + 300
    PICKER_ROW_Y0 = EY + 148
    PICKER_FIELD = (EX + 360, EY + 356)
    PICKER_PRIMARY = (EX + 586, EY + 412)
    PICKER_CANCEL = (EX + 482, EY + 412)


def sync_editor_geom(driver: m4c.Driver, offset: int) -> None:
    """Read the new Editor window geometry from the compositor create log."""
    found = re.findall(
        r"FORGEFRAME: m4a compositor window-create owner=\d+ id=1 x=(-?\d+) y=(-?\d+) "
        r"w=(\d+) h=(\d+) outer=(\d+)x(\d+)",
        driver.log()[offset:],
    )
    if not found:
        raise RuntimeError("Editor window-create line not found after launch")
    x, y, w, h, _outer_w, _outer_h = (int(v) for v in found[-1])
    set_editor_geom(x, y, w, h)


def editor_cell(col: int, row: int) -> tuple[int, int]:
    return (EX + 8 + col * 8 + 4, EY + 34 + row * 16 + 8)


TYPE_CODES = {ch: ch for ch in "abcdefghijklmnopqrstuvwxyz0123456789"}
TYPE_CODES.update(
    {
        " ": "spc",
        ".": "dot",
        "-": "minus",
        "/": "slash",
        "=": "equal",
        ",": "comma",
    }
)

ENTRY_RE = re.compile(r'picker-entry index=(\d+) name="([^"]*)" kind=(dir|file)')
FRAME_PREFIX = b"FORGEFRAME: m4a compositor frame="


def fnv1a64(data: bytes) -> int:
    value = 0xCBF29CE484222325
    for byte in data:
        value ^= byte
        value = (value * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def fmt_hash(data: bytes) -> str:
    return f"{fnv1a64(data):016x}"


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4I staging directory missing: {STAGE_DIR}")
    for name in ("files", "editor"):
        if not os.path.isfile(os.path.join(STAGE_DIR, "bin", name)):
            raise RuntimeError(f"M4I staged app missing: {STAGE_DIR}/bin/{name}")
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


def mark(driver: m4c.Driver) -> int:
    driver.log()
    return len(driver.guest.serial_bytes)


def wait_after(
    driver: m4c.Driver, offset: int, needle: str, count: int = 1, timeout: float = 25.0
) -> bool:
    needle_bytes = needle.encode()
    return driver.harness.wait_log(
        lambda data: data[offset:].count(needle_bytes) >= count, timeout
    )


def must_wait(driver: m4c.Driver, needle: str, timeout: float = 30.0) -> None:
    if not driver.wait_marker(needle, timeout):
        tail = driver.log()[-4000:]
        raise RuntimeError(f"marker not seen: {needle!r}\n--- log tail ---\n{tail}")


def must_wait_after(driver: m4c.Driver, offset: int, needle: str, timeout: float = 25.0) -> None:
    if not wait_after(driver, offset, needle, 1, timeout):
        tail = driver.log()[-4000:]
        raise RuntimeError(f"marker not seen after offset: {needle!r}\n--- log tail ---\n{tail}")


def frame_count(data: bytes | bytearray) -> int:
    return data.count(FRAME_PREFIX)


def send_text(guest: m4a.Guest, harness: m4b.Harness, text: str) -> None:
    for ch in text:
        qcode = TYPE_CODES[ch]
        before = frame_count(bytes(guest.serial_bytes))
        harness.key_tap(qcode, 0.04)
        if not harness.wait_log(
            lambda data, b=before: frame_count(data) > b, timeout=5.0
        ):
            raise RuntimeError(f"no compositor frame after typing {ch!r}")
        guest.read_serial(0.01)


def tap_key(guest: m4a.Guest, harness: m4b.Harness, qcode: str, wait_frame: bool = True) -> None:
    before = frame_count(bytes(guest.serial_bytes))
    harness.key_tap(qcode, 0.05)
    if wait_frame:
        harness.wait_log(lambda data, b=before: frame_count(data) > b, timeout=5.0)
    time.sleep(0.02)
    guest.read_serial(0.01)


def combo(guest: m4a.Guest, harness: m4b.Harness, mods: list[str], key: str) -> None:
    for mod in mods:
        harness.send_events([m4b.key_event(mod, True)])
        time.sleep(0.08)
    harness.send_events([m4b.key_event(key, True)])
    time.sleep(0.08)
    harness.send_events([m4b.key_event(key, False)])
    time.sleep(0.06)
    for mod in reversed(mods):
        harness.send_events([m4b.key_event(mod, False)])
        time.sleep(0.08)
    guest.read_serial(0.05)


def drag(guest: m4a.Guest, harness: m4b.Harness, x1: int, y1: int, x2: int, y2: int) -> None:
    if not harness.move_cursor_to(x1, y1, timeout=25.0):
        raise RuntimeError("drag start move failed")
    time.sleep(0.1)
    harness.send_events([m4b.btn_event("left", True)])
    time.sleep(0.08)
    if not harness.move_cursor_to(x2, y2, timeout=25.0):
        raise RuntimeError("drag end move failed")
    time.sleep(0.1)
    harness.send_events([m4b.btn_event("left", False)])
    time.sleep(0.1)
    guest.read_serial(0.05)


def click_c(driver: m4c.Driver, x: int, y: int, hold: float = 0.08) -> None:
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
        harness.click("left", hold)
        time.sleep(0.18)
        guest.read_serial(0.05)
        return
    raise RuntimeError(f"cursor did not settle at {x},{y}")


def double_click_files(driver: m4c.Driver, index: int) -> None:
    # M4V-1D: Files opens at 60% of the work area, so read its client origin
    # from the latest layout log line instead of using a fixed position.
    ox, oy = m4e.OX, m4e.OY
    layouts = re.findall(
        r"FORGEFRAME: m4f files layout scale=\d+ window=\d+x\d+ at=(-?\d+),(-?\d+)", driver.log()
    )
    if layouts:
        wx, wy = (int(v) for v in layouts[-1])
        ox, oy = wx + m4e.BORDER, wy + m4e.BORDER + m4e.TITLE_H
    x = ox + (m4e.ROW_X - m4e.OX)
    y = oy + (m4e.ROW_Y0 - m4e.OY) + index * m4e.ROW_H
    driver.move(x, y)
    time.sleep(0.2)
    driver.guest.read_serial(0.04)
    driver.double_click_at(x, y)
    time.sleep(0.2)
    driver.guest.read_serial(0.05)


def parse_listing(log: str, path: str) -> dict[str, tuple[int, str, int, str]]:
    return m4e.parse_entries(log, path)


def wait_files_listing(
    driver: m4c.Driver, offset: int, path: str, count: int, timeout: float = 25.0
) -> dict[str, tuple[int, str, int, str]]:
    must_wait_after(driver, offset, f'listing done path="{path}" count={count}', timeout)
    log = driver.log()
    start = log.rfind(f'listing path="{path}" source=')
    return parse_listing(log[start:], path)


def parse_picker(log: str, directory: str) -> dict[str, tuple[int, str]]:
    needle = f'FORGEFRAME: m4i editor picker-list dir="{directory}" count='
    end = log.rfind(needle)
    if end < 0:
        return {}
    start_mode = log.rfind("FORGEFRAME: m4i editor picker mode=", 0, end)
    start_dir = log.rfind("FORGEFRAME: m4i editor picker dir=", 0, end)
    start = max(start_mode, start_dir)
    if start < 0:
        return {}
    section = log[start:end]
    entries: dict[str, tuple[int, str]] = {}
    for match in ENTRY_RE.finditer(section):
        entries[match.group(2)] = (int(match.group(1)), match.group(3))
    return entries


def wait_picker(
    driver: m4c.Driver, offset: int, directory: str, count: int, timeout: float = 25.0
) -> dict[str, tuple[int, str]]:
    must_wait_after(
        driver, offset, f'picker-list dir="{directory}" count={count}', timeout
    )
    return parse_picker(driver.log(), directory)


def picker_row_point(index: int) -> tuple[int, int]:
    return (PICKER_ROW_X, PICKER_ROW_Y0 + index * PICKER_ROW_H)


def replace_field(
    driver: m4c.Driver, old_len: int, text: str, click_field: bool = True
) -> None:
    harness = driver.harness
    guest = driver.guest
    if click_field:
        click_c(driver, *PICKER_FIELD)
    for _ in range(old_len):
        tap_key(guest, harness, "backspace")
    send_text(guest, harness, text)


def close_editor(driver: m4c.Driver) -> None:
    click_c(driver, *EDITOR_CLOSE)
    time.sleep(0.2)


def capture(driver: m4c.Driver, tag: str, image: str, w: int, h: int) -> str:
    driver.park(w, h)
    png, _, _, _ = driver.capture(tag, image, w, h)
    print(f"captured {png}", flush=True)
    return png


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
    report: dict = {}
    try:
        with open(report_path, "r", encoding="utf-8") as handle:
            report = json.load(handle)
    except (OSError, ValueError) as error:
        checks.ok(False, f"host FAT32 checker JSON report readable ({error})")
        return
    checks.ok(report.get("ok") is True and not report.get("issues"), "host FAT32 report ok with no issues")
    entries = {entry["path"]: entry for entry in report.get("entries", [])}
    expected = {
        "docs/sample.txt": SAMPLE_EDITED,
        "docs/saved.txt": SAMPLE_FINAL,
        "docs/crlf.cfg": CRLF_FINAL,
        "docs/invalid.txt": INVALID_INITIAL,
        "docs/big.txt": BIG_INITIAL,
        "ramcopy.txt": HELLO_INITIAL,
    }
    for path, data in expected.items():
        entry = entries.get(path, {})
        checks.ok(
            entry.get("dir") is False
            and entry.get("size") == len(data)
            and entry.get("sha256") == hashlib.sha256(data).hexdigest(),
            f"FAT32 checker: {path} is {len(data)} bytes with the expected SHA-256",
        )
    checks.ok(
        "docs/big.txt" in entries
        and entries["docs/big.txt"].get("size") == len(BIG_INITIAL),
        "FAT32 checker: docs/big.txt is unchanged after the size-limit refusal",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default="build/logs/m4i-gate")
    parser.add_argument("--png-prefix", default="build/screenshots/m4i-gate")
    parser.add_argument("--scratch", default="build/logs/m4i-scratch.img")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    try:
        width, height = (int(part) for part in args.resolution.lower().split("x", 1))
    except ValueError:
        raise SystemExit(f"bad --resolution {args.resolution!r}")
    if (width, height) != (1280, 800):
        raise SystemExit("M4I Editor gate uses fixed 1280x800 coordinates")
    if args.memory != "256M":
        raise SystemExit("M4I Editor gate uses 256M")
    m4e.set_geometry(width, height)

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
    g0 = m4c.taskbar_geom(width, height, 0)
    sx, sy = m4c.start_geom(width, height)
    docs_entries: dict[str, tuple[int, str, int, str]] = {}
    ram_entries: dict[str, tuple[int, str, int, str]] = {}
    try:
        must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
        time.sleep(0.6)

        # Launch Files from the taskbar pin, open /disk/docs and notes.txt-like text.
        offset = mark(driver)
        click_c(driver, g0["pin0"][0] + 20, g0["pin0"][1] + 20)
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4e files ready window=1 w={m4e.WIN_W} h={m4e.WIN_H} title=Files",
            25.0,
        )
        disk_entries = wait_files_listing(driver, offset, "/disk", 2)
        checks.ok(
            set(disk_entries) == {"bin", "docs"},
            "/disk lists bin and docs",
        )
        offset = mark(driver)
        double_click_files(driver, disk_entries["docs"][0])
        must_wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
        docs_entries = wait_files_listing(driver, offset, "/disk/docs", 4)
        checks.ok(
            set(docs_entries) == {"big.txt", "crlf.cfg", "invalid.txt", "sample.txt"},
            "/disk/docs lists the four Editor fixtures",
        )
        offset = mark(driver)
        double_click_files(driver, docs_entries["sample.txt"][0])
        must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/sample.txt" result=launched-editor name=Editor child=',
            20.0,
        )
        must_wait(
            driver,
            f'FORGEFRAME: m4i editor open path="/disk/docs/sample.txt" bytes={len(SAMPLE_INITIAL)} lines=4 line-ending=lf invalid=0 readonly=no hash={fmt_hash(SAMPLE_INITIAL)}',
            25.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor ready window=1", 10.0)
        sync_editor_geom(driver, offset)
        checks.ok(True, "Files launched Editor for sample.txt with LF status and clean hash")

        # Word wrap toggle on and off.
        offset = mark(driver)
        click_c(driver, *WRAP_BTN)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor wrap off", 10.0)
        offset = mark(driver)
        click_c(driver, *WRAP_BTN)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor wrap on", 10.0)
        checks.ok(True, "word wrap toggled off and on")

        # Typing, Enter/newline, Ctrl+End, Ctrl+Home, End, Down, Home, typing.
        click_c(driver, *editor_cell(0, 0))
        combo(guest, harness, ["ctrl"], "end")
        send_text(guest, harness, "delta")
        tap_key(guest, harness, "ret")
        send_text(guest, harness, "line2")
        combo(guest, harness, ["ctrl"], "home")
        tap_key(guest, harness, "end")
        send_text(guest, harness, " one")
        tap_key(guest, harness, "down")
        tap_key(guest, harness, "home")
        send_text(guest, harness, "// ")
        tap_key(guest, harness, "end")
        send_text(guest, harness, " ok")
        combo(guest, harness, ["ctrl"], "home")
        offset = mark(driver)
        tap_key(guest, harness, "pgdn")
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor page key=pgdn line=5 col=1", 10.0)
        offset = mark(driver)
        tap_key(guest, harness, "pgup")
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor page key=pgup line=1 col=1", 10.0)
        checks.ok(True, "PageDown/PageUp moved the cursor across the document and back")
        checks.ok(
            "title name=\"sample.txt\" dirty=yes" in driver.log()
            and "title=sample.txt *" in driver.log(),
            "title shows sample.txt with the unsaved marker",
        )

        # Mouse drag selection over "beta" on row 1, cut, paste at row 2, undo/redo.
        offset = mark(driver)
        drag(
            guest,
            harness,
            editor_cell(3, 1)[0],
            editor_cell(3, 1)[1],
            editor_cell(7, 1)[0],
            editor_cell(7, 1)[1],
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor select start=", timeout=10.0)
        offset = mark(driver)
        combo(guest, harness, ["ctrl"], "x")
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4i editor cut bytes=4 hash={fmt_hash(b'beta')}",
            10.0,
        )
        checks.ok(True, "mouse selection cut four bytes to the in-app clipboard")
        offset = mark(driver)
        click_c(driver, *editor_cell(0, 2))
        combo(guest, harness, ["ctrl"], "v")
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor paste bytes=4", 10.0)
        offset = mark(driver)
        combo(guest, harness, ["ctrl"], "z")
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor undo available=", 10.0)
        offset = mark(driver)
        combo(guest, harness, ["ctrl"], "y")
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor redo available=", 10.0)
        checks.ok(True, "paste, undo and redo logged")

        # Save sample.txt with the edited content.
        offset = mark(driver)
        combo(guest, harness, ["ctrl"], "s")
        must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/docs/sample.txt" bytes={len(SAMPLE_EDITED)} fsync=0 result=ok line-ending=lf hash={fmt_hash(SAMPLE_EDITED)}',
            15.0,
        )
        checks.ok(True, "Ctrl+S saved the edited sample.txt")

        # File > Save As picker; replace the name and save saved.txt.
        click_c(driver, *FILE_BTN)
        offset = mark(driver)
        click_c(driver, *FILE_ITEMS["Save As"])
        must_wait_after(driver, offset, 'FORGEFRAME: m4i editor picker mode=save-as dir="/disk/docs"', 10.0)
        wait_picker(driver, offset, "/disk/docs", 5)
        replace_field(driver, len("sample.txt"), "saved.txt")
        offset = mark(driver)
        click_c(driver, *PICKER_PRIMARY)
        must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/docs/saved.txt" bytes={len(SAMPLE_EDITED)} fsync=0 result=ok line-ending=lf hash={fmt_hash(SAMPLE_EDITED)}',
            20.0,
        )
        checks.ok(True, "File > Save As wrote saved.txt through the file picker")

        # Clean close through MSG_WINDOW_CLOSE.
        offset = mark(driver)
        close_editor(driver)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=closing dirty=no", 10.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)
        checks.ok(True, "clean Editor close destroyed its window and exited")

        # Launch Editor from Start (no file), File > New, then File > Open saved.txt.
        offset = mark(driver)
        click_c(driver, g0["start"][0] + 20, g0["start"][1] + 20)
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        # M4V-1D Start grid: Editor is pinned cell 2, local (420, 88) size 192x80.
        click_c(driver, sx + 420 + 96, sy + 88 + 40)
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Editor result=ok", 15.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor ready window=1", 20.0)
        sync_editor_geom(driver, offset)
        click_c(driver, *FILE_BTN)
        offset = mark(driver)
        click_c(driver, *FILE_ITEMS["New"])
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor new title=Untitled", 10.0)
        click_c(driver, *FILE_BTN)
        offset = mark(driver)
        click_c(driver, *FILE_ITEMS["Open"])
        must_wait_after(driver, offset, 'FORGEFRAME: m4i editor picker mode=open dir="/disk"', 10.0)
        root_picker = wait_picker(driver, offset, "/disk", 3)
        checks.ok(
            root_picker.get("docs", (0, ""))[1] == "dir" and root_picker.get("bin", (0, ""))[1] == "dir",
            "Open picker listed /disk with docs and bin folders",
        )
        offset = mark(driver)
        click_c(driver, *picker_row_point(root_picker["docs"][0]))
        must_wait_after(driver, offset, 'FORGEFRAME: m4i editor picker dir="/disk/docs"', 10.0)
        docs_picker = wait_picker(driver, offset, "/disk/docs", 6)
        checks.ok(
            set(docs_picker) == {"..", "big.txt", "crlf.cfg", "invalid.txt", "sample.txt", "saved.txt"},
            "Open picker listed docs including the newly saved file",
        )
        offset = mark(driver)
        click_c(driver, *picker_row_point(docs_picker["saved.txt"][0]))
        must_wait_after(driver, offset, 'FORGEFRAME: m4i editor picker-select name="saved.txt" kind=file', 10.0)
        click_c(driver, *PICKER_PRIMARY)
        must_wait(
            driver,
            f'FORGEFRAME: m4i editor open path="/disk/docs/saved.txt" bytes={len(SAMPLE_EDITED)} lines=5 line-ending=lf invalid=0 readonly=no hash={fmt_hash(SAMPLE_EDITED)}',
            25.0,
        )
        checks.ok(True, "reopened saved.txt and its bytes match the saved hash")

        # Screenshot: Editor with a file open.
        png_open = capture(driver, "editor-open", args.image, width, height)
        checks.ok(os.path.isfile(png_open), "captured Editor with saved.txt open")

        # Unsaved changes: edit, close, Cancel, close again, Save.
        click_c(driver, *editor_cell(5, 4))
        combo(guest, harness, ["ctrl"], "end")
        send_text(guest, harness, " end")
        must_wait(driver, 'title name="saved.txt" dirty=yes', 10.0)
        must_wait(driver, "title=saved.txt *", 10.0)
        offset = mark(driver)
        close_editor(driver)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=prompt dirty=yes", 10.0)
        png_unsaved = capture(driver, "editor-unsaved", args.image, width, height)
        checks.ok(os.path.isfile(png_unsaved), "captured the unsaved-changes prompt")
        offset = mark(driver)
        click_c(driver, *PROMPT_CANCEL)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-cancel", 10.0)
        checks.ok(
            "window-destroy" not in driver.log()[offset:],
            "Cancel on the prompt kept the Editor window open",
        )
        offset = mark(driver)
        close_editor(driver)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=prompt dirty=yes", 10.0)
        offset = mark(driver)
        click_c(driver, *PROMPT_SAVE)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor prompt-save", 10.0)
        must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/docs/saved.txt" bytes={len(SAMPLE_FINAL)} fsync=0 result=ok line-ending=lf hash={fmt_hash(SAMPLE_FINAL)}',
            20.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-save result=ok", 10.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)
        checks.ok(True, "Cancel kept the window and Save wrote saved.txt then closed")

        # CRLF file from Files: keeps CRLF on save; dirty edit then Don't save.
        time.sleep(0.3)
        offset = mark(driver)
        double_click_files(driver, docs_entries["crlf.cfg"][0])
        must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/crlf.cfg" result=launched-editor name=Editor child=',
            20.0,
        )
        must_wait(
            driver,
            f'FORGEFRAME: m4i editor open path="/disk/docs/crlf.cfg" bytes={len(CRLF_INITIAL)} lines=3 line-ending=crlf invalid=0 readonly=no hash={fmt_hash(CRLF_INITIAL)}',
            25.0,
        )
        sync_editor_geom(driver, offset)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor status line=1 col=1 line-ending=crlf", 10.0)
        click_c(driver, *editor_cell(0, 0))
        combo(guest, harness, ["ctrl"], "end")
        send_text(guest, harness, "key=three")
        tap_key(guest, harness, "ret")
        offset = mark(driver)
        combo(guest, harness, ["ctrl"], "s")
        must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/docs/crlf.cfg" bytes={len(CRLF_FINAL)} fsync=0 result=ok line-ending=crlf hash={fmt_hash(CRLF_FINAL)}',
            20.0,
        )
        checks.ok(True, "crlf.cfg stayed CRLF and the new line used CRLF")
        # Dirty it again, then choose Don't save in the prompt.
        send_text(guest, harness, "zzz")
        offset = mark(driver)
        close_editor(driver)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=prompt dirty=yes", 10.0)
        offset = mark(driver)
        click_c(driver, *PROMPT_DISCARD)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-discard", 10.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)
        checks.ok(True, "Don't save discarded the edit and closed the Editor")

        # Invalid UTF-8 file: shows invalid bytes and saves original bytes.
        time.sleep(0.3)
        offset = mark(driver)
        double_click_files(driver, docs_entries["invalid.txt"][0])
        must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/invalid.txt" result=launched-editor name=Editor child=',
            20.0,
        )
        must_wait(
            driver,
            f'FORGEFRAME: m4i editor open path="/disk/docs/invalid.txt" bytes={len(INVALID_INITIAL)} lines=2 line-ending=lf invalid=2 readonly=no hash={fmt_hash(INVALID_INITIAL)}',
            25.0,
        )
        sync_editor_geom(driver, offset)
        checks.ok(True, "invalid.txt reported invalid=2 and rendered the replacement glyph")
        click_c(driver, *editor_cell(0, 0))
        offset = mark(driver)
        combo(guest, harness, ["ctrl"], "s")
        must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/docs/invalid.txt" bytes={len(INVALID_INITIAL)} fsync=0 result=ok line-ending=lf hash={fmt_hash(INVALID_INITIAL)}',
            20.0,
        )
        checks.ok(True, "saving invalid.txt kept the original raw bytes")
        offset = mark(driver)
        close_editor(driver)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)

        # File size limit: big.txt is MAX+1 bytes and is refused.
        time.sleep(0.3)
        offset = mark(driver)
        double_click_files(driver, docs_entries["big.txt"][0])
        must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/big.txt" result=launched-editor name=Editor child=',
            20.0,
        )
        must_wait(
            driver,
            'FORGEFRAME: m4i editor open-refused path="/disk/docs/big.txt" reason=too-large max=65536 status="File is too large (max 64 KB)"',
            25.0,
        )
        sync_editor_geom(driver, offset)
        checks.ok(
            'FORGEFRAME: m4i editor open path="/disk/docs/big.txt"' not in driver.log(),
            "big.txt (65,537 bytes) was refused with the clear size-limit message",
        )
        offset = mark(driver)
        close_editor(driver)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=closing dirty=no", 10.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)

        # /ram file opens read-only; Save offers Save As to /disk/ramcopy.txt.
        time.sleep(0.3)
        offset = mark(driver)
        click_c(driver, *m4e.RAM_SIDE)
        must_wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/ram" source=sidebar', 15.0)
        ram_entries = wait_files_listing(driver, offset, "/ram", 4)
        checks.ok(
            set(ram_entries) == {"data.bin", "empty.txt", "hello.txt", "notes.txt"},
            "/ram listed the read-only files",
        )
        offset = mark(driver)
        double_click_files(driver, ram_entries["hello.txt"][0])
        must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/ram/hello.txt" result=launched-editor name=Editor child=',
            20.0,
        )
        must_wait(
            driver,
            f'FORGEFRAME: m4i editor open path="/ram/hello.txt" bytes={len(HELLO_INITIAL)} lines=',
            25.0,
        )
        sync_editor_geom(driver, offset)
        checks.ok(
            'FORGEFRAME: m4i editor open path="/ram/hello.txt"' in driver.log()
            and f"readonly=yes hash={fmt_hash(HELLO_INITIAL)}" in driver.log(),
            "/ram/hello.txt opened read-only",
        )
        click_c(driver, *editor_cell(0, 0))
        offset = mark(driver)
        tap_key(guest, harness, "x")
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor edit-refused reason=read-only", 10.0)
        checks.ok(True, "typing in a /ram document was refused as read-only")
        offset = mark(driver)
        combo(guest, harness, ["ctrl"], "s")
        must_wait_after(driver, offset, 'FORGEFRAME: m4i editor picker mode=save-as dir="/disk"', 10.0)
        wait_picker(driver, offset, "/disk", 3)
        checks.ok(True, "Save on a /ram file offered Save As")
        replace_field(driver, len("hello.txt"), "ramcopy.txt")
        offset = mark(driver)
        click_c(driver, *PICKER_PRIMARY)
        must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4i editor save path="/disk/ramcopy.txt" bytes={len(HELLO_INITIAL)} fsync=0 result=ok line-ending=lf hash={fmt_hash(HELLO_INITIAL)}',
            20.0,
        )
        checks.ok(True, "Save As copied the read-only /ram file to /disk/ramcopy.txt")
        offset = mark(driver)
        close_editor(driver)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)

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
        f"\nM4I Editor gate: {checks.passed} passed, {checks.failures} failed",
        flush=True,
    )
    if checks.failures != 0:
        print("M4I GATE: FAIL", flush=True)
        return 1
    print("ALL M4I CHECKS PASSED", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
