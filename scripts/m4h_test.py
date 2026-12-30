#!/usr/bin/env python3
"""Milestone 4H gate: close protocol, Terminal app and Files close confirmation.

Boots the desktop image at 256 MiB / 1280x800 with a fresh 64 MiB FAT32
scratch disk staged from the combined `desktop-disk` directory:

  * Terminal launches from Start, runs built-in commands (help, echo, dir),
    scrolls its scrollback with PageUp/PageDown and closes through
    MSG_WINDOW_CLOSE;
  * Files starts a 1 MiB copy, is closed during the copy, shows the close
    confirmation, Cancel resumes and completes the copy, and a second copy
    closed with Close removes its partial file and exits;
  * a silent test client ignores MSG_WINDOW_CLOSE; the compositor stays
    responsive, destroys the window after the documented 500-tick timeout and
    logs close-request=timeout, and the probe later exits cleanly.

The host FAT32 checker verifies the completed copy and the absence of the
cancelled partial copy after the guest closes.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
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

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("desktop-disk")
SCRATCH_BYTES = 64 * 1024 * 1024

LARGE_BLOCK = b"0123456789abcdef" * 256
LARGE_DATA = LARGE_BLOCK * 256
LARGE2_BLOCK = b"fedcba9876543210" * 256
LARGE2_DATA = LARGE2_BLOCK * 256

# M4V-1D at 100 percent: Files and Terminal open at 60% of the work area,
# 768x451 client at (256, 150), outer 772x487 (slot 0). Title-bar line is
# y=168 and the close button centre is x=256+772-18=1010. The silent probe
# keeps its fixed 240x140 client at (300, 140), outer 244x174.
FILES_CLOSE = (1010, 168)
TERMINAL_CLOSE = (1010, 168)
TERMINAL_TITLE = (356, 168)
SILENT_CLOSE = (526, 158)
SILENT_X, SILENT_Y, SILENT_W, SILENT_H = 300, 140, 240, 140


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"desktop staging directory missing: {STAGE_DIR}")
    for name in ("files", "terminal", "editor", "silent"):
        if not os.path.isfile(os.path.join(STAGE_DIR, "bin", name)):
            raise RuntimeError(f"desktop staged app missing: {STAGE_DIR}/bin/{name}")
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


def text_after(driver: m4c.Driver, offset: int) -> str:
    return driver.log()[offset:]


def must_wait_after(
    driver: m4c.Driver, offset: int, needle: str, timeout: float = 25.0
) -> None:
    if not driver.harness.wait_log(
        lambda data: data[offset:].count(needle.encode()) >= 1, timeout
    ):
        tail = driver.log()[-4000:]
        raise RuntimeError(f"marker not seen after offset: {needle!r}\n--- log tail ---\n{tail}")


def click_c(driver: m4c.Driver, x: int, y: int, hold: float = 0.08) -> None:
    m4i.click_c(driver, x, y, hold)


def click_fast(driver: m4c.Driver, x: int, y: int, hold: float = 0.05) -> None:
    harness = driver.harness
    guest = driver.guest
    if not harness.move_cursor_to(x, y, timeout=6.0):
        raise RuntimeError(f"cursor did not reach {x},{y}")
    time.sleep(0.06)
    guest.read_serial(0.02)
    harness.click("left", hold)
    time.sleep(0.08)
    guest.read_serial(0.04)


def window_owner(
    driver: m4c.Driver, offset: int, x: int, y: int, w: int, h: int
) -> int | None:
    log = text_after(driver, offset)
    match = re.search(
        rf"FORGEFRAME: m4a compositor window-create owner=(\d+) id=1 x={x} y={y} w={w} h={h} outer=",
        log,
    )
    return int(match.group(1)) if match else None


def launch_from_start(
    driver: m4c.Driver,
    g0: dict[str, tuple[int, int]],
    sx: int,
    sy: int,
    local_x: int,
    local_y: int,
    name: str,
    ready: str,
    timeout: float = 25.0,
) -> int:
    offset = mark(driver)
    click_c(driver, g0["start"][0] + 20, g0["start"][1] + 20)
    must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
    launch_offset = mark(driver)
    click_c(driver, sx + local_x, sy + local_y)
    must_wait_after(
        driver, launch_offset, f"FORGEFRAME: m4c shell app-launch name={name} result=ok", 15.0
    )
    must_wait_after(driver, launch_offset, ready, timeout)
    return launch_offset


def wait_copy_progress(
    driver: m4c.Driver, offset: int, dest: str, min_bytes: int, timeout: float = 25.0
) -> int | None:
    pattern = re.compile(
        r'FORGEFRAME: m4e files copy-progress dest="' + re.escape(dest) + r'" bytes=(\d+)'
    )
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        driver.guest.read_serial(0.05)
        matches = pattern.findall(text_after(driver, offset))
        if matches and int(matches[-1]) >= min_bytes:
            return int(matches[-1])
    return None


def start_copy(
    driver: m4c.Driver, index: int, src: str, dest: str, size: int = 1048576
) -> int:
    offset = mark(driver)
    click_c(driver, m4e.ROW_X, m4e.ROW_Y0 + index * m4e.ROW_H)
    must_wait_after(driver, offset, f'FORGEFRAME: m4e files select name="{src}"', 8.0)
    click_c(driver, *m4e.COPY)
    time.sleep(0.15)
    click_c(driver, *m4e.PASTE)
    time.sleep(0.15)
    confirm_offset = mark(driver)
    click_c(driver, *m4e.CONFIRM)
    must_wait_after(
        driver,
        confirm_offset,
        f'FORGEFRAME: m4e files copy-start src="{src}" dest="/disk/docs/{dest}" size={size}',
        10.0,
    )
    return confirm_offset


def check_teardown(
    checks: m4a.Checks, driver: m4c.Driver, offset: int, pid: int, label: str, timeout: float = 15.0
) -> None:
    ok = driver.harness.wait_log(
        lambda data: data[offset:].count(
            f"FORGEFRAME: m2a process exit pid={pid} name=disk-program status=0".encode()
        )
        >= 1,
        timeout,
    )
    checks.ok(ok, f"{label} process exited with status 0")
    ok = driver.harness.wait_log(
        lambda data: data[offset:].count(f"FORGEFRAME: m2a process teardown pid={pid} ".encode())
        >= 1,
        timeout,
    )
    section = text_after(driver, offset)
    match = re.search(rf"FORGEFRAME: m2a process teardown pid={pid} [^\r\n]*", section)
    checks.ok(ok and match is not None and "failed=0" in match.group(0), f"{label} process teardown reported failed=0")


def close_terminal(checks: m4a.Checks, driver: m4c.Driver, pid: int, label: str) -> None:
    offset = mark(driver)
    click_c(driver, *TERMINAL_CLOSE)
    must_wait_after(
        driver,
        offset,
        f"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner={pid} id=1",
        8.0,
    )
    must_wait_after(driver, offset, "FORGEFRAME: m4h terminal close-request window=1", 8.0)
    must_wait_after(driver, offset, "FORGEFRAME: m4h terminal window-destroy ret=0", 8.0)
    must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={pid} id=1", 8.0)
    must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Terminal", 10.0)
    check_teardown(checks, driver, offset, pid, label)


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
        "host FAT32 checker exits 0 with --allow-dirty",
    )
    try:
        with open(report_path, "r", encoding="utf-8") as handle:
            report = json.load(handle)
    except (OSError, ValueError) as error:
        checks.ok(False, f"host FAT32 checker JSON report readable ({error})")
        return
    checks.ok(report.get("ok") is True and not report.get("issues"), "host FAT32 report ok with no issues")
    entries = {entry["path"]: entry for entry in report.get("entries", [])}
    expected = {
        "docs/large.bin": LARGE_DATA,
        "docs/large2.bin": LARGE2_DATA,
        "docs/large copy.bin": LARGE_DATA,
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
        "docs/large2 copy.bin" not in entries,
        "FAT32 checker: cancelled partial docs/large2 copy.bin is absent",
    )
    checks.ok("docs/sample.txt" in entries, "FAT32 checker: docs/sample.txt is present")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default="build/logs/m4h-gate")
    parser.add_argument("--png-prefix", default="build/screenshots/m4h-gate")
    parser.add_argument("--scratch", default="build/logs/m4h-scratch.img")
    parser.add_argument("--timeout", type=float, default=360.0)
    args = parser.parse_args()
    try:
        width, height = (int(part) for part in args.resolution.lower().split("x", 1))
    except ValueError:
        raise SystemExit(f"bad --resolution {args.resolution!r}")
    if (width, height) != (1280, 800):
        raise SystemExit("M4H gate uses fixed 1280x800 coordinates")
    if args.memory != "256M":
        raise SystemExit("M4H gate uses 256M")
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
    pngs: list[str] = []
    try:
        must_wait_after(driver, 0, "FORGEFRAME: m4c shell ready pid=", 100.0)
        must_wait_after(driver, 0, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
        time.sleep(0.6)

        # --- Terminal: launch from Start, built-ins, scrollback, clean close ---
        t_offset = launch_from_start(
            driver,
            g0,
            sx,
            sy,
            316,
            128,
            "Terminal",
            "FORGEFRAME: m4h terminal ready window=1 w=768 h=451",
            25.0,
        )
        tpid = window_owner(driver, t_offset, 256, 150, 768, 451)
        checks.ok(tpid is not None, "Terminal launched from Start created its 768x451 window at (256,150)")
        ready_match = re.search(
            r"FORGEFRAME: m4h terminal ready window=1 w=768 h=451 cols=(\d+) rows=(\d+) scale=100 font=yes",
            driver.log(),
        )
        checks.ok(ready_match is not None, "Terminal ready log reported columns, rows, scale and font")
        offset = mark(driver)
        click_c(driver, *TERMINAL_TITLE)
        must_wait_after(driver, offset, f"FORGEFRAME: m4b compositor click-focus owner={tpid} id=1", 8.0)
        checks.ok(True, "clicking the Terminal title bar focused it")
        for command in ("help", "echo hello", "dir /disk", "dir /disk/docs"):
            offset = mark(driver)
            m4i.send_text(guest, harness, command)
            m4i.tap_key(guest, harness, "ret")
            must_wait_after(driver, offset, f"FORGEFRAME: m4h terminal command={command}", 8.0)
            must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", 8.0)
            checks.ok(True, f"Terminal executed built-in command: {command}")
        time.sleep(0.15)
        offset = mark(driver)
        harness.key_tap("pgup", 0.06)
        must_wait_after(driver, offset, "FORGEFRAME: m4h terminal scroll offset=", 5.0)
        scroll_match = re.search(r"m4h terminal scroll offset=(\d+)", text_after(driver, offset))
        checks.ok(
            scroll_match is not None and int(scroll_match.group(1)) > 0,
            f"PageUp scrolled Terminal scrollback (offset={scroll_match.group(1) if scroll_match else '?'})",
        )
        offset = mark(driver)
        harness.key_tap("pgdn", 0.06)
        must_wait_after(driver, offset, "FORGEFRAME: m4h terminal scroll offset=0", 5.0)
        checks.ok(True, "PageDown returned Terminal scrollback to the live prompt")
        pngs.append(m4i.capture(driver, "terminal-builtins", args.image, width, height))
        checks.ok(os.path.isfile(pngs[-1]), "captured Terminal after built-in commands and scrollback")
        close_terminal(checks, driver, tpid, "Terminal")
        checks.ok(True, "Terminal closed cleanly through MSG_WINDOW_CLOSE")

        # --- Files: close during active copy, Cancel preserves, Close cleans ---
        offset = mark(driver)
        click_c(driver, g0["pin0"][0] + 20, g0["pin0"][1] + 20)
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 15.0)
        must_wait_after(
            driver, offset, f"FORGEFRAME: m4e files ready window=1 w={m4e.WIN_W} h={m4e.WIN_H} title=Files", 25.0
        )
        fpid = window_owner(driver, offset, 256, 150, 768, 451)
        checks.ok(fpid is not None, "Files created its 768x451 window at (256,150)")
        disk_entries = m4i.wait_files_listing(driver, offset, "/disk", 3, 30.0)
        checks.ok(set(disk_entries) == {"bin", "docs", "system"}, "/disk lists bin, docs and system")
        offset = mark(driver)
        m4i.double_click_files(driver, disk_entries["docs"][0])
        must_wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
        docs_entries = m4i.wait_files_listing(driver, offset, "/disk/docs", 3, 30.0)
        checks.ok(
            set(docs_entries) == {"large.bin", "large2.bin", "sample.txt"},
            "/disk/docs lists large.bin, large2.bin and sample.txt",
        )

        # First copy: close -> Cancel resumes and completes the copy.
        copy_offset = start_copy(driver, docs_entries["large.bin"][0], "large.bin", "large copy.bin")
        progress = wait_copy_progress(driver, copy_offset, "/disk/docs/large copy.bin", 65536, 20.0)
        checks.ok(progress is not None and progress >= 65536, f"large.bin copy reported progress (bytes={progress})")
        checks.ok(
            'copy-result dest="/disk/docs/large copy.bin"' not in text_after(driver, copy_offset),
            "large.bin copy was still running when the Files close button was clicked",
        )
        first_close_offset = mark(driver)
        t_close = time.monotonic()
        click_fast(driver, *FILES_CLOSE)
        must_wait_after(
            driver,
            first_close_offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner={fpid} id=1",
            8.0,
        )
        must_wait_after(driver, first_close_offset, "FORGEFRAME: m4e files close-request state=confirm-copy", 8.0)
        must_wait_after(
            driver,
            first_close_offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=client close-request=deferred owner={fpid} id=1",
            8.0,
        )
        checks.ok(True, "Files acknowledged the close request before prompting")
        checks.ok(
            'copy-result dest="/disk/docs/large copy.bin"' not in text_after(driver, copy_offset),
            "Files paused the running copy for the close confirmation",
        )
        pngs.append(m4i.capture(driver, "copy-close-confirm", args.image, width, height))
        checks.ok(os.path.isfile(pngs[-1]), "captured Files close confirmation during active copy")
        offset = mark(driver)
        click_c(driver, *m4e.CANCEL)
        must_wait_after(driver, offset, "FORGEFRAME: m4e files close-cancel state=copy-resumed", 8.0)
        checks.ok(True, "Cancel preserved the running copy")
        must_wait_after(
            driver,
            offset,
            'FORGEFRAME: m4e files copy-result dest="/disk/docs/large copy.bin" bytes=1048576 fsync=0 result=ok',
            30.0,
        )
        checks.ok(True, "resumed large.bin copy completed after Cancel")
        docs_entries = m4i.wait_files_listing(driver, copy_offset, "/disk/docs", 4, 30.0)
        checks.ok("large copy.bin" in docs_entries, "refreshed listing shows the completed large copy.bin")
        remaining = 5.6 - (time.monotonic() - t_close)
        if remaining > 0:
            time.sleep(remaining)
            guest.read_serial(0.05)
        checks.ok(
            "close-request=timeout" not in text_after(driver, first_close_offset)
            and f"window-destroy owner={fpid} " not in text_after(driver, first_close_offset),
            "Cancel kept Files alive past the 500-tick close deadline",
        )

        # Second copy: close -> Close removes the partial file and exits.
        copy_offset = start_copy(
            driver, docs_entries["large2.bin"][0], "large2.bin", "large2 copy.bin"
        )
        progress = wait_copy_progress(driver, copy_offset, "/disk/docs/large2 copy.bin", 65536, 20.0)
        checks.ok(
            progress is not None and progress >= 65536,
            f"large2.bin copy reported progress (bytes={progress})",
        )
        offset = mark(driver)
        click_fast(driver, *FILES_CLOSE)
        must_wait_after(driver, offset, "FORGEFRAME: m4e files close-request state=confirm-copy", 8.0)
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=client close-request=deferred owner={fpid} id=1",
            8.0,
        )
        confirm_offset = mark(driver)
        click_c(driver, *m4e.CONFIRM)
        must_wait_after(
            driver,
            confirm_offset,
            'FORGEFRAME: m4e files copy-cancel dest="/disk/docs/large2 copy.bin"',
            10.0,
        )
        must_wait_after(
            driver,
            confirm_offset,
            'FORGEFRAME: m4e files copy-cleanup dest="/disk/docs/large2 copy.bin" removed=yes code=0',
            10.0,
        )
        must_wait_after(driver, confirm_offset, "FORGEFRAME: m4e files close-confirm removed=yes", 10.0)
        checks.ok(True, "Close during copy removed the partial file")
        must_wait_after(driver, confirm_offset, "FORGEFRAME: m4e files close-now", 10.0)
        must_wait_after(driver, confirm_offset, "FORGEFRAME: m4e files window-destroy ret=0", 10.0)
        must_wait_after(
            driver, confirm_offset, f"FORGEFRAME: m4a compositor window-destroy owner={fpid} id=1", 10.0
        )
        must_wait_after(driver, confirm_offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Files", 10.0)
        checks.ok(
            'copy-result dest="/disk/docs/large2 copy.bin"' not in text_after(driver, copy_offset),
            "closed copy never reported completion",
        )
        check_teardown(checks, driver, confirm_offset, fpid, "Files")

        # --- Non-responsive client: bounded close timeout and fallback cleanup ---
        t_offset = launch_from_start(
            driver,
            g0,
            sx,
            sy,
            316,
            128,
            "Terminal",
            "FORGEFRAME: m4h terminal ready window=1 w=768 h=451",
            25.0,
        )
        tpid2 = window_owner(driver, t_offset, 256, 150, 768, 451)
        checks.ok(tpid2 is not None, "second Terminal launched from Start")
        offset = mark(driver)
        click_c(driver, *TERMINAL_TITLE)
        must_wait_after(driver, offset, f"FORGEFRAME: m4b compositor click-focus owner={tpid2} id=1", 8.0)
        offset = mark(driver)
        m4i.send_text(guest, harness, "silent")
        m4i.tap_key(guest, harness, "ret")
        must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command=silent", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4h silent ready window=1", 20.0)
        spid = window_owner(driver, offset, SILENT_X, SILENT_Y, SILENT_W, SILENT_H)
        checks.ok(spid is not None, "silent probe created its 240x140 window at (300,140)")
        must_wait_after(
            driver, offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Silent Probe", 10.0
        )
        checks.ok(True, "silent probe appeared on the taskbar")

        offset = mark(driver)
        click_fast(driver, *SILENT_CLOSE)
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner={spid} id=1",
            8.0,
        )
        t_sent = time.monotonic()
        must_wait_after(driver, offset, "FORGEFRAME: m4h silent ignore-close window=1", 8.0)
        checks.ok(True, "silent probe received MSG_WINDOW_CLOSE and deliberately ignored it")
        checks.ok(
            f"FORGEFRAME: m4a compositor window-destroy owner={spid} id=1" not in text_after(driver, offset),
            "silent window still existed right after the ignored close request",
        )
        # Prove the compositor keeps handling input while the deadline is pending.
        # (270,300) is inside the Terminal window but left of the silent probe.
        focus_offset = mark(driver)
        click_c(driver, 270, 300)
        must_wait_after(
            driver, focus_offset, f"FORGEFRAME: m4b compositor click-focus owner={tpid2} id=1", 5.0
        )
        checks.ok(True, "compositor handled focus input while the close timeout was pending")
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=timeout close-request=timeout owner={spid} id=1",
            9.5,
        )
        elapsed = time.monotonic() - t_sent
        checks.ok(
            3.0 <= elapsed <= 9.5,
            f"bounded close timeout fired after {elapsed:.2f}s (expected about 5s for 500 ticks)",
        )
        must_wait_after(
            driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={spid} id=1", 4.0
        )
        checks.ok(True, "fallback destroyed the silent window after the timeout")
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Silent Probe", 8.0)
        checks.ok(True, "shell removed the timed-out silent window from the taskbar")
        must_wait_after(driver, offset, "FORGEFRAME: m4h silent timed-exit", 10.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", 8.0)
        checks.ok(True, "silent probe exited cleanly and Terminal finished waiting for it")
        check_teardown(checks, driver, offset, spid, "silent probe")
        close_terminal(checks, driver, tpid2, "second Terminal")

        checks.ok("FORGEFRAME: PANIC" not in driver.log(), "no kernel panic in serial log")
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
        f"\nM4H gate: {checks.passed} passed, {checks.failures} failed",
        flush=True,
    )
    print("Screenshots:", ", ".join(pngs), flush=True)
    if checks.failures != 0:
        print("M4H GATE: FAIL", flush=True)
        return 1
    print("ALL M4H CHECKS PASSED", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
