#!/usr/bin/env python3
"""Milestone 4B input/focus/drag/SHM-limit gate.

Boots the dedicated `m4b-gate-test` image at 256 MiB or 512 MiB. The kernel
gate logs phase markers; this harness sends real mouse moves, clicks, wheel and
key events through QMP `input-send-event`, checks serial logs for focus/z-order
and per-client input delivery, drags window A and pixel-checks the final QEMU
screenshot, and requires QEMU exit status 77 (0x26).
"""

from __future__ import annotations

import argparse
import os
import re
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m4a_test as m4a  # noqa: E402
import screenshot  # noqa: E402

GATE_EXIT = 77  # (0x26 << 1) | 1
DESKTOP = m4a.DESKTOP
BORDER = m4a.BORDER
TITLE = m4a.TITLE
MARKER_A = m4a.MARKER_A
MARKER_B = m4a.MARKER_B
FRAME7_A = m4a.FRAME7_A
FRAME7_B = m4a.FRAME7_B
FOCUS_BORDER = m4a.FOCUS_ACCENT
CURSOR_WHITE = (0xFF, 0xFF, 0xFF)

CURSOR_RE = re.compile(rb"FORGEFRAME: m4b compositor cursor x=(-?\d+) y=(-?\d+)")
CURSOR_INIT_RE = re.compile(rb"FORGEFRAME: m4b compositor cursor-init x=(-?\d+) y=(-?\d+)")
CLICK_FOCUS_RE = re.compile(
    r"FORGEFRAME: m4b compositor click-focus owner=(\d+) id=(\d+) z=(\d+) title=(\d+)"
)
KEY_ROUTE_RE = re.compile(
    r"FORGEFRAME: m4b compositor key-route owner=(\d+) id=(\d+) kind=(\d+) code=(\d+) mods=(\d+) result=(-?\d+)"
)
CLIENT_INPUT_RE = re.compile(
    r"FORGEFRAME: m4b client input role=([AB]) kind=(\d+) code=(\d+) mods=(\d+) value=(-?\d+) dx=(-?\d+) dy=(-?\d+)"
)


def yes_no(flag: bool) -> str:
    return "yes" if flag else "no"


def key_event(qcode: str, down: bool) -> dict:
    return {"type": "key", "data": {"key": {"type": "qcode", "data": qcode}, "down": down}}


def btn_event(button: str, down: bool) -> dict:
    return {"type": "btn", "data": {"button": button, "down": down}}


def rel_event(axis: str, value: int) -> dict:
    return {"type": "rel", "data": {"axis": axis, "value": value}}


class Harness:
    def __init__(self, guest: m4a.Guest) -> None:
        self.guest = guest
        self.qmp_errors: list[str] = []

    def send_events(self, events: list[dict]) -> None:
        if self.guest.qmp is None:
            self.qmp_errors.append("qmp-unavailable")
            return
        try:
            reply = self.guest.qmp.command("input-send-event", {"events": events})
        except OSError as error:
            self.qmp_errors.append(str(error))
            return
        if "error" in reply:
            self.qmp_errors.append(str(reply["error"]))

    def wait_log(self, predicate, timeout: float = 30.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.guest.read_serial(0.03)
            if predicate(self.guest.serial_bytes):
                return True
            if self.guest.process.poll() is not None:
                self.guest.read_serial(0.2)
                return predicate(self.guest.serial_bytes)
        return predicate(self.guest.serial_bytes)

    def wait_marker(self, marker: bytes, timeout: float = 60.0) -> bool:
        return self.wait_log(lambda data: marker in data, timeout)

    def text(self) -> str:
        return self.guest.serial_bytes.decode("utf-8", errors="replace")

    def key_tap(self, qcode: str, hold: float = 0.06) -> None:
        self.send_events([key_event(qcode, True)])
        time.sleep(hold)
        self.send_events([key_event(qcode, False)])
        time.sleep(hold)

    def click(self, button: str = "left", hold: float = 0.08) -> None:
        self.send_events([btn_event(button, True)])
        time.sleep(hold)
        self.send_events([btn_event(button, False)])
        time.sleep(hold)

    def cursor_position(self) -> tuple[int, int]:
        matches = CURSOR_RE.findall(self.guest.serial_bytes)
        if matches:
            return int(matches[-1][0]), int(matches[-1][1])
        init = CURSOR_INIT_RE.findall(self.guest.serial_bytes)
        if init:
            return int(init[-1][0]), int(init[-1][1])
        return 640, 400

    def move_cursor_to(self, target_x: int, target_y: int, timeout: float = 8.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.guest.read_serial(0.02)
            x, y = self.cursor_position()
            if (x, y) == (target_x, target_y):
                return True
            before = len(CURSOR_RE.findall(self.guest.serial_bytes))
            dx = target_x - x
            dy = target_y - y
            step_x = max(-80, min(80, dx))
            step_y = max(-80, min(80, dy))
            events = []
            if step_x:
                events.append(rel_event("x", step_x))
            if step_y:
                events.append(rel_event("y", step_y))
            if not events:
                return True
            self.send_events(events)
            # Wait for one cursor log from this move before the next correction.
            wait_deadline = min(deadline, time.monotonic() + 1.0)
            while time.monotonic() < wait_deadline:
                self.guest.read_serial(0.02)
                if len(CURSOR_RE.findall(self.guest.serial_bytes)) > before:
                    break
        x, y = self.cursor_position()
        return (x, y) == (target_x, target_y)


def check_boot_log(checks: m4a.Checks, log: str) -> dict:
    checks.ok(
        "FORGEFRAME: m4b idt gates vectors=65,66,67 present=3 handler-match=3"
        in log
        and "ist-zero=3/3" in log
        and "verified=yes" in log,
        "IDT gates installed for vectors 65, 66 and 67",
    )
    route = re.search(
        r"FORGEFRAME: m3b ioapic route irq=12 gsi=\d+ vector=67 [^\r\n]*readback=yes",
        log,
    )
    checks.ok(route is not None, "IOAPIC ISA IRQ12 routed to vector 67 with readback")
    checks.ok(
        "FORGEFRAME: m4b ioapic mask" in log and "mouse-irq=12 mouse-vector=67" in log,
        "IOAPIC verified three unmasked routes (keyboard, COM1, mouse)",
    )
    mouse_match = re.search(
        r"FORGEFRAME: m4b mouse init ready=yes wheel=(yes|no) device-id=(\d+) packets=(\d+) irq=12 vector=67",
        log,
    )
    checks.ok(mouse_match is not None, "PS/2 mouse initialised on i8042 aux / IRQ12")
    checks.ok(
        "FORGEFRAME: m4b input init ring-size=512 event-bytes=32 mouse-irq=12 vector=67 compositor-only=yes"
        in log,
        "input ring limits logged",
    )

    ipc_match = re.search(
        r"FORGEFRAME: m4a ipc init max-handles=(\d+) max-shm-objects=(\d+) "
        r"max-shm-object-pages=(\d+) max-shm-object-bytes=(\d+) max-shm-total-pages=(\d+) "
        r"max-shm-total-cap-pages=(\d+) free-frames-at-init=(\d+) max-mappings-per-process=(\d+) "
        r"shm-map-base=0x([0-9a-f]+) shm-map-stride=(\d+) channel-capacity=(\d+) message-bytes=(\d+)",
        log,
    )
    checks.ok(ipc_match is not None, "reworked shared-memory limits logged")
    if ipc_match:
        (
            max_handles,
            max_objects,
            object_pages,
            object_bytes,
            total_pages,
            total_cap,
            free_frames,
            max_mappings,
            map_base,
            map_stride,
            channel_capacity,
            message_bytes,
        ) = (int(value, 16) if index == 8 else int(value) for index, value in enumerate(ipc_match.groups()))
        checks.ok(
            max_handles == 20
            and max_objects == 72
            and object_pages == 2025
            and object_bytes == 8294400
            and max_mappings == 20
            and map_base == 0x40000000
            and map_stride == 8294400,
            "SHM object limit 2025 pages (8,294,400 bytes) and stride 8,294,400",
        )
        checks.ok(
            total_cap == 16384
            and total_pages == min(total_cap, free_frames // 8)
            and total_pages >= 2025,
            f"system SHM page limit = min(16384, free_frames/8) = {total_pages} (free={free_frames})",
        )
        checks.ok(channel_capacity == 8 and message_bytes == 64, "channel limits unchanged")
    checks.ok(
        "max-shm-pages-per-process=4096 max-shm-bytes-per-process=16777216" in log,
        "per-process SHM quota 4096 pages (16 MiB) documented",
    )
    checks.ok(
        "FORGEFRAME: m4a fb mapped" in log and "desktop-input=compositor" in log,
        "framebuffer mapped and desktop keyboard routed to compositor",
    )
    wheel = bool(mouse_match and mouse_match.group(1) == "yes")
    return {"wheel": wheel}


def check_pixels(checks: m4a.Checks, width: int, height: int, pixels: bytes) -> None:
    checks.ok(width == 1280 and height == 800, f"screenshot is 1280x800 (got {width}x{height})")
    if width != 1280 or height != 800:
        return
    # Window A was dragged by its title bar from (120,100) to (360,560) and is
    # focused, so it has the 1 px accent stroke and full-brightness content.
    # Window B stays put and unfocused: M4V-1D dims it slightly and its 1 px
    # stroke is the subtle hairline over surface_layer.
    points = [
        ("wallpaper top-left (10,10)", 10, 10, m4a.wallpaper_colour(10, height)),
        ("old window A area is wallpaper (121,110)", 121, 110, m4a.wallpaper_colour(110, height)),
        ("old window A area is wallpaper (138,142)", 138, 142, m4a.wallpaper_colour(142, height)),
        ("focused window A left hairline stroke (360,570)", 360, 570, FOCUS_BORDER),
        ("focused window A marker (378,610)", 378, 610, MARKER_A),
        ("focused window A frame-7 content (462,694)", 462, 694, FRAME7_A),
        ("focused window A bottom hairline stroke (490,755)", 490, 755, FOCUS_BORDER),
        ("window B left hairline stroke (560,310)", 560, 310, m4a.INACTIVE_BORDER),
        ("window B marker (578,350)", 578, 350, m4a.inactive_dim(MARKER_B)),
        ("window B frame-7 content (662,434)", 662, 434, m4a.inactive_dim(FRAME7_B)),
        ("software cursor white pixel (493,578)", 493, 578, CURSOR_WHITE),
        ("wallpaper between old A and B (400,400)", 400, 400, m4a.wallpaper_colour(400, height)),
    ]
    for label, x, y, expected in points:
        actual = m4a.pixel_at(pixels, width, x, y)
        checks.ok(actual == expected, f"{label} = {expected} (got {actual})")
    # M4V-1D: the focused title bar is mica (not the flat legacy TITLE).
    title = m4a.pixel_at(pixels, width, 490, 572)
    checks.ok(
        title != TITLE
        and title != m4a.wallpaper_colour(572, height, 490, width)
        and all(abs(a - b) <= 12 for a, b in zip(title, DESKTOP)),
        f"focused window A title bar uses mica, not flat legacy TITLE (got {title})",
    )
    focus_pixels = m4a.count_colour(pixels, width, height, FOCUS_BORDER)
    checks.ok(focus_pixels > 100, f"focused accent border drawn in accent ({focus_pixels} pixels)")
    cursor_pixels = m4a.count_colour(pixels, width, height, CURSOR_WHITE)
    checks.ok(cursor_pixels > 10, f"software cursor drawn in white ({cursor_pixels} pixels)")


def check_logs(checks: m4a.Checks, log: str, wheel_sent: bool) -> None:
    spawn = re.search(
        r"FORGEFRAME: m4b gate spawn compositor-pid=(\d+) demo-a-pid=(\d+) demo-b-pid=(\d+)",
        log,
    )
    checks.ok(spawn is not None, "M4B gate spawned compositor and two demo clients")
    if spawn is None:
        return
    comp_pid, demo_a, demo_b = (int(value) for value in spawn.groups())
    idle_begin = log.find("FORGEFRAME: m4b gate idle-begin")
    idle_end = log.find("FORGEFRAME: m4b gate idle ", idle_begin)
    idle_segment = log[idle_begin:idle_end] if idle_begin >= 0 and idle_end > idle_begin else ""
    idle_frames = re.findall(
        r"FORGEFRAME: m4a compositor frame=[^\r\n]*pixels-copied=(\d+)", idle_segment
    )
    idle_pixels = sum(int(value) for value in idle_frames)
    idle_match = re.search(
        r"FORGEFRAME: m4b gate idle ticks-before=(\d+) ticks-after=(\d+) halts=(\d+) "
        r"idle-halts-before=(\d+) idle-halts-after=(\d+) ready-before=(\d+) ready-after=(\d+) "
        r"input-pending=(\d+) action=idle-halt",
        log,
    )
    checks.ok(
        idle_match is not None
        and int(idle_match.group(2)) > int(idle_match.group(1))
        and int(idle_match.group(3)) > 0
        and int(idle_match.group(5)) > int(idle_match.group(4))
        and int(idle_match.group(6)) == 0
        and int(idle_match.group(7)) == 0
        and int(idle_match.group(8)) == 0
        and idle_begin >= 0
        and idle_end > idle_begin
        and len(idle_frames) == 0
        and idle_pixels == 0,
        f"idle window measured 0 pixels copied ({len(idle_frames)} compositor frames) with no runnable work and CPU halting",
    )
    # The idle marker is logged only after the compositor stays quiet for its
    # grace period, so its frame count depends on when the demo traffic pauses.
    compositor_idle = re.search(
        r"FORGEFRAME: m4a compositor idle frames=(\d+) total-pixels=(\d+) action=input-read-block",
        log,
    )
    checks.ok(
        compositor_idle is not None
        and int(compositor_idle.group(1)) > 0
        and int(compositor_idle.group(2)) > 0,
        "idle compositor reported its real cumulative pixel counter and blocked in input_read",
    )
    cursor_init = re.search(
        r"FORGEFRAME: m4b compositor cursor-init x=(\d+) y=(\d+) w=12 h=18", log
    )
    checks.ok(
        cursor_init is not None and cursor_init.group(1) == "640" and cursor_init.group(2) == "400",
        "software cursor initialised at screen centre (640,400), 12x18",
    )
    checks.ok(
        "FORGEFRAME: m4b compositor cursor x=250 y=114" in log
        and "FORGEFRAME: m4b compositor cursor x=690 y=314" in log
        and "FORGEFRAME: m4b compositor cursor x=490 y=574" in log,
        "mouse moves reached A title bar (250,114), B title bar (690,314) and drag end (490,574)",
    )
    moves = CURSOR_RE.findall(log.encode("utf-8"))
    checks.ok(len(moves) >= 20, f"software cursor moved and was damage-logged ({len(moves)} moves)")
    coordinates = [(int(x), int(y)) for x, y in moves]
    checks.ok(
        all(0 <= x <= 1268 and 0 <= y <= 782 for x, y in coordinates),
        "cursor positions stayed clamped within the 1280x800 screen bounds",
    )
    checks.ok(
        (0, 0) in coordinates and (1268, 782) in coordinates,
        "cursor reached and clamped at top-left (0,0) and bottom-right (1268,782)",
    )
    # M4V-2: the anti-aliased cursor with soft shadow uses a 20x26 damage
    # rectangle, so a move copies the old and new rectangles (2 * 520 = 1040).
    cursor_frames = re.findall(
        r"FORGEFRAME: m4a compositor frame=\d+ windows=2 damage_rects=2 pixels-copied=1040",
        log,
    )
    checks.ok(
        len(cursor_frames) >= 8,
        f"cursor moves copied only old and new 20x26 rectangles ({len(cursor_frames)} frames at 1040 pixels)",
    )

    focus_events = CLICK_FOCUS_RE.findall(log)
    checks.ok(
        len(focus_events) == 3
        and focus_events[0] == (str(demo_a), "1", "1", "1")
        and focus_events[1] == (str(demo_b), "1", "1", "1")
        and focus_events[2] == (str(demo_a), "1", "1", "1"),
        f"click focus and raise order: expected A/B/A at z=1 title=1, got {focus_events}",
    )
    checks.ok(
        "FORGEFRAME: m4a compositor window-create" in log
        and "z=0" in log
        and "z=1" in log,
        "initial z-order had A at z=0 and B at z=1",
    )
    cycle = re.search(
        rf"FORGEFRAME: m4b compositor focus-cycle owner={demo_a} id=1 z=1 mode=alt-tab direction=-1",
        log,
    )
    checks.ok(cycle is not None, "Alt+Tab cycled focus to the lower window and raised it")
    checks.ok(
        "FORGEFRAME: m4b compositor shortcut-keyup code=15" in log,
        "Alt+Tab Tab key-up was consumed by the compositor",
    )
    desktop_toggles = re.findall(
        r"FORGEFRAME: m4b compositor desktop-toggle shown=([01]) windows=2", log
    )
    checks.ok(
        desktop_toggles == ["1", "0"],
        f"Win+D toggled desktop shown and restored windows ({desktop_toggles})",
    )
    checks.ok(
        log.count("pixels-copied=1024000") >= 3,
        "desktop show/restore each recomposed the full screen",
    )

    routes = KEY_ROUTE_RE.findall(log)
    routes_parsed = [
        {
            "owner": int(owner),
            "id": int(window_id),
            "kind": int(kind),
            "code": int(code),
            "mods": int(mods),
            "result": int(result),
        }
        for owner, window_id, kind, code, mods, result in routes
    ]
    a_routes = [r for r in routes_parsed if r["code"] == 30]
    b_routes = [r for r in routes_parsed if r["code"] == 48]
    checks.ok(
        len(a_routes) >= 2
        and all(r["owner"] == demo_a and r["id"] == 1 and r["result"] == 0 for r in a_routes)
        and any(r["kind"] == 1 for r in a_routes)
        and any(r["kind"] == 2 for r in a_routes),
        "key 'a' was routed only to focused client A (down and up)",
    )
    checks.ok(
        len(b_routes) >= 2
        and all(r["owner"] == demo_b and r["id"] == 1 and r["result"] == 0 for r in b_routes)
        and any(r["kind"] == 1 for r in b_routes)
        and any(r["kind"] == 2 for r in b_routes),
        "key 'b' was routed only to focused client B (down and up)",
    )
    f_routes = [r for r in routes_parsed if r["code"] == 33]
    checks.ok(
        len(f_routes) >= 2
        and all(r["owner"] == demo_b and r["id"] == 1 and r["result"] == 0 for r in f_routes)
        and any(r["kind"] == 1 and r["mods"] == 4 for r in f_routes)
        and any(r["kind"] == 2 and r["mods"] == 4 for r in f_routes),
        "Alt+F reached focused client B with Alt modifier state",
    )
    alt_routes = [r for r in routes_parsed if r["code"] == 56]
    checks.ok(
        len(alt_routes) >= 2
        and all(r["owner"] == demo_b and r["id"] == 1 and r["result"] == 0 for r in alt_routes)
        and any(r["kind"] == 1 and r["mods"] == 4 for r in alt_routes)
        and any(r["kind"] == 2 and r["mods"] == 0 for r in alt_routes),
        "Alt down/up pair for Alt+F was balanced on client B",
    )
    checks.ok(
        all(r["code"] not in (15, 32, 312, 347, 348) for r in routes_parsed),
        "shortcut keys Tab/D and Win modifiers were not delivered to any client",
    )
    shortcut_mods = re.findall(
        r"FORGEFRAME: m4b compositor shortcut-mod kind=\d+ code=\d+ mods=\d+ action=consume",
        log,
    )
    checks.ok(
        len(shortcut_mods) == 6,
        f"compositor consumed all 6 Alt/Win modifier down/up events ({len(shortcut_mods)})",
    )

    inputs = [
        {
            "role": role,
            "kind": int(kind),
            "code": int(code),
            "mods": int(mods),
            "value": int(value),
        }
        for role, kind, code, mods, value, _dx, _dy in CLIENT_INPUT_RE.findall(log)
    ]
    client_a_codes = {i["code"] for i in inputs if i["role"] == "A"}
    client_b_codes = {i["code"] for i in inputs if i["role"] == "B"}
    checks.ok(
        any(i["role"] == "A" and i["code"] == 30 and i["kind"] in (1, 2) for i in inputs),
        "focused client A logged key 'a'",
    )
    checks.ok(
        any(i["role"] == "B" and i["code"] == 48 and i["kind"] in (1, 2) for i in inputs),
        "focused client B logged key 'b'",
    )
    checks.ok(
        not any(i["role"] == "B" and i["code"] == 30 for i in inputs),
        "unfocused client B received no key 'a'",
    )
    checks.ok(
        not any(i["role"] == "A" and i["code"] == 48 for i in inputs),
        "unfocused client A received no key 'b'",
    )
    checks.ok(
        not any(i["code"] in (15, 32, 312, 347, 348) for i in inputs),
        "no client received Tab/D or Win shortcut modifier events",
    )
    b_alt = [i for i in inputs if i["role"] == "B" and i["code"] == 56]
    b_f = [i for i in inputs if i["role"] == "B" and i["code"] == 33]
    checks.ok(
        any(i["kind"] == 1 and i["mods"] == 4 for i in b_alt)
        and any(i["kind"] == 2 and i["mods"] == 0 for i in b_alt)
        and any(i["kind"] == 1 and i["mods"] == 4 for i in b_f)
        and any(i["kind"] == 2 and i["mods"] == 4 for i in b_f),
        "client B logged balanced Alt down/up and Alt+F down/up",
    )
    checks.ok(30 in client_a_codes and 48 in client_b_codes, "client key logs match focus")
    checks.ok(
        not any(r["result"] != 0 for r in routes_parsed),
        "all routed keys reported result=0",
    )

    checks.ok(
        "FORGEFRAME: m4b compositor window-drag owner="
        + str(demo_a)
        + " id=1 x=360 y=560" in log
        and f"FORGEFRAME: m4b compositor drag-end owner={demo_a} id=1" in log,
        "title-bar drag moved window A to (360,560) and released",
    )
    input_match = re.search(
        r"FORGEFRAME: m4b gate input pushed=(\d+) dropped=(\d+) ring-pending=(\d+) mouse-packets=(\d+) "
        r"sync-errors=(\d+) overflow-errors=(\d+) wheel=(yes|no)",
        log,
    )
    checks.ok(
        input_match is not None
        and int(input_match.group(1)) > 0
        and int(input_match.group(2)) == 0
        and int(input_match.group(3)) == 0
        and int(input_match.group(4)) > 0
        and int(input_match.group(5)) == 0
        and int(input_match.group(6)) == 0,
        "bounded input ring: events pushed and drained, mouse packets decoded, zero drops/sync/overflow errors",
    )
    checks.ok(
        "FORGEFRAME: m4b gate sync-loss" in log
        and "sync-errors-added=2 recovered-packets=2 fault=no probe=yes pass=yes" in log,
        "mouse sync loss recovered without a fault",
    )
    if wheel_sent:
        checks.ok(
            "FORGEFRAME: m4b compositor wheel value=" in log,
            "mouse wheel events reported by device reached compositor",
        )

    checks.ok(
        "FORGEFRAME: m4b probe check=input-read-denied result=PASS value=-3" in log,
        "non-compositor process cannot read input (-3)",
    )
    for check in [
        "shm-create-1080p result=PASS",
        "shm-size-1080p result=PASS value=8294400",
        "shm-map-1080p result=PASS",
        "shm-create-1080p-second result=PASS",
        "shm-map-1080p-second result=PASS",
        "shm-map-stride result=PASS value=8294400",
        "shm-map-edges-distinct result=PASS value=0",
        "shm-unmap-1080p result=PASS value=0",
        "shm-unmap-1080p-second result=PASS value=0",
        "shm-create-over-limit result=PASS value=-12",
        "shm-create-unaligned-1080p result=PASS value=-1",
        "process-quota-denied result=PASS value=-11",
        "process-quota-first-unchanged result=PASS value=8294400",
        "process-quota-fill-to-limit result=PASS",
        "process-quota-exact-denied result=PASS value=-11",
        "process-quota-fill-close result=PASS value=0",
        "system-limit-created-some result=PASS",
        "system-limit-denied result=PASS value=-11",
        "system-limit-reuse result=PASS",
    ]:
        checks.ok(check in log, f"buffer probe check {check}")
    checks.ok(
        re.search(
            r"FORGEFRAME: m4a shm create refused pid=\d+ reason=process-quota pages=2025 "
            r"used-pages=4050 max-pages-per-process=4096 max-bytes-per-process=16777216 ret=-11",
            log,
        )
        is not None,
        "over-quota SHM request returned -11 with no state change",
    )
    checks.ok("FORGEFRAME: m4b probe PASS failures=0" in log, "M4B buffer/input probe passed")
    noleak = re.search(
        r"FORGEFRAME: m4b gate no-leak label=final .*free-equal=yes.*heap-equal=yes.*live=0 zombies=0 table-occupied=0 pass=yes",
        log,
    )
    checks.ok(noleak is not None, "frames, heap and process table returned to baseline (no leaks)")
    checks.ok("FORGEFRAME: M4B PASS" in log, "kernel logged M4B PASS")
    checks.ok(
        m4a.serial_tail.serial_dropped_count(log) == 0,
        f"no dropped serial bytes (serial-dropped={m4a.serial_tail.serial_dropped_count(log)})",
    )
    checks.ok(
        "FORGEFRAME: FATAL" not in log
        and "KERNEL PANIC" not in log
        and "FORGEFRAME: EXCEPTION!" not in log,
        "no kernel FATAL, panic or exception in the run",
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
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

    checks = m4a.Checks()
    guest = m4a.Guest(args.image, args.memory, args.timeout, log_path, test_exit=True)
    harness = Harness(guest)
    wheel_sent = False
    try:
        # Boot to the idle desktop takes 40-65 s on a loaded TCG host; match
        # the 120 s boot timeout the M4A and M4C/M4E gates use.
        ready = harness.wait_marker(b"FORGEFRAME: m4b gate idle ", timeout=120.0)
        checks.ok(ready, "gate booted and reached idle desktop")
        wheel = "FORGEFRAME: m4b mouse init ready=yes wheel=yes" in harness.text()

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=move"), "phase move")
        moved_a = harness.move_cursor_to(250, 114)
        checks.ok(moved_a, "cursor moved to window A title bar (250,114)")

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=click-a"), "phase click-a")
        harness.click("left")

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=key-a"), "phase key-a")
        harness.key_tap("a")

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=click-b"), "phase click-b")
        moved_b = harness.move_cursor_to(690, 314)
        checks.ok(moved_b, "cursor moved to window B title bar (690,314)")
        harness.click("left")

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=key-b"), "phase key-b")
        harness.key_tap("b")
        if wheel:
            wheel_sent = True
            harness.click("wheel-up", hold=0.05)
            harness.click("wheel-down", hold=0.05)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=alt-f"), "phase alt-f")
        harness.send_events([key_event("alt", True)])
        time.sleep(0.06)
        harness.key_tap("f")
        harness.send_events([key_event("alt", False)])
        time.sleep(0.06)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=alt-tab"), "phase alt-tab")
        harness.send_events([key_event("alt", True)])
        time.sleep(0.06)
        harness.send_events([key_event("tab", True)])
        time.sleep(0.06)
        harness.send_events([key_event("tab", False)])
        time.sleep(0.06)
        harness.send_events([key_event("alt", False)])
        time.sleep(0.06)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=win-d"), "phase win-d")
        harness.send_events([key_event("meta_l", True)])
        time.sleep(0.06)
        harness.key_tap("d")
        harness.send_events([key_event("meta_l", False)])
        time.sleep(0.06)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=restore"), "phase restore")
        harness.send_events([key_event("meta_l", True)])
        time.sleep(0.06)
        harness.key_tap("d")
        harness.send_events([key_event("meta_l", False)])
        time.sleep(0.06)

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=clamp"), "phase clamp")
        moved_origin = harness.move_cursor_to(0, 0, timeout=10.0)
        checks.ok(moved_origin, "cursor moved to top-left clamp (0,0)")
        if moved_origin:
            harness.send_events([rel_event("x", -80), rel_event("y", -80)])
            time.sleep(0.1)
            harness.guest.read_serial(0.1)
            checks.ok(
                harness.cursor_position() == (0, 0),
                "cursor stayed clamped at top-left (0,0) after further movement",
            )
        moved_corner = harness.move_cursor_to(1268, 782, timeout=15.0)
        checks.ok(moved_corner, "cursor moved to bottom-right clamp (1268,782)")
        if moved_corner:
            harness.send_events([rel_event("x", 80), rel_event("y", 80)])
            time.sleep(0.1)
            harness.guest.read_serial(0.1)
            checks.ok(
                harness.cursor_position() == (1268, 782),
                "cursor stayed clamped at bottom-right (1268,782) after further movement",
            )

        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b gate phase=drag"), "phase drag")
        moved_drag_start = harness.move_cursor_to(250, 114)
        checks.ok(moved_drag_start, "cursor moved back to A title bar before drag")
        before_focus = len(CLICK_FOCUS_RE.findall(harness.text()))
        harness.send_events([btn_event("left", True)])
        time.sleep(0.08)
        harness.wait_log(
            lambda _data: len(CLICK_FOCUS_RE.findall(harness.text())) > before_focus,
            timeout=3.0,
        )
        dragged = harness.move_cursor_to(490, 574)
        checks.ok(dragged, "cursor dragged A title bar to (490,574)")
        harness.send_events([btn_event("left", False)])
        time.sleep(0.08)

        ready_shot = harness.wait_marker(b"FORGEFRAME: m4b gate screenshot-ready")
        checks.ok(ready_shot, "gate reached screenshot-ready after drag")
        width, height, pixels = screenshot.capture_settled(guest, png_path, since=0)
        check_pixels(checks, width, height, pixels)
        exit_code = guest.wait_exit()
        checks.ok(exit_code == GATE_EXIT, f"QEMU exit status {GATE_EXIT} (got {exit_code})")
        log = harness.text()
        checks.ok(not harness.qmp_errors, f"QMP input-send-event had no errors ({harness.qmp_errors})")
        check_boot_log(checks, log)
        if wheel_sent:
            checks.ok(
                "FORGEFRAME: m4b mouse init ready=yes wheel=yes" in log,
                "wheel-capable PS/2 device detected",
            )
        check_logs(checks, log, wheel_sent)
    finally:
        guest.close()
        print(f"  log: {log_path}")
        print(f"  png: {png_path}")
        print(f"  checks: {checks.passed} passed, {checks.failures} failed")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
