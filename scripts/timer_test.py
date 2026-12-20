#!/usr/bin/env python3
"""Milestone 1D timer gate.

Boots one timer image and checks the parts a marker list cannot:

Positive image (`m1d-timer-test`):

  * the boot reports the PIC remap, the IRQ0-only mask, the PIT divisor, the
    APIC hand-off and `IF=1`, in that order, before `INTERRUPT READY`;
  * the kernel waited for a fixed number of ticks with `hlt` and the count
    advanced by at least that many;
  * every sample after a `hlt` was greater than or equal to the one before it
    (monotonic), and at least one `hlt` returned;
  * QEMU exits with status 39, which only the timer image requests;
  * the achieved rate is measured here, between the `WAIT` and `PASS` lines,
    and reported as approximate: QEMU TCG does not promise wall-clock timing,
    and the 20 ms poll adds jitter.

Negative image (`m1d-masked-test`, `--expect-timeout`):

  * the same boot runs with IRQ0 masked and reaches the wait line with
    `masked=yes` and `ticks=0`;
  * it must NOT reach the pass line and must NOT declare a fault;
  * it must still be running at the timeout. A masked build that exits, or that
    advances, means the mask did not hold, and the negative control is invalid.

Exit status: 0 pass, 1 fail, 2 usage or environment error.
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

import ovmf
import qemu as qemu_mod

TIMER_EXIT = 39  # (0x13 << 1) | 1

COMMON_SETUP = (
    "FORGEFRAME: m1d idt gates vectors=32..47 present=16 handler-match=16",
    "FORGEFRAME: m1d pic remapped primary=0x20..0x27 secondary=0x28..0x2f",
    "FORGEFRAME: m1d pit channel=0 mode=2 input-hz=1193182 divisor=11931 nominal-milli-hz=100006",
    "FORGEFRAME: m1d apic present=yes disabled=yes",
    "FORGEFRAME: m1d interrupts enabled if=yes tick-vector=32 source=pit",
    "FORGEFRAME: INTERRUPT READY (vector 32 = IRQ0",
    "FORGEFRAME: BOOT COMPLETE",
)

POSITIVE_EXPECT = COMMON_SETUP + (
    "FORGEFRAME: m1d pic masks primary=0xfe secondary=0xff irq0-open=yes all-others-masked=yes match=yes",
    "FORGEFRAME: M1D SPURIOUS RULES cases=9 pass=9",
    "FORGEFRAME: M1D TIMER WAIT start=",
    "FORGEFRAME: M1D TIMER PASS start=",
)

MASKED_EXPECT = COMMON_SETUP + (
    "FORGEFRAME: m1d pic masks primary=0xff secondary=0xff irq0-open=no all-others-masked=yes match=yes",
    "FORGEFRAME: M1D TIMER WAIT start=",
    "FORGEFRAME: M1D TIMER EXPECT TIMEOUT irq0-masked=yes gate-must-fail=yes",
)

FORBIDDEN = ("FORGEFRAME: PANIC",)
POLL = 0.02


def in_order(text: str, markers: tuple[str, ...]) -> bool:
    """True when every marker is present and their positions only increase.

    A marker list alone cannot prove that `sti` ran after the IDT, the masks and
    the PIT. This compares the first occurrence of each setup line in the log.
    """
    positions = [text.find(marker) for marker in markers]
    return all(position >= 0 for position in positions) and positions == sorted(positions)


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1


def run(args) -> tuple[str, int | None, bool, float, dict[str, float]]:
    """Boot the image, return (log text, exit status, timed out, elapsed, marks)."""
    os.makedirs(os.path.dirname(os.path.abspath(args.log)), exist_ok=True)
    with open(args.log, "wb"):
        pass

    temp_dir = tempfile.mkdtemp(prefix="forgeframe-timer-")
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    ovmf.prepare_vars(ovmf.find_vars(args.ovmf_vars), vars_path)

    command = [
        qemu_mod.find_qemu(args.qemu),
        *qemu_mod.guest_arguments(
            image=args.image,
            ovmf_code=ovmf.find_code(args.ovmf_code),
            ovmf_vars=vars_path,
            accel=args.accel,
            serial_path=args.log,
            test_exit=True,
            memory=args.memory,
            rtc_base=qemu_mod.GATE_RTC_BASE,
        ),
    ]

    process = subprocess.Popen(
        command,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )

    started = time.monotonic()
    deadline = started + args.timeout
    marks: dict[str, float] = {}
    timed_out = False
    wanted = list(POSITIVE_EXPECT if not args.expect_timeout else MASKED_EXPECT)

    while True:
        text = ""
        try:
            with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
                text = handle.read()
        except FileNotFoundError:
            pass
        now = time.monotonic()
        for marker in wanted:
            if marker not in marks and marker in text:
                marks[marker] = now
        if process.poll() is not None:
            break
        if now > deadline:
            timed_out = True
            break
        time.sleep(POLL)

    elapsed = time.monotonic() - started
    exit_code = process.poll()
    if exit_code is None:
        process.kill()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass
        exit_code = process.poll()

    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        text = ""
    shutil.rmtree(temp_dir, ignore_errors=True)
    return text, exit_code, timed_out, elapsed, marks


def positive(text: str, exit_code: int | None, timed_out: bool, marks: dict[str, float]) -> int:
    checks = Checks()
    print("")
    print("timer assertions")

    for marker in POSITIVE_EXPECT:
        checks.ok(marker in text, f"reported: {marker}")

    checks.ok(exit_code == TIMER_EXIT, f"QEMU exit status is {TIMER_EXIT} (got {exit_code})")
    checks.ok(not timed_out, "the image exited by itself, not by timeout")
    checks.ok(not any(marker in text for marker in FORBIDDEN), "no panic line")
    checks.ok("FORGEFRAME: FATAL" not in text, "no FATAL line")
    checks.ok(
        in_order(
            text,
            (
                "FORGEFRAME: m1d idt gates",
                "FORGEFRAME: m1d pic remapped",
                "FORGEFRAME: m1d pic masks",
                "FORGEFRAME: m1d pit channel=0",
                "FORGEFRAME: m1d apic",
                "FORGEFRAME: m1d interrupts enabled",
                "FORGEFRAME: INTERRUPT READY",
                "FORGEFRAME: M1D TIMER WAIT",
                "FORGEFRAME: M1D TIMER PASS",
            ),
        ),
        "setup lines appear in boot order, with sti last and before the wait",
    )

    pass_match = re.search(
        r"FORGEFRAME: M1D TIMER PASS start=(\d+) end=(\d+) delta=(\d+) requested=(\d+) "
        r"monotonic=(yes|no) halts=(\d+) spurious=(\d+) unexpected=(\d+) if=(yes|no)",
        text,
    )
    if pass_match is None:
        checks.ok(False, "timer pass line reported with every value")
        return finish(checks)

    start, end, delta, requested = (int(pass_match.group(index)) for index in range(1, 5))
    monotonic = pass_match.group(5) == "yes"
    halts = int(pass_match.group(6))
    spurious = int(pass_match.group(7))
    unexpected = int(pass_match.group(8))
    interrupts = pass_match.group(9) == "yes"

    checks.ok(end == start + delta, f"end {end} equals start {start} plus delta {delta}")
    checks.ok(delta >= requested, f"delta {delta} is at least the requested {requested}")
    checks.ok(requested == 100, f"the test asked for 100 ticks (got {requested})")
    checks.ok(monotonic, "every sample was monotonic")
    checks.ok(halts >= 1, f"at least one hlt returned (halts={halts})")
    checks.ok(interrupts, "IF was set after the wait")
    checks.ok(
        spurious == 0 and unexpected == 0,
        f"no spurious or unexpected IRQ (spurious={spurious} unexpected={unexpected})",
    )

    wait_time = marks.get("FORGEFRAME: M1D TIMER WAIT start=")
    pass_time = marks.get("FORGEFRAME: M1D TIMER PASS start=")
    if wait_time is not None and pass_time is not None and pass_time > wait_time:
        elapsed = pass_time - wait_time
        rate = delta / elapsed
        print(
            f"  [note] measured rate {rate:.1f} Hz, approximate: {delta} ticks between the "
            f"WAIT and PASS lines over {elapsed:.2f} s of host wall clock, polled every "
            f"{POLL * 1000:.0f} ms. QEMU TCG does not promise real-time timing."
        )
    else:
        checks.ok(False, "WAIT and PASS timestamps captured for a rate estimate")

    return finish(checks)


def negative(text: str, exit_code: int | None, timed_out: bool) -> int:
    checks = Checks()
    print("")
    print("masked negative-control assertions")

    for marker in MASKED_EXPECT:
        checks.ok(marker in text, f"reported: {marker}")

    checks.ok("masked=yes" in text, "the wait line says IRQ0 is masked")
    checks.ok(
        in_order(
            text,
            (
                "FORGEFRAME: m1d idt gates",
                "FORGEFRAME: m1d pic remapped",
                "FORGEFRAME: m1d pic masks",
                "FORGEFRAME: m1d pit channel=0",
                "FORGEFRAME: m1d apic",
                "FORGEFRAME: m1d interrupts enabled",
                "FORGEFRAME: INTERRUPT READY",
                "FORGEFRAME: M1D TIMER WAIT",
            ),
        ),
        "setup lines appear in boot order, with sti last and before the wait",
    )
    checks.ok("FORGEFRAME: M1D TIMER PASS" not in text, "the masked image never printed PASS")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel fault was declared")
    checks.ok("FORGEFRAME: PANIC" not in text, "no panic line")
    checks.ok(timed_out, "the image made no progress and was stopped by the timeout")
    checks.ok(exit_code is not None, f"QEMU was killed after the timeout (status {exit_code})")

    expect = re.search(
        r"FORGEFRAME: M1D TIMER EXPECT TIMEOUT irq0-masked=yes gate-must-fail=yes "
        r"ticks=(\d+) spurious=(\d+) unexpected=(\d+)",
        text,
    )
    if expect is None:
        checks.ok(False, "masked expectation line reported with tick counters")
    else:
        checks.ok(int(expect.group(1)) == 0, f"no tick reached the counter (got {expect.group(1)})")

    if not timed_out:
        checks.ok(
            False,
            "NEGATIVE CONTROL INVALID: the masked build exited, so the mask did not hold",
        )

    return finish(checks)


def finish(checks: Checks) -> int:
    print("")
    if checks.failures:
        print(f"TIMER: FAIL ({checks.failures} failed check(s))")
        return 1
    print("TIMER: PASS")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", default="build/logs/timer.log")
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument(
        "--expect-timeout",
        action="store_true",
        help="negative control: the image must still run at the timeout",
    )
    parser.add_argument("--memory", default=qemu_mod.MEMORY)
    parser.add_argument("--qemu")
    parser.add_argument("--ovmf-code")
    parser.add_argument("--ovmf-vars")
    parser.add_argument("--accel", default="tcg", choices=("tcg", "whpx"))
    args = parser.parse_args()

    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2

    print("timer test")
    print(f"  guest   {qemu_mod.MACHINE}, {args.memory} RAM, {qemu_mod.SMP} vCPU")
    print(f"  image   {args.image}")
    print(f"  log     {args.log}")
    print(f"  mode    {'masked negative control' if args.expect_timeout else 'positive'}")
    print(f"  timeout {args.timeout:.0f}s")

    text, exit_code, timed_out, elapsed, marks = run(args)
    print(f"  wall time {elapsed:.1f}s, exit status {exit_code}, timeout={timed_out}")

    if args.expect_timeout:
        return negative(text, exit_code, timed_out)
    return positive(text, exit_code, timed_out, marks)


if __name__ == "__main__":
    sys.exit(main())
