#!/usr/bin/env python3
"""Milestone 1E local APIC timer gate.

Positive image (`m1e-timer-test`):

  * the boot installs the APIC IDT gates (64 and 255), remaps the 8259 and
    masks every line, keeps `IA32_APIC_BASE.EN` set, enables the APIC through
    SVR, checks the MMIO mapping, calibrates against PIT channel 2, starts a
    periodic timer on a vector above 32, and sets `IF` last;
  * the periodic reload equals the measured calibration count;
  * the kernel waited for a fixed number of ticks with `hlt`, the count advanced
    by at least that many, every sample was monotonic, and at least one `hlt`
    returned;
  * both 8259 masks read back `0xff` and no PIC vector arrived during the wait;
  * QEMU exits with status 47, which only this image requests;
  * the rate is measured here between `WAIT` and `PASS` and reported as
    approximate: QEMU TCG does not promise wall-clock timing.

Negative image (`m1e-masked-test`, `--expect-timeout`):

  * the same boot runs with the APIC timer LVT masked and reaches the wait line
    with `masked=yes` and `ticks=0`;
  * it must NOT reach the pass line, must NOT declare a fault, and must still be
    running at the timeout.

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

APIC_TIMER_EXIT = 47  # (0x17 << 1) | 1

COMMON_SETUP = (
    "FORGEFRAME: m1e idt gates vectors=64,255 present=2 handler-match=2",
    "FORGEFRAME: m1e pic remapped primary=0x20..0x27 secondary=0x28..0x2f",
    "FORGEFRAME: m1e apic global-enable=",
)
XAPIC_SETUP = COMMON_SETUP + (
    "FORGEFRAME: m1f apic mmio virt=",
    "FORGEFRAME: m1e apic mode=xapic",
)
X2APIC_SETUP = COMMON_SETUP + (
    "FORGEFRAME: m1e x2apic handover=forced",
    "FORGEFRAME: m1e apic mode=x2apic",
    "FORGEFRAME: m1e apic x2apic handover=firmware",
)
TAIL_SETUP = (
    "FORGEFRAME: m1e calibrated window-us=10000",
    "FORGEFRAME: m1e interrupts enabled if=yes tick-vector=64",
    "FORGEFRAME: INTERRUPT READY (vector 64",
    "FORGEFRAME: BOOT COMPLETE",
)
SETUP = XAPIC_SETUP + TAIL_SETUP

POSITIVE_EXPECT = SETUP + (
    "FORGEFRAME: m1e pic remapped primary=0x20..0x27 secondary=0x28..0x2f masks primary=0xff secondary=0xff all-masked=yes",
    "FORGEFRAME: m1e periodic vector=64",
    "FORGEFRAME: M1E TIMER WAIT start=",
    "FORGEFRAME: M1E TIMER PASS start=",
)
X2APIC_POSITIVE_EXPECT = X2APIC_SETUP + TAIL_SETUP + (
    "FORGEFRAME: m1e pic remapped primary=0x20..0x27 secondary=0x28..0x2f masks primary=0xff secondary=0xff all-masked=yes",
    "FORGEFRAME: m1e periodic vector=64",
    "FORGEFRAME: M1E TIMER WAIT start=",
    "FORGEFRAME: M1E ONESHOT mode=tickless available=yes arm=yes start=",
    "FORGEFRAME: M1E TIMER PASS start=",
)

MASKED_EXPECT = XAPIC_SETUP + TAIL_SETUP + (
    "FORGEFRAME: m1e periodic vector=64",
    "FORGEFRAME: M1E TIMER WAIT start=",
    "FORGEFRAME: M1E TIMER EXPECT TIMEOUT lvt-masked=yes gate-must-fail=yes",
)

FORBIDDEN = ("FORGEFRAME: PANIC",)
POLL = 0.02


def in_order(text: str, markers: tuple[str, ...]) -> bool:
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
    os.makedirs(os.path.dirname(os.path.abspath(args.log)), exist_ok=True)
    with open(args.log, "wb"):
        pass

    temp_dir = tempfile.mkdtemp(prefix="forgeframe-apic-")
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
            cpu=args.cpu,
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
    if args.expect_timeout:
        wanted = list(MASKED_EXPECT)
    elif args.x2apic:
        wanted = list(X2APIC_POSITIVE_EXPECT)
    else:
        wanted = list(POSITIVE_EXPECT)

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


def positive(
    text: str, exit_code: int | None, timed_out: bool, marks: dict[str, float], x2apic: bool = False
) -> int:
    checks = Checks()
    print("")
    print("APIC timer assertions" + (" (x2APIC)" if x2apic else " (xAPIC)"))
    expected = X2APIC_POSITIVE_EXPECT if x2apic else POSITIVE_EXPECT

    for marker in expected:
        checks.ok(marker in text, f"reported: {marker}")

    checks.ok(exit_code == APIC_TIMER_EXIT, f"QEMU exit status is {APIC_TIMER_EXIT} (got {exit_code})")
    checks.ok(not timed_out, "the image exited by itself, not by timeout")
    checks.ok(not any(marker in text for marker in FORBIDDEN), "no panic line")
    checks.ok("FORGEFRAME: FATAL" not in text, "no FATAL line")
    if x2apic:
        order_markers = (
            "FORGEFRAME: m1e idt gates",
            "FORGEFRAME: m1e pic remapped",
            "FORGEFRAME: m1e x2apic handover=forced",
            "FORGEFRAME: m1e apic mode=x2apic",
            "FORGEFRAME: m1e apic x2apic handover=firmware",
            "FORGEFRAME: m1e calibrated",
            "FORGEFRAME: m1e periodic",
            "FORGEFRAME: m1e interrupts enabled",
            "FORGEFRAME: INTERRUPT READY",
            "FORGEFRAME: M1E TIMER WAIT",
            "FORGEFRAME: M1E ONESHOT",
            "FORGEFRAME: M1E TIMER PASS",
        )
    else:
        order_markers = (
            # The MMIO page is mapped with the rest of the kernel tables,
            # before the timer setup starts.
            "FORGEFRAME: m1f apic mmio",
            "FORGEFRAME: m1e idt gates",
            "FORGEFRAME: m1e pic remapped",
            "FORGEFRAME: m1e apic mode=xapic",
            "FORGEFRAME: m1e calibrated",
            "FORGEFRAME: m1e periodic",
            "FORGEFRAME: m1e interrupts enabled",
            "FORGEFRAME: INTERRUPT READY",
            "FORGEFRAME: M1E TIMER WAIT",
            "FORGEFRAME: M1E TIMER PASS",
        )
    checks.ok(
        in_order(text, order_markers),
        "setup lines appear in boot order, with sti after the timer and before the wait",
    )
    checks.ok(
        "FORGEFRAME: m1e apic global-enable=already-set" in text
        or "FORGEFRAME: m1e apic global-enable=set-by-kernel" in text,
        "the boot says whether EN was already set",
    )
    print(
        "  [note] "
        + (
            "IA32_APIC_BASE.EN was already set, so the APIC was enabled through SVR only"
            if "global-enable=already-set" in text
            else "EN was clear, so the kernel set it before programming SVR"
        )
    )

    if x2apic:
        checks.ok(
            "FORGEFRAME: m1e apic mode=x2apic" in text
            and "access=msr" in text
            and "eoi-msr=0x80b" in text,
            "x2APIC mode selected with MSR access and MSR EOI",
        )
        oneshot = re.search(
            r"FORGEFRAME: M1E ONESHOT mode=tickless available=yes arm=yes start=(\d+) end=(\d+) "
            r"requested=5 halts=(\d+) ok=yes",
            text,
        )
        checks.ok(
            oneshot is not None
            and int(oneshot.group(2)) >= int(oneshot.group(1)) + 5
            and int(oneshot.group(3)) > 0,
            "tickless one-shot timer armed, slept in hlt and woke from the x2APIC timer",
        )
        if oneshot is not None:
            print(
                f"  [info] one-shot wake: {oneshot.group(1)} -> {oneshot.group(2)} ticks, "
                f"halts={oneshot.group(3)}"
            )
    # M1F: the MMIO page lives in the higher half with PCD+PWT and NX, and the
    # lower-half identity mapping must be gone. The active-tables line from
    # `lapic::init` is the one that checks both through the walker.
    if x2apic:
        mmio = None
    else:
        mmio = re.search(
        r"FORGEFRAME: m1f apic mmio virt=0x([0-9a-f]+) phys=0x([0-9a-f]+) page=4k "
        r"walked=yes writable=yes pcd=yes pwt=yes nx=yes identity-mapped=(yes|no) "
        r"verified=(yes|no)",
        text,
    )
    if x2apic:
        pass
    elif mmio is None:
        checks.ok(False, "APIC MMIO walk line reported with PCD+PWT+NX and identity state")
    else:
        virt = int(mmio.group(1), 16)
        phys = int(mmio.group(2), 16)
        checks.ok(
            virt >= 0xFFFF_8000_0000_0000,
            f"APIC MMIO virtual address 0x{virt:x} is in the higher half",
        )
        checks.ok(phys != virt, f"the APIC is not identity mapped (virt=0x{virt:x} phys=0x{phys:x})")
        checks.ok(mmio.group(3) == "no", "the lower-half identity mapping is not present")
        checks.ok(mmio.group(4) == "yes", "the higher-half mapping is verified by the page walker")
    if not x2apic:
        checks.ok(
            "pcd=yes pwt=yes nx=yes walker=verified identity-mapped=no" in text,
            "the table builder walked the higher-half APIC page with PCD+PWT+NX and no identity alias",
        )

    calibration = re.search(
        r"FORGEFRAME: m1e calibrated window-us=(\d+) apic-counts=(\d+) start=(\d+) end=(\d+) "
        r"divider=(\d+) approx-hz=(\d+)",
        text,
    )
    counts = None
    if calibration is None:
        checks.ok(False, "calibration line reported with every value")
    else:
        window_us, counts, start, end, divider, approx_hz = (int(calibration.group(i)) for i in range(1, 7))
        checks.ok(window_us == 10000, f"the calibration window is 10 ms (got {window_us} us)")
        checks.ok(counts > 0, f"the APIC timer counted during the window (counts={counts})")
        checks.ok(divider == 16, f"the divider is 16 (got {divider})")
        checks.ok(end < start, f"the count went down ({start} -> {end})")
        checks.ok(0 < approx_hz < 400_000_000, f"the measured count is in a sane range (approx {approx_hz} Hz)")
        print("  [note] the measured count is approximate under QEMU TCG, not a clock guarantee")

    periodic = re.search(
        r"FORGEFRAME: m1e periodic vector=(\d+) initial=(\d+) divider=(\d+) mode=periodic lvt=unmasked eoi=apic",
        text,
    )
    if periodic is None:
        checks.ok(False, "periodic start line reported with every value")
    else:
        vector, initial, divider = (int(periodic.group(i)) for i in range(1, 4))
        checks.ok(vector > 32, f"the tick vector is above 32 (got {vector})")
        checks.ok(vector == 64, f"the tick vector is 64 (got {vector})")
        checks.ok(divider == 16, f"the periodic divider is 16 (got {divider})")
        checks.ok(
            counts is not None and initial == counts,
            f"the periodic reload equals the measured count ({initial} vs {counts})",
        )

    pass_match = re.search(
        r"FORGEFRAME: M1E TIMER PASS start=(\d+) end=(\d+) delta=(\d+) requested=(\d+) "
        r"monotonic=(yes|no) halts=(\d+) spurious=(\d+) unexpected=(\d+) pic-strays=(\d+) "
        r"imr-primary=0x([0-9a-f]{2}) imr-secondary=0x([0-9a-f]{2}) if=(yes|no) "
        r"eoi=apic vector=(\d+)",
        text,
    )
    if pass_match is None:
        checks.ok(False, "timer pass line reported with every value")
        return finish(checks)

    start_value, end, delta, requested = (int(pass_match.group(i)) for i in range(1, 5))
    monotonic = pass_match.group(5) == "yes"
    halts = int(pass_match.group(6))
    spurious = int(pass_match.group(7))
    unexpected = int(pass_match.group(8))
    pic_strays = int(pass_match.group(9))
    imr_primary = int(pass_match.group(10), 16)
    imr_secondary = int(pass_match.group(11), 16)
    interrupts = pass_match.group(12) == "yes"
    vector = int(pass_match.group(13))

    checks.ok(end == start_value + delta, f"end {end} equals start {start_value} plus delta {delta}")
    checks.ok(delta >= requested, f"delta {delta} is at least the requested {requested}")
    checks.ok(requested == 100, f"the test asked for 100 ticks (got {requested})")
    checks.ok(monotonic, "every sample was monotonic")
    checks.ok(halts >= 1, f"at least one hlt returned (halts={halts})")
    checks.ok(interrupts, "IF was set after the wait")
    checks.ok(spurious == 0, f"no spurious APIC vector (spurious={spurious})")
    checks.ok(unexpected == 0, f"no unexpected vector (unexpected={unexpected})")
    checks.ok(pic_strays == 0, f"no 8259 vector arrived while masked (pic-strays={pic_strays})")
    checks.ok(
        imr_primary == 0xFF and imr_secondary == 0xFF,
        f"both 8259 masks are closed (primary=0x{imr_primary:02x} secondary=0x{imr_secondary:02x})",
    )
    checks.ok(vector == 64, f"the delivered tick vector is 64 (got {vector})")

    wait_time = marks.get("FORGEFRAME: M1E TIMER WAIT start=")
    pass_time = marks.get("FORGEFRAME: M1E TIMER PASS start=")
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

    checks.ok("masked=yes" in text, "the wait line says the APIC LVT is masked")
    checks.ok(
        in_order(
            text,
            (
                "FORGEFRAME: m1f apic mmio",
                "FORGEFRAME: m1e idt gates",
                "FORGEFRAME: m1e pic remapped",
                "FORGEFRAME: m1e calibrated",
                "FORGEFRAME: m1e periodic",
                "FORGEFRAME: m1e interrupts enabled",
                "FORGEFRAME: INTERRUPT READY",
                "FORGEFRAME: M1E TIMER WAIT",
            ),
        ),
        "setup lines appear in boot order, with sti last and before the wait",
    )
    checks.ok("FORGEFRAME: M1E TIMER PASS" not in text, "the masked image never printed PASS")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel fault was declared")
    checks.ok(timed_out, "the image made no progress and was stopped by the timeout")
    checks.ok(exit_code is not None, f"QEMU was killed after the timeout (status {exit_code})")

    expect = re.search(
        r"FORGEFRAME: M1E TIMER EXPECT TIMEOUT lvt-masked=yes gate-must-fail=yes "
        r"ticks=(\d+) spurious=(\d+)",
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
        print(f"APIC TIMER: FAIL ({checks.failures} failed check(s))")
        return 1
    print("APIC TIMER: PASS")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", default="build/logs/apic-timer.log")
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument(
        "--expect-timeout",
        action="store_true",
        help="negative control: the image must still run at the timeout",
    )
    parser.add_argument("--memory", default=qemu_mod.MEMORY)
    parser.add_argument(
        "--cpu",
        default=None,
        help="QEMU CPU model (for example max,x2apic=on); default: the test VM CPU",
    )
    parser.add_argument(
        "--x2apic",
        action="store_true",
        help="expect the x2APIC MSR timer path with a firmware-style handover",
    )
    parser.add_argument("--qemu")
    parser.add_argument("--ovmf-code")
    parser.add_argument("--ovmf-vars")
    parser.add_argument("--accel", default="tcg", choices=("tcg", "whpx"))
    args = parser.parse_args()

    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2

    print("APIC timer test")
    print(f"  guest   {qemu_mod.MACHINE}, {args.memory} RAM, {qemu_mod.SMP} vCPU, cpu={args.cpu or qemu_mod.DEFAULT_CPU}")
    print(f"  image   {args.image}")
    print(f"  log     {args.log}")
    print(f"  mode    {'masked negative control' if args.expect_timeout else 'positive'}")
    print(f"  timeout {args.timeout:.0f}s")

    text, exit_code, timed_out, elapsed, marks = run(args)
    print(f"  wall time {elapsed:.1f}s, exit status {exit_code}, timeout={timed_out}")

    if args.expect_timeout:
        return negative(text, exit_code, timed_out)
    return positive(text, exit_code, timed_out, marks, x2apic=args.x2apic)


if __name__ == "__main__":
    sys.exit(main())
