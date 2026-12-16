#!/usr/bin/env python3
"""Milestone 1F guarded kernel stack gates.

Two dedicated images:

  overflow (`m1f-stack-overflow-test`): the kernel recurses with the APIC timer
    running until a push reaches the unmapped guard page below the kernel
    stack. The #PF cannot be delivered on the exhausted stack, so the CPU raises
    #DF on IST1. The gate requires:
      * the boot moved to the 64 KiB kernel stack before interrupts started,
      * the #DF handler ran on IST1 (not the kernel stack, not the NMI stack),
      * CR2 (the last page-fault address) or the saved RSP lies inside the guard
        page, and the report is labelled "kernel stack overflow",
      * exit status 35 from the exception path. A reset, a timeout, or a missing
        label fails.

  load (`m1f-stack-load-test`): the kernel uses the stack deeply but legally
    with 16 KiB of headroom while the APIC timer runs. It must complete with
    ticks advancing, no fault, and the lowest RSP still inside the stack and
    above the guard. Exit status 51.

Both images must also prove the stack mapping: 16 frames from M1B, mapped RW NX
in the higher half, walked before use, with the guard page absent, and both IST
guard pages absent.

Exit status: 0 pass, 1 fail, 2 usage or environment error.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))

OVERFLOW_EXIT = 35  # exception path
LOAD_EXIT = 51  # (0x19 << 1) | 1

COMMON = (
    "FORGEFRAME: BOOT BEGIN",
    "FORGEFRAME: limine base revision 6 requested, honoured",
    "FORGEFRAME: m1c page tables active",
    "FORGEFRAME: m1f kernel stack prepare",
    "FORGEFRAME: m1f guards",
    "FORGEFRAME: m1f stack switch",
    "FORGEFRAME: BOOT COMPLETE",
)

KIND_EXPECT = {
    "overflow": (
        "FORGEFRAME: m1e interrupts enabled if=yes",
        "FORGEFRAME: INTERRUPT READY",
        "FORGEFRAME: m1f overflow test begin",
        "FORGEFRAME: EXCEPTION! name=double-fault vector=8",
        "FORGEFRAME: EXCEPTION ist-switch=observed",
        'FORGEFRAME: EXCEPTION label="kernel stack overflow"',
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "load": (
        "FORGEFRAME: m1e interrupts enabled if=yes",
        "FORGEFRAME: INTERRUPT READY",
        "FORGEFRAME: m1f stack load begin",
        "FORGEFRAME: M1F STACK LOAD PASS",
    ),
}

EXIT_CODE = {"overflow": OVERFLOW_EXIT, "load": LOAD_EXIT}


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1


def ordered(text: str, markers: tuple[str, ...]) -> bool:
    positions = [text.find(marker) for marker in markers]
    return all(position >= 0 for position in positions) and positions == sorted(positions)


def check_stack_mapping(text: str, checks: Checks) -> tuple[int, int] | None:
    """Check the M1F stack prepare line and both guard lines."""
    prepare = re.search(
        r"FORGEFRAME: m1f kernel stack prepare frames=(\d+) virt=0x([0-9a-f]+)\.\.0x([0-9a-f]+) "
        r"bytes=(\d+) rw=yes nx=yes walked=yes guard=0x([0-9a-f]+)\.\.0x([0-9a-f]+) "
        r"guard-present=no first-phys=0x([0-9a-f]+) last-phys=0x([0-9a-f]+) "
        r"contiguous=(yes|no) owned=16",
        text,
    )
    if prepare is None:
        checks.ok(False, "kernel stack prepare line reported with every value")
        return None

    frames, base, top, size, guard, guard_end, first_phys, last_phys = (
        int(prepare.group(i), 16 if i in (2, 3, 5, 6, 7, 8) else 10) for i in range(1, 9)
    )
    checks.ok(frames == 16, f"the stack is 16 frames (got {frames})")
    checks.ok(top - base == size, f"stack range 0x{base:x}..0x{top:x} matches bytes={size}")
    checks.ok(size == 65536, f"the kernel stack is 64 KiB (got {size})")
    checks.ok(base % 4096 == 0 and top % 4096 == 0, "stack base and top are page aligned")
    checks.ok(guard_end - guard == 4096, f"guard is one page (got {guard_end - guard})")
    checks.ok(guard_end == base, f"guard 0x{guard:x}..0x{guard_end:x} sits directly below 0x{base:x}")
    checks.ok(first_phys % 4096 == 0 and last_phys % 4096 == 0, "stack frames are page aligned")
    checks.ok(first_phys != 0, "stack frames have real physical addresses")

    guards = re.search(
        r"FORGEFRAME: m1f guards ist=0x([0-9a-f]+) nmi=0x([0-9a-f]+) bytes=4096 "
        r"walked=yes present=no",
        text,
    )
    if guards is None:
        checks.ok(False, "both IST guard pages reported walked and absent")
    else:
        checks.ok(guards.group(1) != guards.group(2), "the #DF and NMI guards are different pages")
    return base, top


def check_switch(text: str, checks: Checks, base: int, top: int) -> None:
    switch = re.search(
        r"FORGEFRAME: m1f stack switch old-rsp=0x([0-9a-f]+) entry-rsp=0x([0-9a-f]+) "
        r"new-rsp=0x([0-9a-f]+) new-top=0x([0-9a-f]+) stack=0x([0-9a-f]+)\.\.0x([0-9a-f]+) "
        r"bytes=(\d+) guard=0x([0-9a-f]+)\.\.0x([0-9a-f]+) guard-present=no "
        r"abi-entry-aligned=(yes|no) new-in-stack=(yes|no) "
        r"old-region=limine-boot-stack new-region=kernel-stack",
        text,
    )
    if switch is None:
        checks.ok(False, "stack switch line reported with old, entry and new RSP")
        return
    old_rsp = int(switch.group(1), 16)
    entry_rsp = int(switch.group(2), 16)
    new_rsp = int(switch.group(3), 16)
    new_top = int(switch.group(4), 16)
    stack_base = int(switch.group(5), 16)
    stack_top = int(switch.group(6), 16)
    guard = int(switch.group(8), 16)
    guard_end = int(switch.group(9), 16)
    checks.ok(new_top == stack_top and stack_base == base and stack_top == top, "switch reports the mapped stack")
    checks.ok(guard_end == base, "switch reports the guard directly below the stack")
    checks.ok(
        entry_rsp == top - 8,
        f"entry RSP 0x{entry_rsp:x} is top-8 (0x{top - 8:x}), after the call pushed its return address",
    )
    checks.ok(entry_rsp % 16 == 8, f"entry RSP 0x{entry_rsp:x} is 8 mod 16, so RSP+8 is 16-aligned")
    checks.ok(base <= entry_rsp < top, f"entry RSP 0x{entry_rsp:x} is inside the kernel stack")
    checks.ok(
        base <= new_rsp <= entry_rsp,
        f"reported new RSP 0x{new_rsp:x} is inside the kernel stack below the entry RSP",
    )
    checks.ok(switch.group(10) == "yes", "the kernel reports the ABI entry alignment check passed")
    checks.ok(switch.group(11) == "yes", "the kernel reports both RSPs inside the kernel stack")
    checks.ok(new_rsp != old_rsp, "the stack pointer actually changed")
    checks.ok(
        not (base <= old_rsp < top),
        f"old RSP 0x{old_rsp:x} was outside the kernel stack (it came from the boot stack)",
    )


def check_overflow(text: str, checks: Checks, base: int, top: int) -> None:
    guard_line = re.search(
        r"FORGEFRAME: m1f kernel stack prepare .*guard=0x([0-9a-f]+)\.\.0x([0-9a-f]+)",
        text,
    )
    if guard_line is None:
        checks.ok(False, "guard range available for the overflow assertions")
        return
    guard = int(guard_line.group(1), 16)
    guard_end = int(guard_line.group(2), 16)

    checks.ok(
        ordered(
            text,
            (
                "FORGEFRAME: m1f kernel stack prepare",
                "FORGEFRAME: m1f stack switch",
                "FORGEFRAME: m1e interrupts enabled if=yes",
                "FORGEFRAME: INTERRUPT READY",
                "FORGEFRAME: BOOT COMPLETE",
                "FORGEFRAME: m1f overflow test begin",
                "FORGEFRAME: EXCEPTION! name=double-fault",
                "FORGEFRAME: EXCEPTION handler-complete",
            ),
        ),
        "boot order: stack prepared, switched, timer enabled, then the overflow test",
    )

    overflow = re.search(
        r"FORGEFRAME: EXCEPTION kernel-stack-overflow=yes guard=0x([0-9a-f]+)\.\.0x([0-9a-f]+) "
        r"cr2-in-guard=(yes|no) saved-rsp-in-guard=(yes|no)",
        text,
    )
    if overflow is None:
        checks.ok(False, "kernel-stack-overflow=yes reported with the guard evidence")
    else:
        checks.ok(
            int(overflow.group(1), 16) == guard and int(overflow.group(2), 16) == guard_end,
            "overflow evidence names the kernel stack guard page",
        )
        checks.ok(
            overflow.group(3) == "yes" or overflow.group(4) == "yes",
            f"CR2 or saved RSP is inside the guard (cr2-in-guard={overflow.group(3)} saved-rsp-in-guard={overflow.group(4)})",
        )
        checks.ok(
            overflow.group(3) == "yes",
            "the kernel reports cr2-in-guard=yes; the fault address is the guard violation",
        )

    label = re.search(
        r'FORGEFRAME: EXCEPTION label="kernel stack overflow" fault-address=0x([0-9a-f]+) '
        r"address-in-guard=yes stack=0x([0-9a-f]+)\.\.0x([0-9a-f]+)",
        text,
    )
    if label is None:
        checks.ok(False, 'the report is labelled "kernel stack overflow" with an in-guard address')
    else:
        address = int(label.group(1), 16)
        checks.ok(guard <= address < guard_end, f"fault address 0x{address:x} is inside the guard page")
        checks.ok(
            int(label.group(2), 16) == base and int(label.group(3), 16) == top,
            "label names the kernel stack range",
        )

    cr2 = re.search(
        r"FORGEFRAME: EXCEPTION cr2=0x([0-9a-f]+) meaning=last-page-fault captured=at-stub-entry",
        text,
    )
    if cr2 is None:
        checks.ok(False, "CR2 is captured and reported for the #DF")
    else:
        value = int(cr2.group(1), 16)
        checks.ok(guard <= value < guard_end, f"CR2 0x{value:x} is inside the guard page")

    saved = re.search(
        r"FORGEFRAME: EXCEPTION interrupted_rsp=unavailable reason=stack-switch "
        r"\(frame\+40 holds the saved RSP 0x([0-9a-f]+)",
        text,
    )
    if saved is None:
        checks.ok(False, "saved RSP is reported as untrusted for the #DF")
    else:
        value = int(saved.group(1), 16)
        checks.ok(
            guard <= value < top,
            f"saved RSP 0x{value:x} is inside the kernel stack guard or stack range",
        )
        # The saved RSP at a double fault depends on the faulting frame
        # layout: it can be inside the guard or at the stack base just above
        # it. The gate accepts either, but the kernel's saved-rsp-in-guard=
        # field must agree with the value it prints.
        if overflow is not None:
            if overflow.group(4) == "yes":
                checks.ok(
                    guard <= value < guard_end,
                    f"saved RSP 0x{value:x} is inside the guard page as reported",
                )
            else:
                checks.ok(
                    base <= value < top,
                    f"saved RSP 0x{value:x} is reported outside the guard and lies in the kernel stack",
                )

    handler = re.search(
        r"FORGEFRAME: EXCEPTION handler_stack=0x([0-9a-f]+) label=handler-entry-stack "
        r"region=ist-stack",
        text,
    )
    df_ist = re.search(
        r"FORGEFRAME: EXCEPTION ist=0x([0-9a-f]+)\.\.0x([0-9a-f]+) contains_handler_stack=yes",
        text,
    )
    if handler is None or df_ist is None:
        checks.ok(False, "#DF handler stack is inside IST1")
    else:
        stack = int(handler.group(1), 16)
        lo, hi = int(df_ist.group(1), 16), int(df_ist.group(2), 16)
        checks.ok(lo <= stack < hi, f"handler stack 0x{stack:x} is inside IST1 [{lo:#x}, {hi:#x})")
    checks.ok(
        "nmi-ist=0x" in text and "contains_handler_stack=no" in text,
        "#DF did not run on the NMI stack",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION! name=page-fault" not in text,
        "the overflow was delivered as #DF on IST1, not as a bare #PF report",
    )


def check_load(text: str, checks: Checks, base: int, top: int) -> None:
    checks.ok(
        ordered(
            text,
            (
                "FORGEFRAME: m1f kernel stack prepare",
                "FORGEFRAME: m1f stack switch",
                "FORGEFRAME: m1e interrupts enabled if=yes",
                "FORGEFRAME: INTERRUPT READY",
                "FORGEFRAME: BOOT COMPLETE",
                "FORGEFRAME: m1f stack load begin",
                "FORGEFRAME: M1F STACK LOAD PASS",
            ),
        ),
        "boot order: stack prepared, switched, timer enabled, then the deep-stack load",
    )
    begin = re.search(
        r"FORGEFRAME: m1f stack load begin stack=0x([0-9a-f]+)\.\.0x([0-9a-f]+) "
        r"guard=0x([0-9a-f]+) requested-ticks=(\d+) headroom-bytes=(\d+)",
        text,
    )
    if begin is None:
        checks.ok(False, "stack load begin line reported with the stack and guard ranges")
    else:
        checks.ok(int(begin.group(1), 16) == base and int(begin.group(2), 16) == top, "load test names the kernel stack")
        checks.ok(int(begin.group(3), 16) + 4096 == base, "load test names the guard directly below the stack")

    passed = re.search(
        r"FORGEFRAME: M1F STACK LOAD PASS ticks-start=(\d+) ticks-end=(\d+) delta=(\d+) "
        r"requested=(\d+) rounds=(\d+) depth=(\d+) min-rsp=0x([0-9a-f]+) "
        r"stack-base=0x([0-9a-f]+) headroom-bytes=(\d+) guard=0x([0-9a-f]+) guard-hit=no",
        text,
    )
    if passed is None:
        checks.ok(False, "stack load pass line reported with ticks, depth and lowest RSP")
        return
    start, end, delta, requested, rounds, depth = (int(passed.group(i)) for i in range(1, 7))
    min_rsp = int(passed.group(7), 16)
    stack_base = int(passed.group(8), 16)
    headroom = int(passed.group(9))
    checks.ok(end == start + delta, f"end {end} equals start {start} plus delta {delta}")
    checks.ok(delta >= requested, f"ticks advanced by at least {requested} (delta={delta})")
    checks.ok(requested == 5, f"the test asked for 5 ticks (got {requested})")
    checks.ok(rounds > 0, f"the deep-stack loop ran ({rounds} rounds)")
    checks.ok(depth > 0, f"recursion used a real frame ({depth} levels)")
    checks.ok(stack_base == base, f"stack base 0x{stack_base:x} matches the mapped stack")
    checks.ok(base <= min_rsp < top, f"lowest RSP 0x{min_rsp:x} is inside the kernel stack")
    checks.ok(min_rsp - stack_base == headroom, "headroom equals min-rsp minus stack-base")
    checks.ok(headroom >= 16384, f"lowest RSP kept at least 16 KiB above the guard (headroom={headroom})")
    checks.ok("FORGEFRAME: EXCEPTION!" not in text, "no fault was delivered during the load test")
    checks.ok("FORGEFRAME: FATAL" not in text, "no FATAL line")


def check_log(args: argparse.Namespace) -> int:
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2

    checks = Checks()
    print("")
    print(f"stack assertions: {args.kind}")
    mapped = check_stack_mapping(text, checks)
    if mapped is not None:
        base, top = mapped
        check_switch(text, checks, base, top)
        if args.kind == "overflow":
            check_overflow(text, checks, base, top)
        else:
            check_load(text, checks, base, top)

    print("")
    if checks.failures:
        print(f"M1F STACK {args.kind.upper()}: FAIL ({checks.failures} failed check(s))")
        return 1
    print(f"M1F STACK {args.kind.upper()}: PASS")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--kind", required=True, choices=("overflow", "load"))
    parser.add_argument("--image")
    parser.add_argument("--log", required=True)
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--memory", default="256M")
    parser.add_argument(
        "--log-only",
        action="store_true",
        help="check an existing log without booting",
    )
    args = parser.parse_args()

    if args.log_only:
        return check_log(args)
    if not args.image:
        print("error: --image is required unless --log-only is given", file=sys.stderr)
        return 2
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2

    command = [
        sys.executable,
        os.path.join(HERE, "smoke_test.py"),
        "--image",
        args.image,
        "--log",
        args.log,
        "--timeout",
        str(args.timeout),
        "--exit-code",
        str(EXIT_CODE[args.kind]),
        "--memory",
        args.memory,
    ]
    for marker in (*COMMON, *KIND_EXPECT[args.kind]):
        command += ["--expect", marker]

    print(f"M1F stack gate: {args.kind} ({args.memory})")
    run = subprocess.run(command)
    if run.returncode != 0:
        print(f"M1F STACK {args.kind.upper()}: FAIL (markers, timeout, or exit status)")
        return 1
    return check_log(args)


if __name__ == "__main__":
    sys.exit(main())
