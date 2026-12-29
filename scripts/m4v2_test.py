#!/usr/bin/env python3
"""M4V-2 motion and icons gate (targeted).

Runs:
  * host checks: FFICON2 fixtures/decoder, FFICON1/icon check, native
    wallpaper check;
  * a 1920x1080 125% desktop session: FFICON2 seal/read-only load, native
    wallpaper, blur cache report, AA cursor, Start flyout animation frames,
    input snap/cancel, Files open animation and idle zero-copy check;
  * a reduced-motion desktop session: no animation runs at all;
  * the existing M4V enablers gate for the 10 s idle timer IRQ figure and the
    2560x1440 desktop profile for the native 1440p wallpaper.

Exit status: 0 pass, 1 fail.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4f_test as m4f  # noqa: E402
import m4i_test as m4i  # noqa: E402
import m4v2_screenshots as shots  # noqa: E402

FAT32_IMAGE = shots.FAT32_IMAGE
W, H, SCALE = shots.W, shots.H, shots.SCALE


def build_scratch(path: str, theme: str, reduced: bool, bad_icon: bool = False) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    extra = tempfile.mkdtemp(prefix="m4v2-test-")
    merged = None
    try:
        os.makedirs(os.path.join(extra, "etc"))
        with open(os.path.join(extra, "etc", "settings.cfg"), "w", encoding="utf-8") as handle:
            handle.write(f"theme={theme}\naccent=#4c9aff\nwallpaper=default\n")
            if reduced:
                handle.write("reduced-motion=on\n")
        stage = shots.STAGE_DIR
        if bad_icon:
            merged = tempfile.mkdtemp(prefix="m4v2-stage-")
            shutil.copytree(shots.STAGE_DIR, merged, dirs_exist_ok=True)
            shutil.copyfile(
                os.path.join(ROOT, "assets", "icons", "fficon2-fixtures", "bad-magic.bin"),
                os.path.join(merged, "system", "icons", "forgeframe-icons-125.fficon"),
            )
            stage = merged
        subprocess.run(
            [
                sys.executable,
                FAT32_IMAGE,
                "--minimal",
                "--out",
                path,
                "--add-dir",
                stage,
                "--add-dir",
                extra,
            ],
            check=True,
            stdout=subprocess.DEVNULL,
        )
    finally:
        shutil.rmtree(extra, ignore_errors=True)
        if merged:
            shutil.rmtree(merged, ignore_errors=True)


def boot_session(run_dir: str, name: str, reduced: bool, bad_icon: bool = False):
    os.makedirs(run_dir, exist_ok=True)
    image = shots.build_scale_image(run_dir)
    png_dir = os.path.join(run_dir, name)
    os.makedirs(png_dir, exist_ok=True)
    scratch = os.path.join(run_dir, f"{name}.img")
    log_path = os.path.join(run_dir, f"{name}.log")
    build_scratch(scratch, "dark", reduced, bad_icon)
    guest = m4a.Guest(
        image,
        "256M",
        300.0,
        log_path,
        test_exit=False,
        resolution=(W, H),
        virtio_blk_disk=scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, png_dir)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 120.0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
    m4i.must_wait(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
    m4i.must_wait(driver, "FORGEFRAME: m4a compositor idle", 40.0)
    time.sleep(0.6)
    return image, scratch, log_path, guest, harness, driver


def log_text(guest) -> str:
    return bytes(guest.serial_bytes).decode("utf-8", "replace")


def check_host(checks: m4a.Checks) -> dict:
    figures: dict = {}
    for label, args in (
        ("FFICON2", ["icon_ff2_check.py"]),
        ("icons", ["icon_check.py"]),
        ("wallpaper", ["wallpaper_asset.py", "--check"]),
    ):
        proc = subprocess.run(
            [sys.executable, os.path.join(HERE, args[0])] + args[1:],
            capture_output=True,
            text=True,
        )
        checks.ok(proc.returncode == 0, f"host {label} check passes")
        for line in proc.stdout.splitlines():
            if "CHECK: PASS" in line:
                print(f"  {line}")
    return figures


def run_normal(checks: m4a.Checks, run_dir: str) -> dict:
    figures: dict = {}
    _, _, _, guest, harness, driver = boot_session(run_dir, "normal", False)
    try:
        text = log_text(guest)
        checks.ok(
            "FORGEFRAME: m4v2 compositor motion mode=full frame-us=16666 reduced-motion=off"
            in text,
            "compositor motion mode full at 60 Hz token",
        )
        icons = re.search(
            r"FORGEFRAME: m4v2 compositor ui-icons path=\S+ scale=125 status=ok "
            r"reason=ok source=shm bytes=(\d+) icons=(\d+) glyphs=(\d+) pages=\d+ "
            r"shm-handle=\d+ seal=ok writable-map=unmapped",
            text,
        )
        checks.ok(icons is not None, "compositor FFICON2 icons loaded from sealed read-only shm")
        if icons:
            figures["icon_bytes"] = int(icons.group(1))
            checks.ok(
                icons.group(2) == "29" and int(icons.group(3)) > 0,
                f"FFICON2 atlas has 29 icons and {icons.group(3)} glyphs",
            )
        app_icons = re.findall(
            r"FORGEFRAME: m4v2 ui-icons path=\S+ scale=125 status=ok reason=ok "
            r"source=shm-ro bytes=\d+ icons=29 glyphs=\d+ pages=\d+ handle=\d+",
            text,
        )
        checks.ok(len(app_icons) >= 2, f"shell and Files load FFICON2 read-only ({len(app_icons)} loads)")
        checks.ok(
            "FORGEFRAME: m4g compositor wallpaper source=svg theme=dark size=1920x1080 cached=yes"
            in text
            and "native=1920x1080" in text,
            "compositor uses native 1920x1080 wallpaper",
        )
        blur = re.search(
            r"FORGEFRAME: m4v2 compositor blur-cache theme=dark cells=(\d+)x(\d+) "
            r"bytes=(\d+) reserved=(\d+) upsample=bilinear dither=bayer4x4",
            text,
        )
        checks.ok(blur is not None, "blur cache reports bilinear upsample and Bayer dithering")
        if blur:
            figures["blur_cells"] = f"{blur.group(1)}x{blur.group(2)}"
            figures["blur_bytes"] = int(blur.group(3))
            figures["blur_reserved"] = int(blur.group(4))
            checks.ok(
                int(blur.group(3)) == int(blur.group(1)) * int(blur.group(2)) * 2,
                f"blur cache bytes = {blur.group(3)} ({blur.group(1)}x{blur.group(2)} RGB565)",
            )
        checks.ok(
            "FORGEFRAME: m4v2 compositor cursor aa=yes shadow=soft w=12 h=18 damage=20x26"
            in text,
            "anti-aliased cursor with soft shadow uses 20x26 damage rect",
        )

                # Idle zero copy: no frame is copied while the desktop is idle.
        idle_frames = len(re.findall(r"FORGEFRAME: m4a compositor frame=", text))
        time.sleep(1.5)
        idle_text = log_text(guest)
        idle_new_frames = len(re.findall(r"FORGEFRAME: m4a compositor frame=", idle_text)) - idle_frames
        checks.ok(idle_new_frames == 0, f"idle desktop copied 0 pixels (new frames={idle_new_frames})")
        checks.ok(
            "m4v2 compositor motion-present" not in idle_text,
            "idle desktop has no animation frames",
        )

        g = m4f.taskbar_geom(W, H, SCALE, 0)
        # Start slide-in animation: collect motion-present dt figures.
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + m4f.p(20, SCALE), g["start"][1] + m4f.p(20, SCALE))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4v2 compositor motion-end kind=flyout-show", 20.0)
        time.sleep(0.3)
        motion = log_text(guest)[offset:]
        start = re.search(
            r"motion-start kind=flyout-show owner=\d+ id=\d+ dur-us=(\d+) curve=enter", motion
        )
        checks.ok(start is not None, "Start flyout starts a slide-in animation")
        dts = [int(v) for v in re.findall(r"motion-present frame=\d+ dt-us=(\d+)", motion)]
        checks.ok(len(dts) >= 1, f"Start animation logged {len(dts)} frame-interval figures {dts}")
        if dts:
            figures["start_frame_dt_us"] = dts
            checks.ok(max(dts) < 2_000_000, f"Start frame intervals are bounded (max={max(dts)} us, TCG)")

        m4i.tap_key(guest, harness, "esc")
        m4i.must_wait(driver, "FORGEFRAME: m4c shell start-close reason=escape", 10.0)
        time.sleep(0.3)

        # Input snap: click Start then immediately press Esc while the
        # animation is running; the animation snaps and Esc is not delayed.
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + m4f.p(20, SCALE), g["start"][1] + m4f.p(20, SCALE))
        m4i.tap_key(guest, harness, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=escape", 10.0)
        snap_text = log_text(guest)[offset:]
        checks.ok(
            "FORGEFRAME: m4v2 compositor motion-snap reason=input" in snap_text,
            "new input snaps the running animation before handling",
        )
        checks.ok(
            "FORGEFRAME: m4v2 compositor motion-start kind=flyout-show" in snap_text,
            "Start animation started before input cancelled it",
        )
        time.sleep(0.3)

        # Files open animation and FFICON2 app load.
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["pin0"][0] + m4f.p(20, SCALE), g["pin0"][1] + m4f.p(20, SCALE))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1", 30.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4v2 compositor motion-start kind=open", 20.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4v2 compositor motion-end kind=open", 20.0)
        # M4V-1D shared icons: Files logs its read-only FFICON2 map after the
        # first listing, so wait for that line before reading files_text.
        m4i.must_wait_after(
            driver,
            offset,
            "FORGEFRAME: m4v2 ui-icons path=/disk/system/icons/forgeframe-icons-125.fficon "
            "scale=125 status=ok reason=ok source=shm-ro",
            20.0,
        )
        time.sleep(0.4)
        files_text = log_text(guest)[offset:]
        checks.ok(
            "FORGEFRAME: m4v2 ui-icons" in files_text and "status=ok" in files_text,
            "Files loads the FFICON2 atlas read-only",
        )
        dts_open = [int(v) for v in re.findall(r"motion-present frame=\d+ dt-us=(\d+)", files_text)]
        figures["open_frame_dt_us"] = dts_open
        checks.ok(len(dts_open) >= 1, f"Files open logged frame-interval figures {dts_open}")

        # Cursor movement with damage tracking.
        driver.move(900, 500)
        time.sleep(0.2)
        checks.ok(
            "FORGEFRAME: m4b compositor cursor x=" in log_text(guest),
            "cursor movement logged with damage-tracked redraw",
        )
        checks.ok("FORGEFRAME: FATAL" not in log_text(guest), "no kernel FATAL in desktop log")
    finally:
        try:
            with open(run_dir + "/normal.log", "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()
    return figures


def run_reduced(checks: m4a.Checks, run_dir: str) -> None:
    image, _, _, guest, harness, driver = boot_session(run_dir, "reduced", True)
    try:
        text = log_text(guest)
        checks.ok(
            "FORGEFRAME: m4v2 compositor motion mode=reduced frame-us=16666 reduced-motion=on"
            in text,
            "reduced-motion setting reaches the compositor",
        )
        g = m4f.taskbar_geom(W, H, SCALE, 0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + m4f.p(20, SCALE), g["start"][1] + m4f.p(20, SCALE))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        time.sleep(0.5)
        reduced_text = log_text(guest)[offset:]
        checks.ok(
            "FORGEFRAME: m4v2 compositor motion-start" not in reduced_text,
            "reduced motion starts no animation for Start",
        )
        checks.ok(
            "FORGEFRAME: m4v2 compositor motion-present" not in reduced_text,
            "reduced motion renders no animation frames",
        )
        # Start still shows its final state without animation.
        png, _, _, _ = driver.capture("reduced-start", image, W, H)
        checks.ok(bool(png) and os.path.isfile(png), "reduced-motion Start renders final frame")
        m4i.tap_key(guest, harness, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=escape", 10.0)
    finally:
        try:
            with open(run_dir + "/reduced.log", "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def run_fallback(checks: m4a.Checks, run_dir: str) -> None:
    _, _, _, guest, _, _ = boot_session(run_dir, "fallback", False, True)
    try:
        text = log_text(guest)
        comp = re.search(
            r"FORGEFRAME: m4v2 compositor ui-icons .* status=fallback reason=(bad-magic) "
            r"source=embedded-ff1",
            text,
        )
        checks.ok(comp is not None, "compositor rejects malformed FFICON2 blob and falls back to embedded FFICON1")
        app = re.findall(
            r"FORGEFRAME: m4v2 ui-icons .* status=fallback reason=ui-icons-invalid source=embedded-ff1",
            text,
        )
        checks.ok(len(app) >= 1, f"apps receive embedded-ff1 fallback after malformed blob ({len(app)} loads)")
    finally:
        guest.close()


def run_subgate(checks: m4a.Checks, label: str, args: list[str], expect: str) -> None:
    proc = subprocess.run(
        [sys.executable, os.path.join(HERE, args[0])] + args[1:],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    out = proc.stdout + proc.stderr
    checks.ok(proc.returncode == 0 and expect in out, f"{label} passes")
    for line in out.splitlines():
        if "idle" in line.lower() or "timer" in line.lower() or "pass" in line.lower():
            print(f"  {line}")


def run_m4v_enablers(checks: m4a.Checks) -> None:
    for option in ("--m4v-enablers-gate", "--desktop-1440p"):
        subprocess.run(["bash", "./scripts/build.sh", option], cwd=ROOT, check=True, stdout=subprocess.DEVNULL)
    run_dir = os.path.join(ROOT, "build", "logs", "m4v2-gate")
    os.makedirs(run_dir, exist_ok=True)
    run_subgate(
        checks,
        "M4V enablers gate (idle timer IRQ)",
        [
            "m4_enablers_test.py",
            "--mode",
            "gate",
            "--image",
            "build/forgeframe-test-m4v-enablers.img",
            "--log-prefix",
            "build/logs/m4v2-gate/enablers",
            "--png-prefix",
            "build/logs/m4v2-gate/enablers-png",
        ],
        "idle desktop used",
    )
    run_subgate(
        checks,
        "M4V 2560x1440 desktop profile",
        [
            "m4_enablers_test.py",
            "--mode",
            "desktop-1440p",
            "--desktop-1440p",
            "build/forgeframe-desktop-1440p.img",
            "--log-prefix",
            "build/logs/m4v2-gate/enablers-1440",
            "--png-prefix",
            "build/logs/m4v2-gate/enablers-1440-png",
        ],
        "2560x1440",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--skip-subgates", action="store_true")
    args = parser.parse_args()
    checks = m4a.Checks()
    run_dir = os.path.join(ROOT, "build", "logs", "m4v2-gate")
    print("== M4V-2 host checks: FFICON2, icons, native wallpapers ==")
    check_host(checks)
    print("== M4V-2 desktop 1920x1080 125%: motion, icons, cursor, blur ==")
    figures = run_normal(checks, run_dir)
    print("== M4V-2 reduced-motion desktop ==")
    run_reduced(checks, run_dir)
    print("== M4V-2 malformed FFICON2 fallback ==")
    run_fallback(checks, run_dir)
    if not args.skip_subgates:
        print("== M4V-2 idle timer IRQ and 2560x1440 native wallpaper ==")
        run_m4v_enablers(checks)
    for key, value in figures.items():
        print(f"  {key}: {value}")
    print(f"M4V-2 CHECK: {'PASS' if checks.failures == 0 else 'FAIL'} (passed={checks.passed} failed={checks.failures})")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
