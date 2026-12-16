#!/usr/bin/env python3
"""Milestone 1G kernel heap gates.

Modes:

  functional  boots `m1g-heap-test` (exit status 53) and checks the kernel's
              heap log: the guard page and whole heap window are walked and
              absent, Box/Vec growth/String/format work, every size class from
              16 to 2048 bytes survives allocate/free cycles, whole-page
              allocations are mapped RW NX, alignments 1..4096 are honoured,
              alignment 8192 is refused with no state change, a layout above
              the 16 MiB cap returns null with a clear heap out-of-memory
              report, in-use bytes return to the starting value (0), the 16 MiB
              cap returns a clean null, and allocation works again after
              everything is freed.
  irq-alloc   negative control. The timer handler tries to allocate; the gate
              requires the clear interrupt-context FATAL line and no timeout.
  uaf         negative control. A freed block is modified then reallocated; the
              gate requires the clear poison use-after-free FATAL line and no
              timeout.
  oom-panic   fills the heap to the cap, then Box::new fails; the gate requires
              a heap-specific out-of-memory report, the clear PANIC over serial,
              and no timeout.

Exit status: 0 pass, 1 fail, 2 usage or environment error.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))

HEAP_EXIT = 53  # (0x1A << 1) | 1

COMMON = (
    "FORGEFRAME: BOOT BEGIN",
    "FORGEFRAME: limine base revision 6 requested, honoured",
    "FORGEFRAME: m1c page tables active",
    "FORGEFRAME: m1f stack switch",
    "FORGEFRAME: m1e interrupts enabled if=yes",
    "FORGEFRAME: INTERRUPT READY",
    "FORGEFRAME: BOOT COMPLETE",
    "FORGEFRAME: m1g heap init",
    "FORGEFRAME: m1g heap guard=",
    "FORGEFRAME: m1g heap ready",
)

FUNCTIONAL_EXPECT = (
    "FORGEFRAME: m1g heap test begin",
    "FORGEFRAME: m1g heap functional PASS",
    "FORGEFRAME: m1g heap exhaustion PASS",
    "FORGEFRAME: M1G HEAP PASS",
)

PASS_MARKER = "FORGEFRAME: M1G HEAP PASS"

NEGATIVE = {
    "irq-alloc": {
        "expect": "FORGEFRAME: m1g interrupt-alloc control begin",
        "required": (
            "FORGEFRAME: m1g interrupt-alloc control begin",
            "FORGEFRAME: FATAL: heap allocation refused reason=interrupt-context",
            "context=interrupt-handler",
        ),
        "forbidden": (
            PASS_MARKER,
            "FORGEFRAME: m1g heap allocation from interrupt context was NOT refused",
        ),
        "label": "M1G HEAP IRQ-ALLOC NEGATIVE",
    },
    "uaf": {
        "expect": "FORGEFRAME: m1g use-after-free control begin",
        "required": (
            "FORGEFRAME: m1g use-after-free control begin",
            "FORGEFRAME: m1g use-after-free control wrote-freed-block",
            "FORGEFRAME: FATAL: heap use-after-free detected",
            "reason=poison-corrupted",
        ),
        "forbidden": (
            PASS_MARKER,
            "FORGEFRAME: FATAL: m1g heap use-after-free was NOT detected",
        ),
        "label": "M1G HEAP UAF NEGATIVE",
    },
    "oom-panic": {
        "expect": "FORGEFRAME: m1g oom panic control heap-full",
        "required": (
            "FORGEFRAME: m1g oom panic control heap-full pages=4096 trigger=Box::new",
            "FORGEFRAME: heap out of memory: allocation size=1 align=1 returned null",
            "FORGEFRAME: PANIC",
            "FORGEFRAME: panic message=memory allocation of ",
            "bytes failed",
        ),
        "forbidden": (PASS_MARKER, "unexpectedly succeeded"),
        "label": "M1G HEAP OOM PANIC",
    },
}


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1


def search(pattern: str, text: str):
    return re.search(pattern, text)


def check_functional(text: str, checks: Checks) -> None:
    init = search(
        r"FORGEFRAME: m1g heap init base=0x([0-9a-f]+) end=0x([0-9a-f]+) "
        r"cap-bytes=([0-9]+) cap-pages=([0-9]+) guard=0x([0-9a-f]+)[.][.]0x([0-9a-f]+) "
        r"guard-walked=yes guard-present=no window-absent=yes page-size=4096 "
        r"permissions=rw-nx small-classes=16[.].[0-9]+ large=whole-pages "
        r"max-alignment=4096 refuse-above=4096 poison=(on|off)",
        text,
    )
    if init is None:
        checks.ok(False, "heap init line with window, cap, guard and permissions")
    else:
        base, end = int(init.group(1), 16), int(init.group(2), 16)
        guard, guard_end = int(init.group(5), 16), int(init.group(6), 16)
        checks.ok(end - base == 16 * 1024 * 1024, "heap window is 16 MiB")
        checks.ok(int(init.group(3)) == 16 * 1024 * 1024, "cap-bytes is 16777216")
        checks.ok(int(init.group(4)) == 4096, "cap-pages is 4096")
        checks.ok(guard_end == base and guard_end - guard == 4096, "guard is one page below the heap")
        checks.ok(init.group(7) == "on", "poison is on in this test build")

    guard = search(
        r"FORGEFRAME: m1g heap guard=0x([0-9a-f]+)[.][.]0x([0-9a-f]+) "
        r"walked=yes present=no source=page-walker",
        text,
    )
    checks.ok(guard is not None, "guard page walked as absent through the page walker")
    if guard is not None:
        checks.ok(
            int(guard.group(2), 16) - int(guard.group(1), 16) == 4096,
            "walked guard reported as one page",
        )

    for size in (16, 32, 64, 128, 256, 512, 1024, 2048):
        line = search(
            rf"FORGEFRAME: m1g heap size-class bytes={size} cycles=8 "
            r"blocks-per-cycle=64 in-use-bytes=0",
            text,
        )
        checks.ok(line is not None, f"size class {size} bytes cycled 8x64 blocks and freed all")

    checks.ok(
        "FORGEFRAME: m1g heap core box=ok vec-growth=ok string=ok format=ok in-use-bytes=0"
        in text,
        "Box, Vec growth, String and format! work and free back to zero in-use",
    )
    for step in ("box", "vec-growth", "string"):
        line = search(
            rf"FORGEFRAME: m1g heap global-allocator step={step} in-use-bytes=([0-9]+) delta=([0-9]+)",
            text,
        )
        if line is None:
            checks.ok(False, f"real global allocator step {step} records heap stats")
        else:
            checks.ok(
                int(line.group(1)) > 0 and int(line.group(2)) > 0,
                f"real global allocator step {step} increases in-use bytes",
            )
    checks.ok(
        "FORGEFRAME: m1g heap global-allocator PASS box=ok vec-growth=ok string=ok "
        "black-box=yes stats-changed=yes start-in-use-bytes=0 end-in-use-bytes=0"
        in text,
        "real global allocator Box, Vec growth and String use black_box and return stats to start",
    )
    checks.ok(
        search(
            r"FORGEFRAME: m1g heap large count=5 .* mappings=rw-nx in-use-bytes=0",
            text,
        )
        is not None,
        "whole-page allocations mapped RW NX and freed",
    )
    checks.ok(
        "FORGEFRAME: m1g heap alignments count=13 range=1..4096 "
        "refused-alignment=8192 null=yes state-unchanged=yes refused-over-cap=yes"
        in text,
        "alignments 1 to 4096 honoured; alignment 8192 refused cleanly",
    )
    checks.ok(
        "FORGEFRAME: heap out of memory: allocation size=16777217 align=16 returned null "
        "cap-bytes=16777216"
        in text,
        "layout above the 16 MiB cap refused with a heap out-of-memory report",
    )

    functional = search(
        r"FORGEFRAME: m1g heap functional PASS checks=([0-9]+)/([0-9]+) "
        r"start-in-use-bytes=([0-9]+) end-in-use-bytes=([0-9]+) "
        r"mapped-bytes=([0-9]+) slab-pages=([0-9]+) alloc-calls=([0-9]+) "
        r"dealloc-calls=([0-9]+) guard-present=no",
        text,
    )
    if functional is None:
        checks.ok(False, "functional pass line with stats")
    else:
        passed, total = int(functional.group(1)), int(functional.group(2))
        checks.ok(total > 0 and passed == total, f"functional checks passed: {passed}/{total}")
        checks.ok(
            functional.group(3) == functional.group(4) == "0",
            "in-use bytes returned to the starting value (0) after functional test",
        )
        checks.ok(int(functional.group(5)) > 0, "heap mapped bytes grew on demand")
        checks.ok(int(functional.group(6)) > 0, "slab pages were assigned to size classes")
        checks.ok(
            int(functional.group(7)) > 0 and int(functional.group(8)) > 0,
            "allocation and deallocation counters advanced",
        )

    exhaustion = search(
        r"FORGEFRAME: m1g heap exhaustion null-returned=yes "
        r"allocated-large-pages=([0-9]+) cap-pages=4096 cap-bytes=16777216 "
        r"mapped-bytes=([0-9]+) in-use-bytes=([0-9]+) oom-refusals=([0-9]+)",
        text,
    )
    if exhaustion is None:
        checks.ok(False, "exhaustion line with a clean null at the cap")
    else:
        checks.ok(
            int(exhaustion.group(2)) == 16 * 1024 * 1024,
            "exhaustion mapped the whole 16 MiB cap",
        )
        checks.ok(int(exhaustion.group(3)) > 0, "in-use bytes positive at cap")
        checks.ok(int(exhaustion.group(4)) >= 1, "a clean null refusal was counted")

    exhaustion_pass = search(
        r"FORGEFRAME: m1g heap exhaustion PASS null=yes freed-large-pages=([0-9]+) "
        r"recovered=yes end-in-use-bytes=0 mapped-bytes=([0-9]+) large-pages-live=0",
        text,
    )
    if exhaustion_pass is None:
        checks.ok(False, "exhaustion pass line shows free and recovery")
    else:
        checks.ok(
            int(exhaustion_pass.group(2)) == 16 * 1024 * 1024,
            "all heap pages stay mapped after recovery",
        )
        if exhaustion is not None:
            checks.ok(
                exhaustion_pass.group(1) == exhaustion.group(1),
                "every exhausted large page was freed",
            )

    final = search(
        r"FORGEFRAME: M1G HEAP PASS start-in-use-bytes=([0-9]+) "
        r"end-in-use-bytes=([0-9]+) mapped-bytes=([0-9]+) checks=([0-9]+)/([0-9]+) "
        r"guard-present=no poison=yes alignments=1[.].4096 exhausted-large-pages=([0-9]+) "
        r"recovered=yes",
        text,
    )
    if final is None:
        checks.ok(False, "final M1G HEAP PASS line")
    else:
        checks.ok(
            final.group(1) == final.group(2) == "0",
            "final in-use bytes equal the starting value (0)",
        )
        checks.ok(
            int(final.group(3)) == 16 * 1024 * 1024,
            "final mapped bytes is the 16 MiB cap",
        )
        checks.ok(
            int(final.group(4)) == int(final.group(5)) and int(final.group(4)) > 0,
            f"final kernel checks passed: {final.group(4)}/{final.group(5)}",
        )

    checks.ok("FORGEFRAME: FATAL" not in text, "no FATAL line")
    checks.ok("FORGEFRAME: PANIC" not in text, "no PANIC line")


def run_functional(args: argparse.Namespace) -> int:
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    timeout = args.timeout if args.timeout is not None else 120.0
    command = [
        sys.executable,
        os.path.join(HERE, "smoke_test.py"),
        "--image",
        args.image,
        "--log",
        args.log,
        "--timeout",
        str(timeout),
        "--exit-code",
        str(HEAP_EXIT),
        "--memory",
        args.memory,
    ]
    for marker in (*COMMON, *FUNCTIONAL_EXPECT):
        command += ["--expect", marker]
    print(f"M1G heap gate: functional ({args.memory})")
    run = subprocess.run(command)
    if run.returncode != 0:
        print("M1G HEAP FUNCTIONAL: FAIL (markers, timeout, or exit status)")
        return 1
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2
    checks = Checks()
    print("")
    print("heap assertions: functional")
    check_functional(text, checks)
    print("")
    if checks.failures:
        print(f"M1G HEAP FUNCTIONAL: FAIL ({checks.failures} failed check(s))")
        return 1
    print("M1G HEAP FUNCTIONAL: PASS")
    return 0


def run_negative(args: argparse.Namespace) -> int:
    spec = NEGATIVE[args.kind]
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    timeout = args.timeout if args.timeout is not None else 45.0
    command = [
        sys.executable,
        os.path.join(HERE, "smoke_test.py"),
        "--image",
        args.image,
        "--log",
        args.log,
        "--timeout",
        str(timeout),
        "--memory",
        args.memory,
        "--expect",
        spec["expect"],
    ]
    print(f"M1G heap negative control: {args.kind} ({args.memory})")
    run = subprocess.run(command, capture_output=True, text=True)
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2

    checks = Checks()
    print("")
    print(f"heap negative assertions: {args.kind}")
    checks.ok(run.returncode != 0, "the boot harness rejected the control boot")
    checks.ok("[TIMEOUT]" not in run.stdout, "the control was detected before the timeout")
    wall = search(r"wall time ([0-9.]+)s", run.stdout)
    if wall is None:
        checks.ok(False, "wall time reported by the harness")
    else:
        checks.ok(
            float(wall.group(1)) < timeout - 1.0,
            f"control stopped early ({wall.group(1)}s, timeout {timeout:.0f}s), not by timeout",
        )
    for required in spec["required"]:
        checks.ok(required in text, f"log contains: {required}")
    for forbidden in spec["forbidden"]:
        checks.ok(forbidden not in text, f"log does not contain: {forbidden}")
    print("")
    if checks.failures:
        print(f"{spec['label']}: FAIL ({checks.failures} failed check(s))")
        return 1
    print(f"{spec['label']}: PASS")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--kind", required=True, choices=("functional", "irq-alloc", "uaf", "oom-panic")
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=None)
    args = parser.parse_args()
    if args.kind == "functional":
        return run_functional(args)
    return run_negative(args)


if __name__ == "__main__":
    sys.exit(main())
