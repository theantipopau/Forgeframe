#!/usr/bin/env python3
"""Milestone 4F gate: tickless idle and display scaling.

Boots the dedicated `m4f-gate-test` image for the display-scale matrix:

  scale-100           1280x800, no override   -> rule gives 100, 8x16 console
  scale-100-override  1600x1200, =100         -> boot override selects 100
  scale-125           1600x1200, no override  -> rule gives 125, 8x16 console
  scale-150           1600x1200, =150         -> boot override selects 150
  scale-200           1600x1200, =200         -> boot override selects 200, 16x32

The matrix also covers the time zone boot option: runs without it use the
default +10:00 (Sydney) offset, `forgeframe.tz=+02:30` uses the command-line
offset, and `forgeframe.tz=BAD` is ignored and falls back to the +10:00 default.

The kernel gate proves the tickless idle path (10-second periodic baseline vs
the same 10-second idle window with tickless on, one-shot log, clock deadline
wake at tick 6000, 1-second sleep probe, uptime against elapsed time), logs the
scale rule/console font, and spawns the compositor, shell, Files and toolkit
demo. The host drives the shell flyouts over QMP, captures screenshots at every
scale, checks layout logs and visible pixels, and requires exit status 85
(0x2a).
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 85  # (0x2a << 1) | 1
MKIMAGE = os.path.join(HERE, "mkimage.py")
KERNEL = os.path.join(ROOT, "kernel", "target", "x86_64-unknown-none", "release", "forgeframe-kernel")
LIMINE = os.path.join(ROOT, "tools", "limine-binary", "limine-binary", "BOOTX64.EFI")
BASE_CONFIG = os.path.join(ROOT, "boot", "limine-m4f.conf")

DESKTOP = (0x1B, 0x24, 0x30)
SURFACE = (0x24, 0x30, 0x3F)
BORDER = (0x3A, 0x4A, 0x5E)
FIELD_BG = (0x18, 0x21, 0x2C)
LIST_BG = (0x1E, 0x29, 0x37)
DISABLED = (0x4A, 0x55, 0x65)

CONFIGS = [
    {
        "name": "scale-100",
        "scale": 100,
        "width": 1280,
        "height": 800,
        "option": "",
        "source": "rule",
        "font": "8x16",
        "tz": "+10:00",
        "tz_minutes": 600,
        "tz_source": "default",
        "time": "10:00",
        "clock_update": "10:01",
    },
    {
        "name": "scale-100-override",
        "scale": 100,
        "width": 1600,
        "height": 1200,
        "option": "forgeframe.scale=100 forgeframe.tz=+02:30",
        "source": "cmdline",
        "font": "8x16",
        "tz": "+02:30",
        "tz_minutes": 150,
        "tz_source": "cmdline",
        "time": "02:30",
        "clock_update": "02:31",
    },
    {
        "name": "scale-125",
        "scale": 125,
        "width": 1600,
        "height": 1200,
        "option": "",
        "source": "rule",
        "font": "8x16",
        "tz": "+10:00",
        "tz_minutes": 600,
        "tz_source": "default",
        "time": "10:00",
        "clock_update": "10:01",
    },
    {
        "name": "scale-150",
        "scale": 150,
        "width": 1600,
        "height": 1200,
        "option": "forgeframe.scale=150 forgeframe.tz=BAD",
        "source": "cmdline",
        "font": "8x16",
        "tz": "+10:00",
        "tz_minutes": 600,
        "tz_source": "invalid-cmdline-ignored",
        "time": "10:00",
        "clock_update": "10:01",
    },
    {
        "name": "scale-200",
        "scale": 200,
        "width": 1600,
        "height": 1200,
        "option": "forgeframe.scale=200",
        "source": "cmdline",
        "font": "16x32",
        "tz": "+10:00",
        "tz_minutes": 600,
        "tz_source": "default",
        "time": "10:00",
        "clock_update": "10:01",
    },
]


def p(value: int, scale: int) -> int:
    """Match ui::scale::px_at: round half up, minimum 1 for positive lengths."""
    if value == 0:
        return 0
    scaled = (value * scale + 50) // 100
    return max(1, scaled) if value > 0 else -scaled


def taskbar_geom(w: int, h: int, scale: int, run_n: int = 0) -> dict[str, tuple[int, int]]:
    total = p(40, scale) + p(8, scale) + p(96, scale) + p(8, scale) + p(128, scale)
    if run_n > 0:
        total += p(8, scale) + run_n * p(40, scale) + (run_n - 1) * p(4, scale)
    start_x = (w - total) // 2
    ty = h - p(48, scale)
    by = ty + p(4, scale)
    pin_x = start_x + p(40, scale) + p(8, scale) + p(96, scale) + p(8, scale)
    clock_x = w - p(8, scale) - p(64, scale)
    notif_x = clock_x - p(4, scale) - p(40, scale)
    qs_x = notif_x - p(4, scale) - p(64, scale)
    geom = {
        "ty": (0, ty),
        "start": (start_x, by),
        "pin0": (pin_x, by),
        "clock": (clock_x, by),
        "notif": (notif_x, by),
        "qs": (qs_x, by),
    }
    return geom


def start_origin(w: int, h: int, scale: int) -> tuple[int, int]:
    sw = min(p(640, scale), w - p(16, scale))
    sh = min(p(480, scale), h - p(48, scale) - p(12, scale))
    sx = (w - sw) // 2
    sy = h - p(56, scale) - sh
    return sx, sy


def qs_origin(w: int, h: int, scale: int) -> tuple[int, int]:
    return w - p(8, scale) - p(384, scale), h - p(56, scale) - p(196, scale)


def notif_origin(w: int, h: int, scale: int) -> tuple[int, int]:
    height = min(p(480, scale), h - p(64, scale))
    return w - p(8, scale) - p(384, scale), h - p(56, scale) - height


def files_geom(w: int, h: int, scale: int) -> tuple[int, int, int, int]:
    """Match ui/app.rs WindowClient::create_default: 60% of the work area, centred."""
    work_h = h - p(48, scale)
    width = max(w * 60 // 100, p(512, scale), 1)
    width = min(width, 1600, w)
    height = max(work_h * 60 // 100, 1)
    height = min(height, 960, work_h)
    return (w - width) // 2, (work_h - height) // 2, width, height


def wait_after(driver: m4c.Driver, offset: int, needle: str, timeout: float = 15.0) -> bool:
    needle_bytes = needle.encode()
    return driver.harness.wait_log(
        lambda data: data[offset:].count(needle_bytes) >= 1, timeout
    )


def mark(driver: m4c.Driver) -> int:
    driver.log()
    return len(driver.guest.serial_bytes)


def text_after(driver: m4c.Driver, offset: int) -> str:
    return driver.log()[offset:]


def expect_pixel(
    checks: m4a.Checks, label: str, px: bytes, w: int, x: int, y: int, color: tuple[int, int, int]
) -> None:
    actual = m4a.pixel_at(px, w, x, y)
    checks.ok(actual == color, f"{label} ({x},{y}) = {color} (got {actual})")


def near_pixel(
    checks: m4a.Checks,
    label: str,
    px: bytes,
    w: int,
    x: int,
    y: int,
    color: tuple[int, int, int],
    tol: int,
) -> None:
    actual = m4a.pixel_at(px, w, x, y)
    checks.ok(
        all(abs(a - b) <= tol for a, b in zip(actual, color)),
        f"{label} ({x},{y}) within +/-{tol} of {color} (got {actual})",
    )


def make_image(kernel: str, limine: str, name: str, option: str, log_prefix: str) -> str:
    if not os.path.isfile(kernel):
        raise SystemExit(f"error: kernel ELF not found: {kernel}")
    if not os.path.isfile(limine):
        raise SystemExit(f"error: limine binary not found: {limine}")
    with open(BASE_CONFIG, "r", encoding="utf-8") as handle:
        config_text = handle.read()
    if option:
        config_text = config_text.replace(
            "cmdline: forgeframe.milestone=4f forgeframe.boot=limine",
            f"cmdline: forgeframe.milestone=4f forgeframe.boot=limine {option}",
        )
        if option not in config_text:
            raise RuntimeError("could not append scale override to limine-m4f.conf")
    run_dir = os.path.dirname(os.path.abspath(log_prefix))
    os.makedirs(run_dir, exist_ok=True)
    stem = os.path.basename(log_prefix)
    config_path = os.path.join(run_dir, f"m4f-config-{stem}-{name}.conf")
    with open(config_path, "w", encoding="utf-8") as handle:
        handle.write(config_text)
    image_path = os.path.join(run_dir, f"m4f-gate-{stem}-{name}.img")
    subprocess.run(
        [
            sys.executable,
            MKIMAGE,
            "--output",
            image_path,
            "--kernel",
            kernel,
            "--limine",
            limine,
            "--config",
            config_path,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    return image_path


def check_logs(checks: m4a.Checks, cfg: dict, log: str) -> None:
    scale = cfg["scale"]
    w = cfg["width"]
    h = cfg["height"]
    name = cfg["name"]

    match = re.search(
        r"FORGEFRAME: m4f display scale=(\d+) percent source=([\w-]+) resolution=(\d+)x(\d+) "
        r"rule=width<1600:100,width<2240:125,width<2880:150,else:200 console-font=(8x16|16x32)",
        log,
    )
    checks.ok(match is not None, f"{name}: display scale log present")
    if match:
        checks.ok(
            int(match.group(1)) == scale
            and match.group(2) == cfg["source"]
            and int(match.group(3)) == w
            and int(match.group(4)) == h
            and match.group(5) == cfg["font"],
            f"{name}: display scale={scale} source={cfg['source']} resolution={w}x{h} console-font={cfg['font']}",
        )

    checks.ok(
        "FORGEFRAME: m4f timer one-shot available=yes" in log
        and "FORGEFRAME: m4f tickless mode=oneshot available=yes" in log,
        f"{name}: one-shot APIC timer probed and tickless mode entered",
    )
    checks.ok(
        "FORGEFRAME: m4f gate display" in log
        and f"scale={scale} valid=yes console-font={cfg['font']}" in log
        and "rule-check=yes" in log,
        f"{name}: kernel display rule boundary and console font checks passed",
    )

    baseline = re.search(
        r"FORGEFRAME: m4f gate periodic-baseline ticks=(\d+) timer-irqs=(\d+) one-shot=yes "
        r"mode=periodic-forced guest-ms=(\d+)",
        log,
    )
    checks.ok(baseline is not None, f"{name}: 10-second periodic timer baseline recorded")
    baseline_irqs = int(baseline.group(2)) if baseline else 0
    if baseline:
        checks.ok(
            int(baseline.group(1)) >= 1000
            and int(baseline.group(3)) == 10000
            and baseline_irqs >= 900,
            f"{name}: periodic forced baseline over 10 s has one interrupt per tick ({baseline_irqs} IRQs / {baseline.group(1)} ticks)",
        )

    for tag in ("before-clock", "desktop"):
        idle = re.search(
            rf"FORGEFRAME: m4f gate idle tag={tag} .*tick-delta=(\d+) timer-irqs=(\d+) "
            r"periodic-baseline-irqs=(\d+) .*pass=yes",
            log,
        )
        checks.ok(idle is not None, f"{name}: tickless idle measurement tag={tag} passed")
        if idle and baseline:
            idle_irqs = int(idle.group(2))
            checks.ok(
                int(idle.group(1)) >= 20
                and idle_irqs <= 2
                and idle_irqs * 100 <= baseline_irqs,
                f"{name}: idle tag={tag} used {idle_irqs} timer IRQs vs periodic baseline {baseline_irqs}",
            )

    desktop = re.search(
        r"FORGEFRAME: m4f gate idle tag=desktop .*tick-delta=(\d+) timer-irqs=(\d+) "
        r"periodic-baseline-irqs=(\d+) ratio=(\d+):1 .*pass=yes",
        log,
    )
    checks.ok(desktop is not None, f"{name}: 10-second tickless desktop idle measurement present")
    if desktop and baseline:
        delta = int(desktop.group(1))
        idle_irqs = int(desktop.group(2))
        ratio = int(desktop.group(4))
        checks.ok(
            1000 <= delta <= 1002
            and 1 <= idle_irqs <= 2
            and idle_irqs * 100 <= baseline_irqs
            and ratio >= 100,
            f"{name}: 10 s desktop idle used {idle_irqs} timer IRQs vs {desktop.group(3)} periodic ({ratio}:1), tick delta={delta}",
        )

    for marker in ("idle-begin", "idle-end"):
        checks.ok(
            f"FORGEFRAME: m4f gate {marker} tag=desktop " in log,
            f"{name}: host timing marker {marker} present",
        )

    clock = re.search(
        r"FORGEFRAME: m4f gate clock-wake ticks-before=(\d+) ticks-after=(\d+) timer-irqs=(\d+) "
        r"deadline=6000 next-deadline=12000 pass=yes",
        log,
    )
    checks.ok(clock is not None, f"{name}: shell clock minute deadline wake passed")
    if clock:
        checks.ok(
            int(clock.group(2)) >= 6000 and int(clock.group(3)) <= 4,
            f"{name}: clock woke on time at tick {clock.group(2)} with {clock.group(3)} timer IRQs",
        )
    checks.ok(
        f"FORGEFRAME: m4c shell clock-update time={cfg['clock_update']}" in log,
        f"{name}: shell logged clock-update time={cfg['clock_update']} at the minute boundary",
    )
    m5a_clock = re.search(
        r"FORGEFRAME: m5a clock source=rtc valid=yes time=\d\d:\d\d:\d\d date=2026-12-17 "
        r"epoch=\d+ boot-tick=\d+ timezone-minutes=(-?\d+) timezone-source=([\w-]+) ticks-hz=\d+",
        log,
    )
    checks.ok(
        m5a_clock is not None
        and int(m5a_clock.group(1)) == cfg["tz_minutes"]
        and m5a_clock.group(2) == cfg["tz_source"],
        f"{name}: boot clock used the fixed timezone offset ({cfg['tz_minutes']} min, source={cfg['tz_source']})",
    )
    shell_clock = re.search(
        r"FORGEFRAME: m4c shell clock source=rtc time=(\d\d:\d\d) date=2026-12-17 tz=([+-]\d\d:\d\d)",
        log,
    )
    checks.ok(
        shell_clock is not None
        and shell_clock.group(1) == cfg["time"]
        and shell_clock.group(2) == cfg["tz"],
        f"{name}: shell taskbar clock logged local time time={cfg['time']} tz={cfg['tz']}",
    )

    probe = re.search(
        rf"FORGEFRAME: m4f probe display-scale={scale} sleep-requested=100 "
        r"sleep-elapsed=(\d+) sleep-tolerance=2 sleep-result=0 pass=yes",
        log,
    )
    checks.ok(probe is not None, f"{name}: 1-second sleep probe woke on time with scale={scale}")
    if probe:
        checks.ok(
            100 <= int(probe.group(1)) <= 102,
            f"{name}: sleep elapsed ticks={probe.group(1)} (requested 100, tolerance 100..102)",
        )

    checks.ok(
        f"FORGEFRAME: m4f compositor scale={scale} percent" in log,
        f"{name}: compositor read display scale {scale} from FbInfo",
    )

    shell = re.search(
        r"FORGEFRAME: m4f shell layout scale=(\d+) screen=(\d+)x(\d+) taskbar-h=(\d+) "
        r"label-cap=(\d+) start=(\d+)x(\d+)@(-?\d+),(-?\d+) qs=(\d+)x(\d+) "
        r"notif=(\d+)x(\d+) clipped=(yes|no)",
        log,
    )
    checks.ok(shell is not None, f"{name}: shell layout log present")
    if shell:
        sw = min(p(640, scale), w - p(16, scale))
        sh = min(p(480, scale), h - p(48, scale) - p(12, scale))
        qw, qh = p(384, scale), p(196, scale)
        nw = p(384, scale)
        nh = min(p(480, scale), h - p(64, scale))
        checks.ok(
            int(shell.group(1)) == scale
            and int(shell.group(2)) == w
            and int(shell.group(3)) == h
            and int(shell.group(4)) == p(48, scale)
            and int(shell.group(5)) > 0
            and int(shell.group(6)) == sw
            and int(shell.group(7)) == sh
            and int(shell.group(8)) == (w - sw) // 2
            and int(shell.group(9)) == h - p(56, scale) - sh
            and int(shell.group(10)) == qw
            and int(shell.group(11)) == qh
            and int(shell.group(12)) == nw
            and int(shell.group(13)) == nh
            and shell.group(14) == "no",
            f"{name}: shell metrics taskbar-h={p(48, scale)} start={sw}x{sh} qs={qw}x{qh} notif={nw}x{nh} clipped=no",
        )

    fx, fy, fw, fh = files_geom(w, h, scale)
    files = re.search(
        r"FORGEFRAME: m4f files layout scale=(\d+) window=(\d+)x(\d+) at=(-?\d+),(-?\d+) clipped=(yes|no)",
        log,
    )
    checks.ok(files is not None, f"{name}: Files layout log present")
    if files:
        checks.ok(
            int(files.group(1)) == scale
            and int(files.group(2)) == fw
            and int(files.group(3)) == fh
            and int(files.group(4)) == fx
            and int(files.group(5)) == fy
            and files.group(6) == "no",
            f"{name}: Files window={fw}x{fh} at={fx},{fy} clipped=no",
        )
    checks.ok(
        f"FORGEFRAME: m4e files ready window=1 w={fw} h={fh} title=Files" in log,
        f"{name}: Files ready log reports the default centred window size",
    )

    toolkit = re.search(
        r"FORGEFRAME: m4f toolkit layout scale=(\d+) window=(\d+)x(\d+) clipped=(yes|no)", log
    )
    checks.ok(toolkit is not None, f"{name}: toolkit layout log present")
    if toolkit:
        checks.ok(
            int(toolkit.group(1)) == scale
            and int(toolkit.group(2)) == p(480, scale)
            and int(toolkit.group(3)) == p(360, scale)
            and toolkit.group(4) == "no",
            f"{name}: toolkit window={p(480, scale)}x{p(360, scale)} clipped=no",
        )
    checks.ok(
        f"FORGEFRAME: m4d demo ready window=1 w={p(480, scale)} h={p(360, scale)} title=Forgeframe Toolkit"
        in log,
        f"{name}: toolkit demo ready log reports scaled window size",
    )
    checks.ok(
        f"FORGEFRAME: m4g compositor wallpaper source=svg theme=dark size={w}x{h} cached=yes" in log,
        f"{name}: compositor cached the SVG wallpaper for {w}x{h}",
    )
    checks.ok(
        serial_tail.serial_dropped_count(log) == 0,
        f"{name}: no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log)})",
    )
    checks.ok(
        "FORGEFRAME: FATAL" not in log and "FORGEFRAME: M4F PASS" in log,
        f"{name}: kernel gate passed with no FATAL line",
    )


def run_config(
    checks: m4a.Checks,
    args: argparse.Namespace,
    cfg: dict,
    image: str,
    log_prefix: str,
    png_prefix: str,
) -> None:
    name = cfg["name"]
    scale = cfg["scale"]
    w = cfg["width"]
    h = cfg["height"]
    print(f"\n-- M4F {name}: {w}x{h} scale={scale}% ({cfg['option'] or 'auto rule'}) --")
    log_path = f"{log_prefix}-{name}.log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(png_prefix)), exist_ok=True)
    guest = m4a.Guest(
        image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=True,
        resolution=(w, h),
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, os.path.join(png_prefix, name))

    try:
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4f gate begin", timeout=30.0),
            f"{name}: kernel M4F gate began",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4f gate phase=desktop", timeout=120.0),
            f"{name}: tickless checks passed and desktop phase reached",
        )
        log_so_far = driver.log()

        # Desktop screenshot: taskbar metrics and scaled Files window surfaces.
        driver.park(w, h)
        _, _, _, px = driver.capture("desktop", image, w, h)
        g = taskbar_geom(w, h, scale, 0)
        ty = g["ty"][1]
        expect_pixel(
            checks,
            f"{name} wallpaper above taskbar",
            px,
            w,
            20,
            ty - 2,
            m4a.wallpaper_colour(ty - 2, h),
        )
        top_row = m4a.pixel_at(px, w, 20, ty)
        checks.ok(
            top_row != DESKTOP,
            f"{name} taskbar top row is a translucent hairline over surface_layer (got {top_row})",
        )
        expect_pixel(checks, f"{name} taskbar surface mid", px, w, 20, h - p(24, scale), DESKTOP)
        # M4V-1D: Files opens at its default 60% work-area centred size and is
        # unfocused here, so its content is dimmed and its chrome is mica.
        dim = m4a.inactive_dim
        fx, fy, fw, fh = files_geom(w, h, scale)
        fox, foy = fx + p(2, scale), fy + p(2, scale) + p(32, scale)
        expect_pixel(checks, f"{name} Files toolbar bg", px, w, fox + p(4, scale), foy + p(10, scale), dim(DESKTOP))
        expect_pixel(
            checks,
            f"{name} Files sidebar surface",
            px,
            w,
            fox + p(8, scale) + p(20, scale),
            foy + p(74, scale) + p(20, scale),
            dim(SURFACE),
        )
        expect_pixel(
            checks,
            f"{name} Files list background",
            px,
            w,
            fox + p(120, scale) + p(20, scale),
            foy + p(74, scale) + p(24, scale) + p(20, scale),
            dim(SURFACE),
        )

        # Start flyout.
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4f gate phase=start", timeout=15.0),
            f"{name}: phase start",
        )
        offset = mark(driver)
        start = g["start"]
        checks.ok(
            driver.click_at(start[0] + p(20, scale), start[1] + p(20, scale)),
            f"{name}: cursor moved to scaled Start button",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button"),
            f"{name}: Start opened from scaled taskbar button",
        )
        sx, sy = start_origin(w, h, scale)
        _, _, _, px = driver.capture("start", image, w, h, since=offset)
        expect_pixel(
            checks,
            f"{name} Start search field bg",
            px,
            w,
            sx + p(276, scale),
            sy + p(20, scale),
            SURFACE,
        )
        near_pixel(
            checks,
            f"{name} Start panel acrylic tint near surface_card",
            px,
            w,
            sx + p(552, scale),
            sy + p(250, scale),
            SURFACE,
            18,
        )
        offset = mark(driver)
        driver.key("esc")
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=escape"),
            f"{name}: Escape closed Start",
        )

        # Quick Settings flyout.
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4f gate phase=qs", timeout=15.0),
            f"{name}: phase qs",
        )
        offset = mark(driver)
        qs = g["qs"]
        checks.ok(
            driver.click_at(qs[0] + p(32, scale), qs[1] + p(20, scale)),
            f"{name}: cursor moved to scaled Quick Settings button",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray"),
            f"{name}: Quick Settings opened from scaled taskbar button",
        )
        qx, qy = qs_origin(w, h, scale)
        _, _, _, px = driver.capture("qs", image, w, h, since=offset)
        near_pixel(
            checks,
            f"{name} Quick Settings panel gap acrylic tint near surface_card",
            px,
            w,
            qx + p(190, scale),
            qy + p(70, scale),
            SURFACE,
            18,
        )
        expect_pixel(
            checks,
            f"{name} Quick Settings disabled tile",
            px,
            w,
            qx + p(196, scale) + p(160, scale),
            qy + p(44, scale) + p(54, scale),
            DISABLED,
        )
        offset = mark(driver)
        driver.key("esc")
        checks.ok(
            wait_after(
                driver, offset, "FORGEFRAME: m4c shell panel-close name=quick-settings reason=escape"
            ),
            f"{name}: Escape closed Quick Settings",
        )

        # Notifications flyout.
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4f gate phase=notif", timeout=15.0),
            f"{name}: phase notif",
        )
        offset = mark(driver)
        nb = g["notif"]
        checks.ok(
            driver.click_at(nb[0] + p(20, scale), nb[1] + p(20, scale)),
            f"{name}: cursor moved to scaled Notifications button",
        )
        checks.ok(
            wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=notifications trigger=tray"),
            f"{name}: Notifications opened from scaled taskbar button",
        )
        nx, ny = notif_origin(w, h, scale)
        notif_w = p(384, scale)
        _, _, _, px = driver.capture("notif", image, w, h, since=offset)
        near_pixel(
            checks,
            f"{name} Notifications panel acrylic tint near surface_card",
            px,
            w,
            nx + p(200, scale),
            ny + p(20, scale),
            SURFACE,
            18,
        )
        near_pixel(
            checks,
            f"{name} Notifications right panel acrylic tint near surface_card",
            px,
            w,
            nx + notif_w - p(16, scale),
            ny + p(20, scale),
            SURFACE,
            18,
        )
        offset = mark(driver)
        driver.key("esc")
        checks.ok(
            wait_after(
                driver, offset, "FORGEFRAME: m4c shell panel-close name=notifications reason=escape"
            ),
            f"{name}: Escape closed Notifications",
        )

        # Toolkit demo window screenshot.
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4f gate phase=toolkit", timeout=20.0),
            f"{name}: phase toolkit",
        )
        _, _, _, px = driver.capture("toolkit", image, w, h, since=0)
        tox, toy = p(120, scale) + p(2, scale), p(100, scale) + p(2, scale) + p(32, scale)
        # M4V-1D: the unfocused toolkit window has a mica title bar and dimmed
        # content and text field.
        dim = m4a.inactive_dim
        title = m4a.pixel_at(
            px,
            w,
            p(120, scale) + p(250, scale),
            p(100, scale) + p(2, scale) + p(16, scale),
        )
        checks.ok(
            title != m4a.TITLE
            and all(abs(a - b) <= 8 for a, b in zip(title, dim(DESKTOP))),
            f"{name} toolkit title bar uses mica, not flat legacy TITLE (got {title})",
        )
        expect_pixel(
            checks,
            f"{name} toolkit window surface",
            px,
            w,
            tox + p(470, scale),
            toy + p(8, scale),
            dim(SURFACE),
        )
        expect_pixel(
            checks,
            f"{name} toolkit text field background",
            px,
            w,
            tox + p(16, scale) + p(100, scale),
            toy + p(88, scale) + p(16, scale),
            dim(FIELD_BG),
        )

        # Let the 10-second tickless desktop idle window run and compare guest
        # uptime with host wall time (documented tolerance: +/-1.0 s).
        idle_begin = harness.wait_marker(b"FORGEFRAME: m4f gate idle-begin tag=desktop", timeout=20.0)
        idle_begin_time = time.monotonic()
        idle_end = harness.wait_marker(b"FORGEFRAME: m4f gate idle-end tag=desktop", timeout=20.0)
        idle_end_time = time.monotonic()
        idle_host = idle_end_time - idle_begin_time
        checks.ok(
            idle_begin and idle_end,
            f"{name}: 10-second desktop idle markers observed",
        )
        checks.ok(
            idle_begin and idle_end and abs(idle_host - 10.0) <= 1.0,
            f"{name}: desktop idle wall time {idle_host:.2f} s matches 10 s guest time within +/-1.0 s",
        )

        checks.ok(
            harness.wait_marker(b"FORGEFRAME: M4F PASS", timeout=30.0),
            f"{name}: kernel logged M4F PASS",
        )
        exit_code = guest.wait_exit(timeout=30.0)
        checks.ok(
            exit_code == GATE_EXIT,
            f"{name}: QEMU exited with status {GATE_EXIT} (0x2a clean M4F gate pass), got {exit_code}",
        )
        final_log = driver.log()
        check_logs(checks, cfg, final_log)
    finally:
        guest.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", default=os.path.join(ROOT, "build", "forgeframe-test-m4f-gate.img"))
    parser.add_argument("--kernel", default=KERNEL)
    parser.add_argument("--limine", default=LIMINE)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--log-prefix", default=os.path.join(ROOT, "build", "logs", "m4f-gate"))
    parser.add_argument("--png-prefix", default=os.path.join(ROOT, "build", "screenshots", "m4f-gate"))
    parser.add_argument("--timeout", type=float, default=240.0)
    parser.add_argument("--only", default="", help="comma-separated config names for a focused run")
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")

    selected = [name for name in args.only.split(",") if name]
    checks = m4a.Checks()
    failed = 0
    for cfg in CONFIGS:
        if selected and cfg["name"] not in selected:
            continue
        if cfg["option"]:
            image = make_image(args.kernel, args.limine, cfg["name"], cfg["option"], args.log_prefix)
        else:
            image = args.image
        before = checks.failures
        run_config(checks, args, cfg, image, args.log_prefix, args.png_prefix)
        if checks.failures != before:
            failed += 1

    print(f"\nM4F gate summary: {checks.passed} passed, {checks.failures} failed, configs failed={failed}")
    if checks.failures != 0:
        print("M4F GATE: FAIL")
        return 1
    print("M4F GATE: PASS (tickless idle + scaling at 100, 125, 150 and 200 percent)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
