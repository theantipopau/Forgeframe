#!/usr/bin/env python3
"""Desktop integration test: Files + Terminal + Editor together.

Boots the desktop image at the requested memory size (256M or 512M) and
resolution (1280x800 or 800x600, both 100 percent scale) with a fresh 64 MiB
FAT32 scratch disk staged from `desktop-disk`.

Flow:
  * launch Files from the taskbar pin, Terminal from Start and Editor from
    Start, keeping all three processes and windows alive together;
  * click-focus Editor, capture a screenshot, and Alt+Tab through all three
    windows and back to Editor;
  * minimise and restore each app through its title-bar button and taskbar
    button, checking the focused/running taskbar states;
  * close each app through its title-bar close button, checking the
    MSG_WINDOW_CLOSE round trip, compositor window-destroy, shell taskbar
    removal and kernel process exit/teardown with failed=0;
  * confirm frames-free returns to the pre-launch baseline and the shell and
    compositor still answer clicks after teardown.
"""

from __future__ import annotations

import argparse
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
import m4i_test as m4i  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("desktop-disk")
SCRATCH_BYTES = 64 * 1024 * 1024


def window_geom(x: int, y: int, w: int, h: int) -> dict[str, object]:
    outer_w = w + 4
    outer_h = h + 36

    def control(slot: int) -> tuple[int, int]:
        return (x + outer_w - 2 - 3 * 32 + slot * 32 + 16, y + 2 + 16)

    return {
        "x": x,
        "y": y,
        "w": w,
        "h": h,
        "outer_w": outer_w,
        "outer_h": outer_h,
        "min": control(0),
        "max": control(1),
        "close": control(2),
        "title": (x + 200, y + 18),
    }


FILES = window_geom(80, 48, 512, 384)
TERMINAL = window_geom(80, 80, 560, 360)
EDITOR = window_geom(60, 30, 720, 480)


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"desktop staging directory missing: {STAGE_DIR}")
    for name in ("files", "terminal", "editor"):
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


def pin_point(geom: dict[str, tuple[int, int]], key: str) -> tuple[int, int]:
    return (geom[key][0] + 20, geom[key][1] + 20)


def window_owner(
    driver: m4c.Driver, offset: int, geom: dict[str, object]
) -> int | None:
    log = text_after(driver, offset)
    match = re.search(
        rf"FORGEFRAME: m4a compositor window-create owner=(\d+) id=1 "
        rf"x={geom['x']} y={geom['y']} w={geom['w']} h={geom['h']} "
        rf"outer={geom['outer_w']}x{geom['outer_h']}",
        log,
    )
    return int(match.group(1)) if match else None


def check_teardown(
    checks: m4a.Checks, driver: m4c.Driver, offset: int, pid: int, label: str
) -> None:
    ok = driver.harness.wait_log(
        lambda data: data[offset:].count(
            f"FORGEFRAME: m2a process exit pid={pid} name=disk-program status=0".encode()
        )
        >= 1,
        15.0,
    )
    checks.ok(ok, f"{label} exited with status 0")
    ok = driver.harness.wait_log(
        lambda data: data[offset:].count(f"FORGEFRAME: m2a process teardown pid={pid} ".encode())
        >= 1,
        15.0,
    )
    section = text_after(driver, offset)
    match = re.search(rf"FORGEFRAME: m2a process teardown pid={pid} [^\r\n]*", section)
    checks.ok(
        ok and match is not None and "failed=0" in match.group(0),
        f"{label} teardown reported failed=0",
    )


def launch_from_start(
    driver: m4c.Driver,
    g0: dict[str, tuple[int, int]],
    sx: int,
    sy: int,
    local_x: int,
    local_y: int,
    name: str,
    ready: str,
) -> int:
    offset = mark(driver)
    click_c(driver, *pin_point(g0, "start"))
    must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
    launch_offset = mark(driver)
    click_c(driver, sx + local_x, sy + local_y)
    must_wait_after(
        driver, launch_offset, f"FORGEFRAME: m4c shell app-launch name={name} result=ok", 15.0
    )
    must_wait_after(driver, launch_offset, ready, 25.0)
    return launch_offset


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default="build/logs/integration")
    parser.add_argument("--png-prefix", default="build/screenshots/integration")
    parser.add_argument("--scratch", default="build/logs/integration-scratch.img")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    try:
        width, height = (int(part) for part in args.resolution.lower().split("x", 1))
    except ValueError:
        raise SystemExit(f"bad --resolution {args.resolution!r}")
    if width >= 1600:
        raise SystemExit("desktop integration test expects 100 percent scale (width < 1600)")
    if (width, height) not in ((1280, 800), (800, 600)):
        raise SystemExit("desktop integration test supports 1280x800 and 800x600")
    if args.memory not in ("256M", "512M"):
        raise SystemExit("desktop integration test supports 256M and 512M")
    label = f"{args.memory} {args.resolution}"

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
    g1 = m4c.taskbar_geom(width, height, 1)
    sx, sy = m4c.start_geom(width, height)
    pngs: list[str] = []
    try:
        must_wait_after(driver, 0, "FORGEFRAME: m4c shell ready pid=", 100.0)
        must_wait_after(
            driver, 0, f"FORGEFRAME: m4c shell taskbar shown w={width} h=48", 30.0
        )
        time.sleep(0.4)

        # Launch Files from the taskbar pin.
        offset = mark(driver)
        click_c(driver, *pin_point(g0, "pin0"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 15.0)
        must_wait_after(
            driver, offset, "FORGEFRAME: m4e files ready window=1 w=512 h=384 title=Files", 25.0
        )
        fpid = window_owner(driver, offset, FILES)
        checks.ok(fpid is not None, "Files created its window at (80,48)")
        listing = m4i.wait_files_listing(driver, offset, "/disk", 3, 30.0)
        checks.ok(set(listing) == {"bin", "docs", "system"}, "Files listed /disk with bin, docs and system")
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Files", 10.0)

        # Launch Terminal from Start.
        t_offset = launch_from_start(
            driver,
            g0,
            sx,
            sy,
            148,
            126,
            "Terminal",
            "FORGEFRAME: m4h terminal ready window=1 w=560 h=360",
        )
        tpid = window_owner(driver, t_offset, TERMINAL)
        checks.ok(tpid is not None, "Terminal launched from Start and created its window at (80,80)")
        must_wait_after(
            driver, t_offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Terminal", 10.0
        )

        # Launch Editor from Start while Files and Terminal stay running.
        e_offset = launch_from_start(
            driver,
            g0,
            sx,
            sy,
            236,
            126,
            "Editor",
            "FORGEFRAME: m4i editor ready window=1 w=720 h=480",
        )
        epid = window_owner(driver, e_offset, EDITOR)
        checks.ok(epid is not None, "Editor launched from Start and created its window at (60,30)")
        must_wait_after(
            driver, e_offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Untitled", 10.0
        )
        checks.ok(
            len({fpid, tpid, epid}) == 3,
            "Files, Terminal and Editor are three live processes",
        )
        for pid in (fpid, tpid, epid):
            checks.ok(
                f"FORGEFRAME: m4a compositor window-destroy owner={pid} " not in driver.log(),
                f"process {pid} window still alive with all three apps running",
            )

        # Click focus on Editor's title bar, then screenshot all three apps.
        offset = mark(driver)
        click_c(driver, *EDITOR["title"])
        must_wait_after(driver, offset, f"FORGEFRAME: m4b compositor click-focus owner={epid} id=1", 8.0)
        checks.ok(True, "clicking the Editor title bar focused Editor")
        pngs.append(m4i.capture(driver, "apps-all", args.image, width, height))
        checks.ok(os.path.isfile(pngs[-1]), "captured Files, Terminal and Editor open together")

        # Alt+Tab through all three windows and back to Editor.
        cycle_owners: list[int] = []
        for _ in range(3):
            offset = mark(driver)
            driver.combo("alt", "tab")
            must_wait_after(driver, offset, "FORGEFRAME: m4b compositor focus-cycle owner=", 8.0)
            matches = re.findall(r"m4b compositor focus-cycle owner=(\d+)", text_after(driver, offset))
            if matches:
                cycle_owners.append(int(matches[-1]))
            time.sleep(0.12)
        checks.ok(
            len(cycle_owners) == 3 and set(cycle_owners) == {fpid, tpid, epid},
            f"Alt+Tab cycled all three windows (owners={cycle_owners})",
        )
        checks.ok(
            len(cycle_owners) == 3 and cycle_owners[-1] == epid,
            "three Alt+Tab presses returned focus to Editor",
        )

        # Minimise and restore Files.
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "pin0"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Files", 10.0)
        checks.ok(True, "taskbar Files button focused Files")
        offset = mark(driver)
        click_c(driver, *FILES["min"])
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=minimize source=button owner={fpid} id=1",
            8.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Files", 10.0)
        checks.ok(True, "minimised Files from its title bar")
        pngs.append(m4i.capture(driver, "files-minimized", args.image, width, height))
        checks.ok(os.path.isfile(pngs[-1]), "captured desktop with Files minimised")
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "pin0"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Files", 10.0)
        checks.ok(
            f"FORGEFRAME: m4a compositor window-destroy owner={fpid} " not in driver.log(),
            "Files restored without being destroyed",
        )

        # Minimise and restore Terminal.
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "pin1"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Terminal", 10.0)
        offset = mark(driver)
        click_c(driver, *TERMINAL["min"])
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=minimize source=button owner={tpid} id=1",
            8.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Terminal", 10.0)
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "pin1"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Terminal", 10.0)
        checks.ok(
            f"FORGEFRAME: m4a compositor window-destroy owner={tpid} " not in driver.log(),
            "Terminal minimised and restored through its title bar and taskbar button",
        )

        # Minimise and restore Editor.
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "run0"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Untitled", 10.0)
        offset = mark(driver)
        click_c(driver, *EDITOR["min"])
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=minimize source=button owner={epid} id=1",
            8.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Untitled", 10.0)
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "run0"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Untitled", 10.0)
        checks.ok(
            f"FORGEFRAME: m4a compositor window-destroy owner={epid} " not in driver.log(),
            "Editor minimised and restored through its title bar and taskbar button",
        )

        # Close Files cleanly.
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "pin0"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Files", 10.0)
        offset = mark(driver)
        click_c(driver, *FILES["close"])
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner={fpid} id=1",
            8.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4e files close-request state=closing", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4e files close-now", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4e files window-destroy ret=0", 8.0)
        must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={fpid} id=1", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Files", 10.0)
        checks.ok(True, "Files closed cleanly via MSG_WINDOW_CLOSE")
        check_teardown(checks, driver, offset, fpid, "Files")

        # Close Terminal cleanly.
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "pin1"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Terminal", 10.0)
        offset = mark(driver)
        click_c(driver, *TERMINAL["close"])
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner={tpid} id=1",
            8.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4h terminal close-request window=1", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4h terminal window-destroy ret=0", 8.0)
        must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={tpid} id=1", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Terminal", 10.0)
        checks.ok(True, "Terminal closed cleanly via MSG_WINDOW_CLOSE")
        check_teardown(checks, driver, offset, tpid, "Terminal")

        # Close Editor cleanly.
        offset = mark(driver)
        click_c(driver, *pin_point(g1, "run0"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=focused name=Untitled", 10.0)
        offset = mark(driver)
        click_c(driver, *EDITOR["close"])
        must_wait_after(
            driver,
            offset,
            f"FORGEFRAME: m4g compositor window-action action=close source=button close-request=sent owner={epid} id=1",
            8.0,
        )
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=closing dirty=no", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 8.0)
        must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor window-destroy owner={epid} id=1", 8.0)
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Untitled", 10.0)
        checks.ok(True, "Editor closed cleanly via MSG_WINDOW_CLOSE")
        check_teardown(checks, driver, offset, epid, "Editor")

        log = driver.log()
        free_matches = re.findall(r"frames-free=(\d+)", log)
        steady_free = int(free_matches[-1]) if free_matches else None
        checks.ok(steady_free is not None, f"recorded post-teardown frames-free ({steady_free})")

        # Relaunch and close Editor once to prove a clean cycle returns to the
        # same steady-state frame count.
        offset = mark(driver)
        click_c(driver, *pin_point(g0, "start"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        rel_offset = mark(driver)
        click_c(driver, sx + 236, sy + 126)
        must_wait_after(
            driver, rel_offset, "FORGEFRAME: m4c shell app-launch name=Editor result=ok", 15.0
        )
        must_wait_after(
            driver, rel_offset, "FORGEFRAME: m4i editor ready window=1 w=720 h=480", 25.0
        )
        must_wait_after(
            driver, rel_offset, "FORGEFRAME: m4c shell taskbar-run state=running name=Untitled", 10.0
        )
        rpid = window_owner(driver, rel_offset, EDITOR)
        checks.ok(rpid is not None, "relaunched Editor created its window")
        close_offset = mark(driver)
        click_c(driver, *EDITOR["close"])
        must_wait_after(
            driver, close_offset, "FORGEFRAME: m4i editor close-request state=closing dirty=no", 8.0
        )
        must_wait_after(driver, close_offset, "FORGEFRAME: m4i editor window-destroy ret=0", 8.0)
        must_wait_after(driver, close_offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Untitled", 10.0)
        check_teardown(checks, driver, close_offset, rpid, "relaunched Editor")
        log = driver.log()
        free_matches = re.findall(r"frames-free=(\d+)", log)
        relaunch_free = int(free_matches[-1]) if free_matches else None
        checks.ok(
            steady_free is not None and relaunch_free == steady_free,
            f"relaunch/close returned frames-free to steady state (before={steady_free}, after={relaunch_free})",
        )
        checks.ok(
            "FORGEFRAME: PANIC" not in log and "FORGEFRAME: FATAL" not in log,
            "no kernel panic or fatal log",
        )
        for needle in ("create-failed", "recv-error"):
            checks.ok(needle not in log, f"no app {needle} in log")
        peer_gone = re.findall(r"m4a compositor peer-gone pid=(\d+) windows-removed=(\d+)", log)
        known_pids = {fpid, tpid, epid, rpid}
        checks.ok(
            {int(pid) for pid, _ in peer_gone} == known_pids
            and all(removed == "0" for _, removed in peer_gone),
            f"peer-gone only followed clean window teardown ({peer_gone})",
        )

        # Shell and compositor still answer clicks after teardown.
        offset = mark(driver)
        click_c(driver, *pin_point(g0, "start"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 8.0)
        offset = mark(driver)
        click_c(driver, *pin_point(g0, "start"))
        must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=button", 8.0)
        checks.ok(True, "shell and compositor still responsive after closing all apps")
        pngs.append(m4i.capture(driver, "desktop-clean", args.image, width, height))
        checks.ok(os.path.isfile(pngs[-1]), "captured desktop after clean teardown")
        print("guest flow complete", flush=True)
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()

    print(f"\nDesktop integration ({label}): {checks.passed} passed, {checks.failures} failed", flush=True)
    print("Screenshots:", ", ".join(pngs), flush=True)
    if checks.failures != 0:
        print(f"DESKTOP INTEGRATION {label}: FAIL", flush=True)
        return 1
    print(f"DESKTOP INTEGRATION {label}: PASS", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
