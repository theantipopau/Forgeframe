#!/usr/bin/env python3
"""M4F stabilisation stress gate harness.

Boots the dedicated m4f-stress-test image. The kernel spawns seven one-tick
sleepers (10,003 sleep/wake cycles total) and a compositor-role consumer. The
host sends 10,000 QMP mouse moves in acknowledged batches, then types 2,000
letters through QMP while moving the mouse. The consumer reconstructs the exact
text and logs it; the host compares it byte-for-byte and checks the kernel's
sleep lateness (tolerance 2 ticks), tick advancement, timer/input counts and
QEMU exit status 87.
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

import evidence  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 87  # (0x2b << 1) | 1
INPUT_TOTAL = 10_000
INPUT_BATCH = 2
TEXT_TOTAL = 2_000
TEXT_BATCH = 2
ALPHABET = "abcdefghijklmnopqrstuvwxyz"


class GateTimeout(RuntimeError):
    pass


def expected_text() -> str:
    return "".join(ALPHABET[i % len(ALPHABET)] for i in range(TEXT_TOTAL))


def wait_marker(guest: m4a.Guest, marker: bytes, timeout: float) -> None:
    deadline = time.monotonic() + timeout
    while True:
        if marker in guest.serial_bytes:
            return
        if guest.process.poll() is not None:
            time.sleep(0.05)
            guest.tail.stop()
            if marker in guest.serial_bytes:
                return
            raise GateTimeout(f"QEMU exited before marker {marker!r}")
        if time.monotonic() >= deadline:
            time.sleep(0.01)
            if marker in guest.serial_bytes:
                return
            raise GateTimeout(f"timeout waiting for marker {marker!r}")
        time.sleep(0.002)


def qmp_send(guest: m4a.Guest, events: list[dict], errors: list[str]) -> None:
    assert guest.qmp is not None
    try:
        reply = guest.qmp.command("input-send-event", {"events": events})
    except OSError as error:
        errors.append(str(error))
        raise GateTimeout(f"QMP input-send-event failed: {error}") from error
    if "error" in reply:
        errors.append(str(reply["error"]))
        raise GateTimeout(f"QMP input-send-event error: {reply['error']}")


def run_input_phase(guest: m4a.Guest, errors: list[str]) -> None:
    for count in range(INPUT_BATCH, INPUT_TOTAL + 1, INPUT_BATCH):
        # One QMP command per relative event so QEMU syncs and emits one PS/2
        # packet per event instead of coalescing the batch into one dx delta.
        # Two packets (8 bytes) stay well below QEMU's 16-byte PS/2 queue even
        # if the guest has not drained between commands.
        for _ in range(INPUT_BATCH):
            qmp_send(guest, [m4b.rel_event("x", 1)], errors)
        marker = f"FORGEFRAME: m4f stress input progress={count} status=next".encode()
        wait_marker(guest, marker, 10.0)
    wait_marker(
        guest,
        f"FORGEFRAME: m4f stress input ready=yes events={INPUT_TOTAL}".encode(),
        10.0,
    )


def run_text_phase(guest: m4a.Guest, errors: list[str], expected: str) -> None:
    for start in range(0, TEXT_TOTAL, TEXT_BATCH):
        chunk = expected[start : start + TEXT_BATCH]
        # Interleave mouse movement with every text batch so the shared i8042
        # path alternates keyboard and auxiliary bytes throughout the typing.
        events = [m4b.rel_event("x", 1), m4b.rel_event("y", 1)]
        for char in chunk:
            events.append(m4b.key_event(char, True))
            events.append(m4b.key_event(char, False))
        qmp_send(guest, events, errors)
        count = start + TEXT_BATCH
        marker = f"FORGEFRAME: m4f stress text progress={count} status=next".encode()
        wait_marker(guest, marker, 10.0)


def check_log(checks: m4a.Checks, log: str, expected: str) -> None:
    config = re.search(
        r"FORGEFRAME: m4f stress config one-shot=yes tick-hz=(\d+) sleepers=7 "
        r"sleep-cycles=10003 input-target=10000 text-target=2000 sleep-tolerance-ticks=2",
        log,
    )
    checks.ok(config is not None, "stress gate configured with one-shot idle and 2-tick tolerance")
    checks.ok("FORGEFRAME: m4f stress ready consumer-pid=" in log, "stress gate reached ready marker")
    done = re.search(
        r"FORGEFRAME: m4f stress done sleep-cycles=10003 sleep-wakes=(\d+) "
        r"sleep-max-late-ticks=(\d+) sleep-tolerance-ticks=2 input-pushed=(\d+) "
        r"input-dropped=(\d+) input-pending=(\d+) ticks-before=(\d+) ticks-after=(\d+) "
        r"tick-delta=(\d+) timer-irqs=(\d+) idle-halts=(\d+) checks=(\d+)/(\d+) pass=(yes|no)",
        log,
    )
    checks.ok(done is not None, "kernel logged final stress summary")
    if done is not None:
        (
            sleep_wakes,
            max_late,
            pushed,
            dropped,
            pending,
            ticks_before,
            ticks_after,
            tick_delta,
            timer_irqs,
            idle_halts,
            passed_checks,
            total_checks,
            passed,
        ) = done.groups()
        checks.ok(
            int(sleep_wakes) >= 10_000 and int(max_late) <= 2,
            f"sleep/wake cycles={sleep_wakes} and max lateness={max_late} <= 2 ticks",
        )
        checks.ok(
            int(ticks_after) > int(ticks_before) and int(tick_delta) >= 1400,
            f"ticks kept advancing: {ticks_before} -> {ticks_after} (delta {tick_delta})",
        )
        checks.ok(
            int(pushed) >= 10_000 and int(dropped) == 0 and int(pending) == 0,
            f"input/wake cycles={pushed} dropped={dropped} pending={pending}",
        )
        checks.ok(int(timer_irqs) > 0, f"timer interrupts observed during stress ({timer_irqs})")
        checks.ok(int(idle_halts) > 0, f"idle halts observed during stress ({idle_halts})")
        checks.ok(passed == "yes" and passed_checks == total_checks, "kernel stress checks passed")
    checks.ok(
        "FORGEFRAME: M4F STRESS PASS sleep-cycles=" in log,
        "kernel logged M4F STRESS PASS",
    )
    sleeper_lines = re.findall(
        r"FORGEFRAME: m4f stress sleeper index=\d+ cycles=\d+ elapsed-min=\d+ elapsed-max=\d+ pass=(yes|no)",
        log,
    )
    checks.ok(
        len(sleeper_lines) == 7 and all(result == "yes" for result in sleeper_lines),
        f"all 7 sleepers completed with pass=yes (got {len(sleeper_lines)} lines)",
    )
    checks.ok(
        f"FORGEFRAME: m4f stress input progress={INPUT_TOTAL} status=next" in log
        and f"FORGEFRAME: m4f stress text progress={TEXT_TOTAL} status=next" in log,
        "host flow-control markers reached the full input and text totals",
    )
    text_match = re.search(
        r"FORGEFRAME: m4f stress text-done events=2000 extra-mouse=(\d+) text=([a-z]+)",
        log,
    )
    checks.ok(text_match is not None, "consumer logged completed text line")
    if text_match is not None:
        extra_mouse = int(text_match.group(1))
        actual = text_match.group(2)
        checks.ok(extra_mouse > 0, f"mouse moved during typing ({extra_mouse} events)")
        checks.ok(
            len(actual) == TEXT_TOTAL,
            f"reconstructed text length is {TEXT_TOTAL} (got {len(actual)})",
        )
        checks.ok(actual == expected, "reconstructed text matches the 2,000 QMP-typed characters exactly")
    checks.ok(
        serial_tail.serial_dropped_count(log) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log)})",
    )
    checks.ok("FORGEFRAME: FATAL" not in log, "no kernel FATAL")
    checks.ok("FORGEFRAME: EXCEPTION!" not in log, "no kernel exception")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", default=os.path.join(ROOT, "build", "forgeframe-test-m4f-stress.img"))
    parser.add_argument("--memory", default="512M")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument(
        "--log",
        default=None,
        help="serial log path (default: unique run directory/m4f-stress.log)",
    )
    args = parser.parse_args()
    if args.log is None:
        args.log = os.path.join(evidence.run_dir(), "m4f-stress.log")
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")
    os.makedirs(os.path.dirname(os.path.abspath(args.log)), exist_ok=True)

    checks = m4a.Checks()
    expected = expected_text()
    errors: list[str] = []
    guest: m4a.Guest | None = None
    host_ok = True
    try:
        guest = m4a.Guest(
            args.image,
            args.memory,
            args.timeout,
            args.log,
            test_exit=True,
        )
        try:
            wait_marker(guest, b"FORGEFRAME: m4f stress ready ", 90.0)
            checks.ok(True, "guest reached stress ready marker")
            run_input_phase(guest, errors)
            checks.ok(True, "sent 10,000 mouse events in acknowledged batches")
            run_text_phase(guest, errors, expected)
            wait_marker(guest, b"FORGEFRAME: m4f stress text-done events=2000", 30.0)
            checks.ok(True, "sent 2,000 characters with interleaved mouse movement")
        except GateTimeout as error:
            host_ok = False
            checks.ok(False, f"host input/text phase: {error}")

        exit_code = guest.wait_exit(timeout=120.0) if host_ok else None
        if host_ok:
            checks.ok(exit_code == GATE_EXIT, f"QEMU exit status {GATE_EXIT} (got {exit_code})")
        log = bytes(guest.serial_bytes).decode("utf-8", errors="replace")
        checks.ok(not errors, f"QMP input-send-event had no errors ({errors})")
        check_log(checks, log, expected)
    finally:
        if guest is not None:
            guest.close()
            log_path = guest.log_path
        else:
            log_path = args.log
    print(f"  log: {log_path}")
    print(f"  qmp: {evidence.qmp_log_for(log_path)}")
    print(f"  checks: {checks.passed} passed, {checks.failures} failed")
    if checks.failures != 0:
        print("M4F STRESS GATE: FAIL")
        return 1
    print("M4F STRESS GATE: PASS (10,000 sleep/wake and input/wake cycles, 2,000-character exact text with mouse motion)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
