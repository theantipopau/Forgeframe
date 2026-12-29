#!/usr/bin/env python3
"""M4V-1 UI font runtime gate: shared read-only font, probe, fallback.

Modes:
  valid    Desktop image with desktop-disk staged with the per-scale FFFONT2
           files. Requires the compositor to build one shared-memory object for
           the current scale (writable mapping unmapped, sealed with
           shm_seal_ro, seal=ok), passes the handle to shell, Files, Editor
           and Settings (each logs source=shm-ro and maps it read-only), opens
           shell, Files, Editor, Settings and Terminal, checks two apps render
           anti-aliased text from the same object, reports system-wide font
           memory, requires a writable shm_map of the font handle to be refused
           with -3, runs /disk/bin/m4v1-probe through Terminal and requires its
           write to the read-only mapping to fault (user-write-denied) while
           the other apps keep working.
  missing  Same staging without any forgeframe-sans font file. Requires the
           compositor and apps to log status=fallback reason=ui-font-missing
           source=console-font and a working console-font Files window.
  invalid  Same staging with a corrupted scale font (bad magic). Requires the
           compositor to log reason=font2-bad-magic and the apps to fall back
           with reason=ui-font-invalid.

Host parser and malformed-fixture checks are in scripts/ui_font_check.py.
"""

from __future__ import annotations

import argparse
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

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("desktop-disk")
SCRATCH_BYTES = 64 * 1024 * 1024
MANIFEST = os.path.join(ROOT, "build", "generated", "ui_font.txt")
SCALES_MANIFEST = os.path.join(ROOT, "build", "generated", "ui_font-scales.txt")


def scale_for_width(width: int) -> int:
    if width < 1600:
        return 100
    if width < 2240:
        return 125
    if width < 2880:
        return 150
    return 200


def read_manifest(path: str) -> dict[str, str]:
    data: dict[str, str] = {}
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            if "=" in line:
                key, value = line.strip().split("=", 1)
                data[key] = value
    return data


def scale_manifest(percent: int) -> dict[str, str]:
    data = read_manifest(SCALES_MANIFEST)
    prefix = f"scale.{percent}."
    out: dict[str, str] = {}
    for key, value in data.items():
        if key.startswith(prefix):
            out[key[len(prefix) :]] = value
    if not out:
        raise RuntimeError(f"no per-scale manifest data for {percent}%")
    return out


def full_font_pages() -> int:
    data = read_manifest(MANIFEST)
    size = int(data["bytes"])
    return (size + 4095) // 4096


def font_path(percent: int) -> str:
    return f"/disk/system/fonts/forgeframe-sans-{percent}.fffont"


def build_scratch(path: str, mode: str) -> None:
    stage = STAGE_DIR
    if not os.path.isdir(stage):
        raise RuntimeError(f"desktop staging directory missing: {stage}")
    if mode != "valid":
        stage = os.path.join(ROOT, "build", "user", f"m4v1-{mode}-disk")
        if os.path.exists(stage):
            shutil.rmtree(stage)
        shutil.copytree(STAGE_DIR, stage)
        fonts_dir = os.path.join(stage, "system", "fonts")
        removed = 0
        for name in sorted(os.listdir(fonts_dir)):
            if name.startswith("forgeframe-sans") and name.endswith(".fffont"):
                target = os.path.join(fonts_dir, name)
                if mode == "missing":
                    os.remove(target)
                    removed += 1
                else:
                    with open(target, "rb") as handle:
                        data = bytearray(handle.read())
                    if not data:
                        raise RuntimeError(f"empty font file: {target}")
                    data[0] ^= 0xFF
                    with open(target, "wb") as handle:
                        handle.write(data)
        if mode == "missing" and removed == 0:
            raise RuntimeError("no staged font files to remove")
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
            stage,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


def must_wait(driver: m4c.Driver, needle: str, timeout: float) -> None:
    if not driver.harness.wait_log(lambda data: needle.encode() in data, timeout):
        raise RuntimeError(f"marker not seen: {needle!r}\n--- log tail ---\n{driver.log()[-4000:]}")


def wait_regex(driver: m4c.Driver, pattern: str, timeout: float, offset: int = 0) -> re.Match:
    compiled = re.compile(pattern)

    def check(data: bytes) -> bool:
        return compiled.search(data.decode("utf-8", errors="replace")[offset:]) is not None

    if not driver.harness.wait_log(check, timeout):
        raise RuntimeError(f"pattern not seen: {pattern!r}\n--- log tail ---\n{driver.log()[-4000:]}")
    return compiled.search(driver.log()[offset:])


def app_font_pattern(prefix: str, scale: int, scale_info: dict[str, str], ok: bool, reason: str = "") -> str:
    bytes_value = scale_info["bytes"] if ok else "0"
    if ok:
        return (
            rf"FORGEFRAME: {prefix} ui-font path={re.escape(font_path(scale))} scale={scale} "
            rf"status=ok reason=ok source=shm-ro bytes={bytes_value} atlases={scale_info['atlases']} "
            rf"glyphs={scale_info['glyphs']} pages={scale_info['pages']} load-us=[0-9]+"
        )
    pages = "0"
    return (
        rf"FORGEFRAME: {prefix} ui-font path={re.escape(font_path(scale))} scale={scale} "
        rf"status=fallback reason={re.escape(reason)} source=console-font bytes={bytes_value} "
        rf"atlases=0 glyphs=0 pages={pages} load-us=[0-9]+"
    )


def font_app_logs(log: str, prefix: str) -> list[str]:
    needle = f"FORGEFRAME: {prefix} ui-font "
    return [line for line in log.splitlines() if needle in line]


def shm_ro_maps(log: str, pages: int) -> list[tuple[int, int]]:
    pattern = re.compile(
        rf"FORGEFRAME: m4a shm map pid=(\d+) handle=\d+ base=0x[0-9a-f]+ pages={pages} object=(\d+) perm=ro"
    )
    return [(int(pid), int(obj)) for pid, obj in pattern.findall(log)]


def run_terminal_command(driver: m4c.Driver, text: str) -> int:
    offset = m4i.mark(driver)
    m4i.send_text(driver.guest, driver.harness, text)
    m4i.tap_key(driver.guest, driver.harness, "ret")
    m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4h terminal command={text}", 10.0)
    return offset


def check_anti_aliased(pixels: bytes, width: int, x0: int, x1: int, y0: int, y1: int, minimum: int, label: str) -> int:
    colours: set[tuple[int, int, int]] = set()
    for y in range(y0, y1):
        row = y * width * 3
        for x in range(x0, x1):
            off = row + x * 3
            colours.add(tuple(pixels[off : off + 3]))
    if len(colours) < minimum:
        raise RuntimeError(f"{label} text area has only {len(colours)} colours (expected anti-aliased UI text)")
    print(f"pixel check: {label} text area colours={len(colours)} (anti-aliased UI font)", flush=True)
    return len(colours)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=("valid", "missing", "invalid"), required=True)
    parser.add_argument("--image", default=os.path.join(ROOT, "build", "forgeframe-desktop.img"))
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default=os.path.join(ROOT, "build", "logs", "m4v1"))
    parser.add_argument("--png-prefix", default=os.path.join(ROOT, "build", "screenshots", "m4v1"))
    parser.add_argument("--scratch", default=None)
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--capture", default=None, help="optional output PNG for the Files gate view")
    parser.add_argument("--no-pixel-check", action="store_true")
    args = parser.parse_args()

    width, height = (int(x) for x in args.resolution.lower().split("x"))
    scale = scale_for_width(width)
    scale_info = scale_manifest(scale)
    font_bytes = int(scale_info["bytes"])
    font_pages = int(scale_info["pages"])
    font_atlases = int(scale_info["atlases"])
    font_glyphs = int(scale_info["glyphs"])
    stick_pid = 0
    scratch = args.scratch or os.path.join(ROOT, "build", "logs", f"m4v1-{args.mode}-scratch.img")
    build_scratch(scratch, args.mode)
    log_path = f"{args.log_prefix}-{args.mode}.log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(args.png_prefix, exist_ok=True)

    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=scratch,
        rtc_base=None,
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

    threading.Thread(target=serial_logger, daemon=True).start()
    result = 1
    try:
        must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 120.0)
        must_wait(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
        must_wait(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
        time.sleep(0.8)
        g = m4c.taskbar_geom(width, height, 0)
        pin_files = (g["pin0"][0] + 20, g["pin0"][1] + 20)
        pin_terminal = (g["pin1"][0] + 20, g["pin1"][1] + 20)
        pin_settings = (g["pin2"][0] + 20, g["pin2"][1] + 20)

        if args.mode == "valid":
            wait_regex(
                driver,
                rf"FORGEFRAME: m4v1 compositor ui-font path={re.escape(font_path(scale))} scale={scale} "
                rf"status=ok reason=ok source=shm bytes={font_bytes} atlases={font_atlases} "
                rf"glyphs={font_glyphs} pages={font_pages} shm-handle=\d+ seal=ok "
                rf"writable-map=unmapped load-us=[0-9]+",
                30.0,
            )
            wait_regex(driver, app_font_pattern("m4c shell", scale, scale_info, True), 30.0)

            offset = len(guest.serial_bytes)
            m4i.click_c(driver, *pin_files)
            must_wait(driver, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
            wait_regex(driver, app_font_pattern("m4e files", scale, scale_info, True), 30.0)
            wait_regex(driver, r"FORGEFRAME: m4e files ready window=1 w=\d+ h=\d+ title=Files", 30.0)
            if not harness.wait_log(
                lambda d: b'FORGEFRAME: m4e files listing done path="/disk" count=3' in d[offset:],
                30.0,
            ):
                raise RuntimeError("Files did not list /disk with 3 entries")
            log = driver.log()
            root = m4i.parse_listing(log, "/disk")
            if set(root) != {"bin", "docs", "system"}:
                raise RuntimeError(f"/disk root mismatch: {sorted(root)}")

            if args.capture:
                driver.park(width, height)
                png, got_w, got_h, pixels = driver.capture("files-valid", args.image, width, height)
                if (got_w, got_h) != (width, height):
                    raise RuntimeError(f"capture size {got_w}x{got_h}")
                os.makedirs(os.path.dirname(os.path.abspath(args.capture)), exist_ok=True)
                if os.path.abspath(png) != os.path.abspath(args.capture):
                    shutil.copyfile(png, args.capture)
                if not args.no_pixel_check:
                    layouts = re.findall(
                        r"FORGEFRAME: m4f files layout scale=\d+ window=(\d+)x(\d+) at=(-?\d+),(-?\d+)",
                        driver.log(),
                    )
                    fw, fh, fx, fy = (int(v) for v in layouts[-1])
                    check_anti_aliased(
                        pixels,
                        width,
                        fx + 20,
                        min(fx + fw - 8, fx + 520),
                        fy + 44,
                        min(fy + fh - 8, fy + 420),
                        80,
                        "Files",
                    )
                print(f"captured {args.capture}", flush=True)

            # Open Editor from Files by opening /disk/docs/sample.txt.
            offset = len(guest.serial_bytes)
            m4i.double_click_files(driver, root["docs"][0])
            must_wait(driver, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
            if not harness.wait_log(
                lambda d: b'FORGEFRAME: m4e files listing done path="/disk/docs" count=3' in d[offset:],
                20.0,
            ):
                raise RuntimeError("Files did not list /disk/docs with 3 entries")
            docs = m4i.parse_listing(driver.log(), "/disk/docs")
            if "sample.txt" not in docs:
                raise RuntimeError(f"/disk/docs missing sample.txt: {sorted(docs)}")
            offset = len(guest.serial_bytes)
            m4i.double_click_files(driver, docs["sample.txt"][0])
            must_wait(
                driver,
                'FORGEFRAME: m4e files open path="/disk/docs/sample.txt" result=launched-editor',
                20.0,
            )
            wait_regex(driver, app_font_pattern("m4i editor", scale, scale_info, True), 30.0)
            must_wait(driver, "FORGEFRAME: m4i editor ready window=1", 20.0)

            # Open Settings and Terminal from Start. Editor is one unpinned
            # taskbar run, so the taskbar is shifted left by one run button.
            g_run = m4c.taskbar_geom(width, height, 1)
            sx, sy = m4c.start_geom(width, height)
            offset = len(guest.serial_bytes)
            m4i.click_c(driver, g_run["start"][0] + 20, g_run["start"][1] + 20)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
            m4i.click_c(driver, sx + 420 + 96, sy + 172 + 40)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Settings result=ok", 20.0)
            wait_regex(driver, app_font_pattern("m4k settings", scale, scale_info, True), 30.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 20.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=launch", 10.0)

            offset = len(guest.serial_bytes)
            m4i.click_c(driver, g_run["start"][0] + 20, g_run["start"][1] + 20)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
            m4i.click_c(driver, sx + 220 + 96, sy + 88 + 40)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 20.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1", 20.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=launch", 10.0)
            offset = len(guest.serial_bytes)
            m4i.click_c(driver, 400, 300)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)

            # Two apps (and the shell) render from one shared read-only object.
            log = driver.log()
            maps = shm_ro_maps(log, font_pages)
            pids = {pid for pid, _ in maps}
            objects = {obj for _, obj in maps}
            if len(objects) != 1:
                raise RuntimeError(f"expected one shared read-only font object, got {sorted(objects)}")
            font_object = next(iter(objects))
            if len(pids) < 4:
                raise RuntimeError(f"expected shell, Files, Editor and Settings to map the shared font, got pids {sorted(pids)}")
            for prefix in ("m4e files", "m4i editor", "m4k settings"):
                logs = font_app_logs(log, prefix)
                if not logs or "source=shm-ro" not in logs[-1]:
                    raise RuntimeError(f"missing shared-font app log for {prefix}")
            # M4V-2 motion gives the compositor (pid 2) its own anonymous
            # offscreen buffer; apps must not map a private font copy.
            comp = re.search(r"m2a process create pid=(\d+) name=compositor", log)
            comp_pid = comp.group(1) if comp else "2"
            anon_pids = set(re.findall(r"m4v anon map pid=(\d+)", log)) - {comp_pid}
            if anon_pids:
                raise RuntimeError(
                    f"an app still maps a private anonymous font copy (pids {sorted(anon_pids)})"
                )
            create_pattern = re.compile(
                rf"FORGEFRAME: m4a shm create pid=\d+ handle=\d+ pages={font_pages} bytes={font_pages * 4096}\b"
            )
            creates = create_pattern.findall(log)
            if len(creates) != 1:
                raise RuntimeError(f"expected one font shared object create, got {len(creates)}")
            old_pages = full_font_pages()
            old_per_app = old_pages * 4096
            shared_bytes = font_pages * 4096
            print(
                f"M4V1 FONT MEMORY scale={scale} shared_pages={font_pages} shared_object_bytes={shared_bytes} "
                f"shared_physical_bytes={shared_bytes} mapped_ro_processes={len(pids)} "
                f"mapped_ro_pids={','.join(str(p) for p in sorted(pids))} mapped_virtual_bytes={len(pids) * shared_bytes} "
                f"old_per_app_pages={old_pages} old_per_app_bytes={old_per_app} "
                f"old_four_apps_bytes={old_per_app * 4} terminal_private_bytes=0",
                flush=True,
            )

            # Read-only write probe through Terminal.
            offset = run_terminal_command(driver, "m4v1-probe")
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-start pid=", 10.0)
            start_line = driver.log()[offset:]
            match = re.search(r"job-start pid=(\d+) path=/disk/bin/m4v1-probe", start_line)
            if not match:
                raise RuntimeError(f"probe job-start missing\n{start_line[-1500:]}")
            probe_pid = int(match.group(1))
            m4i.must_wait_after(
                driver,
                offset,
                'FORGEFRAME: m4v1 probe rendered text="bin docs system" status=ok source=shm-ro',
                15.0,
            )
            wait_regex(
                driver,
                rf"FORGEFRAME: m4v1 probe writable-map handle=\d+ ret=-3\r?\n",
                10.0,
            )
            wait_regex(
                driver,
                rf"FORGEFRAME: m4a shm map refused pid={probe_pid} handle=\d+ object={font_object} "
                rf"reason=sealed ret=-3",
                10.0,
            )
            if args.capture and not args.no_pixel_check:
                time.sleep(0.3)
                driver.park(width, height)
                _, got_w, got_h, pixels = driver.capture("probe-valid", args.image, width, height)
                if (got_w, got_h) != (width, height):
                    raise RuntimeError(f"probe capture size {got_w}x{got_h}")
                check_anti_aliased(pixels, width, 310, 535, 175, 230, 25, "Probe")
            m4i.click_c(driver, 350, 200)
            m4i.tap_key(driver.guest, driver.harness, "a")
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4v1 probe write-attempt", 10.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4v1 probe write-attempt pid=", 10.0)
            wait_regex(
                driver,
                rf"FORGEFRAME: m2a user fault pid={probe_pid} kind=page-fault vector=14 error=0x[0-9a-f]+ "
                rf"rip=0x[0-9a-f]+ address=0x[0-9a-f]+ address-source=cr2 reason=user-write-denied cs=0x[0-9a-f]+",
                10.0,
            )
            wait_regex(
                driver,
                rf"FORGEFRAME: m2a process killed pid={probe_pid} name=\S+ reason=user-write-denied",
                10.0,
            )
            m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4a compositor peer-gone pid={probe_pid} windows-removed=1", 10.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", 10.0)
            log = driver.log()
            probe_maps = [obj for pid, obj in shm_ro_maps(log, font_pages) if pid == probe_pid]
            if probe_maps != [font_object]:
                raise RuntimeError(f"probe did not map the shared font object read-only: {probe_maps}")
            if "write-survived" in log:
                raise RuntimeError("probe write to the read-only font mapping did not fault")
            killed_pids = re.findall(r"FORGEFRAME: m2a process killed pid=(\d+) ", log)
            if set(killed_pids) != {str(probe_pid)}:
                raise RuntimeError(f"fault containment broken, killed pids: {killed_pids}")
            # Other apps keep working: refocus Terminal and run a command.
            offset = len(guest.serial_bytes)
            m4i.click_c(driver, 400, 300)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
            time.sleep(0.1)
            offset = run_terminal_command(driver, "hostname")
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-start pid=", 10.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-line forgeframe", 10.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", 15.0)
            if "FORGEFRAME: m4a compositor recv-error" in log or "FORGEFRAME: m4a compositor unknown-message" in log:
                raise RuntimeError("compositor reported an error after the probe fault")
            print(
                f"M4V1 PROBE: PASS pid={probe_pid} fault=user-write-denied object={font_object} "
                f"others=shell,Files,Editor,Settings,Terminal",
                flush=True,
            )
            print(
                f"M4V1 RUNTIME valid: PASS path={font_path(scale)} font_status=ok source=shm-ro "
                f"two_apps=Files,Probe rendered_same_text=\"bin docs system\" shared_object={font_object} files_root=bin,docs,system image={args.image}",
                flush=True,
            )
            stick_pid = probe_pid
        else:
            reason_app = "ui-font-missing" if args.mode == "missing" else "ui-font-invalid"
            if args.mode == "missing":
                wait_regex(
                    driver,
                    rf"FORGEFRAME: m4v1 compositor ui-font path={re.escape(font_path(scale))} scale={scale} "
                    rf"status=fallback reason=ui-font-missing source=console-font bytes=0 atlases=0 glyphs=0 "
                    rf"pages=0 seal=none load-us=[0-9]+",
                    30.0,
                )
            else:
                wait_regex(
                    driver,
                    rf"FORGEFRAME: m4v1 compositor ui-font path={re.escape(font_path(scale))} scale={scale} "
                    rf"status=fallback reason=font2-bad-magic source=console-font bytes={font_bytes} "
                    rf"atlases=0 glyphs=0 pages=0 seal=none load-us=[0-9]+",
                    30.0,
                )
            wait_regex(driver, app_font_pattern("m4c shell", scale, scale_info, False, reason_app), 30.0)
            offset = len(guest.serial_bytes)
            m4i.click_c(driver, *pin_files)
            must_wait(driver, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
            wait_regex(driver, app_font_pattern("m4e files", scale, scale_info, False, reason_app), 30.0)
            wait_regex(driver, r"FORGEFRAME: m4e files ready window=1 w=\d+ h=\d+ title=Files", 30.0)
            if not harness.wait_log(
                lambda d: b'FORGEFRAME: m4e files listing done path="/disk" count=3' in d[offset:],
                30.0,
            ):
                raise RuntimeError("Files did not list /disk with 3 entries in fallback mode")
            root = m4i.parse_listing(driver.log(), "/disk")
            if set(root) != {"bin", "docs", "system"}:
                raise RuntimeError(f"/disk root mismatch: {sorted(root)}")
            if args.capture:
                driver.park(width, height)
                png, got_w, got_h, _ = driver.capture(f"files-{args.mode}", args.image, width, height)
                if (got_w, got_h) != (width, height):
                    raise RuntimeError(f"capture size {got_w}x{got_h}")
                os.makedirs(os.path.dirname(os.path.abspath(args.capture)), exist_ok=True)
                if os.path.abspath(png) != os.path.abspath(args.capture):
                    shutil.copyfile(png, args.capture)
                print(f"captured {args.capture}", flush=True)
            log = driver.log()
            font_ro = re.search(
                rf"FORGEFRAME: m4a shm map pid=\d+ handle=\d+ base=0x[0-9a-f]+ pages={font_pages} object=\d+ perm=ro",
                log,
            )
            if font_ro:
                raise RuntimeError("fallback mode still mapped a shared font object")
            print(
                f"M4V1 RUNTIME {args.mode}: PASS path={font_path(scale)} font_status=fallback "
                f"reason={reason_app} source=console-font files_root=bin,docs,system image={args.image}",
                flush=True,
            )
        result = 0
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()
    return result


if __name__ == "__main__":
    raise SystemExit(main())
