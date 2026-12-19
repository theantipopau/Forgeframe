#!/usr/bin/env python3
"""Milestone 2A isolated user-process gates.

Modes:

  gate  boots `m2a-gate-test` (exit status 55) and checks the real serial log:
        SMEP/SMAP state, syscall MSR values and read-back, hello writes and
        exits 0 before BOOT COMPLETE, all four isolation cases kill only their
        process with the right fault kind/address/reason, bad write pointers
        and unknown syscall return errors, a non-canonical SYSRET return is
        refused and kills only that process, a ring-3 timer loop advances ticks
        and exits 0, every process tears down with zero failed frees, and frame
        and heap counts return to the pre-process baseline.

  neg-user-bit         negative control: a lower-half page mapped without the
                       user bit must be caught by the invariant walker.
  neg-kernel-user-bit  negative control: an upper-half kernel page mapped with
                       the user bit must be caught by the invariant walker.

Both negative controls must fail clearly with a FATAL line before the timeout,
and must not print M2A PASS. Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

import serial_tail

HERE = os.path.dirname(os.path.abspath(__file__))

GATE_EXIT = 55  # (0x1B << 1) | 1

COMMON = (
    "FORGEFRAME: BOOT BEGIN",
    "FORGEFRAME: kernel entry",
    "FORGEFRAME: limine base revision 6 requested, honoured",
    "FORGEFRAME: frames summary",
    "FORGEFRAME: m1c page tables active",
    "FORGEFRAME: m1f stack switch",
    "FORGEFRAME: m1e interrupts enabled if=yes",
    "FORGEFRAME: INTERRUPT READY",
    "FORGEFRAME: BOOT COMPLETE",
)

GATE_EXPECT = (
    "FORGEFRAME: m2a cpu smep-supported=yes smep-enabled=yes smap-supported=yes smap-enabled=yes copy-helpers=explicit",
    "FORGEFRAME: m2a syscall msr star=0x0010000800000000",
    "clears=IF,DF,TF,AC efer-sce=yes readback=yes",
    "FORGEFRAME: m2a user hello",
    "FORGEFRAME: m2a hello PASS",
    "FORGEFRAME: m2a gate begin",
    "FORGEFRAME: m2a user bad-pointers rejected",
    "FORGEFRAME: m2a bad-pointer case",
    "FORGEFRAME: m2a user noncanonical trigger",
    "FORGEFRAME: m2a SYSRET refused",
    "FORGEFRAME: m2a noncanonical case",
    "FORGEFRAME: m2a user timer loop done",
    "FORGEFRAME: m2a timer-in-ring3",
    "FORGEFRAME: M2A NO-LEAK",
    "FORGEFRAME: M2A PASS",
)

PASS_MARKER = "FORGEFRAME: M2A PASS"

NEGATIVE = {
    "neg-user-bit": {
        "failure": "user-page-without-user-bit",
        "label": "M2A NEGATIVE USER BIT",
    },
    "neg-kernel-user-bit": {
        "failure": "kernel-page-with-user-bit",
        "label": "M2A NEGATIVE KERNEL USER BIT",
    },
}

ISOLATION = {
    "unmapped-write": ("unmapped-write", "page-fault", 14, "cr2"),
    "kernel-address-jump": ("kernel-address", "page-fault", 14, "cr2"),
    "divide-zero": ("divide-error", "divide-error", 0, "rip"),
    "stack-guard-overflow": ("user-stack-guard", "page-fault", 14, "cr2"),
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


def check_gate(text: str, checks: Checks) -> None:
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC line")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL line")
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )
    checks.ok(
        "FORGEFRAME: EXCEPTION!" not in text
        and "FORGEFRAME: EXCEPTION rip=" not in text,
        "no ring-0 exception report (all expected faults stayed in ring 3)",
    )

    cpu = search(
        r"FORGEFRAME: m2a cpu smep-supported=yes smep-enabled=yes "
        r"smap-supported=yes smap-enabled=yes copy-helpers=explicit",
        text,
    )
    checks.ok(cpu is not None, "SMEP and SMAP enabled; all user copies use explicit helpers")

    msr = search(
        r"FORGEFRAME: m2a syscall msr star=0x([0-9a-f]{16}) lstar=0x([0-9a-f]{16}) "
        r"fmask=0x([0-9a-f]{8}) clears=IF,DF,TF,AC efer-sce=yes readback=yes",
        text,
    )
    if msr is None:
        checks.ok(False, "syscall MSR line with STAR, LSTAR, FMASK and read-back")
    else:
        checks.ok(msr.group(1) == "0010000800000000", "IA32_STAR is 0x0010000800000000")
        checks.ok(int(msr.group(2), 16) != 0, "IA32_LSTAR points to the syscall entry stub")
        checks.ok(msr.group(3) == "00040700", "IA32_FMASK is 0x00040700 (clears IF, DF, TF, AC)")

    hello_write = text.find("FORGEFRAME: m2a user hello")
    hello_pass = text.find("FORGEFRAME: m2a hello PASS")
    boot_complete = text.find("FORGEFRAME: BOOT COMPLETE")
    checks.ok(hello_write != -1, "hello wrote its message through write(1, ...)")
    checks.ok(
        search(
            r"FORGEFRAME: m2a process exit pid=1 name=hello status=0",
            text,
        )
        is not None,
        "hello exited with status 0",
    )
    checks.ok(
        search(
            r"FORGEFRAME: m2a hello PASS pid=1 name=hello status=0 continued-to-kernel=yes",
            text,
        )
        is not None,
        "kernel reported hello status 0 and continued",
    )
    checks.ok(
        hello_write != -1 and hello_pass != -1 and boot_complete != -1
        and hello_write < hello_pass < boot_complete,
        "hello write and PASS appear before BOOT COMPLETE",
    )

    isolation_matches = re.findall(
        r"FORGEFRAME: m2a isolation case=([a-z-]+) pid=([0-9]+) result=killed "
        r"reason=([a-z-]+) expected=([a-z-]+) kernel-continues=yes pass=yes",
        text,
    )
    by_case = {case: (int(pid), reason, expected) for case, pid, reason, expected in isolation_matches}
    checks.ok(len(isolation_matches) == 4, "all four isolation cases reported once")
    fault_lines = re.findall(
        r"FORGEFRAME: m2a user fault pid=([0-9]+) kind=([a-z-]+) vector=([0-9]+) "
        r"error=0x([0-9a-f]+) rip=0x([0-9a-f]+) address=0x([0-9a-f]+) "
        r"address-source=([a-z0-9]+) reason=([a-z-]+) cs=0x([0-9a-f]{4})",
        text,
    )
    faults_by_pid = {int(row[0]): row for row in fault_lines}
    isolation_pids = set()
    for name, (want_reason, want_kind, want_vector, want_source) in ISOLATION.items():
        entry = by_case.get(name)
        if entry is None:
            checks.ok(False, f"isolation case {name} killed with the expected reason")
            continue
        pid, reason, expected = entry
        isolation_pids.add(pid)
        checks.ok(
            reason == want_reason and expected == want_reason,
            f"isolation case {name}: killed reason={want_reason} (pid {pid})",
        )
        fault = faults_by_pid.get(pid)
        if fault is None:
            checks.ok(False, f"isolation case {name}: prints fault kind, address and pid")
            continue
        _, kind, vector, _error, _rip, address, source, fault_reason, cs = fault
        address_value = int(address, 16)
        checks.ok(
            kind == want_kind and int(vector) == want_vector and source == want_source
            and fault_reason == want_reason and cs == "0023",
            f"isolation case {name}: ring-3 kind={want_kind} vector={want_vector} source={want_source}",
        )
        if name == "unmapped-write":
            checks.ok(address_value == 0x1000_0000, "unmapped write faults on address 0x10000000")
        elif name == "kernel-address-jump":
            checks.ok(
                address_value == 0xffff_ffff_8000_0000,
                "kernel jump faults on kernel address 0xffffffff80000000",
            )
        elif name == "stack-guard-overflow":
            checks.ok(
                0x7f_e000 <= address_value < 0x7f_f000,
                "stack overflow faults inside the user stack guard page",
            )
        checks.ok(
            sum(1 for value in by_case.values() if value[0] == pid) == 1,
            f"isolation case {name}: unique process pid",
        )
    checks.ok(len(isolation_pids) == 4, "isolation cases ran as four separate processes")

    bad = search(
        r"FORGEFRAME: m2a bad-pointer case pid=([0-9]+) result=exited status=0 "
        r"kernel-fault=no pass=yes",
        text,
    )
    checks.ok(bad is not None, "bad-pointer case exited 0 without a kernel fault")
    for reason, ptr, length in (
        ("kernel-address", "ffffffff80000000", 4),
        ("unmapped-range", "0000000010000000", 4),
        ("pointer-overflow", "fffffffffffffff8", 16),
    ):
        line = search(
            rf"FORGEFRAME: m2a syscall write refused pid=[0-9]+ reason={reason} "
            rf"ptr=0x{ptr} len={length} ret=-2",
            text,
        )
        checks.ok(line is not None, f"write refused reason={reason} ptr=0x{ptr} len={length} ret=-2")
    unknown = search(
        r"FORGEFRAME: m2a syscall unknown pid=[0-9]+ number=99 ret=-1",
        text,
    )
    checks.ok(unknown is not None, "unknown syscall number 99 returned -1 invalid argument")

    noncanonical = search(
        r"FORGEFRAME: m2a SYSRET refused pid=([0-9]+) rc=0x0000800000000000 "
        r"canonical=no user-half=no action=kill-process reason=noncanonical-return "
        r"\(Intel SYSRET would raise #GP in ring 0\)",
        text,
    )
    checks.ok(noncanonical is not None, "non-canonical RCX refused before SYSRET")
    if noncanonical is not None:
        pid = noncanonical.group(1)
        checks.ok(
            search(
                rf"FORGEFRAME: m2a process killed pid={pid} name=noncanonical-return "
                r"reason=noncanonical-return",
                text,
            )
            is not None
            and search(
                rf"FORGEFRAME: m2a noncanonical case pid={pid} result=killed "
                r"reason=noncanonical-return ring0-fault=no pass=yes",
                text,
            )
            is not None,
            "non-canonical return killed only that process without a ring-0 fault",
        )

    timer = search(
        r"FORGEFRAME: m2a timer-in-ring3 pid=([0-9]+) ticks-before=([0-9]+) "
        r"ticks-after=([0-9]+) delta=([0-9]+) min=2 exited-status=0 pass=yes",
        text,
    )
    if timer is None:
        checks.ok(False, "timer-in-ring-3 line with tick counts")
    else:
        before, after, delta = int(timer.group(2)), int(timer.group(3)), int(timer.group(4))
        checks.ok(
            after > before and delta == after - before and delta >= 2,
            f"ring-3 busy loop saw timer ticks advance by {delta}",
        )
        checks.ok(
            search(
                rf"FORGEFRAME: m2a process exit pid={timer.group(1)} name=timer-loop status=0",
                text,
            )
            is not None,
            "timer-loop exited with status 0",
        )

    teardowns = re.findall(
        r"FORGEFRAME: m2a process teardown pid=([0-9]+) freed-frames=([0-9]+) "
        r"user-frames=([0-9]+) kernel-stack-frames=([0-9]+) table-frames=([0-9]+) "
        r"failed=([0-9]+) frames-free=([0-9]+)",
        text,
    )
    checks.ok(len(teardowns) == 8, "eight processes ran and tore down (hello + 7 gate cases)")
    checks.ok(
        all(int(row[5]) == 0 and int(row[1]) > 0 for row in teardowns),
        "every teardown freed frames with failed=0",
    )
    checks.ok(
        len({int(row[0]) for row in teardowns}) == len(teardowns),
        "every teardown has a unique process id",
    )

    baseline = search(
        r"FORGEFRAME: m2a gate baseline free-frames=([0-9]+) heap-in-use-bytes=([0-9]+) "
        r"next-process=hello",
        text,
    )
    noleak = search(
        r"FORGEFRAME: M2A NO-LEAK free-frames-before=([0-9]+) free-frames-after=([0-9]+) "
        r"free-frames-equal=([a-z]+) heap-in-use-before=([0-9]+) "
        r"heap-in-use-after=([0-9]+) heap-in-use-equal=([a-z]+) "
        r"frames-allocated-after=([0-9]+)",
        text,
    )
    if baseline is None or noleak is None:
        checks.ok(False, "baseline and NO-LEAK lines present")
    else:
        base_free, base_heap = int(baseline.group(1)), int(baseline.group(2))
        free_before, free_after = int(noleak.group(1)), int(noleak.group(2))
        heap_before, heap_after = int(noleak.group(4)), int(noleak.group(5))
        checks.ok(
            base_free == free_before == free_after and noleak.group(3) == "yes",
            f"free frame count identical before first process and after last teardown ({base_free})",
        )
        checks.ok(
            base_heap == heap_before == heap_after and noleak.group(6) == "yes",
            f"heap in-use bytes identical before first process and after last teardown ({base_heap})",
        )
        checks.ok(
            0 <= text.find("FORGEFRAME: m2a gate baseline")
            < text.find("FORGEFRAME: m2a process create pid=1 name=hello"),
            "baseline is recorded before the first (hello) process is created",
        )
    resources = search(
        r"FORGEFRAME: resources at-boot-complete frames-allocated=([0-9]+) "
        r"frames-free=([0-9]+) frames-total=([0-9]+) consistent=yes "
        r"heap-mapped-bytes=([0-9]+) heap-in-use-bytes=([0-9]+)",
        text,
    )
    if noleak is not None and resources is not None:
        checks.ok(
            resources.group(2) == noleak.group(2) and resources.group(5) == noleak.group(5),
            "BOOT COMPLETE resource report keeps the same free frames and heap in-use bytes",
        )
    else:
        checks.ok(False, "resource report present after the gate")

    final = search(
        r"FORGEFRAME: M2A PASS checks=([0-9]+)/([0-9]+) processes=8 hello=yes "
        r"isolation=4 unmapped-write=yes kernel-address=yes divide-zero=yes "
        r"stack-guard=yes bad-pointers=yes noncanonical-handled=yes "
        r"timer-in-ring3=yes no-leaks=yes smep=yes",
        text,
    )
    if final is None:
        checks.ok(False, "final M2A PASS summary line")
    else:
        checks.ok(
            int(final.group(1)) == int(final.group(2)) and int(final.group(1)) > 0,
            f"kernel gate checks passed: {final.group(1)}/{final.group(2)}",
        )


def run_gate(args: argparse.Namespace) -> int:
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    timeout = args.timeout if args.timeout is not None else 120.0
    command = [
        sys.executable,
        os.path.join(HERE, "smoke_test.py"),
        "--image", args.image,
        "--log", args.log,
        "--memory", args.memory,
        "--timeout", str(timeout),
        "--exit-code", str(GATE_EXIT),
    ]
    for marker in (*COMMON, *GATE_EXPECT):
        command += ["--expect", marker]
    print(f"M2A gate: isolated user process ({args.memory})")
    run = subprocess.run(command)
    if run.returncode != 0:
        print("M2A GATE: FAIL (markers, timeout, exit status, or forbidden line)")
        return 1
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2
    checks = Checks()
    print("")
    print("M2A gate assertions")
    check_gate(text, checks)
    print("")
    if checks.failures:
        print(f"M2A GATE: FAIL ({checks.failures} failed check(s))")
        return 1
    print(f"M2A GATE: PASS ({args.memory})")
    return 0


def run_negative(args: argparse.Namespace) -> int:
    spec = NEGATIVE[args.kind]
    failure = spec["failure"]
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    timeout = args.timeout if args.timeout is not None else 45.0
    begin_marker = f"FORGEFRAME: m2a negative control begin violation={failure}"
    fatal_line = (
        f"FORGEFRAME: FATAL: m2a negative control caught violation={failure} "
        f"expected={failure} (gate fails clearly as required)"
    )
    command = [
        sys.executable,
        os.path.join(HERE, "smoke_test.py"),
        "--image", args.image,
        "--log", args.log,
        "--memory", args.memory,
        "--timeout", str(timeout),
        "--expect", "FORGEFRAME: BOOT COMPLETE",
        "--expect", begin_marker,
    ]
    print(f"M2A negative control: {args.kind} ({args.memory})")
    run = subprocess.run(command, capture_output=True, text=True)
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2

    checks = Checks()
    print("")
    print(f"M2A negative assertions: {args.kind}")
    checks.ok(run.returncode != 0, "the boot harness rejected the control boot")
    checks.ok("[TIMEOUT]" not in run.stdout, "the violation was detected before the timeout")
    wall = search(r"wall time ([0-9.]+)s", run.stdout)
    if wall is None:
        checks.ok(False, "wall time reported by the harness")
    else:
        checks.ok(
            float(wall.group(1)) < timeout - 1.0,
            f"control stopped early ({wall.group(1)}s, timeout {timeout:.0f}s), not by timeout",
        )
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: m1c page tables active",
        "FORGEFRAME: m1f stack switch",
        "FORGEFRAME: m1e interrupts enabled if=yes",
        "FORGEFRAME: m2a hello PASS",
        "FORGEFRAME: BOOT COMPLETE",
        begin_marker,
        fatal_line,
    ):
        checks.ok(marker in text, f"log contains: {marker}")
    checks.ok(PASS_MARKER not in text, "log does not contain the M2A PASS marker")
    checks.ok(
        "m2a negative control was NOT detected" not in text,
        "log does not say the violation went undetected",
    )
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )
    print("")
    if checks.failures:
        print(f"{spec['label']}: FAIL ({checks.failures} failed check(s))")
        return 1
    print(f"{spec['label']}: PASS ({args.memory})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument(
        "--kind", required=True, choices=("gate", *NEGATIVE.keys())
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=None)
    args = parser.parse_args()
    if args.kind == "gate":
        return run_gate(args)
    return run_negative(args)


if __name__ == "__main__":
    sys.exit(main())
