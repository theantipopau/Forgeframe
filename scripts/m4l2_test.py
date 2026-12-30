#!/usr/bin/env python3
"""Milestone 4L-2 input coalescing and Files parity gate.

Boots the desktop image at 256 MiB with a real 1280x800 display and a fresh
64 MiB FAT32 scratch disk seeded from build/user/m4l2-disk (`bin/files`,
`bin/editor`, `bin/terminal`, `bin/settings` and the docs fixtures). The gate
sends 200 characters without pacing to Files, Editor and Terminal and requires
the exact text in each app's log and saved file:

  * Files search field: the final `search query="<200 chars>"` log line has
    every character and matches nothing;
  * Editor: open the empty edit200.txt, type 200 characters unpaced, Ctrl+S,
    and require the save log hash plus the host FAT32 file SHA-256 to match the
    exact 200 bytes;
  * Terminal: type the same 200 characters unpaced and require the exact
    `terminal command=<200 chars>` line.

It also checks the Files parity fixes driven through real input:

  * normal Delete (keyboard) moves an item to the Recycle Bin with no
    confirmation dialog; Ctrl+Z undoes that last delete and restores the file;
  * Shift+Delete still asks for confirmation: Escape cancels, Enter deletes
    permanently;
  * copying a folder recursively logs progress and copies the nested tree to
    `tree copy`;
  * a hung client that stops reading its channel is isolated: its drops are
    reported (not hidden), Files still gets the exact 200 unpaced characters
    and the compositor keeps drawing; the hung window closes through the
    500-tick timeout;
  * a burst with Shift arrives in order with balanced modifier down/up pairs,
    and unpaced Alt+Tab bursts still cycle focus;
  * the compositor logs key drops only for the hung client.

After closing the guest, `scripts/fat32_check.py --allow-dirty` checks the
host FAT32 image, the restored file, the permanently deleted file, the saved
200-byte document and the recursively copied folder contents.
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
import m4i_test as m4i  # noqa: E402
import m4l2_fixtures as fixtures  # noqa: E402
import desktop_layout as dl  # noqa: E402
import qemu as qemu_mod  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("m4l2-disk")
SCRATCH_BYTES = 64 * 1024 * 1024

# Files controls, bound from the compositor window-create line after launch.
FILES: dl.FilesGeom | None = None
TYPED = fixtures.TYPED_200
TYPE_BYTES = TYPED.encode("ascii")
TREE_TOTAL = fixtures.TREE_TOTAL
DISPLAY_DOCS = 5
FINAL_DOCS = 5


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4L2 staging directory missing: {STAGE_DIR}")
    for name in ("files", "editor", "terminal", "settings", "hung"):
        if not os.path.isfile(os.path.join(STAGE_DIR, "bin", name)):
            raise RuntimeError(f"M4L2 staged app missing: m4l2-disk/bin/{name}")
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


def cclick(driver: m4c.Driver, cx: int, cy: int) -> None:
    m4i.click_c(driver, *FILES.at(cx, cy))


def key(driver: m4c.Driver, qcode: str) -> None:
    m4i.tap_key(driver.guest, driver.harness, qcode)


def combo(driver: m4c.Driver, mods: list[str], name: str) -> None:
    m4i.combo(driver.guest, driver.harness, mods, name)


def select_row(driver: m4c.Driver, entries: dict, name: str) -> int:
    row = entries[name][0]
    offset = m4i.mark(driver)
    m4i.click_c(driver, *FILES.row(row))
    m4i.must_wait_after(driver, offset, f'FORGEFRAME: m4e files select name="{name}"', 10.0)
    return offset


def open_docs_address(driver: m4c.Driver) -> int:
    offset = m4i.mark(driver)
    cclick(driver, 230, 21)
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files address focus mode=click", 10.0)
    m4i.send_text(driver.guest, driver.harness, "/disk/docs")
    key(driver, "ret")
    m4i.must_wait_after(
        driver, offset, 'FORGEFRAME: m4e files address commit path="/disk/docs" result=ok', 10.0
    )
    m4i.wait_files_listing(driver, offset, "/disk/docs", DISPLAY_DOCS)
    return offset


def send_unpaced(driver: m4c.Driver, text: str) -> None:
    """Send key down/up events with no sleep and no per-key frame wait."""
    harness = driver.harness
    for ch in text:
        qcode = m4i.TYPE_CODES[ch]
        harness.send_events([m4b.key_event(qcode, True)])
        harness.send_events([m4b.key_event(qcode, False)])


def send_burst(driver: m4c.Driver, events: list[tuple[str, bool]]) -> None:
    """Send an unpaced ordered key burst (key down/up events, no sleeps)."""
    harness = driver.harness
    for qcode, down in events:
        harness.send_events([m4b.key_event(qcode, down)])


ROUTE_RE = re.compile(
    r"FORGEFRAME: m4b compositor key-route owner=(\d+) id=(\d+) kind=(\d+) "
    r"code=(\d+) mods=(\d+) result=(-?\d+) key-drops=(\d+)"
)


def key_routes(driver: m4c.Driver, offset: int, owner: int, codes: set[int]) -> list[tuple[str, str, str]]:
    text = driver.log()[offset:]
    routes = []
    for match in ROUTE_RE.finditer(text):
        if int(match.group(1)) == owner and int(match.group(4)) in codes:
            routes.append((match.group(3), match.group(4), match.group(5)))
    return routes


def parse_focus_owner(text: str) -> int:
    match = re.search(r"FORGEFRAME: m4b compositor click-focus owner=(\d+) id=1", text)
    if match is None:
        raise RuntimeError("click-focus owner marker missing")
    return int(match.group(1))



def wait_regex(driver: m4c.Driver, offset: int, pattern: str, timeout: float = 25.0) -> str:
    compiled = re.compile(pattern)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        driver.guest.read_serial(0.03)
        text = driver.log()[offset:]
        match = compiled.search(text)
        if match:
            return match.group(0)
        if driver.guest.process.poll() is not None:
            break
    tail = driver.log()[-4000:]
    raise RuntimeError(f"pattern not seen after offset: {pattern!r}\n--- log tail ---\n{tail}")


def wait_fat32(checks: m4a.Checks, scratch: str, log_path: str) -> None:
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
        "host FAT32 checker exits 0 with --allow-dirty "
        f"({result.stdout.strip().splitlines()[0] if result.stdout.strip() else 'no output'})",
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
        "docs/delete-me.txt": fixtures.DELETE_ME,
        "docs/edit200.txt": TYPE_BYTES,
        "docs/sample.txt": fixtures.SAMPLE,
        "docs/tree/a.txt": fixtures.TREE_A,
        "docs/tree/sub/b.txt": fixtures.TREE_B,
        "docs/tree copy/a.txt": fixtures.TREE_A,
        "docs/tree copy/sub/b.txt": fixtures.TREE_B,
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
        "docs/perm.txt" not in entries,
        "FAT32 checker: Shift+Delete permanently removed docs/perm.txt",
    )
    checks.ok(
        not any(
            path.startswith("$RECYCLE.BIN/$R") or "/$R" in path
            for path in entries
        ),
        "FAT32 checker: Ctrl+Z left no item files in the Recycle Bin",
    )
    checks.ok(
        report.get("fsinfo_free") == report.get("free_clusters"),
        "FAT32 checker: FSInfo free count matches actual free clusters",
    )


def main() -> int:
    global FILES
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default="build/logs/m4l2-gate")
    parser.add_argument("--png-prefix", default="build/screenshots/m4l2-gate")
    parser.add_argument("--scratch", default="build/logs/m4l2-scratch.img")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    try:
        width, height = (int(part) for part in args.resolution.lower().split("x", 1))
    except ValueError:
        raise SystemExit(f"bad --resolution {args.resolution!r}")
    if (width, height) != (1280, 800):
        raise SystemExit("M4L2 gate runs at 1280x800")
    if args.memory != "256M":
        raise SystemExit("M4L2 gate uses 256M")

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
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
        time.sleep(0.6)
        shell = dl.shell_layout(driver.log())
        tb0 = shell.taskbar(0)

        # ---- Files launch and /disk/docs listing ----
        print("phase: files launch", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *dl.center(tb0["pin0"]))
        m4i.must_wait_after(
            driver,
            offset,
            "FORGEFRAME: m4e files ready window=1",
            25.0,
        )
        FILES = dl.FilesGeom(dl.last_window(driver.log()[offset:], wid=1))
        disk_entries = m4i.wait_files_listing(driver, offset, "/disk", 2)
        checks.ok(set(disk_entries) == {"bin", "docs"}, "/disk lists bin and docs")
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, disk_entries["docs"][0])
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
        docs = m4i.wait_files_listing(driver, offset, "/disk/docs", DISPLAY_DOCS)
        checks.ok(
            set(docs) == {"delete-me.txt", "edit200.txt", "perm.txt", "sample.txt", "tree"},
            f"/disk/docs lists the M4L2 fixtures ({sorted(docs)})",
        )

        # ---- Files: 200 unpaced characters in the search field ----
        print("phase: files unpaced typing", flush=True)
        offset = m4i.mark(driver)
        cclick(driver, 430, 21)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files search focus", 10.0)
        send_unpaced(driver, TYPED)
        expected_search = f'FORGEFRAME: m4e files search query="{TYPED}" matches=0\r\n'
        m4i.must_wait_after(driver, offset, expected_search, 45.0)
        checks.ok(True, "Files search field holds the exact 200 unpaced characters")
        offset = m4i.mark(driver)
        key(driver, "esc")
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files search query="" matches=5', 10.0)

        # ---- Files: normal Delete has no confirm; Ctrl+Z restores the delete ----
        print("phase: files delete and undo", flush=True)
        select_row(driver, docs, "delete-me.txt")
        offset = m4i.mark(driver)
        key(driver, "delete")
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files recycle delete name="delete-me.txt" stored="$R1" '
            'original="/disk/docs/delete-me.txt"',
            15.0,
        )
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files delete name="delete-me.txt" kind=file result=ok',
            10.0,
        )
        after_delete = m4i.wait_files_listing(driver, offset, "/disk/docs", 4)
        checks.ok("delete-me.txt" not in after_delete, "normal Delete removed delete-me.txt")
        checks.ok(
            'FORGEFRAME: m4e files delete-cancel name="delete-me.txt"' not in driver.log()[offset:],
            "normal Delete logged no confirmation dialog or cancel",
        )
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "z")
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files undo name="delete-me.txt" stored="$R1" '
            'original="/disk/docs/delete-me.txt" result=ok',
            15.0,
        )
        restored = m4i.wait_files_listing(driver, offset, "/disk/docs", DISPLAY_DOCS)
        checks.ok(
            "delete-me.txt" in restored and restored["delete-me.txt"][2] == len(fixtures.DELETE_ME),
            "Ctrl+Z restored delete-me.txt from the Recycle Bin with its original size",
        )

        # Recycle Bin is empty again after the undo.
        offset = m4i.mark(driver)
        cclick(driver, 60, 187)
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files listing path="/disk/$RECYCLE.BIN" source=sidebar', 10.0)
        bin_entries = m4i.wait_files_listing(driver, offset, "/disk/$RECYCLE.BIN", 0)
        checks.ok(len(bin_entries) == 0, "Ctrl+Z removed the restored item from the Recycle Bin")
        offset = open_docs_address(driver)
        docs = m4i.wait_files_listing(driver, offset, "/disk/docs", DISPLAY_DOCS)

        # ---- Files: Shift+Delete still asks for confirmation ----
        print("phase: files shift+delete confirm", flush=True)
        select_row(driver, docs, "perm.txt")
        offset = m4i.mark(driver)
        combo(driver, ["shift"], "delete")
        time.sleep(0.15)
        key(driver, "esc")
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files delete-cancel name="perm.txt"', 10.0)
        checks.ok(
            'FORGEFRAME: m4e files delete name="perm.txt"' not in driver.log()[offset:],
            "Shift+Delete Escape cancelled and kept perm.txt",
        )
        offset = m4i.mark(driver)
        combo(driver, ["shift"], "delete")
        time.sleep(0.15)
        key(driver, "ret")
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files delete name="perm.txt" kind=file permanent=yes result=ok',
            15.0,
        )
        after_perm = m4i.wait_files_listing(driver, offset, "/disk/docs", 4)
        checks.ok("perm.txt" not in after_perm, "Shift+Delete permanently deleted perm.txt after Enter")

        # ---- Files: recursive folder copy with progress ----
        print("phase: files recursive folder copy", flush=True)
        select_row(driver, after_perm, "tree")
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "c")
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files clipboard action=copy name="tree" path="/disk/docs/tree"',
            10.0,
        )
        combo(driver, ["ctrl"], "v")
        key(driver, "ret")
        m4i.must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4e files copy-start src="tree" dest="/disk/docs/tree copy" '
            f"size={TREE_TOTAL} tick=",
            15.0,
        )
        wait_regex(
            driver,
            offset,
            r'FORGEFRAME: m4e files copy-start src="tree" dest="/disk/docs/tree copy" '
            r"size=" + str(TREE_TOTAL) + r" tick=\d+ kind=dir\r\n",
            15.0,
        )
        checks.ok(True, "folder copy logged copy-start with kind=dir and total bytes")
        m4i.must_wait_after(
            driver,
            offset,
            f'FORGEFRAME: m4e files copy-result dest="/disk/docs/tree copy" '
            f"bytes={TREE_TOTAL} fsync=0 result=ok",
            25.0,
        )
        progress = [
            int(value)
            for value in re.findall(
                r'FORGEFRAME: m4e files copy-progress dest="/disk/docs/tree copy" bytes=(\d+)',
                driver.log()[offset:],
            )
        ]
        checks.ok(
            bool(progress) and all(0 < value <= TREE_TOTAL for value in progress),
            f"folder copy logged progress bytes within the folder total ({progress})",
        )
        copied = m4i.wait_files_listing(driver, offset, "/disk/docs", FINAL_DOCS)
        checks.ok(
            "tree copy" in copied and copied["tree copy"][1] == "dir",
            "refreshed list after folder copy shows tree copy as a folder",
        )

        # ---- Terminal: 200 unpaced characters ----
        print("phase: terminal unpaced typing", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *dl.center(tb0["pin1"]))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1", 20.0)
        term_win = dl.last_window(driver.log()[offset:], wid=1)
        term_geom = dl.TerminalGeom(term_win)
        focus_offset = m4i.mark(driver)
        m4i.click_c(driver, *term_geom.at(218, 136))
        m4i.must_wait_after(driver, focus_offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
        term_pid = parse_focus_owner(driver.log()[focus_offset:])
        offset = m4i.mark(driver)
        send_unpaced(driver, TYPED)
        key(driver, "ret")
        expected_command = f"FORGEFRAME: m4h terminal command={TYPED}\r\n"
        m4i.must_wait_after(driver, offset, expected_command, 45.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", 20.0)
        checks.ok(True, "Terminal holds the exact 200 unpaced characters")

        # ---- Burst ordering and balanced Shift modifier pair ----
        burst_offset = m4i.mark(driver)
        send_burst(
            driver,
            [("shift", True), ("a", True), ("a", False), ("b", True), ("b", False), ("shift", False)],
        )
        wait_regex(
            driver,
            burst_offset,
            rf"FORGEFRAME: m4b compositor key-route owner={term_pid} id=1 kind=2 code=42 mods=0 ",
            10.0,
        )
        routes = key_routes(driver, burst_offset, term_pid, {42, 30, 48})
        expected_routes = [
            ("1", "42", "1"),
            ("1", "30", "1"),
            ("2", "30", "1"),
            ("1", "48", "1"),
            ("2", "48", "1"),
            ("2", "42", "0"),
        ]
        checks.ok(
            routes == expected_routes,
            f"Shift burst reached Terminal in order with balanced modifier down/up ({routes})",
        )
        offset = m4i.mark(driver)
        combo(driver, ["ctrl"], "c")
        m4i.must_wait_after(
            driver, offset, "FORGEFRAME: m4j terminal shortcut name=ctrl-c action=cancel-line", 10.0
        )

        # ---- Slow client: a hung app must not block Files or the compositor ----
        print("phase: slow client isolation", flush=True)
        hung_phase = m4i.mark(driver)
        offset = hung_phase
        m4i.send_text(driver.guest, driver.harness, "hung")
        key(driver, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command=hung", 8.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4l2 hung ready window=1", 20.0)
        m4i.must_wait_after(
            driver, offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Hung Probe", 10.0
        )
        hung_win = dl.last_window(driver.log()[offset:], wid=1)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *hung_win.title())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
        hung_pid = parse_focus_owner(driver.log()[offset:])
        frames_before = driver.log().count("FORGEFRAME: m4a compositor frame=")
        slow_offset = m4i.mark(driver)
        send_unpaced(driver, "abcdef")
        wait_regex(
            driver,
            slow_offset,
            rf"FORGEFRAME: m4b compositor key-route owner={hung_pid} id=1 kind=\d+ "
            r"code=\d+ mods=\d+ result=-4 key-drops=\d+",
            15.0,
        )
        slow_log = driver.log()[slow_offset:]
        drop_first = re.search(
            rf"FORGEFRAME: m4b compositor key-drop owner={hung_pid} id=1 [^\r\n]*result=-4 total=(\d+)",
            slow_log,
        )
        drop_routes = re.findall(
            rf"FORGEFRAME: m4b compositor key-route owner={hung_pid} id=1 [^\r\n]*result=-4 key-drops=(\d+)",
            slow_log,
        )
        checks.ok(
            drop_first is not None and bool(drop_routes) and int(drop_routes[-1]) > 0,
            f"hung client key drops were reported, not hidden (first={drop_first.group(1) if drop_first else None}, total={drop_routes[-1] if drop_routes else None})",
        )

        # Close the hung window: full channel still uses the close timeout.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *hung_win.close)
        m4i.must_wait_after(
            driver, offset, f"FORGEFRAME: m4g compositor window-action action=close source=button close-request=pending ret=-4 owner={hung_pid} id=1", 8.0
        )
        close_started = time.monotonic()
        m4i.must_wait_after(
            driver, offset, f"FORGEFRAME: m4g compositor window-action action=close source=timeout close-request=timeout owner={hung_pid} id=1", 9.5
        )
        elapsed = time.monotonic() - close_started
        checks.ok(
            3.0 <= elapsed <= 9.5,
            f"hung window close timeout fired after {elapsed:.2f}s (expected about 5s for 500 ticks)",
        )
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={hung_pid} id=1", 4.0)
        checks.ok(True, "hung window closed through the bounded close timeout")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Hung Probe", 8.0)

        # Files is still healthy and gets the exact 200 characters unpaced
        # while the hung process is alive and its channel stays unread.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *FILES.win.title())
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
        files_pid = parse_focus_owner(driver.log()[offset:])
        offset = m4i.mark(driver)
        cclick(driver, 430, 21)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files search focus", 10.0)
        offset = m4i.mark(driver)
        send_unpaced(driver, TYPED)
        m4i.must_wait_after(driver, offset, expected_search, 45.0)
        checks.ok(True, "Files holds the exact 200 unpaced characters while a hung client is stalled")
        offset = m4i.mark(driver)
        key(driver, "esc")
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files search query="" matches=5', 10.0)
        frames_after = driver.log().count("FORGEFRAME: m4a compositor frame=")
        checks.ok(
            frames_after > frames_before,
            f"compositor kept drawing while the hung client was stalled (frames {frames_before}->{frames_after})",
        )
        m4i.must_wait_after(driver, hung_phase, "FORGEFRAME: m4l2 hung timed-exit", 15.0)
        m4i.must_wait_after(driver, hung_phase, "FORGEFRAME: m4h terminal command-done", 10.0)

        # ---- Alt+Tab burst still cycles focus, with no leaked modifier events ----
        def alt_tab_burst() -> int:
            start = m4i.mark(driver)
            send_burst(driver, [("alt", True), ("tab", True), ("tab", False), ("alt", False)])
            return start

        ab_offset = alt_tab_burst()
        wait_regex(driver, ab_offset, rf"FORGEFRAME: m4b compositor focus-cycle owner={term_pid} id=1 ", 8.0)
        m4i.must_wait_after(driver, ab_offset, "FORGEFRAME: m4b compositor shortcut-keyup code=15", 8.0)
        seg = driver.log()[ab_offset:]
        checks.ok(
            not [m for m in ROUTE_RE.finditer(seg) if int(m.group(4)) in (15, 56)],
            "Alt+Tab burst leaked no Alt or Tab key-route events to a client",
        )
        checks.ok(
            "FORGEFRAME: m4b compositor shortcut-mod kind=1 code=56 mods=4 action=consume" in seg
            and "FORGEFRAME: m4b compositor shortcut-mod kind=2 code=56 mods=0 action=consume" in seg,
            "Alt+Tab burst consumed a balanced Alt down/up modifier pair",
        )
        checks.ok(True, "Alt+Tab burst cycled focus from Files to Terminal")
        ab2_offset = alt_tab_burst()
        wait_regex(driver, ab2_offset, rf"FORGEFRAME: m4b compositor focus-cycle owner={files_pid} id=1 ", 8.0)
        m4i.must_wait_after(driver, ab2_offset, "FORGEFRAME: m4b compositor shortcut-keyup code=15", 8.0)
        checks.ok(True, "second Alt+Tab burst cycled focus back to Files")

        offset = m4i.mark(driver)
        m4i.click_c(driver, *term_win.close)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal close-request window=1", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal window-destroy ret=0", 10.0)

        # ---- Editor: 200 unpaced characters saved with exact hash ----
        print("phase: editor unpaced typing", flush=True)
        offset = select_row(driver, copied, "edit200.txt")
        key(driver, "ret")
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files open path="/disk/docs/edit200.txt" result=launched-editor name=Editor child=',
            15.0,
        )
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4i editor open path="/disk/docs/edit200.txt" bytes=0 lines=1 '
            "line-ending=lf invalid=0 readonly=no hash=cbf29ce484222325",
            20.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor ready window=1", 20.0)
        editor_win = dl.last_window(driver.log()[offset:], wid=1)
        m4i.click_c(driver, *dl.EditorGeom(editor_win).cell(0, 0))
        time.sleep(0.1)
        offset = m4i.mark(driver)
        send_unpaced(driver, TYPED)
        combo(driver, ["ctrl"], "s")
        m4i.must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4i editor save path="/disk/docs/edit200.txt" bytes=200 '
            f"fsync=0 result=ok line-ending=lf hash={m4i.fmt_hash(TYPE_BYTES)}",
            45.0,
        )
        checks.ok(True, "Editor saved the exact 200 unpaced characters (hash and length match)")
        offset = m4i.mark(driver)
        m4i.click_c(driver, *editor_win.close)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=closing dirty=no", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)

        # ---- Close Files and finish ----
        offset = m4i.mark(driver)
        m4i.click_c(driver, *FILES.win.close)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files close-request state=closing", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files window-destroy ret=0", 10.0)
        log = driver.log()
        drop_owners = {
            int(match.group(1))
            for match in re.finditer(r"FORGEFRAME: m4b compositor key-drop owner=(\d+)", log)
        }
        checks.ok(
            drop_owners == {hung_pid},
            f"compositor logged dropped keys only for the hung client ({sorted(drop_owners)})",
        )
        checks.ok("recv-error" not in log, "no client reported recv-error")
        checks.ok(
            'FORGEFRAME: m4e files copy-error' not in log,
            "recursive folder copy logged no copy errors",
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

    wait_fat32(checks, args.scratch, log_path)
    print(f"\nM4L2 gate: {checks.passed} passed, {checks.failures} failed", flush=True)
    if checks.failures != 0:
        print("M4L2 GATE: FAIL", flush=True)
        return 1
    print("ALL M4L2 CHECKS PASSED", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
