#!/usr/bin/env python3
"""Milestone 1A exception-delivery gate for one dedicated test image.

The smoke harness already checks markers, the timeout, and the controlled exit.
This script adds the assertions that a marker check cannot make, by reading the
values the kernel reported:

  pf  vector 14, error code 0, CR2 equals the address the kernel verified
      unmapped, the page-fault error bits are all zero, RIP is inside the
      declared fault site, and the handler ran on the interrupted stack (not
      the double-fault IST stack).
  rsp vector 6 at an RSP that is 8 mod 16 on a valid static stack. The value the
      fault stub stored immediately before the fault, the handler's value read
      from the saved-RSP slot, and the kernel's own cross-check must all agree,
      and the frame must satisfy the 64-bit alignment rule frame + 56 == RSP & !15.
  gp  vector 13, error code 0x28 (selector index 5), RIP is inside the declared
      fault site, CR2 is explicitly not presented, handler stack is not IST.
  df  vector 8, error code 0, the handler stack lies inside the IST1 range the
      kernel printed, the IST switch is reported as observed, the interrupted
      RSP is reported unavailable, CR2 is captured as the last page-fault
      address, both overflow conditions are reported separately as no, and the
      report is not labelled as a kernel stack overflow.

M1C kinds run after the CR3 switch and check the new permissions:

  rodata  write to .rodata: #PF present=1 write=1, CR2 equals the target.
  exec    instruction fetch from .data: #PF present=1 fetch=1, CR2 equals the
          called data address.
  guard   write to the page below the IST stack: #PF present=0 write=1, CR2
          inside the guard range.
  hhdm    write through the direct-map alias of a .rodata page: #PF
          present=0 write=1, CR2 equals hhdm + the target's physical address.
          The kernel image is absent from the direct map, so the alias cannot
          bypass the read-only section permission.

A fault that is delivered with the wrong vector, a CR2 that does not match the
verified target, a handler that ran on the wrong stack, a timeout, a reset, or a
generic panic all fail. Exit status: 0 pass, 1 fail, 2 usage or environment.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

EXCEPTION_EXIT = 35  # (0x11 << 1) | 1

COMMON_EXPECT = (
    "FORGEFRAME: BOOT BEGIN",
    "FORGEFRAME: kernel entry",
    "FORGEFRAME: limine base revision 6 requested, honoured",
    "FORGEFRAME: EXCEPTION READY",
    "FORGEFRAME: memmap entries=",
    "FORGEFRAME: memmap usable=",
    "FORGEFRAME: m1c page tables active",
    "FORGEFRAME: m1c CR3 SWITCHED",
    "FORGEFRAME: m1f stack switch",
    "FORGEFRAME: BOOT COMPLETE",
)

KIND_EXPECT = {
    "pf": (
        "FORGEFRAME: m1a pf walker-self-check=pass",
        "FORGEFRAME: EXCEPTION! name=page-fault",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "gp": (
        "FORGEFRAME: EXCEPTION! name=general-protection",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "df": (
        "FORGEFRAME: EXCEPTION! name=double-fault",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "rsp": (
        "FORGEFRAME: m1a rsp test-stack=",
        "FORGEFRAME: EXCEPTION! name=invalid-opcode",
        "FORGEFRAME: EXCEPTION rsp-regression",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "rodata": (
        "FORGEFRAME: m1c rodata target=",
        "FORGEFRAME: EXCEPTION! name=page-fault",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "exec": (
        "FORGEFRAME: m1c exec target=",
        "FORGEFRAME: EXCEPTION! name=page-fault",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "guard": (
        "FORGEFRAME: m1c guard target=",
        "FORGEFRAME: EXCEPTION! name=page-fault",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
    "hhdm": (
        "FORGEFRAME: m1c hhdm target=",
        "FORGEFRAME: EXCEPTION! name=page-fault",
        "FORGEFRAME: EXCEPTION handler-complete",
    ),
}

HERE = os.path.dirname(os.path.abspath(__file__))


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1

    def decimal(self, actual: int, expected: int, description: str) -> None:
        self.ok(actual == expected, f"{description}: {actual} (expected {expected})")

    def hex(self, actual: int, expected: int, description: str) -> None:
        self.ok(actual == expected, f"{description}: {actual:#x} (expected {expected:#x})")


def value(text: str, pattern: str, description: str, checks: Checks, base: int = 16) -> int | None:
    match = re.search(pattern, text)
    if match is None:
        checks.ok(False, f"{description}: not reported")
        return None
    return int(match.group(1), base)


def check_pf(text: str, checks: Checks) -> None:
    target_match = re.search(
        r"FORGEFRAME: m1a pf target=0x([0-9a-f]+) walk=not-present fault-site=0x([0-9a-f]+)",
        text,
    )
    if target_match is None:
        checks.ok(False, "verified target and fault site reported")
        return
    target = int(target_match.group(1), 16)
    site = int(target_match.group(2), 16)

    vector = value(
        text, r"FORGEFRAME: EXCEPTION! name=page-fault vector=(\d+)", "vector", checks, 10
    )
    if vector is not None:
        checks.decimal(vector, 14, "vector")

    error = value(
        text,
        r"FORGEFRAME: EXCEPTION! name=page-fault vector=14 error=0x([0-9a-f]+)",
        "error code",
        checks,
    )
    if error is not None:
        checks.hex(error, 0, "error code (read, not-present, supervisor)")

    cr2 = value(
        text,
        r"FORGEFRAME: EXCEPTION cr2=0x([0-9a-f]+) meaning=faulting-virtual-address",
        "CR2",
        checks,
    )
    if cr2 is not None:
        checks.hex(cr2, target, "CR2 equals the verified-unmapped target")

    rip = value(text, r"FORGEFRAME: EXCEPTION rip=0x([0-9a-f]+)", "RIP", checks)
    if rip is not None:
        checks.ok(
            site <= rip < site + 16,
            f"RIP is inside the fault site [{site:#x}, {site + 16:#x})",
        )

    checks.ok(
        "FORGEFRAME: EXCEPTION pf-error present=0 write=0 user=0 reserved=0 fetch=0" in text,
        "page-fault error bits present=0 write=0 user=0 reserved=0 fetch=0",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION interrupted_rsp=0x" in text
        and "source=saved-rsp-slot" in text
        and "frame-check=consistent" in text,
        "interrupted RSP read from the saved slot and consistent with the frame",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION handler_stack=" in text and "region=other-stack" in text,
        "handler ran on the interrupted stack, not the IST stack",
    )


def check_gp(text: str, checks: Checks) -> None:
    site_match = re.search(r"FORGEFRAME: m1a gp condition=.*fault-site=0x([0-9a-f]+)", text)
    if site_match is None:
        checks.ok(False, "fault site reported")
        return
    site = int(site_match.group(1), 16)

    vector = value(
        text,
        r"FORGEFRAME: EXCEPTION! name=general-protection vector=(\d+)",
        "vector",
        checks,
        10,
    )
    if vector is not None:
        checks.decimal(vector, 13, "vector")

    error = value(
        text,
        r"FORGEFRAME: EXCEPTION! name=general-protection vector=13 error=0x([0-9a-f]+)",
        "error code",
        checks,
    )
    if error is not None:
        checks.hex(error, 0x28, "error code (selector index 5)")

    rip = value(text, r"FORGEFRAME: EXCEPTION rip=0x([0-9a-f]+)", "RIP", checks)
    if rip is not None:
        checks.ok(
            site <= rip < site + 16,
            f"RIP is inside the fault site [{site:#x}, {site + 16:#x})",
        )

    checks.ok("FORGEFRAME: EXCEPTION cr2=not-read" in text, "CR2 is not presented for #GP")
    checks.ok(
        "FORGEFRAME: EXCEPTION interrupted_rsp=0x" in text
        and "source=saved-rsp-slot" in text
        and "frame-check=consistent" in text,
        "interrupted RSP read from the saved slot and consistent with the frame",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION handler_stack=" in text and "region=other-stack" in text,
        "handler ran on the interrupted stack, not the IST stack",
    )


def check_df(text: str, checks: Checks) -> None:
    vector = value(
        text, r"FORGEFRAME: EXCEPTION! name=double-fault vector=(\d+)", "vector", checks, 10
    )
    if vector is not None:
        checks.decimal(vector, 8, "vector")

    error = value(
        text,
        r"FORGEFRAME: EXCEPTION! name=double-fault vector=8 error=0x([0-9a-f]+)",
        "error code",
        checks,
    )
    if error is not None:
        checks.hex(error, 0, "error code")

    stack_match = re.search(
        r"FORGEFRAME: EXCEPTION handler_stack=0x([0-9a-f]+) label=handler-entry-stack region=([a-z-]+)",
        text,
    )
    ist_match = re.search(r"FORGEFRAME: EXCEPTION ist=0x([0-9a-f]+)\.\.0x([0-9a-f]+)", text)
    if stack_match is None or ist_match is None:
        checks.ok(False, "handler stack and IST range reported")
    else:
        stack = int(stack_match.group(1), 16)
        region = stack_match.group(2)
        base = int(ist_match.group(1), 16)
        top = int(ist_match.group(2), 16)
        checks.ok(region == "ist-stack", f"handler region is ist-stack (got {region})")
        checks.ok(base <= stack < top, f"handler stack {stack:#x} is inside IST [{base:#x}, {top:#x})")

    checks.ok("FORGEFRAME: EXCEPTION ist-switch=observed" in text, "IST stack switch observed")
    checks.ok(
        "FORGEFRAME: EXCEPTION interrupted_rsp=unavailable" in text,
        "interrupted RSP is reported unavailable, not guessed",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION cr2=0x" in text
        and "meaning=last-page-fault" in text,
        "CR2 is captured as the last page-fault address for #DF",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION kernel-stack-overflow=no" in text,
        "the unrelated #DF is not labelled a kernel stack overflow",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: EXCEPTION kernel-stack-overflow=no .*"
            r"cr2-in-guard=no saved-rsp-in-overflow-range=no overflow-rsp-range=0x[0-9a-f]+\.\.0x[0-9a-f]+",
            text,
        )
        is not None,
        "both overflow conditions are reported separately and are no"
        " (CR2 stale/not in guard, saved RSP outside guard-base .. stack-base + 64)",
    )
    checks.ok('label="kernel stack overflow"' not in text, "no overflow label on the unrelated #DF")
    checks.ok(
        "FORGEFRAME: EXCEPTION df-frame=saved-cpu-frame-untrusted" in text,
        "saved #DF frame is labelled untrusted",
    )


def check_m1c_fault(text: str, checks: Checks, kind: str, target: int, site: int, error: int) -> None:
    vector = value(text, r"FORGEFRAME: EXCEPTION! name=page-fault vector=(\d+)", "vector", checks, 10)
    if vector is not None:
        checks.decimal(vector, 14, "vector")
    code = value(
        text,
        r"FORGEFRAME: EXCEPTION! name=page-fault vector=14 error=0x([0-9a-f]+)",
        "error code",
        checks,
    )
    if code is not None:
        checks.hex(code, error, f"error code for {kind}")
    cr2 = value(
        text,
        r"FORGEFRAME: EXCEPTION cr2=0x([0-9a-f]+) meaning=faulting-virtual-address",
        "CR2",
        checks,
    )
    if cr2 is not None:
        checks.hex(cr2, target, f"CR2 equals the {kind} target")
    rip = value(text, r"FORGEFRAME: EXCEPTION rip=0x([0-9a-f]+)", "RIP", checks)
    if rip is not None:
        checks.ok(site <= rip < site + 16, f"RIP is inside the fault site [{site:#x}, {site + 16:#x})")
    checks.ok(
        "FORGEFRAME: EXCEPTION handler_stack=" in text and "region=other-stack" in text,
        "handler ran on the interrupted stack, not the IST stack",
    )


def check_rodata(text: str, checks: Checks) -> None:
    match = re.search(
        r"FORGEFRAME: m1c rodata target=0x([0-9a-f]+) walk=present mapped=present "
        r"writable=no nx=yes fault-site=0x([0-9a-f]+)",
        text,
    )
    if match is None:
        checks.ok(False, "read-only target, permissions and fault site reported")
        return
    target, site = int(match.group(1), 16), int(match.group(2), 16)
    check_m1c_fault(text, checks, "rodata", target, site, 0x3)
    checks.ok(
        "FORGEFRAME: EXCEPTION pf-error present=1 write=1 user=0 reserved=0 fetch=0" in text,
        "page-fault error bits present=1 write=1 fetch=0 (CR0.WP is on)",
    )


def check_exec(text: str, checks: Checks) -> None:
    match = re.search(
        r"FORGEFRAME: m1c exec target=0x([0-9a-f]+) walk=present mapped=present "
        r"writable=yes nx=yes fault-site=0x([0-9a-f]+)",
        text,
    )
    if match is None:
        checks.ok(False, "data target, permissions and fault site reported")
        return
    target, site = int(match.group(1), 16), int(match.group(2), 16)
    check_m1c_fault(text, checks, "exec", target, site, 0x11)
    checks.ok(
        "FORGEFRAME: EXCEPTION pf-error present=1 write=0 user=0 reserved=0 fetch=1" in text,
        "page-fault error bits present=1 fetch=1 (NX is on)",
    )


def check_guard(text: str, checks: Checks) -> None:
    match = re.search(
        r"FORGEFRAME: m1c guard target=0x([0-9a-f]+) range=0x([0-9a-f]+)\.\.0x([0-9a-f]+) "
        r"walk=present mapped=not-present fault-site=0x([0-9a-f]+)",
        text,
    )
    if match is None:
        checks.ok(False, "guard address, range, walk result and fault site reported")
        return
    target = int(match.group(1), 16)
    base, end = int(match.group(2), 16), int(match.group(3), 16)
    site = int(match.group(4), 16)
    checks.hex(target, base, "guard target is the range start")
    checks.hex(end - base, 4096, "guard is one page")
    cr2 = value(
        text,
        r"FORGEFRAME: EXCEPTION cr2=0x([0-9a-f]+) meaning=faulting-virtual-address",
        "CR2",
        checks,
    )
    if cr2 is not None:
        checks.ok(base <= cr2 < end, f"CR2 {cr2:#x} is inside the guard page [{base:#x}, {end:#x})")
    check_m1c_fault(text, checks, "guard", target, site, 0x2)
    checks.ok(
        "FORGEFRAME: EXCEPTION pf-error present=0 write=1 user=0 reserved=0 fetch=0" in text,
        "page-fault error bits present=0 write=1 (the guard is unmapped)",
    )


def check_hhdm(text: str, checks: Checks) -> None:
    match = re.search(
        r"FORGEFRAME: m1c hhdm target=0x([0-9a-f]+) phys=0x([0-9a-f]+) "
        r"hhdm=0x([0-9a-f]+) alias=0x([0-9a-f]+) walk=present "
        r"mapped=not-present fault-site=0x([0-9a-f]+)",
        text,
    )
    if match is None:
        checks.ok(False, "HHDM alias, physical address, walk result and fault site reported")
        return
    phys, hhdm, alias = (int(match.group(index), 16) for index in (2, 3, 4))
    site = int(match.group(5), 16)
    checks.hex(alias, hhdm + phys, "alias is the direct map of the target physical page")
    check_m1c_fault(text, checks, "hhdm", alias, site, 0x2)
    checks.ok(
        "FORGEFRAME: EXCEPTION pf-error present=0 write=1" in text,
        "page-fault error bits present=0 write=1 (the image is absent from the direct map)",
    )


def check_rsp(text: str, checks: Checks) -> None:
    """Saved-RSP regression: the computed value must equal the recorded one."""
    expected = value(
        text,
        r"FORGEFRAME: m1a rsp test-stack=0x[0-9a-f]+\.\.0x[0-9a-f]+ expected=0x([0-9a-f]+)",
        "expected RSP",
        checks,
    )
    if expected is not None:
        checks.ok(
            expected % 16 == 8,
            f"test RSP is 8 mod 16, not 16-byte aligned (remainder {expected % 16})",
        )

    vector = value(
        text, r"FORGEFRAME: EXCEPTION! name=invalid-opcode vector=(\d+)", "vector", checks, 10
    )
    if vector is not None:
        checks.decimal(vector, 6, "vector")
    error = value(
        text,
        r"FORGEFRAME: EXCEPTION! name=invalid-opcode vector=6 error=0x([0-9a-f]+)",
        "error code",
        checks,
    )
    if error is not None:
        checks.hex(error, 0, "error code")

    frame = value(text, r"FORGEFRAME: EXCEPTION frame=0x([0-9a-f]+)", "frame address", checks)
    reported = value(
        text, r"FORGEFRAME: EXCEPTION interrupted_rsp=0x([0-9a-f]+)", "interrupted RSP", checks
    )
    recorded = value(
        text, r"FORGEFRAME: EXCEPTION rsp-regression recorded=0x([0-9a-f]+)", "recorded RSP", checks
    )
    echoed = value(
        text,
        r"FORGEFRAME: EXCEPTION rsp-regression recorded=0x[0-9a-f]+ reported=0x([0-9a-f]+)",
        "reported-by-regression RSP",
        checks,
    )
    if expected is not None and frame is not None:
        checks.hex(
            frame + 56,
            expected & ~0xF,
            "frame + 56 equals the saved RSP aligned down to 16 bytes",
        )
    if expected is not None and reported is not None:
        checks.hex(reported, expected, "handler's interrupted RSP equals the recorded value")
    if expected is not None and recorded is not None:
        checks.hex(recorded, expected, "value stored by the fault stub equals the expected RSP")
    if expected is not None and echoed is not None:
        checks.hex(echoed, expected, "value compared inside the kernel equals the expected RSP")
    checks.ok(
        "FORGEFRAME: EXCEPTION interrupted_rsp=0x" in text
        and "source=saved-rsp-slot" in text
        and "frame-check=consistent" in text,
        "interrupted RSP is read from the saved slot, not reconstructed from frame + 40",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION rsp-regression recorded=0x" in text
        and "match=yes" in text,
        "kernel cross-check reports match=yes",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION handler_stack=" in text and "region=other-stack" in text,
        "handler ran on the test stack, not the IST stack",
    )


CHECKERS = {
    "pf": check_pf,
    "gp": check_gp,
    "df": check_df,
    "rsp": check_rsp,
    "rodata": check_rodata,
    "exec": check_exec,
    "guard": check_guard,
    "hhdm": check_hhdm,
}


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--kind", required=True, choices=sorted(CHECKERS))
    parser.add_argument("--image", help="required unless --log-only is given")
    parser.add_argument("--log", required=True)
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--memory", default="256M", help="guest RAM (default: 256M)")
    parser.add_argument(
        "--log-only",
        action="store_true",
        help="check an existing log without booting (negative-control tool, not a gate)",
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

    marker_command = [
        sys.executable,
        os.path.join(HERE, "smoke_test.py"),
        "--image",
        args.image,
        "--log",
        args.log,
        "--timeout",
        str(args.timeout),
        "--exit-code",
        str(EXCEPTION_EXIT),
        "--memory",
        args.memory,
    ]
    for marker in (*COMMON_EXPECT, *KIND_EXPECT[args.kind]):
        marker_command += ["--expect", marker]

    print(f"exception gate: {args.kind}")
    run = subprocess.run(marker_command)
    if run.returncode != 0:
        # The smoke harness already printed the serial tail.
        print(f"EXCEPTION {args.kind.upper()}: FAIL (markers, timeout, or exit status)")
        return 1

    return check_log(args)


def check_log(args: argparse.Namespace) -> int:
    """Run the per-vector assertions against one serial log."""
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2

    checks = Checks()
    print("")
    print(f"exception assertions: {args.kind}")
    CHECKERS[args.kind](text, checks)

    print("")
    if checks.failures:
        print(f"EXCEPTION {args.kind.upper()}: FAIL ({checks.failures} assertion(s))")
        return 1
    print(f"EXCEPTION {args.kind.upper()}: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
