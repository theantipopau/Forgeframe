#!/usr/bin/env python3
"""M4V-1 finish gate (targeted).

Checks the 10 M4V-1 review items:
  1. Inter UI font in shell, titles, Files, Editor, Settings (logs + source).
  2. Shell scaling at 100/125/150/200% (taskbar height, Start width, label cap).
  3. Wallpaper covers corners and edges at 1920x1080 and 1280x800.
  4. No orange corner bracket in the top-left desktop region.
  5. Calm wallpaper SVG source and native 1920x1080/2560x1440 assets.
  6. Default window ~60% work area, centred and cascaded.
  7. Start Pinned/Recommended/user/Power, with Restart via syscall 35.
  8. Files command bar labels, icon-only mode at 200%, no clipping.
  9. Build-time FAT timestamps (not 1980).
 10. Stronger elevation: shadow, acrylic tint and top highlight.
Also checks idle zero-copy and the review sheet dimensions.

Exit status: 0 pass, 1 fail.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

from PIL import Image  # noqa: E402

import evidence  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4f_test as m4f  # noqa: E402
import m4i_test as m4i  # noqa: E402
import m4v1d_screenshots as shots  # noqa: E402

W, H = 1920, 1080
CONFIGS = ((1920, 1080, 125), (1280, 800, 100))
THEMES = ("dark", "light")


def px(value: int, scale: int) -> int:
    return (value * scale + 50) // 100


def lum(rgb) -> float:
    return 0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2]


def log_text(guest) -> str:
    return bytes(guest.serial_bytes).decode("utf-8", "replace")


def wait_log(driver: m4c.Driver, needle: str, timeout: float = 30.0) -> None:
    m4i.must_wait(driver, needle, timeout)


def start_session(run_dir: str, name: str, width: int, height: int, scale: int):
    os.makedirs(run_dir, exist_ok=True)
    image = shots.build_scale_image(run_dir, width, height, scale)
    scratch = os.path.join(run_dir, f"{name}.img")
    log_path = os.path.join(run_dir, f"{name}.log")
    png_dir = os.path.join(run_dir, f"{name}-png")
    os.makedirs(png_dir, exist_ok=True)
    shots.build_scratch(scratch, "dark")
    guest = m4a.Guest(
        image,
        "256M",
        240.0,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, png_dir)
    wait_log(driver, "FORGEFRAME: m4c shell ready pid=", 120.0)
    wait_log(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
    wait_log(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
    return scratch, log_path, guest, harness, driver


def check_sources(checks: m4a.Checks) -> None:
    proc = subprocess.run(
        [sys.executable, os.path.join(HERE, "wallpaper_asset.py"), "--check"],
        capture_output=True,
        text=True,
    )
    checks.ok(proc.returncode == 0, "native wallpaper sources pass wallpaper_asset --check")
    for line in proc.stdout.splitlines():
        if "CHECK: PASS" in line:
            print(f"  {line}")
    for name in ("forgeframe-dark.svg", "forgeframe-light.svg"):
        path = os.path.join(ROOT, "assets", "wallpaper", name)
        with open(path, "r", encoding="utf-8") as handle:
            svg = handle.read().lower()
        checks.ok("<line " not in svg and "<polyline" not in svg and "<path" not in svg, f"{name} has no bracket strokes")
        checks.ok("#ff8a3d" not in svg, f"{name} has no old orange bracket colour")
        checks.ok("<circle" in svg or "rx=" in svg, f"{name} has calm rounded shapes")
        checks.ok("lineargradient" in svg, f"{name} has a soft gradient")
    for w, h in ((1920, 1080), (2560, 1440)):
        for name in ("forgeframe-dark", "forgeframe-light"):
            path = os.path.join(ROOT, "assets", "wallpaper", f"{name}-{w}x{h}.svg")
            checks.ok(os.path.isfile(path), f"native wallpaper source {name}-{w}x{h}.svg exists")
    theme = open(os.path.join(ROOT, "user", "src", "ui", "theme.rs"), encoding="utf-8").read()
    m_raised = re.search(r"ELEVATION_RAISED: Shadow = Shadow \{ dx: 0, dy: (\d+), blur: (\d+), alpha: (\d+) \}", theme)
    m_flyout = re.search(r"ELEVATION_FLYOUT: Shadow = Shadow \{ dx: 0, dy: (\d+), blur: (\d+), alpha: (\d+) \}", theme)
    m_dialog = re.search(r"ELEVATION_DIALOG: Shadow = Shadow \{ dx: 0, dy: (\d+), blur: (\d+), alpha: (\d+) \}", theme)
    checks.ok(m_raised is not None and int(m_raised.group(3)) in range(64, 92), "raised shadow alpha is 25-35%")
    checks.ok(m_flyout is not None and int(m_flyout.group(3)) in range(70, 100), "flyout shadow alpha is 27-39%")
    checks.ok(m_dialog is not None and int(m_dialog.group(3)) in range(80, 110), "dialog shadow alpha is 31-43%")
    comp = open(os.path.join(ROOT, "user", "src", "compositor.rs"), encoding="utf-8").read()
    checks.ok(
        "let highlight = scale::px(1).max(1)" in comp and "ly < highlight" in comp,
        "flyout has a 1 px top highlight over the stroke",
    )
    checks.ok("acrylic" in comp.lower() and "208" in comp, "acrylic tint weight is stronger (208)")
    checks.ok("title-font=inter" in comp, "compositor title font uses Inter")
    editor = open(os.path.join(ROOT, "user", "src", "editor.rs"), encoding="utf-8").read()
    settings = open(os.path.join(ROOT, "user", "src", "settings.rs"), encoding="utf-8").read()
    checks.ok("text::draw_text" in editor and "font::draw_text" in editor, "Editor uses Inter chrome and mono document grid")
    checks.ok("font::draw_text" not in settings, "Settings draws all text with the Inter facade")


def check_final_logs(checks: m4a.Checks) -> None:
    for width, height, scale in CONFIGS:
        tag = f"{width}x{height}-{scale}"
        for theme in THEMES:
            log_path = os.path.join(
                ROOT, "build", "logs", "m4v1d-screen", tag, "logs", f"m4v1d-{tag}-{theme}.log"
            )
            checks.ok(os.path.isfile(log_path), f"{tag} {theme} capture log exists")
            if not os.path.isfile(log_path):
                continue
            text = open(log_path, encoding="utf-8", errors="replace").read()
            metrics = re.search(
                r"m4c shell metrics scale=(\d+) taskbar-h=(\d+) start-w=(\d+) label-cap=(\d+)",
                text,
            )
            checks.ok(metrics is not None and int(metrics.group(1)) == scale, f"{tag} {theme} shell metrics log")
            if metrics:
                expected_taskbar = px(48, scale)
                expected_start = min(px(640, scale), width - px(16, scale))
                checks.ok(
                    int(metrics.group(2)) == expected_taskbar,
                    f"{tag} {theme} taskbar height {metrics.group(2)} == {expected_taskbar}",
                )
                checks.ok(
                    int(metrics.group(3)) == expected_start,
                    f"{tag} {theme} Start width {metrics.group(3)} == {expected_start}",
                )
                checks.ok(int(metrics.group(4)) > 0, f"{tag} {theme} label cap height positive")
            layout = re.search(
                r"m4f shell layout scale=(\d+) screen=(\d+)x(\d+) taskbar-h=(\d+) label-cap=(\d+) "
                r"start=(\d+)x(\d+)@(-?\d+),(-?\d+) qs=\S+ notif=\S+ clipped=(yes|no)",
                text,
            )
            checks.ok(layout is not None and layout.group(10) == "no", f"{tag} {theme} shell layout not clipped")
            checks.ok(
                "m4v1 compositor title-font=inter source=shm" in text,
                f"{tag} {theme} window titles use Inter",
            )
            checks.ok(
                "m4v1 compositor ui-font path=" in text and "status=ok" in text and "source=shm" in text,
                f"{tag} {theme} compositor Inter UI font loaded from sealed shm",
            )
            checks.ok(
                re.search(r"m4c shell ui-font path=\S+ scale=\d+ status=ok .*source=shm-ro", text) is not None,
                f"{tag} {theme} shell uses Inter from sealed shm",
            )
            checks.ok(
                "m4c shell start-recent count=3 source=/disk" in text,
                f"{tag} {theme} Start Recommended lists recent /disk files",
            )
            files_layout = re.search(
                r"m4f files layout scale=(\d+) window=(\d+)x(\d+) at=(-?\d+),(-?\d+) "
                r"clipped=(yes|no) cmd-mode=(labels|icons)",
                text,
            )
            checks.ok(
                files_layout is not None
                and files_layout.group(6) == "no"
                and files_layout.group(7) == "labels",
                f"{tag} {theme} Files command bar shows labels without clipping",
            )
            checks.ok(
                re.search(r"m4e files ui-font path=\S+ scale=\d+ status=ok .*source=shm-ro", text) is not None,
                f"{tag} {theme} Files uses Inter from sealed shm",
            )
            checks.ok(
                re.search(r"m4k settings ui-font path=\S+ scale=\d+ status=ok .*source=shm-ro", text) is not None,
                f"{tag} {theme} Settings uses Inter from sealed shm",
            )
            windows = re.findall(
                r"m4a compositor window-create owner=(\d+) id=\d+ x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+)",
                text,
            )
            app_windows = [(int(x), int(y), int(w), int(h)) for owner, x, y, w, h in windows if int(owner) >= 5]
            checks.ok(len(app_windows) >= 2, f"{tag} {theme} Files and Settings windows created")
            if len(app_windows) >= 2:
                checks.ok(
                    app_windows[0] == shots.default_window(width, height, scale, 0),
                    f"{tag} {theme} Files opens at 60% work area, centred ({app_windows[0]})",
                )
                checks.ok(
                    app_windows[1] == shots.default_window(width, height, scale, 1),
                    f"{tag} {theme} Settings cascades from Files ({app_windows[1]})",
                )
            start = re.search(r"start=(\d+)x(\d+)@(-?\d+),(-?\d+)", text)
            if start:
                sw, sh, sx, sy = map(int, start.groups())
                ratio = sw * sh / (width * (height - px(48, scale)))
                checks.ok(0.20 < ratio < 0.45, f"{tag} {theme} Start footprint is a Windows 11 panel ({ratio:.2f})")


def check_screens(checks: m4a.Checks) -> None:
    root = os.path.join(ROOT, "build", "screenshots", "m4v1d")
    for width, height, scale in CONFIGS:
        tag = f"{width}x{height}-{scale}"
        taskbar = px(48, scale)
        for theme in THEMES:
            folder = os.path.join(root, tag)
            for scene in shots.SCENES:
                path = os.path.join(folder, f"{theme}-{scene}.png")
                checks.ok(os.path.isfile(path), f"{tag} {theme}-{scene}.png exists")
            desktop = Image.open(os.path.join(folder, f"{theme}-desktop.png")).convert("RGB")
            checks.ok(desktop.size == (width, height), f"{tag} {theme} desktop is {width}x{height}")
            corners = [
                desktop.getpixel((3, 3)),
                desktop.getpixel((width - 4, 3)),
                desktop.getpixel((3, height - 4)),
                desktop.getpixel((width - 4, height - 4)),
            ]
            checks.ok(all(sum(c) > 30 for c in corners), f"{tag} {theme} all four wallpaper corners are covered")
            checks.ok(
                len({corners[0], corners[1], corners[2], corners[3]}) >= 2,
                f"{tag} {theme} corners are wallpaper, not a single flat fill",
            )
            edges = [
                desktop.getpixel((width // 2, 2)),
                desktop.getpixel((2, height // 2)),
                desktop.getpixel((width - 3, height // 2)),
                desktop.getpixel((width // 2, height - taskbar - 3)),
            ]
            checks.ok(all(sum(c) > 30 for c in edges), f"{tag} {theme} all four wallpaper edges are covered")
            right_diffs = [
                max(abs(a - b) for a, b in zip(desktop.getpixel((width - 3, y)), desktop.getpixel((width - 31, y))))
                for y in range(taskbar + 20, height - taskbar - 20, 17)
            ]
            bottom_diffs = [
                max(abs(a - b) for a, b in zip(desktop.getpixel((x, height - taskbar - 4)), desktop.getpixel((x, height - taskbar - 32))))
                for x in range(20, width - 20, 17)
            ]
            right_mean = sum(right_diffs) / len(right_diffs)
            bottom_mean = sum(bottom_diffs) / len(bottom_diffs)
            checks.ok(
                right_mean < 8.0 and max(right_diffs) <= 32,
                f"{tag} {theme} right edge matches interior, no flat band (mean {right_mean:.1f}, max {max(right_diffs)})",
            )
            checks.ok(
                bottom_mean < 8.0 and max(bottom_diffs) <= 32,
                f"{tag} {theme} bottom edge matches interior, no flat band (mean {bottom_mean:.1f}, max {max(bottom_diffs)})",
            )
            orange = 0
            for y in range(0, min(height - taskbar, 620), 2):
                for x in range(0, min(width // 2, 640), 2):
                    r, g, b = desktop.getpixel((x, y))
                    if r > 170 and 70 < g < 185 and b < 115 and r - g > 45 and r - b > 80:
                        orange += 1
            checks.ok(orange == 0, f"{tag} {theme} no orange corner bracket in top-left ({orange} pixels)")

            start_img = Image.open(os.path.join(folder, f"{theme}-start.png")).convert("RGB")
            log_path = os.path.join(
                ROOT, "build", "logs", "m4v1d-screen", tag, "logs", f"m4v1d-{tag}-{theme}.log"
            )
            text = open(log_path, encoding="utf-8", errors="replace").read()
            start = re.search(r"start=(\d+)x(\d+)@(-?\d+),(-?\d+)", text)
            if start:
                sw, sh, sx, sy = map(int, start.groups())
                cx = sx + sw // 2
                shadow = lum(desktop.getpixel((cx, sy + sh + 4))) - lum(start_img.getpixel((cx, sy + sh + 4)))
                checks.ok(shadow >= 5.0, f"{tag} {theme} Start shadow darkens below edge ({shadow:.1f})")
                if width == 1920 or theme == "dark":
                    highlight = lum(start_img.getpixel((cx, sy))) - lum(start_img.getpixel((cx, sy + 6)))
                    checks.ok(highlight >= 3.0, f"{tag} {theme} Start top highlight is lighter ({highlight:.1f})")
                backdrop = lum(start_img.getpixel((cx, sy + 20))) - lum(desktop.getpixel((cx, sy + 20)))
                checks.ok(abs(backdrop) > 1.0, f"{tag} {theme} Start uses a visible acrylic tint ({backdrop:.1f})")

    sheet_path = os.path.join(ROOT, "fonts", "ui", "m4v1d", "before-after.png")
    checks.ok(os.path.isfile(sheet_path), "M4V-1 review sheet exists")
    if os.path.isfile(sheet_path):
        with Image.open(sheet_path) as sheet:
            checks.ok(sheet.size == (3848, 9970), f"review sheet is 3848x9970 ({sheet.size[0]}x{sheet.size[1]})")


def fat_timestamp(path: str, name: bytes) -> tuple[int, int, int] | None:
    data = open(path, "rb").read()
    pos = 0
    while True:
        idx = data.find(name, pos)
        if idx < 0:
            return None
        pos = idx + 1
        if idx + 32 > len(data):
            continue
        attr = data[idx + 11]
        if attr not in (0x10, 0x20):
            continue
        raw = int.from_bytes(data[idx + 24 : idx + 26], "little")
        if raw == 0:
            continue
        year = 1980 + ((raw >> 9) & 0x7F)
        month = (raw >> 5) & 0x0F
        day = raw & 0x1F
        if 1 <= month <= 12 and 1 <= day <= 31:
            return year, month, day


def check_timestamps(checks: m4a.Checks) -> None:
    scratch = os.path.join(
        ROOT, "build", "logs", "m4v1d-screen", "1920x1080-125", "logs", "m4v1d-1920x1080-125-dark.img"
    )
    checks.ok(os.path.isfile(scratch), "capture scratch disk exists for timestamp check")
    if not os.path.isfile(scratch):
        return
    for label, raw_name in (("sample.txt", b"SAMPLE  TXT"), ("settings.cfg", b"SETTINGSCFG")):
        stamp = fat_timestamp(scratch, raw_name)
        checks.ok(stamp is not None, f"FAT entry for {label} found ({stamp})")
        if stamp:
            year, month, day = stamp
            checks.ok(year >= 2025, f"{label} timestamp is build time, not 1980 ({year:04}-{month:02}-{day:02})")


def boot_metrics(checks: m4a.Checks, run_dir: str) -> None:
    expectations = {}
    for scale in (100, 125, 150, 200):
        scratch, log_path, guest, harness, driver = start_session(
            run_dir, f"metrics-{scale}", W, H, scale
        )
        try:
            wait_log(driver, f"FORGEFRAME: m4c shell metrics scale={scale} ", 30.0)
            match = re.search(
                rf"m4c shell metrics scale={scale} taskbar-h=(\d+) start-w=(\d+) label-cap=(\d+)",
                log_text(guest),
            )
            checks.ok(match is not None, f"{scale}% shell metrics log present")
            if match:
                taskbar, start_w, cap = map(int, match.groups())
                expectations[scale] = (taskbar, start_w, cap)
                checks.ok(taskbar == px(48, scale), f"{scale}% taskbar height {taskbar} == {px(48, scale)}")
                expected_start = min(px(640, scale), W - px(16, scale))
                checks.ok(start_w == expected_start, f"{scale}% Start width {start_w} == {expected_start}")
                checks.ok(cap > 0, f"{scale}% label cap height positive ({cap})")
            if scale == 100:
                wait_log(driver, "FORGEFRAME: m4a compositor idle", 30.0)
                time.sleep(0.6)
                before = len(re.findall(r"m4a compositor frame=", log_text(guest)))
                time.sleep(1.5)
                idle = log_text(guest)
                after = len(re.findall(r"m4a compositor frame=", idle))
                checks.ok(after - before == 0, f"idle desktop copied 0 pixels (new frames={after - before})")
                checks.ok("m4v2 compositor motion-present" not in idle.split("m4a compositor idle")[-1], "idle desktop has no animation frames")
            if scale == 200:
                wait_log(driver, "FORGEFRAME: m4c shell idle", 20.0)
                time.sleep(0.8)
                driver.park(W, H)
                time.sleep(0.3)
                g200 = m4f.taskbar_geom(W, H, 200, 0)
                offset = m4i.mark(driver)
                m4i.click_c(driver, g200["start"][0] + px(20, 200), g200["start"][1] + px(20, 200))
                m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
                time.sleep(0.5)
                sx200 = (W - min(px(640, 200), W - px(16, 200))) // 2
                sy200 = H - px(56, 200) - min(px(480, 200), H - px(48, 200) - px(12, 200))
                offset = m4i.mark(driver)
                m4i.click_c(driver, sx200 + px(116, 200), sy200 + px(128, 200))
                m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Files result=ok", 20.0)
                m4i.must_wait_after(driver, offset, "FORGEFRAME: m4f files layout scale=200 ", 40.0)
                files = re.search(
                    r"m4f files layout scale=200 window=\d+x\d+ at=-?\d+,-?\d+ clipped=(yes|no) cmd-mode=(labels|icons)",
                    log_text(guest),
                )
                checks.ok(
                    files is not None and files.group(1) == "no" and files.group(2) == "icons",
                    "200% Files command bar drops to icon-only without clipping",
                )
        finally:
            guest.close()

    # Editor UI font and Start Power -> Restart flow at the verified 1280x800 100% layout.
    fw, fh = 1280, 800
    scratch, log_path, guest, harness, driver = start_session(run_dir, "flow-100", fw, fh, 100)
    try:
        wait_log(driver, "FORGEFRAME: m4c shell idle", 20.0)
        time.sleep(0.8)
        driver.park(fw, fh)
        time.sleep(0.3)
        g = m4f.taskbar_geom(fw, fh, 100, 0)
        sx = (fw - 640) // 2
        sy = fh - px(56, 100) - 480
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + px(20, 100), g["start"][1] + px(20, 100))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        time.sleep(0.4)
        offset = m4i.mark(driver)
        m4i.click_c(driver, sx + px(516, 100), sy + px(128, 100))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Editor result=ok", 20.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor ready window=1", 30.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor ui-font path=", 20.0)
        checks.ok(
            re.search(r"m4i editor ui-font path=\S+ scale=100 status=ok .*source=shm-ro", log_text(guest)) is not None,
            "Editor uses Inter from sealed shm",
        )
    finally:
        guest.close()

    # Start Power menu -> Restart -> syscall 35 from a fresh 1280x800 100% boot.
    scratch, log_path, guest, harness, driver = start_session(run_dir, "power-100", fw, fh, 100)
    try:
        wait_log(driver, "FORGEFRAME: m4c shell idle", 20.0)
        time.sleep(0.8)
        driver.park(fw, fh)
        time.sleep(0.3)
        g = m4f.taskbar_geom(fw, fh, 100, 0)
        sx = (fw - 640) // 2
        sy = fh - px(56, 100) - 480
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["start"][0] + px(20, 100), g["start"][1] + px(20, 100))
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        time.sleep(0.5)
        power_x = sx + (640 - 136 + 58)
        power_y = sy + (480 - 52 + 18)
        offset = m4i.mark(driver)
        m4i.click_c(driver, power_x, power_y)
        time.sleep(0.5)
        restart_x = sx + (640 - 136 + 58)
        restart_y = sy + (480 - 132 + 40 + 19)
        m4i.click_c(driver, restart_x, restart_y)
        m4i.must_wait_after(
            driver, offset, "FORGEFRAME: m4c shell power action=restart via=syscall-35", 10.0
        )
        checks.ok(
            "m4c shell power action=restart via=syscall-35" in log_text(guest),
            "Start Power > Restart calls syscall 35",
        )
    finally:
        guest.close()
    if 100 in expectations and 200 in expectations:
        cap100 = expectations[100][2]
        cap200 = expectations[200][2]
        checks.ok(
            cap200 >= cap100 * 2 - 2 and cap200 <= cap100 * 2 + 2,
            f"label cap height scales 100%->200% ({cap100}->{cap200})",
        )
    if 100 in expectations and 125 in expectations:
        checks.ok(
            expectations[125][2] > expectations[100][2],
            f"label cap height grows at 125% ({expectations[100][2]}->{expectations[125][2]})",
        )


def main() -> int:
    checks = m4a.Checks()
    run_dir = os.path.join(ROOT, "build", "logs", "m4v1d-gate")
    print("== M4V-1 source checks: wallpaper, elevation, Inter facade ==")
    check_sources(checks)
    print("== M4V-1 final capture logs: font, scaling, Start, Files, geometry ==")
    check_final_logs(checks)
    print("== M4V-1 screenshots: wallpaper coverage, bracket, elevation ==")
    check_screens(checks)
    print("== M4V-1 sample disk timestamps ==")
    check_timestamps(checks)
    print("== M4V-1 boot gate: 100/125/150/200%, idle, Editor, Power, icon-only Files ==")
    boot_metrics(checks, run_dir)
    print(f"M4V-1 CHECK: {'PASS' if checks.failures == 0 else 'FAIL'} (passed={checks.passed} failed={checks.failures})")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
