#!/usr/bin/env python3
"""Milestone 5P wait_event gate: boot the 256M/512M gate image with a fresh
FAT32 scratch disk holding /disk/bin/child and check every user/kernel result
line, the QEMU test-exit status, no faults and no resource leaks."""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m3c_test  # noqa: E402
import serial_tail  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("m5p-disk")
GATE_EXIT = 95  # (0x2f << 1) | 1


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


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M5P staging directory missing: {STAGE_DIR}")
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


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default="q35")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--scratch", required=True)
    args = parser.parse_args()

    checks = Checks()
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    generate_scratch(args.scratch)
    status, timed_out, error = m3c_test.run_boot(
        image=args.image,
        memory=args.memory,
        log_path=log_path,
        timeout=args.timeout,
        scratch=args.scratch,
        machine=args.machine,
    )
    text = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
    checks.ok(
        status == GATE_EXIT and not timed_out,
        f"gate boot exits with code {GATE_EXIT} (status={status}, timeout={timed_out}, error={error})",
    )
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: kernel entry",
        "FORGEFRAME: BOOT COMPLETE",
        "FORGEFRAME: m5p gate begin",
        "FORGEFRAME: m5p gate baseline",
    ):
        checks.ok(marker in text, f"gate marker present: {marker}")
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL")
    checks.ok("FORGEFRAME: EXCEPTION!" not in text, "no ring-0 exception")
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )

    gate = re.search(
        r"FORGEFRAME: m5p gate baseline .*one-shot=(yes|no)",
        text,
    )
    checks.ok(gate is not None and gate.group(1) == "yes", "tickless one-shot timer is active")

    live_dsdt = re.search(
        r"FORGEFRAME: m5p acpi dsdt address=0x[0-9a-f]+ length=(\d+) max-bytes=1048576 "
        r"checksum=ok s5=parsed slp-typa=0x0000 slp-typb=0x0000 pass=yes",
        text,
    )
    checks.ok(
        live_dsdt is not None and int(live_dsdt.group(1)) > 4096,
        "live QEMU DSDT larger than 4 KiB parsed _S5 with full checksum",
    )
    fixtures = (
        ("200k-accept", "accept"),
        ("no-s5", "reject-or-fallback", "s5-absent"),
        ("truncated-package", "reject-or-fallback", "s5-truncated"),
        ("bad-checksum", "reject-or-fallback", "sdt-bad-checksum"),
        ("overlong-length", "reject-or-fallback", "sdt-too-large"),
        ("short-length", "reject-or-fallback", "sdt-bad-length"),
        ("past-mapped", "reject-or-fallback", "sdt-past-mapped-memory"),
    )
    for entry in fixtures:
        name, expect = entry[0], entry[1]
        result = entry[2] if len(entry) > 2 else "accept"
        pattern = (
            rf"FORGEFRAME: m5p acpi dsdt-fixture case={re.escape(name)} "
            rf"expect={re.escape(expect)} result={re.escape(result)} pass=yes"
        )
        checks.ok(re.search(pattern, text) is not None, f"ACPI fixture {name}: {result}")
    checks.ok(
        re.search(r"FORGEFRAME: m5p gate acpi-dsdt-fixtures passed=7/7 pass=yes", text) is not None,
        "kernel ACPI DSDT fixture selfcheck 7/7",
    )
    ssdt_fixtures = (
        ("ssdt-only", "accept", "ssdt-0"),
        ("ssdt-second", "accept", "ssdt-1"),
        ("neither", "s5-absent", "none"),
        ("malformed-ssdt", "sdt-bad-checksum", "none"),
        ("malformed-then-valid", "accept", "ssdt-1"),
        ("malformed-package", "s5-truncated", "none"),
        ("dsdt-wins", "accept", "dsdt"),
    )
    for name, result, origin in ssdt_fixtures:
        pattern = (
            rf"FORGEFRAME: m5p acpi ssdt-fixture case={re.escape(name)} "
            rf"expect={re.escape(result)} result={re.escape(result)} "
            rf"origin={re.escape(origin)} pass=yes"
        )
        checks.ok(
            re.search(pattern, text) is not None,
            f"ACPI SSDT fixture {name}: {result} (origin={origin})",
        )
    checks.ok(
        re.search(r"FORGEFRAME: m5p gate acpi-ssdt-fixtures passed=7/7 pass=yes", text) is not None,
        "kernel ACPI SSDT fixture selfcheck 7/7",
    )

    channel = re.search(r"FORGEFRAME: m5p user channel-open ret=0 pass=yes", text)
    checks.ok(channel is not None, "user opened a compositor channel")

    errors = re.search(
        r"FORGEFRAME: m5p user errors bad-args=yes",
        text,
    )
    checks.ok(errors is not None, "wait_event argument error contract (-1)")

    bad_ptrs = re.search(
        r"FORGEFRAME: m5p user errors bad-ptr-fds fds-ptr-ret=-2 msg-ptr-ret=-2 "
        r"bad-fd-ret=-1 console-ret=-1 pass=yes",
        text,
    )
    checks.ok(bad_ptrs is not None, "wait_event pointer errors (-2) and invalid/console fds (-1)")

    nochannel_kernel = re.search(
        r"FORGEFRAME: m5p wait_event refused pid=\d+ reason=no-compositor-channel ret=-3",
        text,
    )
    nochannel_child = re.search(
        r"FORGEFRAME: m5p child nochannel ret=-3 expected=-3 pass=yes",
        text,
    )
    nochannel = re.search(
        r"FORGEFRAME: m5p user nochannel-child pid=\d+ reaped=yes status=0 pass=yes",
        text,
    )
    checks.ok(
        nochannel_kernel is not None and nochannel_child is not None and nochannel is not None,
        "msg_ptr != 0 without a compositor channel returns -3",
    )

    poll = re.search(
        r"FORGEFRAME: m5p user poll empty=0 nomessage=0 peek1=1 peek2=1 invalid-with-msg=-1 "
        r"consumed=1 tag=7 after=0 pass=yes",
        text,
    )
    checks.ok(
        poll is not None,
        "poll/peek reports queued message without consuming; consume returns bit0; invalid fd does not consume",
    )

    both = re.search(
        r"FORGEFRAME: m5p user both-ready mask=3 tag=8 byte-read=1 pass=yes",
        text,
    )
    checks.ok(both is not None, "both message and pipe ready at once return mask=3")

    blocked_msg = re.search(
        r"FORGEFRAME: m5p user message-blocked mask=1 tag=9 elapsed=(\d+) pass=yes",
        text,
    )
    checks.ok(
        blocked_msg is not None and int(blocked_msg.group(1)) >= 10,
        f"message arrives while blocked (elapsed={blocked_msg.group(1) if blocked_msg else 'n/a'})",
    )

    pipe_blocked = re.search(
        r"FORGEFRAME: m5p user pipe-blocked mask=2 elapsed=(\d+) bytes=16 eof-mask=2 "
        r"eof-read=0 child-status=0 pass=yes",
        text,
    )
    checks.ok(
        pipe_blocked is not None and int(pipe_blocked.group(1)) >= 8,
        f"pipe data arrives while blocked, then EOF wakes waiter (elapsed={pipe_blocked.group(1) if pipe_blocked else 'n/a'})",
    )

    timeout = re.search(
        r"FORGEFRAME: m5p user timeout mask=0 elapsed=(\d+) pass=yes",
        text,
    )
    checks.ok(
        timeout is not None and int(timeout.group(1)) >= 6,
        f"bounded timeout returns 0 after ticks (elapsed={timeout.group(1) if timeout else 'n/a'})",
    )

    eof = re.search(r"FORGEFRAME: m5p user eof mask=2 read=0 pass=yes", text)
    checks.ok(eof is not None, "EOF on read end is ready (mask=2) and reads 0")

    broken = re.search(
        r"FORGEFRAME: m5p user broken-pipe mask=2 write-ret=-13 pass=yes",
        text,
    )
    checks.ok(broken is not None, "broken pipe on write end is ready (mask=2) and write returns -13")

    many = re.search(
        r"FORGEFRAME: m5p user many-output bytes=12288 messages=30 eof=yes loops=(\d+) "
        r"child-status=0 pass=yes",
        text,
    )
    checks.ok(
        many is not None,
        "child output >10 KiB (12288 bytes) and 30 messages both complete",
    )

    kill = re.search(
        r"FORGEFRAME: m5p user kill-blocked child=\d+ state=13 kill-ret=0 reaped=yes "
        r"status=0x400000000000000d pass=yes",
        text,
    )
    checks.ok(
        kill is not None,
        "child blocked in wait_event shows state 13 and is killed with status reason 13",
    )

    cycles = re.search(
        r"FORGEFRAME: m5p user cycles count=10000 child-status=0 pass=yes",
        text,
    )
    checks.ok(cycles is not None, "10,000 wait/wake cycles completed")

    tickless = re.search(
        r"FORGEFRAME: m5p user tickless-wait mask=0 elapsed=(\d+) idle-halts-before=(\d+) "
        r"idle-halts-after=(\d+) idle-halts-delta=(\d+) pass=yes",
        text,
    )
    checks.ok(
        tickless is not None
        and int(tickless.group(1)) >= 4
        and int(tickless.group(4)) >= 1,
        "wait_event tick deadline wakes tickless idle (idle halts rose, timeout fired)",
    )

    driver_user = re.search(
        r"FORGEFRAME: m5p user driver checks=(\d+) passed=(\d+) cycles=10000 "
        r"idle-halts-delta=(\d+) idle-ok=yes pass=yes",
        text,
    )
    checks.ok(
        driver_user is not None and driver_user.group(1) == driver_user.group(2),
        f"user driver checks {driver_user.group(2) if driver_user else '?'}/{driver_user.group(1) if driver_user else '?'} passed",
    )

    driver = re.search(
        r"FORGEFRAME: m5p gate driver returned status=0 killed=no reaped=([a-z-]+) pass=yes",
        text,
    )
    checks.ok(driver is not None, "kernel gate saw driver exit status 0")

    compositor = re.search(
        r"FORGEFRAME: m5p gate compositor returned status=0 killed=no reaped=([a-z-]+) pass=yes",
        text,
    )
    checks.ok(compositor is not None, "compositor helper exited cleanly after driver exit")

    counts = re.search(
        r"FORGEFRAME: m5p gate wait-event-counts blocks=(\d+) wakes=(\d+) pass=yes",
        text,
    )
    checks.ok(
        counts is not None and int(counts.group(1)) >= 10000 and int(counts.group(2)) >= 10000,
        f"kernel wait_event blocks={counts.group(1) if counts else '?'} wakes={counts.group(2) if counts else '?'}",
    )

    leak = re.search(
        r"FORGEFRAME: m5p NO-LEAK free-frames-before=(\d+) free-frames-after=(\d+) "
        r"free-frames-equal=(yes|no) frames-allocated-before=(\d+) frames-allocated-after=(\d+) "
        r"heap-in-use-before=(\d+) heap-in-use-after=(\d+) heap-in-use-equal=(yes|no) "
        r"table-occupied=(\d+) live=(\d+) zombies=(\d+) fds-open=(\d+) "
        r"pipes-active=(\d+) pipe-ends=(\d+) pass=(yes|no)",
        text,
    )
    checks.ok(leak is not None, "NO-LEAK final resource line present")
    if leak is not None:
        checks.ok(
            leak.group(3) == "yes"
            and leak.group(1) == leak.group(2)
            and leak.group(4) == leak.group(5)
            and leak.group(8) == "yes"
            and leak.group(6) == leak.group(7)
            and leak.group(9) == "0"
            and leak.group(10) == "0"
            and leak.group(11) == "0"
            and leak.group(12) == "0"
            and leak.group(13) == "0"
            and leak.group(14) == "0"
            and leak.group(15) == "yes",
            "no frame, heap, fd or pipe leak; process table empty",
        )

    summary = re.search(
        r"FORGEFRAME: M5P PASS checks=(\d+)/(\d+) blocks=(\d+) wakes=(\d+) cycles=10000 "
        r"one-shot=yes no-leaks=yes unmount-clean=yes",
        text,
    )
    checks.ok(summary is not None, "M5P PASS summary present")
    if summary is not None:
        checks.ok(
            summary.group(1) == summary.group(2) and int(summary.group(3)) >= 10000,
            f"kernel gate checks {summary.group(1)}/{summary.group(2)}, blocks={summary.group(3)}",
        )

    print(f"M5P RESULT: {'PASS' if checks.failures == 0 else 'FAIL'} ({checks.passed} passed, {checks.failures} failed)")
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
