#!/usr/bin/env python3
"""Milestone 4A compositor, window-model and crash gate.

Modes:
  gate     boot `m4a-gate-test`, capture a real QEMU screenshot when the gate
           logs `screenshot-ready`, check expected pixel colours, check the
           isolation/limit probe, damage-tracking figures, idle halts and the
           no-leak baseline, and require QEMU exit status 73 (0x24).
  crash    boot `m4a-crash-test`, let the compositor fault on purpose, capture
           the restored kernel console, check console pixels and logs, and
           require QEMU exit status 75 (0x25).
  desktop  boot the normal `forgeframe-desktop.img`, wait for the desktop and
           shell, capture the desktop screenshot, check pixels, then drive the
           shell over COM1 to prove serial and shell still work.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import os
import re
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import ovmf  # noqa: E402
import qemu as qemu_mod  # noqa: E402
import evidence  # noqa: E402
import screenshot  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 73  # (0x24 << 1) | 1
CRASH_EXIT = 75  # (0x25 << 1) | 1
PROMPT = b"forgeframe> "

DESKTOP = (0x1B, 0x24, 0x30)
# M4V-1D calm native wallpaper dark gradient (bg_top, bg_bottom).
WALLPAPER_TOP = (0x0D, 0x16, 0x24)
WALLPAPER_BOTTOM = (0x1A, 0x2A, 0x3F)
BORDER = (0x3A, 0x4A, 0x5E)
FOCUS_ACCENT = (0x4C, 0x9A, 0xFF)
TITLE = (0x2B, 0x3A, 0x4D)
HOVER = (0x34, 0x46, 0x5C)
PRESSED = (0x1F, 0x5F, 0xA8)
MARKER_A = (0xFF, 0xD2, 0x3D)
MARKER_B = (0x3D, 0xD6, 0xFF)
FRAME7_A = (0x3F, 0xA0, 0xE0)
FRAME7_B = (0xD0, 0x50, 0xA0)
# M4V-1D: inactive windows dim by blending black at alpha 22 over the whole
# window (content plus mica title bar); the 1 px subtle stroke is blended
# over that dimmed surface_layer (0x1B2430).
INACTIVE_DIM_ALPHA = 22
INACTIVE_BORDER = (45, 54, 66)
CONSOLE_BG = (0x0C, 0x0F, 0x14)
CONSOLE_TEXT = (0xE8, 0xEB, 0xF1)
SURFACE = (0x24, 0x30, 0x3F)
TEXT = (0xE8, 0xEB, 0xF1)
MUTED = (0x9A, 0xA7, 0xB8)
FIELD_BG = (0x18, 0x21, 0x2C)
BUTTON = (0x2E, 0x40, 0x55)
DISABLED = (0x4A, 0x55, 0x65)
LIST_BG = (0x1E, 0x29, 0x37)


class Checks:
    def __init__(self) -> None:
        self.failures = 0
        self.passed = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if condition:
            self.passed += 1
        else:
            self.failures += 1


def parse_ppm(path: str) -> tuple[int, int, bytes]:
    with open(path, "rb") as handle:
        data = handle.read()
    if not data.startswith(b"P6"):
        raise RuntimeError("screendump is not a binary PPM (P6)")
    index = 2
    fields: list[bytes] = []
    while len(fields) < 3:
        while index < len(data) and data[index : index + 1].isspace():
            index += 1
        if data[index : index + 1] == b"#":
            while index < len(data) and data[index : index + 1] != b"\n":
                index += 1
            continue
        start = index
        while index < len(data) and not data[index : index + 1].isspace():
            index += 1
        fields.append(data[start:index])
    index += 1
    width, height, maxval = (int(field) for field in fields)
    if maxval != 255:
        raise RuntimeError(f"unsupported PPM maxval {maxval}")
    pixels = data[index:]
    if len(pixels) < width * height * 3:
        raise RuntimeError("truncated PPM pixel data")
    return width, height, pixels


def pixel_at(pixels: bytes, width: int, x: int, y: int) -> tuple[int, int, int]:
    offset = (y * width + x) * 3
    return pixels[offset], pixels[offset + 1], pixels[offset + 2]


def inactive_dim(colour: tuple[int, int, int]) -> tuple[int, int, int]:
    """Match the compositor's inactive-window dim (blend black at alpha 22)."""
    keep = 255 - INACTIVE_DIM_ALPHA
    return tuple((value * keep + 127) // 255 for value in colour)


_WALLPAPER_TABLES: dict[str, tuple[int, int, int, int, list[tuple[int, ...]]]] = {}


def _tdiv(a: int, b: int) -> int:
    """Integer division that truncates toward zero, like Rust."""
    q = abs(a) // b
    return q if a >= 0 else -q


def _wallpaper_tables() -> dict[str, tuple[int, int, int, int, list[tuple[int, ...]]]]:
    if _WALLPAPER_TABLES:
        return _WALLPAPER_TABLES
    path = os.path.join(ROOT, "user", "src", "wallpaper_data.rs")
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    shape_re = re.compile(
        r"Shape \{ x: (-?\d+), y: (-?\d+), w: (-?\d+), h: (-?\d+), rx: (-?\d+), "
        r"color: 0x([0-9a-fA-F]+), alpha: (\d+), stroke: (-?\d+) \}"
    )
    for name in ("DARK_1920", "DARK_2560", "LIGHT_1920", "LIGHT_2560"):
        shapes_m = re.search(
            rf"static {name}_SHAPES: \[Shape; \d+\] = \[(.*?)\n\];", text, re.S
        )
        meta_m = re.search(
            rf"pub static {name}: Wallpaper = Wallpaper \{{ view_w: (\d+), view_h: (\d+), "
            r"bg_top: 0x([0-9a-fA-F]+), bg_bottom: 0x([0-9a-fA-F]+),",
            text,
        )
        if not shapes_m or not meta_m:
            raise RuntimeError(f"wallpaper table {name} missing from wallpaper_data.rs")
        shapes = [
            (int(a), int(b), int(c), int(d), int(e), int(f, 16), int(g), int(h))
            for a, b, c, d, e, f, g, h in shape_re.findall(shapes_m.group(1))
        ]
        _WALLPAPER_TABLES[name] = (
            int(meta_m.group(1)),
            int(meta_m.group(2)),
            int(meta_m.group(3), 16),
            int(meta_m.group(4), 16),
            shapes,
        )
    return _WALLPAPER_TABLES


def _in_rounded_r(lx: int, ly: int, w: int, h: int, radius: int) -> bool:
    if radius <= 0:
        return True
    r = radius

    def check(dx: int, dy: int) -> bool:
        return dx * dx + dy * dy <= r * r

    if lx < r and ly < r:
        return check(r - 1 - lx, r - 1 - ly)
    if lx >= w - r and ly < r:
        return check(lx - (w - r), r - 1 - ly)
    if lx < r and ly >= h - r:
        return check(r - 1 - lx, ly - (h - r))
    if lx >= w - r and ly >= h - r:
        return check(lx - (w - r), ly - (h - r))
    return True


def wallpaper_pixel(
    x: int, y: int, width: int, height: int, theme: int = 0
) -> tuple[int, int, int]:
    """Match the compositor's native wallpaper pixel (gradient plus shapes)."""
    tables = _wallpaper_tables()
    if theme == 1:
        name = "LIGHT_2560" if (width == 2560 and height == 1440) else "LIGHT_1920"
    else:
        name = "DARK_2560" if (width == 2560 and height == 1440) else "DARK_1920"
    view_w, view_h, bg_top, bg_bottom, shapes = tables[name]
    cw = max(1, min(width, 2560))
    ch = max(1, min(height, 1440))
    px = max(0, min(x, cw - 1))
    py = max(0, min(y, ch - 1))
    t = _tdiv(py * 255, ch - 1) if ch > 1 else 0
    top = ((bg_top >> 16) & 0xFF, (bg_top >> 8) & 0xFF, bg_top & 0xFF)
    bottom = ((bg_bottom >> 16) & 0xFF, (bg_bottom >> 8) & 0xFF, bg_bottom & 0xFF)
    colour = [
        max(0, min(255, a + _tdiv((b - a) * t, 255)))
        for a, b in zip(top, bottom)
    ]
    for sx, sy, sw, sh, srx, scolour, salpha, sstroke in shapes:
        x0 = _tdiv(sx * cw, view_w)
        y0 = _tdiv(sy * ch, view_h)
        x1 = _tdiv((sx + sw) * cw, view_w)
        y1 = _tdiv((sy + sh) * ch, view_h)
        rw = x1 - x0
        rh = y1 - y0
        if rw <= 0 or rh <= 0:
            continue
        if not (x0 <= px < x0 + rw and y0 <= py < y0 + rh):
            continue
        r = _tdiv(srx * cw, view_w) if srx > 0 else 0
        r = min(r, min(rw, rh) // 2)
        swidth = (
            max(1, _tdiv(sstroke * cw + view_w // 2, view_w)) if sstroke > 0 else 0
        )
        lx = px - x0
        ly = py - y0
        inside = _in_rounded_r(lx, ly, rw, rh, r)
        if swidth > 0:
            if rw <= 2 * swidth or rh <= 2 * swidth:
                ink = False
            elif (
                lx >= swidth
                and ly >= swidth
                and lx < rw - swidth
                and ly < rh - swidth
            ):
                ink = not _in_rounded_r(
                    lx - swidth,
                    ly - swidth,
                    rw - 2 * swidth,
                    rh - 2 * swidth,
                    max(0, r - swidth),
                )
            else:
                ink = inside
        else:
            ink = inside
        if ink:
            fg = ((scolour >> 16) & 0xFF, (scolour >> 8) & 0xFF, scolour & 0xFF)
            colour = [
                (f * salpha + bg * (255 - salpha) + 127) // 255
                for f, bg in zip(fg, colour)
            ]
    return (colour[0], colour[1], colour[2])


def wallpaper_colour(
    y: int, height: int, x: int = 0, width: int | None = None, theme: int = 0
) -> tuple[int, int, int]:
    """Match the compositor's native wallpaper at (x, y) of a screen."""
    if width is None:
        width = height * 16 // 10
    return wallpaper_pixel(x, y, width, height, theme)


def count_colour(pixels: bytes, width: int, height: int, colour: tuple[int, int, int]) -> int:
    target = bytes(colour)
    count = 0
    stride = width * 3
    for y in range(height):
        row = pixels[y * stride : (y + 1) * stride]
        for x in range(0, stride, 3):
            if row[x : x + 3] == target:
                count += 1
    return count


class Guest:
    def __init__(
        self,
        image: str,
        memory: str,
        timeout: float,
        log_path: str,
        test_exit: bool,
        resolution: tuple[int, int] | None = None,
        virtio_blk_disk: str | None = None,
        serial_input: bool = False,
        rtc_base: str | None = qemu_mod.GATE_RTC_BASE,
        machine_options: str | None = None,
        usb_devices: list[str] | None = None,
        network: dict | None = None,
    ) -> None:
        self.image = image
        self.memory = memory
        self.timeout = timeout
        self.log_path = log_path
        self.test_exit = test_exit
        self.temp_dir = tempfile.mkdtemp(prefix="forgeframe-m4a-")
        self.serial_socket: socket.socket | None = None
        self.qmp: screenshot.Qmp | None = None
        self.exit_code: int | None = None
        self.timed_out = False
        self.serial_input = serial_input
        self.serial_port = screenshot.free_port() if serial_input else None
        self.qmp_port = screenshot.free_port()
        qemu_path = qemu_mod.find_qemu(None)
        ovmf_code = ovmf.find_code(None)
        ovmf_vars = ovmf.find_vars(None)
        vars_path = os.path.join(self.temp_dir, "ovmf-vars.fd")
        ovmf.prepare_vars(ovmf_vars, vars_path)
        self.stderr_path = os.path.join(self.temp_dir, "qemu-stderr.txt")
        self.stderr_handle = open(self.stderr_path, "w", encoding="utf-8", errors="replace")
        os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
        with open(log_path, "wb"):
            pass
        command = [
            qemu_path,
            *qemu_mod.guest_arguments(
                image=image,
                ovmf_code=ovmf_code,
                ovmf_vars=vars_path,
                serial_path=None if serial_input else log_path,
                serial_tcp_port=self.serial_port,
                qmp_port=self.qmp_port,
                test_exit=test_exit,
                memory=memory,
                resolution=resolution,
                virtio_blk_disk=virtio_blk_disk,
                rtc_base=rtc_base,
                machine_options=machine_options,
                usb_devices=usb_devices,
                **(network or {}),
            ),
        ]
        self.process = subprocess.Popen(
            command,
            stdout=subprocess.DEVNULL,
            stderr=self.stderr_handle,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        if serial_input:
            deadline = time.monotonic() + 20.0
            while time.monotonic() < deadline:
                if self.process.poll() is not None:
                    break
                try:
                    self.serial_socket = socket.create_connection(
                        ("127.0.0.1", self.serial_port), timeout=0.5
                    )
                    self.serial_socket.settimeout(0.05)
                    break
                except OSError:
                    time.sleep(0.05)
            if self.serial_socket is None:
                raise RuntimeError("could not connect to the COM1 serial socket")
            self.tail = serial_tail.SerialTail(log_path, sock=self.serial_socket)
        else:
            self.tail = serial_tail.SerialTail(log_path)
        self.qmp = screenshot.Qmp(self.qmp_port, log_path=evidence.qmp_log_for(log_path))
        self.qmp.command("qmp_capabilities")

    @property
    def serial_bytes(self) -> bytes:
        return self.tail.snapshot()

    def read_serial(self, duration: float = 0.0) -> None:
        # The reader thread tails the serial file continuously; this call only
        # paces callers that poll for a marker.
        if duration > 0.0:
            time.sleep(duration)

    def wait_for(self, marker: bytes, timeout: float | None = None) -> bool:
        deadline = time.monotonic() + (timeout if timeout is not None else self.timeout)
        while time.monotonic() < deadline:
            if marker in self.serial_bytes:
                return True
            if self.process.poll() is not None:
                time.sleep(0.05)
                self.tail.stop()
                return marker in self.serial_bytes
            time.sleep(0.01)
        return marker in self.serial_bytes

    def wait_exit(self, timeout: float | None = None) -> int | None:
        deadline = time.monotonic() + (timeout if timeout is not None else self.timeout)
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                time.sleep(0.05)
                self.tail.stop()
                self.exit_code = self.process.returncode
                return self.exit_code
            time.sleep(0.02)
        self.timed_out = True
        return None

    def send_line(self, line: str) -> None:
        assert self.serial_socket is not None
        self.serial_socket.sendall(line.encode("ascii") + b"\r")

    def capture(self, png_path: str) -> tuple[int, int, bytes]:
        assert self.qmp is not None
        ppm_path = os.path.join(self.temp_dir, "screen.ppm")
        if os.path.exists(ppm_path):
            os.remove(ppm_path)
        reply = self.qmp.command("screendump", {"filename": ppm_path})
        if "error" in reply:
            raise RuntimeError(f"screendump failed: {reply['error']}")
        deadline = time.monotonic() + 5.0
        while time.monotonic() < deadline:
            if os.path.exists(ppm_path) and os.path.getsize(ppm_path) > 1024:
                break
            time.sleep(0.05)
        if not os.path.exists(ppm_path):
            raise RuntimeError(f"screendump did not create {ppm_path}")
        width, height, pixels = parse_ppm(ppm_path)
        os.makedirs(os.path.dirname(os.path.abspath(png_path)), exist_ok=True)
        screenshot.ppm_to_png(ppm_path, png_path)
        return width, height, pixels

    def close(self) -> None:
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                try:
                    self.process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    pass
        self.tail.stop()
        try:
            if self.serial_socket is not None:
                self.serial_socket.close()
        except OSError:
            pass
        self.stderr_handle.close()
        try:
            with open(self.log_path + "-qemu-stderr.txt", "wb") as handle:
                with open(self.stderr_path, "rb") as source:
                    handle.write(source.read())
        except OSError:
            pass
        if self.qmp is not None:
            self.qmp.close()
        with open(self.log_path, "wb") as handle:
            handle.write(self.serial_bytes)


def check_desktop_pixels(checks: Checks, width: int, height: int, pixels: bytes) -> None:
    checks.ok(width == 1280 and height == 800, f"screenshot is 1280x800 (got {width}x{height})")
    if width != 1280 or height != 800:
        return
    points = [
        ("wallpaper top-left (10,10)", 10, 10, wallpaper_colour(10, height)),
        ("window A left hairline stroke (120,110)", 120, 110, INACTIVE_BORDER),
        ("window A marker (138,150)", 138, 150, inactive_dim(MARKER_A)),
        ("window A frame-7 content (222,234)", 222, 234, inactive_dim(FRAME7_A)),
        ("window A bottom hairline stroke (250,295)", 250, 295, INACTIVE_BORDER),
        ("wallpaper right of A (395,110)", 395, 110, wallpaper_colour(110, height, 395, width)),
        ("window B left hairline stroke (560,310)", 560, 310, INACTIVE_BORDER),
        ("window B marker (578,350)", 578, 350, inactive_dim(MARKER_B)),
        ("window B frame-7 content (662,434)", 662, 434, inactive_dim(FRAME7_B)),
        ("wallpaper between windows (400,400)", 400, 400, wallpaper_colour(400, height)),
    ]
    for label, x, y, expected in points:
        actual = pixel_at(pixels, width, x, y)
        checks.ok(actual == expected, f"{label} = {expected} (got {actual})")
    # M4V-1D: the title bar is mica (blurred wallpaper under surface_layer),
    # not the flat legacy TITLE fill; both windows are unfocused here.
    for label, x, y in (("window A", 200, 110), ("window B", 640, 310)):
        title = pixel_at(pixels, width, x, y)
        checks.ok(
            title != TITLE
            and title != wallpaper_colour(y, height, x, width)
            and all(abs(a - b) <= 8 for a, b in zip(title, inactive_dim(DESKTOP))),
            f"{label} title bar uses mica, not flat legacy TITLE (got {title})",
        )


def check_desktop_profile_pixels(checks: Checks, width: int, height: int, pixels: bytes) -> None:
    checks.ok(width == 1280 and height == 800, f"screenshot is 1280x800 (got {width}x{height})")
    if width != 1280 or height != 800:
        return
    points = [
        ("wallpaper top-left (10,10)", 10, 10, wallpaper_colour(10, height)),
        ("wallpaper centre with no demo window (700,300)", 700, 300, wallpaper_colour(300, height)),
        ("taskbar surface (300,776)", 300, 776, DESKTOP),
    ]
    for label, x, y, expected in points:
        actual = pixel_at(pixels, width, x, y)
        checks.ok(actual == expected, f"{label} = {expected} (got {actual})")
    top_row = pixel_at(pixels, width, 640, 752)
    checks.ok(
        top_row != DESKTOP,
        f"taskbar top row is a translucent hairline over surface_layer (got {top_row})",
    )


def check_gate_log(checks: Checks, log: str) -> None:
    ipc_init = re.search(
        r"FORGEFRAME: m4a ipc init max-handles=20 max-shm-objects=72 "
        r"max-shm-object-pages=2025 max-shm-object-bytes=8294400 "
        r"max-shm-total-pages=\d+ max-shm-total-cap-pages=16384 free-frames-at-init=\d+ "
        r"max-mappings-per-process=20 shm-map-base=0x40000000 shm-map-stride=8294400 "
        r"channel-capacity=8 message-bytes=64",
        log,
    )
    checks.ok(ipc_init is not None, "documented IPC limits logged")
    checks.ok(
        "FORGEFRAME: m4a fb mapped" in log
        and (
            "cache=wc pat=4 pcd=no pwt=no walked=yes nx=yes owner=compositor console=serial-only" in log
            or "cache=uncached pat=0 pcd=yes pwt=yes walked=yes nx=yes owner=compositor console=serial-only" in log
        ),
        "compositor framebuffer grant is write-combining (or uncached fallback), NX and serial-only console",
    )
    checks.ok("FORGEFRAME: m4a console suspended action=serial-only" in log, "kernel console suspended")
    checks.ok("FORGEFRAME: m4a compositor ready" in log, "compositor ready")
    checks.ok(
        "FORGEFRAME: m4a compositor frame=1 windows=0 damage_rects=1 pixels-copied=1024000" in log,
        "initial desktop frame copied 1024000 pixels",
    )
    checks.ok(
        "FORGEFRAME: m4a compositor window-create" in log
        and "x=120 y=100 w=256 h=160 outer=260x196 z=0" in log,
        "window A created at 120,100 256x160 z=0",
    )
    checks.ok(
        "x=560 y=300 w=256 h=160 outer=260x196 z=1" in log,
        "window B created at 560,300 256x160 z=1",
    )
    checks.ok(
        log.count("pixels-copied=40960") >= 14,
        "each buffer update copied only its 256x160=40960 pixel rectangle",
    )
    # M4V-1/M4V-2 animations add idle frames before the final demo frame;
    # check the last idle record before the gate asks for the screenshot.
    shot_index = log.find("FORGEFRAME: m4a gate screenshot-ready")
    idle_compositor = re.findall(
        r"FORGEFRAME: m4a compositor idle frames=(\d+) total-pixels=(\d+) action=input-read-block",
        log[:shot_index] if shot_index >= 0 else "",
    )
    checks.ok(
        len(idle_compositor) > 0
        and int(idle_compositor[-1][0]) >= 17
        and int(idle_compositor[-1][1]) > 0,
        "idle compositor reported its real cumulative pixel counter and blocked in input_read",
    )
    idle_match = re.search(
        r"FORGEFRAME: m4a gate idle ticks-before=(\d+) ticks-after=(\d+) halts=(\d+) idle-halts-before=(\d+) idle-halts-after=(\d+) pixels-copied=0 action=idle-halt",
        log,
    )
    checks.ok(
        idle_match is not None
        and int(idle_match.group(2)) > int(idle_match.group(1))
        and int(idle_match.group(3)) > 0
        and int(idle_match.group(5)) > int(idle_match.group(4)),
        "idle desktop halted the CPU between frames (idle halts advanced)",
    )
    checks.ok("FORGEFRAME: m4a gate screenshot-ready" in log, "gate requested screenshot")
    checks.ok("FORGEFRAME: m4a gate screenshot-done" in log, "gate continued after screenshot")
    checks.ok("FORGEFRAME: m4a probe PASS failures=0" in log, "isolation/limit probe passed")
    spawn = re.search(
        r"FORGEFRAME: m4a gate spawn compositor-pid=(\d+) demo-a-pid=(\d+) demo-b-pid=(\d+)",
        log,
    )
    compositor_pid = spawn.group(1) if spawn else None
    probe_objects = re.search(
        r"FORGEFRAME: m4a gate probe-objects before=(\d+) after=(\d+) pass=yes",
        log,
    )
    checks.ok(
        probe_objects is not None and probe_objects.group(1) == probe_objects.group(2),
        "probe shared-memory objects (including the sealed object) freed after close and unmap",
    )
    seal_refused = re.findall(
        r"FORGEFRAME: m4a shm seal refused pid=\d+ handle=0 object=\d+ "
        r"reason=writable-mapping count=1 holder-slot=\d+ ret=-3",
        log,
    )
    checks.ok(
        len(seal_refused) >= 2,
        "shm_seal_ro refused with -3 while an owner or receiver writable mapping was live",
    )
    sealed_map_refusals = re.findall(
        r"FORGEFRAME: m4a shm map refused pid=(\d+) handle=\d+ object=\d+ reason=sealed ret=-3",
        log,
    )
    checks.ok(
        compositor_pid is not None
        and len(sealed_map_refusals) >= 2
        and compositor_pid in sealed_map_refusals,
        "writable map refused with -3 after seal for the owner and the compositor receiver",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m4a shm map refused pid=\d+ handle=0 flags=2 reason=bad-flags ret=-1",
            log,
        )
        is not None,
        "shm_map rejects unknown flags with -1",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m4a shm map pid=\d+ handle=0 base=0x40000000 pages=1 object=\d+ perm=ro",
            log,
        )
        is not None,
        "read-only shared mapping logged perm=ro",
    )
    checks.ok(
        "perm=rw" in log,
        "read-write shared mapping logged perm=rw",
    )
    checks.ok(
        "FORGEFRAME: m4a ro-receiver mapped base=0x40000000 perm=ro" in log,
        "receiver mapped the shared object read-only",
    )
    ro_fault = re.search(
        r"FORGEFRAME: m4a gate ro-fault pid=(\d+) reason=user-write-denied "
        r"compositor-alive=yes live=3 objects-before=(\d+) objects-after=(\d+) pass=yes",
        log,
    )
    checks.ok(
        ro_fault is not None,
        "read-only receiver write fault killed only the receiver; compositor and demos survived",
    )
    if ro_fault is not None:
        ro_pid = ro_fault.group(1)
        checks.ok(
            ro_fault.group(2) == ro_fault.group(3),
            "receiver shared-memory object freed after handle and mapping release",
        )
        ro_fault_line = re.search(
            rf"FORGEFRAME: m2a user fault pid={ro_pid} kind=page-fault vector=14 "
            r"error=0x([0-9a-f]+) rip=0x[0-9a-f]+ address=0x0*40000000 "
            r"address-source=cr2 reason=user-write-denied cs=0x0023",
            log,
        )
        checks.ok(
            ro_fault_line is not None and (int(ro_fault_line.group(1), 16) & 0x7) == 0x7,
            "read-only mapping write faulted as present+write+user at the shared mapping base",
        )
        checks.ok(
            re.search(
                rf"FORGEFRAME: m2a process killed pid={ro_pid} name=m4a-ro-receiver "
                r"reason=user-write-denied",
                log,
            )
            is not None,
            "receiver kill line names user-write-denied",
        )
    for check in [
        "fb-map-denied result=PASS value=-3",
        "input-read-denied result=PASS value=-3",
        "shm-map-forged-999 result=PASS value=-1",
        "shm-map-empty-table result=PASS value=-1",
        "shm-create-too-large result=PASS value=-12",
        "shm-map-ro-create result=PASS value=0",
        "shm-map-rw-create result=PASS",
        "shm-map-ro-invalid-flag result=PASS value=-1",
        "shm-map-ro-unmap-rw result=PASS value=0",
        "shm-map-readonly result=PASS",
        "shm-map-ro-content result=PASS value=305419896",
        "shm-map-ro-handle-close result=PASS value=0",
        "shm-map-ro-after-handle-close result=PASS value=305419896",
        "shm-map-ro-unmap result=PASS value=0",
        "shm-seal-create result=PASS value=0",
        "shm-seal-bad-handle result=PASS value=-1",
        "shm-seal-rw-map result=PASS",
        "shm-seal-refused-owner-writable result=PASS value=-3",
        "shm-seal-owner-unmap result=PASS value=0",
        "shm-seal-window-create result=PASS value=0",
        "shm-seal-refused-receiver-writable result=PASS value=-3",
        "shm-seal-window-destroy result=PASS value=0",
        "shm-seal result=PASS value=0",
        "shm-seal-again result=PASS value=0",
        "shm-map-after-seal-owner-writable-denied result=PASS value=-3",
        "shm-map-after-seal-readonly result=PASS",
        "shm-map-after-seal-content result=PASS value=1587609601",
        "shm-map-after-seal-receiver-writable-denied result=PASS",
        "shm-seal-handle-close result=PASS value=0",
        "shm-seal-after-handle-close result=PASS value=1587609601",
        "shm-seal-unmap result=PASS value=0",
        "shm-map-twenty result=PASS value=20",
        "shm-map-twenty-first-denied result=PASS value=-11",
        "handle-table-twenty result=PASS value=20",
        "handle-table-twenty-first-denied result=PASS value=-11",
        "system-objects-twenty result=PASS value=20",
        "system-keep-twenty-mapped result=PASS value=20",
        "system-objects-twenty-more result=PASS value=20",
        "handle-table-after-mappings-denied result=PASS value=-11",
        "channel-open-twice result=PASS value=-7",
        "channel-send-bad-peer result=PASS value=-1",
        "channel-send-bad-pointer result=PASS value=-2",
        "channel-recv-bad-pointer result=PASS value=-2",
        "channel-send-forged-handle result=PASS value=-1",
        "window-create result=PASS value=0",
        "window-create-second result=PASS value=0",
        "window-move result=PASS value=0",
        "window-resize result=PASS value=0",
        "window-raise result=PASS value=0",
        "window-hide result=PASS value=0",
        "window-show result=PASS value=0",
        "window-destroy result=PASS value=0",
        "window-destroy-second result=PASS value=0",
        "queue-drain-eight-acks result=PASS value=8",
    ]:
        checks.ok(check in log, f"probe check {check}")
    checks.ok("FORGEFRAME: m4a compositor ack-failed" in log and "ret=-4" in log, "channel queue-full returned -4")
    checks.ok(
        "FORGEFRAME: m4a compositor window-move" in log and "id=7 x=920 y=120" in log,
        "window move handled",
    )
    checks.ok(
        "FORGEFRAME: m4a compositor window-resize" in log and "id=7 w=96 h=64" in log,
        "window resize handled",
    )
    checks.ok("FORGEFRAME: m4a compositor window-raise" in log and "id=7 z=3" in log, "window raise moved window 7 to the top z-order")
    checks.ok("FORGEFRAME: m4a compositor window-show" in log and "visible=0" in log, "window hide handled")
    checks.ok("FORGEFRAME: m4a compositor window-show" in log and "visible=1" in log, "window show handled")
    checks.ok("FORGEFRAME: m4a compositor window-destroy" in log and "id=7" in log, "window destroy handled")
    checks.ok("FORGEFRAME: m4a compositor window-destroy" in log and "id=8" in log, "second window destroy handled")
    checks.ok("FORGEFRAME: m4a compositor peer-gone" in log, "compositor handled client peer-gone")
    crash_match = re.search(
        r"FORGEFRAME: m4a gate client-crash pid=(\d+) reason=divide-error compositor-alive=yes",
        log,
    )
    checks.ok(crash_match is not None, "client crash left the compositor alive")
    if crash_match:
        crash_pid = crash_match.group(1)
        checks.ok(
            f"FORGEFRAME: m2a process killed pid={crash_pid} name=demo-crash reason=divide-error" in log,
            "kernel contained the client divide-error fault",
        )
        peer_gone = f"FORGEFRAME: m4a compositor peer-gone pid={crash_pid} windows-removed=1"
        checks.ok(peer_gone in log, "client crash removed only its window")
        peer_index = log.find(peer_gone)
        before_peer = log[max(0, peer_index - 400):peer_index] if peer_index >= 0 else ""
        checks.ok(
            "FORGEFRAME: m4a compositor frame=" in before_peer and "windows=2" in before_peer,
            "two demo windows remained after the client crash",
        )
    probe_map = re.search(
        r"FORGEFRAME: m4a shm map pid=(\d+) handle=0 base=0x40000000 pages=6 object=(\d+)",
        log,
    )
    demo_before = []
    if probe_map:
        demo_before = re.findall(
            r"FORGEFRAME: m4a shm map pid=(\d+) handle=0 base=0x40000000 pages=40 object=(\d+)",
            log[: probe_map.start()],
        )
    checks.ok(
        probe_map is not None
        and len(demo_before) >= 2
        and all(obj != probe_map.group(2) for _, obj in demo_before),
        "probe handle 0 maps its own object, not a demo client's buffer",
    )
    checks.ok(
        "FORGEFRAME: m4a gate no-leak" in log and "pass=yes" in log,
        "frames and heap returned to baseline after all processes exited",
    )
    sleep_done = re.findall(
        r"FORGEFRAME: m4a sleep done pid=\d+ deadline=\d+ now=\d+ slices-while-asleep=(\d+) run-ticks-while-asleep=(\d+)",
        log,
    )
    checks.ok(
        len(sleep_done) > 0 and all(a == "0" and b == "0" for a, b in sleep_done),
        "sleeping process used no time slices while asleep",
    )
    checks.ok(
        "FORGEFRAME: m4a gate sleep" in log and "slices-while-asleep=0" in log and "violations=0" in log,
        "kernel sleep gate passed",
    )
    checks.ok("FORGEFRAME: m4a compositor ended" in log and "action=restore-kernel-console" in log, "compositor end restored console")
    checks.ok("FORGEFRAME: m4a console restored action=redraw" in log, "kernel console restored")
    checks.ok("FORGEFRAME: M4A PASS" in log, "kernel logged M4A PASS")
    checks.ok(
        serial_tail.serial_dropped_count(log) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log)})",
    )
    checks.ok("FORGEFRAME: FATAL" not in log, "no kernel FATAL")
    checks.ok("KERNEL PANIC" not in log, "no kernel panic")


def check_crash_log(checks: Checks, log: str) -> None:
    checks.ok("FORGEFRAME: m4a compositor crash-now ticks=" in log, "compositor crashed on purpose")
    checks.ok(
        "name=compositor reason=divide-error" in log,
        "kernel contained the compositor divide-error fault",
    )
    checks.ok(
        "FORGEFRAME: m4a compositor ended" in log
        and "reason=divide-error action=restore-kernel-console" in log,
        "kernel logged why it took the screen back",
    )
    checks.ok("FORGEFRAME: m4a console restored action=redraw" in log, "kernel redrew the text console")
    checks.ok("FORGEFRAME: m4a crash screenshot-ready" in log, "crash gate requested screenshot")
    checks.ok("FORGEFRAME: m4a crash screenshot-done" in log, "crash gate continued after screenshot")
    checks.ok("FORGEFRAME: m4a crash no-leak" in log and "pass=yes" in log, "no leak after compositor crash")
    checks.ok("FORGEFRAME: M4A CRASH PASS" in log, "kernel logged M4A CRASH PASS")
    checks.ok(
        serial_tail.serial_dropped_count(log) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log)})",
    )
    checks.ok("FORGEFRAME: FATAL" not in log, "no kernel FATAL")
    checks.ok("KERNEL PANIC" not in log, "no kernel panic")


def check_crash_pixels(checks: Checks, width: int, height: int, pixels: bytes) -> None:
    checks.ok(width == 1280 and height == 800, f"screenshot is 1280x800 (got {width}x{height})")
    if width != 1280 or height != 800:
        return
    bg = pixel_at(pixels, width, 10, 10)
    checks.ok(bg == CONSOLE_BG, f"restored console background at (10,10) = {CONSOLE_BG} (got {bg})")
    text_pixels = count_colour(pixels, width, height, CONSOLE_TEXT)
    desktop_pixels = count_colour(pixels, width, height, DESKTOP)
    border_pixels = count_colour(pixels, width, height, BORDER)
    checks.ok(text_pixels > 100, f"restored console contains text pixels ({text_pixels})")
    checks.ok(desktop_pixels == 0, f"desktop colour is gone after compositor crash ({desktop_pixels} pixels)")
    checks.ok(border_pixels == 0, f"window border colour is gone after compositor crash ({border_pixels} pixels)")


def check_desktop_log(checks: Checks, log: str) -> None:
    checks.ok("FORGEFRAME: boot profile=desktop" in log, "boot profile is desktop")
    checks.ok(
        re.search(
            r"FORGEFRAME: m4a desktop start profile=desktop compositor-pid=\d+ shell-pid=\d+ live=\d+",
            log,
        )
        is not None,
        "supervisor started compositor and shell only on the desktop profile",
    )
    checks.ok(
        "FORGEFRAME: m4a compositor ready" in log
        and "FORGEFRAME: m4c shell ready" in log,
        "compositor and shell ready",
    )
    checks.ok("FORGEFRAME: m4a fb mapped" in log, "compositor mapped framebuffer")
    checks.ok("FORGEFRAME: m3b shell ready" in log, "shell started with desktop")
    checks.ok(
        "FORGEFRAME: m4c shell taskbar shown w=1280 h=48" in log,
        "shell drew the taskbar without a demo window",
    )
    checks.ok(
        "FORGEFRAME: m4g compositor wallpaper source=svg theme=dark size=1280x800 cached=yes"
        in log,
        "compositor rendered the SVG wallpaper once for the screen",
    )
    checks.ok(
        "FORGEFRAME: m4d demo" not in log and "toolkit-demo" not in log,
        "desktop profile did not auto-launch the toolkit demo",
    )
    checks.ok(
        "FORGEFRAME: m4a compositor idle" in log and "action=input-read-block" in log,
        "desktop idle compositor blocked in input_read",
    )
    checks.ok("Built-in commands" in log, "shell answered help over COM1 while desktop was running")
    checks.ok(
        serial_tail.serial_dropped_count(log) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log)})",
    )
    checks.ok("FORGEFRAME: FATAL" not in log, "no kernel FATAL")
    checks.ok("KERNEL PANIC" not in log, "no kernel panic")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mode", choices=("gate", "crash", "desktop"), default="gate")
    parser.add_argument("--image", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--png", default=None)
    parser.add_argument("--timeout", type=float, default=120.0)
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")
    log_path = args.log_prefix + ".log"
    png_path = args.png or (args.log_prefix + ".png")
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(png_path)), exist_ok=True)

    checks = Checks()
    guest = Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=args.mode in ("gate", "crash"),
        serial_input=args.mode == "desktop",
    )
    try:
        if args.mode == "gate":
            ready = guest.wait_for(b"FORGEFRAME: m4a gate screenshot-ready")
            checks.ok(ready, "gate reached screenshot-ready")
            width, height, pixels = screenshot.capture_settled(guest, png_path, since=0)
            check_desktop_pixels(checks, width, height, pixels)
            exit_code = guest.wait_exit()
            checks.ok(exit_code == GATE_EXIT, f"QEMU exit status {GATE_EXIT} (got {exit_code})")
            log = guest.serial_bytes.decode("utf-8", errors="replace")
            check_gate_log(checks, log)
        elif args.mode == "crash":
            ready = guest.wait_for(b"FORGEFRAME: m4a crash screenshot-ready")
            checks.ok(ready, "crash gate reached screenshot-ready")
            width, height, pixels = guest.capture(png_path)
            check_crash_pixels(checks, width, height, pixels)
            exit_code = guest.wait_exit()
            checks.ok(exit_code == CRASH_EXIT, f"QEMU exit status {CRASH_EXIT} (got {exit_code})")
            log = guest.serial_bytes.decode("utf-8", errors="replace")
            check_crash_log(checks, log)
        else:
            # Record the log offset before the shell queues its taskbar update:
            # the compositor draws that frame after the marker, so the idle
            # marker that follows it proves the taskbar is on screen.
            since = len(guest.serial_bytes)
            ready = guest.wait_for(b"FORGEFRAME: m4c shell taskbar shown w=1280 h=48")
            checks.ok(ready, "desktop reached taskbar shown state with no demo window")
            width, height, pixels = screenshot.capture_settled(guest, png_path, since=since)
            check_desktop_profile_pixels(checks, width, height, pixels)
            prompt_ok = guest.wait_for(PROMPT, timeout=30.0)
            checks.ok(prompt_ok, "shell prompt appeared over COM1")
            if prompt_ok:
                start = len(guest.serial_bytes)
                guest.send_line("help")
                deadline = time.monotonic() + 20.0
                while time.monotonic() < deadline:
                    guest.read_serial(0.05)
                    if b"Built-in commands" in guest.serial_bytes[start:] and PROMPT in guest.serial_bytes[start:]:
                        break
            log = guest.serial_bytes.decode("utf-8", errors="replace")
            check_desktop_log(checks, log)
    finally:
        guest.close()

    print(f"  screenshot: {png_path}")
    print(f"  serial log: {log_path}")
    print(f"M4A {args.mode.upper()} {'PASS' if checks.failures == 0 else 'FAIL'} checks={checks.passed}/{checks.passed + checks.failures}")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
