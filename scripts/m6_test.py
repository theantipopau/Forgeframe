#!/usr/bin/env python3
"""Milestone 6 USB (xHCI) input gate and desktop machine checks.

Modes:
  gate         Boot the m6-usb-gate-test image on q35 with qemu-xhci, a 4-port
               USB 2.0 hub, and usb-kbd and usb-mouse behind it. Drive QMP caps
               lock, 2,000 typed characters with mouse motion, typematic repeat,
               desktop focus/drag/right-click and shortcuts, keyboard/mouse
               device_del/device_add hot-plug behind the hub, tickless idle and
               leak checks. Requires QEMU exit 99 (0x31).
  desktop-ps2  Boot the desktop profile on q35 with usb=off and no USB
               devices; verify the PS/2-only machine reaches a working
               desktop (cursor motion, click and key routing).
  desktop-usb  Boot the desktop profile on q35 with usb=off,i8042=off and the
               xHCI keyboard/mouse; verify the USB-only machine does not hang
               and reaches a working desktop.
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
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402

GATE_EXIT = 99  # (0x31 << 1) | 1
ALPHABET = "abcdefghijklmnopqrstuvwxyz"
TEXT_TOTAL = 2_000
TEXT_BATCH = 2
USB_DEVICES_GATE = [
    "qemu-xhci,id=xhci",
    # Root port 1 holds a 4-port USB 2.0 hub; keyboard port 1 and mouse port 2
    # are downstream of it. QEMU addresses hub ports as <root-port>.<hub-port>.
    "usb-hub,bus=xhci.0,port=1,id=hub0,ports=4",
    "usb-kbd,bus=xhci.0,port=1.1,id=kbd",
    "usb-mouse,bus=xhci.0,port=1.2,id=mouse",
]
USB_DEVICES_ONLY = [
    "qemu-xhci,id=xhci",
    "usb-kbd,bus=xhci.0,id=kbd",
    "usb-mouse,bus=xhci.0,id=mouse",
]


def expected_text() -> str:
    return "".join(ALPHABET[i % len(ALPHABET)] for i in range(TEXT_TOTAL))


def key_event(qcode: str, down: bool) -> dict:
    return {"type": "key", "data": {"key": {"type": "qcode", "data": qcode}, "down": down}}


def btn_event(button: str, down: bool) -> dict:
    return {"type": "btn", "data": {"button": button, "down": down}}


def rel_event(axis: str, value: int) -> dict:
    return {"type": "rel", "data": {"axis": axis, "value": value}}


def qmp_send(guest: m4a.Guest, events: list[dict], errors: list[str]) -> None:
    if guest.qmp is None:
        errors.append("qmp-unavailable")
        return
    try:
        reply = guest.qmp.command("input-send-event", {"events": events})
    except OSError as error:
        errors.append(str(error))
        return
    if "error" in reply:
        errors.append(str(reply["error"]))


def qmp_command(guest: m4a.Guest, command: str, arguments: dict, errors: list[str]) -> bool:
    if guest.qmp is None:
        errors.append("qmp-unavailable")
        return False
    try:
        reply = guest.qmp.command(command, arguments)
    except OSError as error:
        errors.append(str(error))
        return False
    if "error" in reply:
        errors.append(f"{command}: {reply['error']}")
        return False
    return True


def run_gate(image: str, memory: str, log_path: str, timeout: float, checks: m4a.Checks) -> None:
    guest = m4a.Guest(
        image,
        memory,
        timeout,
        log_path,
        test_exit=True,
        machine_options=",usb=off",
        usb_devices=USB_DEVICES_GATE,
    )
    harness = m4b.Harness(guest)
    errors: list[str] = []
    try:
        checks.ok(harness.wait_marker(b"FORGEFRAME: m6 gate enumeration ", timeout=60.0), "gate booted and enumerated USB")
        checks.ok(harness.wait_marker(b"FORGEFRAME: m6 gate baseline ", timeout=10.0), "gate recorded leak baseline")
        enum_match = re.search(
            r"FORGEFRAME: m6 gate enumeration ready=yes hub=1 kbd=1 mouse=1 present=3 xhci-frames=4 device-frames=15 owned-frames=19",
            harness.text(),
        )
        checks.ok(enum_match is not None, "controller, hub and both devices bound with driver-owned DMA frames")
        boot_log = harness.text()
        checks.ok(
            re.search(
                r"FORGEFRAME: m6 usb hub port=\d+ slot=\d+ speed=(?:high|full) vendor=0x[0-9a-f]{4} product=0x[0-9a-f]{4} ports=4 superspeed=no characteristics=0x[0-9a-f]{4} power-on-good-ms=\d+ current-ma=\d+ driver=usb-hub reason=ok",
                boot_log,
            )
            is not None,
            "USB 2.0 hub descriptor parsed (4 ports) and hub driver bound",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m6 usb hub-init port=\d+ slot=\d+ ports=4 powered=4 power-set=yes superspeed=no .* status=ok",
                boot_log,
            )
            is not None,
            "all four hub ports powered with SET_FEATURE(PORT_POWER)",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m6 usb hub-port hub-slot=\d+ port=1 action=reset status=ok connected=yes enabled=yes powered=yes speed=\w+ change-cleared=yes route=0x1 depth=1",
                boot_log,
            )
            is not None
            and re.search(
                r"FORGEFRAME: m6 usb hub-port hub-slot=\d+ port=2 action=reset status=ok connected=yes enabled=yes powered=yes speed=\w+ change-cleared=yes route=0x2 depth=1",
                boot_log,
            )
            is not None,
            "hub ports 1 and 2 reset, change bits cleared, children enumerated by route",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m6 usb device port=\d+ route=0x1 depth=1 parent-slot=\d+ parent-port=1 slot=\d+ speed=full .* driver=usb-kbd reason=ok",
                boot_log,
            )
            is not None
            and re.search(
                r"FORGEFRAME: m6 usb device port=\d+ route=0x2 depth=1 parent-slot=\d+ parent-port=2 slot=\d+ speed=full .* driver=usb-mouse reason=ok",
                boot_log,
            )
            is not None,
            "keyboard and mouse enumerated behind the hub with route strings and TT fields",
        )

        # Caps Lock LED, then exact 2,000-character text with mouse motion.
        checks.ok(harness.wait_marker(b"FORGEFRAME: m6 gate phase=text-ready", timeout=20.0), "phase text-ready")
        harness.key_tap("caps_lock", hold=0.10)
        checks.ok(
            harness.wait_log(
                lambda data: b"FORGEFRAME: m6 usb kbd leds num=0 caps=1 scroll=0 status=ok" in data,
                timeout=10.0,
            ),
            "Caps Lock LED SET_REPORT completed (caps=1)",
        )

        expected = expected_text()
        text_failed = False
        for start in range(0, TEXT_TOTAL, TEXT_BATCH):
            chunk = expected[start : start + TEXT_BATCH]
            events: list[dict] = []
            # Move the USB mouse on every batch while typing.
            events.append(rel_event("x", 1))
            events.append(rel_event("y", 1))
            for char in chunk:
                events.append(key_event(char, True))
                events.append(key_event(char, False))
            qmp_send(guest, events, errors)
            count = start + TEXT_BATCH
            marker = f"FORGEFRAME: m6 text progress={count} status=next".encode()
            if not harness.wait_marker(marker, timeout=20.0):
                checks.ok(False, f"text progress={count}")
                text_failed = True
                break
        checks.ok(not text_failed and len(errors) == 0, "typed 2,000 characters through the USB keyboard")
        text_done = harness.wait_marker(b"FORGEFRAME: m6 text-done keys=2000", timeout=10.0)
        checks.ok(text_done, "probe logged text-done keys=2000")
        match = re.search(
            r"FORGEFRAME: m6 text-done keys=2000 extra-mouse=(\d+) text=([a-z]+)",
            harness.text(),
        )
        checks.ok(
            match is not None and int(match.group(1)) > 0 and match.group(2) == expected,
            "reconstructed text matches the 2,000 typed characters while the mouse moved",
        )
        if match:
            print(f"  [info] text extra-mouse={match.group(1)} length={len(match.group(2))}")

        # Caps Lock LED off, then hold 'z' for typematic repeat.
        harness.key_tap("caps_lock", hold=0.10)
        checks.ok(
            harness.wait_log(
                lambda data: b"FORGEFRAME: m6 usb kbd leds num=0 caps=0 scroll=0 status=ok" in data,
                timeout=10.0,
            ),
            "Caps Lock LED cleared via SET_REPORT (caps=0)",
        )
        qmp_send(guest, [key_event("z", True)], errors)
        time.sleep(1.2)
        qmp_send(guest, [key_event("z", False)], errors)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 repeat key=z downs=", timeout=10.0),
            "probe logged typematic repeat result",
        )
        repeat_match = re.search(
            r"FORGEFRAME: m6 repeat key=z downs=(\d+) pass=(yes|no)",
            harness.text(),
        )
        checks.ok(
            repeat_match is not None and int(repeat_match.group(1)) >= 4 and repeat_match.group(2) == "yes",
            "typematic repeat produced key-down events from tick deadlines",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate text-complete ", timeout=20.0),
            "gate text phase completed",
        )
        text_complete = re.search(
            r"FORGEFRAME: m6 gate text-complete key-downs=(\d+) key-ups=(\d+) repeats=(\d+) mouse-moves=(\d+) "
            r"led-updates=(\d+) led-failures=0 rollover=0 ctrl-ok=(\d+) ctrl-fail=0",
            harness.text(),
        )
        checks.ok(
            text_complete is not None
            and int(text_complete.group(1)) >= 2000
            and int(text_complete.group(2)) >= 2000
            and int(text_complete.group(3)) >= 3
            and int(text_complete.group(4)) > 0
            and int(text_complete.group(5)) >= 2,
            "gate counters: key down/up, repeats, mouse moves, LED updates, zero failures",
        )

        # Desktop phase: focus, drag, right-click, modifiers and shortcuts.
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate spawn compositor-pid=", timeout=20.0),
            "gate spawned compositor and demo windows",
        )
        spawn_match = re.search(
            r"FORGEFRAME: m6 gate spawn compositor-pid=(\d+) demo-a-pid=(\d+) demo-b-pid=(\d+)",
            harness.text(),
        )
        checks.ok(spawn_match is not None, "parsed compositor/demo pids")
        demo_a = int(spawn_match.group(2)) if spawn_match else -1
        demo_b = int(spawn_match.group(3)) if spawn_match else -1
        checks.ok(harness.wait_marker(b"FORGEFRAME: m6 gate phase=desktop-ready", timeout=20.0), "phase desktop-ready")
        checks.ok(harness.move_cursor_to(250, 114), "USB mouse moved cursor to window A title bar")
        harness.click("left")
        checks.ok(
            harness.wait_marker(f"FORGEFRAME: m4b compositor click-focus owner={demo_a}".encode(), timeout=10.0),
            "USB left click focused demo window A",
        )
        checks.ok(harness.move_cursor_to(690, 314), "USB mouse moved cursor to window B title bar")
        harness.click("left")
        checks.ok(
            harness.wait_marker(f"FORGEFRAME: m4b compositor click-focus owner={demo_b}".encode(), timeout=10.0),
            "USB left click focused demo window B",
        )

        # Shift+A, Ctrl+C, Alt+F delivered to focused B with modifier state.
        qmp_send(guest, [key_event("shift", True)], errors)
        time.sleep(0.06)
        harness.key_tap("a", hold=0.06)
        qmp_send(guest, [key_event("shift", False)], errors)
        time.sleep(0.06)
        checks.ok(
            harness.wait_log(
                lambda data: re.search(
                    rf"FORGEFRAME: m4b compositor key-route owner={demo_b} id=\d+ kind=\d+ code=30 mods=1 result=0".encode(),
                    data,
                )
                is not None,
                timeout=8.0,
            ),
            "Shift+A delivered with mods=1",
        )
        qmp_send(guest, [key_event("ctrl", True)], errors)
        time.sleep(0.06)
        harness.key_tap("c", hold=0.06)
        qmp_send(guest, [key_event("ctrl", False)], errors)
        time.sleep(0.06)
        checks.ok(
            harness.wait_log(
                lambda data: re.search(
                    rf"FORGEFRAME: m4b compositor key-route owner={demo_b} id=\d+ kind=\d+ code=46 mods=2 result=0".encode(),
                    data,
                )
                is not None,
                timeout=8.0,
            ),
            "Ctrl+C delivered with mods=2",
        )
        qmp_send(guest, [key_event("alt", True)], errors)
        time.sleep(0.06)
        harness.key_tap("f", hold=0.06)
        qmp_send(guest, [key_event("alt", False)], errors)
        time.sleep(0.06)
        checks.ok(
            harness.wait_log(
                lambda data: re.search(
                    rf"FORGEFRAME: m4b compositor key-route owner={demo_b} id=\d+ kind=\d+ code=33 mods=4 result=0".encode(),
                    data,
                )
                is not None,
                timeout=8.0,
            ),
            "Alt+F delivered with mods=4",
        )

        # Alt+Tab cycles focus; Win+D toggles the desktop twice.
        qmp_send(guest, [key_event("alt", True)], errors)
        time.sleep(0.06)
        qmp_send(guest, [key_event("tab", True)], errors)
        time.sleep(0.06)
        qmp_send(guest, [key_event("tab", False)], errors)
        time.sleep(0.06)
        qmp_send(guest, [key_event("alt", False)], errors)
        time.sleep(0.06)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4b compositor shortcut-action name=alt-tab", timeout=8.0),
            "Alt+Tab shortcut handled by compositor",
        )
        qmp_send(guest, [key_event("meta_l", True)], errors)
        time.sleep(0.06)
        harness.key_tap("d", hold=0.06)
        qmp_send(guest, [key_event("meta_l", False)], errors)
        time.sleep(0.06)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4b compositor shortcut-action name=win-d", timeout=8.0),
            "Win+D shortcut handled by compositor",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4b compositor desktop-toggle shown=1", timeout=8.0),
            "Win+D showed the desktop",
        )
        qmp_send(guest, [key_event("meta_l", True)], errors)
        time.sleep(0.06)
        harness.key_tap("d", hold=0.06)
        qmp_send(guest, [key_event("meta_l", False)], errors)
        time.sleep(0.06)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4b compositor desktop-toggle shown=0", timeout=8.0),
            "second Win+D restored the windows",
        )

        # Drag window A by its title bar; right-click window B.
        checks.ok(harness.move_cursor_to(250, 114), "cursor back on window A title bar")
        qmp_send(guest, [btn_event("left", True)], errors)
        time.sleep(0.06)
        checks.ok(harness.move_cursor_to(490, 574, timeout=10.0), "USB mouse dragged to (490,574)")
        qmp_send(guest, [btn_event("left", False)], errors)
        time.sleep(0.06)
        checks.ok(
            harness.wait_marker(
                f"FORGEFRAME: m4b compositor window-drag owner={demo_a} id=1 x=360 y=560".encode(),
                timeout=8.0,
            ),
            "USB drag moved window A to (360,560)",
        )
        checks.ok(
            harness.wait_marker(f"FORGEFRAME: m4b compositor drag-end owner={demo_a} id=1".encode(), timeout=8.0),
            "USB drag released",
        )
        checks.ok(harness.move_cursor_to(690, 314), "cursor moved to window B for right-click")
        harness.click("right")
        checks.ok(
            harness.wait_marker(f"FORGEFRAME: m4j compositor right-click owner={demo_b}".encode(), timeout=8.0),
            "USB right-click reached demo window B",
        )
        checks.ok(harness.wait_marker(b"FORGEFRAME: m6 gate phase=desktop-done", timeout=25.0), "phase desktop-done")

        # Hot-plug: keyboard and mouse device_del / device_add at run time.
        def wait_phase(name: str) -> None:
            checks.ok(harness.wait_marker(f"FORGEFRAME: m6 gate phase={name}".encode(), timeout=30.0), f"phase {name}")

        wait_phase("unplug-kbd")
        checks.ok(qmp_command(guest, "device_del", {"id": "kbd"}, errors), "QMP device_del kbd")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug step=kbd-removed kbd=0 mouse=1", timeout=20.0),
            "keyboard removed, mouse still bound",
        )
        wait_phase("replug-kbd")
        checks.ok(qmp_command(guest, "device_add", {"driver": "usb-kbd", "id": "kbd", "bus": "xhci.0", "port": "1.1"}, errors), "QMP device_add kbd behind hub")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug step=kbd-added kbd=1 mouse=1", timeout=20.0),
            "keyboard re-added and enumerated",
        )
        wait_phase("unplug-mouse")
        checks.ok(qmp_command(guest, "device_del", {"id": "mouse"}, errors), "QMP device_del mouse")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug step=mouse-removed kbd=1 mouse=0", timeout=20.0),
            "mouse removed, keyboard still bound",
        )
        wait_phase("kbd-without-mouse")
        harness.key_tap("a", hold=0.06)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug other=kbd-without-mouse", timeout=15.0),
            "keyboard keeps working while mouse is removed",
        )
        wait_phase("replug-mouse")
        checks.ok(qmp_command(guest, "device_add", {"driver": "usb-mouse", "id": "mouse", "bus": "xhci.0", "port": "1.2"}, errors), "QMP device_add mouse behind hub")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug step=mouse-added kbd=1 mouse=1", timeout=20.0),
            "mouse re-added and enumerated",
        )
        wait_phase("unplug-kbd-2")
        checks.ok(qmp_command(guest, "device_del", {"id": "kbd"}, errors), "QMP device_del kbd (second time)")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug step=kbd-removed-2 kbd=0 mouse=1", timeout=20.0),
            "keyboard removed again, mouse still bound",
        )
        wait_phase("mouse-without-kbd")
        qmp_send(guest, [rel_event("x", 20), rel_event("y", 10)], errors)
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug other=mouse-without-kbd", timeout=15.0),
            "mouse keeps working while keyboard is removed",
        )
        wait_phase("replug-kbd-2")
        checks.ok(qmp_command(guest, "device_add", {"driver": "usb-kbd", "id": "kbd", "bus": "xhci.0", "port": "1.1"}, errors), "QMP device_add kbd behind hub (second time)")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m6 gate hotplug step=kbd-added-2 kbd=1 mouse=1", timeout=20.0),
            "keyboard re-added again and enumerated",
        )
        checks.ok(harness.wait_marker(b"FORGEFRAME: m6 gate hotplug done ", timeout=10.0), "hot-plug phase done")
        checks.ok(harness.wait_marker(b"FORGEFRAME: m6 gate idle one-shot=yes ", timeout=15.0), "gate logged tickless idle line")
        checks.ok(
            harness.wait_log(
                lambda data: b"FORGEFRAME: m6 gate idle one-shot=yes " in data
                and b"tickless=yes action=idle-halt" in data
                and b"input-pending=0" in data,
                timeout=10.0,
            ),
            "idle remained tickless (one-shot, bounded timer interrupts)",
        )
        checks.ok(harness.wait_marker(b"FORGEFRAME: M6 PASS ", timeout=20.0), "kernel logged M6 PASS")
        code = guest.wait_exit(timeout=20.0)
        checks.ok(code == GATE_EXIT, f"QEMU exit code {GATE_EXIT} (got {code})")

        log = harness.text()
        checks.ok(
            "FORGEFRAME: m6 usb controller " in log
            and "class=0x0c/0x03/0x30" in log
            and "bound=xhci" in log,
            "enumeration log shows the xHCI controller",
        )
        checks.ok(
            re.search(r"FORGEFRAME: m6 usb device .*vendor=0x[0-9a-f]{4} product=0x[0-9a-f]{4} .*driver=usb-kbd reason=ok", log)
            is not None
            and re.search(r"FORGEFRAME: m6 usb device .*vendor=0x[0-9a-f]{4} product=0x[0-9a-f]{4} .*driver=usb-mouse reason=ok", log)
            is not None,
            "enumeration log shows both devices with vendor/product/class and drivers",
        )
        hub_resets = len(re.findall(r"FORGEFRAME: m6 usb hub-port hub-slot=\d+ port=\d+ action=reset status=ok", log))
        hub_removed = len(re.findall(r"FORGEFRAME: m6 usb device-removed port=\d+ slot=\d+ driver=usb-(?:kbd|mouse) reason=disconnected", log))
        checks.ok(
            hub_resets >= 5 and hub_removed >= 3,
            f"hot-unplug behind the hub removed three devices and re-reset their hub ports (resets={hub_resets}, removed={hub_removed})",
        )
        checks.ok(
            "FORGEFRAME: m6 usb fixture name=truncated-device-descriptor result=rejected-or-ignored ok=yes" in log
            and "FORGEFRAME: m6 usb fixture name=descriptor-length-past-end result=rejected-or-ignored ok=yes" in log
            and "FORGEFRAME: m6 usb fixture name=zero-length-descriptor result=rejected-or-ignored ok=yes" in log
            and "FORGEFRAME: m6 usb fixture name=oversize-wtotallength result=rejected-or-ignored ok=yes" in log
            and "FORGEFRAME: m6 usb fixture name=bad-completion-code result=rejected-or-ignored ok=yes" in log
            and "FORGEFRAME: m6 usb fixture name=bad-slot-id result=rejected-or-ignored ok=yes" in log
            and "FORGEFRAME: m6 usb fixture name=endpoint-wrong-address result=rejected-or-ignored ok=yes" in log
            and re.search(r"FORGEFRAME: m6 usb fixtures pass=(\d+) fail=0", log) is not None,
            "all malformed fixtures rejected or ignored without fault or leak",
        )
        noleak = re.search(
            r"FORGEFRAME: m6 gate no-leak label=final .*free-equal=yes.*heap-equal=yes.*usb-equal=yes.*live=0 zombies=0 table-occupied=0 pass=yes",
            log,
        )
        checks.ok(noleak is not None, "frames, heap, DMA frames and process table returned to baseline")
        pass_match = re.search(r"FORGEFRAME: M6 PASS checks=(\d+)/(\d+)", log)
        checks.ok(
            pass_match is not None and int(pass_match.group(1)) == int(pass_match.group(2)) and int(pass_match.group(2)) > 0,
            "kernel gate checks all passed",
        )
        checks.ok(len(errors) == 0, f"no QMP errors ({errors[:2]})")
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
    finally:
        guest.close()


def run_desktop(
    image: str,
    memory: str,
    log_path: str,
    timeout: float,
    checks: m4a.Checks,
    mode: str,
) -> None:
    usb = mode == "desktop-usb"
    machine_options = ",usb=off,i8042=off" if usb else ",usb=off"
    guest = m4a.Guest(
        image,
        memory,
        timeout,
        log_path,
        test_exit=False,
        machine_options=machine_options,
        usb_devices=USB_DEVICES_ONLY if usb else None,
    )
    harness = m4b.Harness(guest)
    errors: list[str] = []
    try:
        checks.ok(harness.wait_marker(b"FORGEFRAME: BOOT COMPLETE", timeout=60.0), "boot completed")
        checks.ok(harness.wait_marker(b"FORGEFRAME: m4b compositor cursor-init", timeout=40.0), "desktop compositor started")
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4a compositor window-create owner=", timeout=30.0),
            "desktop shell window created",
        )
        checks.ok(
            harness.wait_marker(b"FORGEFRAME: m4c compositor shell-ready", timeout=30.0),
            "desktop shell ready for input",
        )
        log = harness.text()
        if usb:
            checks.ok(
                "FORGEFRAME: m3b i8042 probe present=no reason=absent action=continue-usb-only" in log,
                "i8042 absent probe logged, continuing USB-only",
            )
            checks.ok(
                "FORGEFRAME: m3b ioapic route-unavailable" in log
                or "FORGEFRAME: m3b routing " in log,
                "USB-only boot progressed past i8042/IOAPIC setup",
            )
            checks.ok(
                re.search(r"FORGEFRAME: m6 usb controller .*bound=xhci", log) is not None,
                "xHCI controller enumerated on USB-only machine",
            )
            checks.ok(
                re.search(r"FORGEFRAME: m6 usb device .*driver=usb-kbd reason=ok", log) is not None
                and re.search(r"FORGEFRAME: m6 usb device .*driver=usb-mouse reason=ok", log) is not None,
                "USB keyboard and mouse bound on USB-only machine",
            )
        else:
            checks.ok(
                "FORGEFRAME: m3b i8042 probe present=yes reason=ok action=ps2-and-usb" in log,
                "i8042 probed present on PS/2-only machine",
            )
            checks.ok(
                "FORGEFRAME: m6 usb controller absent reason=no-xhci-controller driver=none action=continue" in log,
                "absent xHCI controller logged and boot continued",
            )
        initial_x, initial_y = harness.cursor_position()
        before_len = len(m4b.CURSOR_RE.findall(guest.serial_bytes))
        qmp_send(guest, [rel_event("x", 60), rel_event("y", 40)], errors)
        moved = harness.wait_log(
            lambda data: len(m4b.CURSOR_RE.findall(data)) > before_len,
            timeout=10.0,
        )
        checks.ok(moved, "mouse motion updated the desktop cursor")
        nx, ny = harness.cursor_position()
        checks.ok((nx, ny) != (initial_x, initial_y), f"cursor moved from ({initial_x},{initial_y}) to ({nx},{ny})")
        start_x, start_y = m4c.taskbar_geom(1280, 800, 0)["start"]
        checks.ok(
            harness.move_cursor_to(start_x + 20, start_y + 20, timeout=10.0),
            "mouse moved cursor to the Start button",
        )
        start_before = harness.text().count("FORGEFRAME: m4c shell start-open trigger=button")
        harness.click("left")
        checks.ok(
            harness.wait_log(
                lambda data: data.decode("utf-8", "replace").count(
                    "FORGEFRAME: m4c shell start-open trigger=button"
                )
                > start_before,
                timeout=10.0,
            ),
            "left click opened the Start menu",
        )
        before_key = len(re.findall(r"FORGEFRAME: m4b compositor (?:key-route|key-unrouted|shortcut-mod)", harness.text()))
        harness.key_tap("a", hold=0.08)
        checks.ok(
            harness.wait_log(
                lambda data: len(re.findall(r"FORGEFRAME: m4b compositor (?:key-route|key-unrouted|shortcut-mod)", data.decode("utf-8", "replace")))
                > before_key,
                timeout=10.0,
            ),
            "key press processed by the desktop",
        )
        time.sleep(0.5)
        checks.ok(guest.process.poll() is None, "desktop stayed alive (no hang or crash)")
        log = harness.text()
        checks.ok(len(errors) == 0, f"no QMP errors ({errors[:2]})")
        checks.ok(
            "FORGEFRAME: FATAL" not in log
            and "KERNEL PANIC" not in log
            and "FORGEFRAME: EXCEPTION!" not in log,
            "no kernel FATAL, panic or exception in the run",
        )
    finally:
        guest.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mode", choices=("gate", "desktop-ps2", "desktop-usb"), default="gate")
    parser.add_argument("--image", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--timeout", type=float, default=240.0)
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    checks = m4a.Checks()
    print(f"M6 TEST: mode={args.mode} memory={args.memory} image={args.image}")
    try:
        if args.mode == "gate":
            run_gate(args.image, args.memory, log_path, args.timeout, checks)
        else:
            run_desktop(args.image, args.memory, log_path, args.timeout, checks, args.mode)
    except Exception as error:  # noqa: BLE001
        checks.ok(False, f"harness exception: {error}")
    if checks.failures:
        print(f"M6 TEST ({args.mode}): FAIL checks={checks.passed}/{checks.passed + checks.failures}")
        return 1
    print(f"M6 TEST ({args.mode}): PASS checks={checks.passed}/{checks.passed + checks.failures}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
