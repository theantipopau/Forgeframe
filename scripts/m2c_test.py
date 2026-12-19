#!/usr/bin/env python3
"""Milestone 2C scheduler and multiple-process gate.

Boots `m2c-gate-test` (exit status 59) at the chosen RAM size and checks the
real serial log:
  * two non-yielding busy processes run round robin and finish with a fair
    share of slices and run ticks within the documented proportional
    tolerance (10% of the longer run, floors 4 slices / 8 ticks),
  * a deliberately unfair scheduler (4-tick `unfair-a` vs 1-tick `unfair-b`
    slices) fails the same fairness check as a negative control,
  * one process crashes (divide by zero) while another keeps running and exits
    normally,
  * wait returns the status of a normal exit and of a crash, rejects a
    non-child with -3 immediately, rejects a bad status pointer with -2, and
    takes the immediate path for an already-zombie child while a new spawn
    during that zombie's lifetime gets a distinct pid,
  * two processes call yield() explicitly, check its return, surrender their
    slices and exit 0 with the yield count recorded,
  * two processes hold distinct XMM0..XMM15 and MXCSR values across many timer
    preemptions and both verify their own values (mismatch=0),
  * two deep-stack writers make 8000+ write() syscalls each while being
    preempted, with stack canaries intact (no wrong-process user RSP),
  * the ninth process is refused when the eight-entry table is full, with
    unchanged frames and heap,
  * an orphaned child is reaped by the kernel, leaving no zombie,
  * the idle task halts with interrupts enabled and ticks advance,
  * free frames and heap in-use bytes return to baseline after every wave,
  * the host build target (`x86_64-unknown-none`) reports fxsr and no sse or
    sse2, confirming the kernel build does not emit SSE instructions.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

import serial_tail

HERE = os.path.dirname(os.path.abspath(__file__))

GATE_EXIT = 59  # (0x1D << 1) | 1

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
    "FORGEFRAME: m2c gate baseline free-frames=",
    "FORGEFRAME: m2c scheduler init max-processes=8 time-slice-ticks=2 ",
    "FORGEFRAME: m2c fairness ",
    "FORGEFRAME: m2c fairness-negative-control ",
    "FORGEFRAME: m2c fault-containment ",
    "FORGEFRAME: m2c wait-normal ",
    "FORGEFRAME: m2c wait-crash ",
    "FORGEFRAME: m2c wait-immediate ",
    "FORGEFRAME: m2c fpu-isolation ",
    "FORGEFRAME: m2c syscall-stack-safety ",
    "FORGEFRAME: m2c table-full ",
    "FORGEFRAME: m2c yield-proof ",
    "FORGEFRAME: m2c idle-task ",
    "FORGEFRAME: m2c NO-LEAK ",
    "FORGEFRAME: M2C PASS checks=",
    "FORGEFRAME: m2c gate exit via port 0xf4",
)

PASS_MARKER = "FORGEFRAME: M2C PASS"

EXPECTED_SPAWN_NAMES = [
    "busy-a",
    "busy-b",
    "survivor",
    "crasher",
    "wait-parent-normal",
    "child-exit7",
    "wait-parent-crash",
    "child-crash",
    "wait-parent-badptr",
    "child-exit9",
    "nonchild-target",
    "wait-nonchild",
    "fpu-a",
    "fpu-b",
    "stack-writer-a",
    "stack-writer-b",
    "holder-0",
    "holder-1",
    "holder-2",
    "holder-3",
    "holder-4",
    "holder-5",
    "holder-6",
    "holder-7",
    "orphan-parent",
    "orphan-child",
    "yield-a",
    "yield-b",
    "wait-parent-immediate",
    "child-exit7-immediate",
    "spawn-during-zombie",
    "unfair-a",
    "unfair-b",
]

EXPECTED_WAVES = [
    "fairness",
    "fault-containment",
    "wait-normal",
    "wait-crash",
    "wait-bad-pointer",
    "wait-nonchild",
    "fpu-isolation",
    "syscall-stack-safety",
    "table-full",
    "orphan",
    "yield-proof",
    "wait-immediate",
    "fairness-negative-control",
]

CRASH_DIVIDE_STATUS = "4000000000000007"


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1


def search(pattern: str, text: str):
    return re.search(pattern, text)


def check_host_target_no_sse(checks: Checks) -> None:
    try:
        result = subprocess.run(
            ["rustc", "--print", "cfg", "--target", "x86_64-unknown-none"],
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError as error:
        checks.ok(False, f"rustc target cfg available: {error}")
        return
    cfg = result.stdout
    has_fxsr = 'target_feature="fxsr"' in cfg
    has_sse = 'target_feature="sse"' in cfg
    has_sse2 = 'target_feature="sse2"' in cfg
    checks.ok(
        result.returncode == 0 and has_fxsr and not has_sse and not has_sse2,
        "host build target x86_64-unknown-none has fxsr and no sse/sse2 "
        f"(fxsr={has_fxsr}, sse={has_sse}, sse2={has_sse2})",
    )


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
        "no ring-0 exception report",
    )

    # --- Scheduler init, baseline and resource bookkeeping -----------------
    init_line = search(
        r"FORGEFRAME: m2c scheduler init max-processes=8 time-slice-ticks=2 "
        r"policy=preemptive-round-robin timer=apic-vector-64 fpu=fxsave "
        r"fpu-area-bytes=512 fpu-clean=fwc=0x037f,mxcsr=0x1f80 fpu-clean-ok=yes "
        r"kernel-sse=not-used target=x86_64-unknown-none "
        r"syscall-rsp=per-process-gs reaping=outside-interrupt",
        text,
    )
    checks.ok(init_line is not None, "scheduler init documents table, slice, timer, FXSAVE, GS state and reaping")

    baseline = search(
        r"FORGEFRAME: m2c gate baseline free-frames=([0-9]+) heap-in-use-bytes=([0-9]+) "
        r"frames-allocated=([0-9]+) max-processes=8 time-slice-ticks=2 "
        r"policy=preemptive-round-robin",
        text,
    )
    if baseline is None:
        checks.ok(False, "baseline line with frames, heap and document constants")
        base_free = base_heap = base_alloc = -1
    else:
        base_free, base_heap, base_alloc = (int(baseline.group(i)) for i in (1, 2, 3))
        checks.ok(True, f"baseline free-frames={base_free} heap-in-use={base_heap} allocated={base_alloc}")

    hello_create = text.find("FORGEFRAME: m2a process create pid=1 name=hello")
    hello_pass = text.find(
        "FORGEFRAME: m2a hello PASS pid=1 name=hello status=0 continued-to-kernel=yes"
    )
    boot_complete = text.find("FORGEFRAME: BOOT COMPLETE")
    checks.ok(
        hello_create != -1 and hello_pass != -1 and boot_complete != -1
        and 0 <= text.find("FORGEFRAME: m2c gate baseline") < hello_create < hello_pass < boot_complete,
        "baseline is before hello; hello passes before BOOT COMPLETE",
    )
    checks.ok(
        0 <= text.find("FORGEFRAME: m2c scheduler init") < text.find("FORGEFRAME: m2c gate baseline"),
        "scheduler initialised before the gate baseline",
    )

    resources = search(
        r"FORGEFRAME: resources at-boot-complete frames-allocated=([0-9]+) "
        r"frames-free=([0-9]+) frames-total=([0-9]+) consistent=yes "
        r"heap-mapped-bytes=([0-9]+) heap-in-use-bytes=([0-9]+)",
        text,
    )
    if resources is None or baseline is None:
        checks.ok(False, "BOOT COMPLETE resource report present")
    else:
        checks.ok(
            int(resources.group(1)) == base_alloc
            and int(resources.group(2)) == base_free
            and int(resources.group(5)) == base_heap,
            "BOOT COMPLETE resource report matches the pre-gate baseline",
        )

    # --- Spawns, creations, teardowns and reaps ----------------------------
    spawns = re.findall(
        r"FORGEFRAME: m2c spawn pid=([0-9]+) name=([a-z0-9-]+) elf=m2c\.elf "
        r"slot=([0-9]+) parent=([0-9]+) state=ready entry=0x([0-9a-f]+) "
        r"kernel-stack=0x([0-9a-f]+)\.\.0x([0-9a-f]+) scratch-zero=yes",
        text,
    )
    checks.ok(
        len(spawns) == len(EXPECTED_SPAWN_NAMES),
        f"{len(EXPECTED_SPAWN_NAMES)} m2c processes were spawned ({len(spawns)})",
    )
    checks.ok(
        [row[1] for row in spawns] == EXPECTED_SPAWN_NAMES,
        "spawn order and names match the M2C gate waves",
    )
    spawn_pids = [int(row[0]) for row in spawns]
    checks.ok(
        len(set(spawn_pids)) == len(spawn_pids)
        and spawn_pids == list(range(2, 2 + len(spawn_pids))),
        f"spawn pids are unique and sequential from 2 ({spawn_pids[:1]}..{spawn_pids[-1:]})",
    )
    checks.ok(
        all(0 <= int(row[2]) < 8 and len(row[3]) > 0 for row in spawns),
        "every process has a table slot in 0..7 and a clean scratch marker",
    )
    stack_bases = [int(row[5], 16) for row in spawns]
    checks.ok(
        len(set(stack_bases)) <= 8
        and all(base % 0x10000 == 0x1000 for base in stack_bases),
        "per-slot kernel stacks live at distinct 64 KiB-stride guarded windows",
    )

    creates = re.findall(
        r"FORGEFRAME: m2a process create pid=([0-9]+) name=([a-z0-9-]+) "
        r"case=([0-9]+) elf=([a-z0-9.]+)",
        text,
    )
    created_total = 1 + len(EXPECTED_SPAWN_NAMES)
    checks.ok(
        len(creates) == created_total,
        f"hello plus {len(EXPECTED_SPAWN_NAMES)} m2c processes created ({len(creates)})",
    )
    checks.ok(
        [int(row[0]) for row in creates] == list(range(1, created_total + 1))
        and creates[0][1] == "hello"
        and creates[0][3] == "hello.elf"
        and all(row[3] == "m2c.elf" for row in creates[1:])
        and [row[1] for row in creates[1:]] == EXPECTED_SPAWN_NAMES,
        f"all processes use the ELF loader path with sequential pids 1..{created_total} and no pid reuse",
    )
    checks.ok(
        len(re.findall(r"FORGEFRAME: m2b load pid=[0-9]+ name=[a-z0-9-]+ elf=m2c\.elf ", text))
        == len(EXPECTED_SPAWN_NAMES),
        "every scheduled process logged an m2c.elf load through the M2B ELF loader",
    )

    teardowns = re.findall(
        r"FORGEFRAME: m2a process teardown pid=([0-9]+) freed-frames=([0-9]+) "
        r"user-frames=([0-9]+) kernel-stack-frames=4 table-frames=([0-9]+) "
        r"failed=([0-9]+) frames-free=([0-9]+)",
        text,
    )
    checks.ok(
        len(teardowns) == created_total,
        f"hello plus {len(EXPECTED_SPAWN_NAMES)} processes tore down ({len(teardowns)})",
    )
    checks.ok(
        len({int(row[0]) for row in teardowns}) == created_total
        and {int(row[0]) for row in teardowns} == set(range(1, created_total + 1)),
        "each created process has exactly one teardown",
    )
    checks.ok(
        all(int(row[1]) > 0 and int(row[4]) == 0 for row in teardowns),
        "every teardown freed frames with failed=0",
    )
    checks.ok(
        int(teardowns[-1][5]) == base_free if teardowns else False,
        "final teardown leaves the baseline number of free frames",
    )

    reaps = re.findall(
        r"FORGEFRAME: m2c reap pid=([0-9]+) name=([a-z0-9-]+) "
        r"reason=(wait|orphan) status=0x([0-9a-f]+) freed-frames=([0-9]+) "
        r"failed=([0-9]+) outside-interrupt=yes",
        text,
    )
    checks.ok(
        len(reaps) == len(spawn_pids),
        f"{len(spawn_pids)} scheduled processes were reaped ({len(reaps)})",
    )
    checks.ok(
        len({int(row[0]) for row in reaps}) == len(spawn_pids)
        and {int(row[0]): row[1] for row in reaps}
        == {int(row[0]): row[1] for row in spawns},
        "every spawned process was reaped exactly once with its own pid and name",
    )
    checks.ok(
        all(int(row[4]) > 0 and int(row[5]) == 0 for row in reaps),
        "every reap freed frames with failed=0 outside interrupt context",
    )
    waits = [row for row in reaps if row[2] == "wait"]
    orphans = [row for row in reaps if row[2] == "orphan"]
    checks.ok(
        len(waits) == 3 and len(orphans) == len(spawn_pids) - 3,
        f"three children were reaped by wait and {len(spawn_pids) - 3} orphans by the kernel ({len(waits)}/{len(orphans)})",
    )

    # --- Wave no-leak bookkeeping -----------------------------------------
    waves = re.findall(
        r"FORGEFRAME: m2c wave name=([a-z-]+) free-frames=([0-9]+) "
        r"free-baseline=([0-9]+) free-equal=yes frames-allocated=([0-9]+) "
        r"allocated-baseline=([0-9]+) heap-in-use=([0-9]+) heap-baseline=([0-9]+) "
        r"heap-equal=yes live=0 zombies=0 table-occupied=0 pass=yes",
        text,
    )
    checks.ok(
        [row[0] for row in waves] == EXPECTED_WAVES,
        f"all {len(EXPECTED_WAVES)} gate waves report empty table and no leaks ({len(waves)})",
    )
    checks.ok(
        all(
            int(row[1]) == int(row[2]) == base_free
            and int(row[3]) == int(row[4]) == base_alloc
            and int(row[5]) == int(row[6]) == base_heap
            for row in waves
        )
        if baseline is not None else False,
        "every wave returns free frames, allocated count and heap in-use to baseline",
    )

    # --- Fairness -----------------------------------------------------------
    fairness = search(
        r"FORGEFRAME: m2c fairness busy-a-pid=([0-9]+) busy-b-pid=([0-9]+) "
        r"a-slices=([0-9]+) b-slices=([0-9]+) slice-diff=([0-9]+) "
        r"a-run-ticks=([0-9]+) b-run-ticks=([0-9]+) tick-diff=([0-9]+) "
        r"a-preemptions=([0-9]+) b-preemptions=([0-9]+) "
        r"a-yields=([0-9]+) b-yields=([0-9]+) "
        r"tolerance-slices=([0-9]+) tolerance-ticks=([0-9]+) tolerance-percent=10 "
        r"non-yielding=yes both-progressed=yes fair=yes",
        text,
    )
    if fairness is None:
        checks.ok(False, "fairness line with slice/tick figures and tolerances")
    else:
        a_pid, b_pid = int(fairness.group(1)), int(fairness.group(2))
        a_sl, b_sl, sl_diff = (int(fairness.group(i)) for i in (3, 4, 5))
        a_tk, b_tk, tk_diff = (int(fairness.group(i)) for i in (6, 7, 8))
        a_pr, b_pr = int(fairness.group(9)), int(fairness.group(10))
        a_y, b_y = int(fairness.group(11)), int(fairness.group(12))
        tol_sl, tol_tk = int(fairness.group(13)), int(fairness.group(14))
        expected_sl_tol = max(4, max(a_sl, b_sl) * 10 // 100)
        expected_tk_tol = max(8, max(a_tk, b_tk) * 10 // 100)
        checks.ok(
            a_pid == spawn_pids[0] and b_pid == spawn_pids[1],
            "fairness pids match busy-a and busy-b spawns",
        )
        checks.ok(
            sl_diff == abs(a_sl - b_sl) <= tol_sl
            and tk_diff == abs(a_tk - b_tk) <= tol_tk
            and tol_sl == expected_sl_tol
            and tol_tk == expected_tk_tol
            and a_sl >= 2 and b_sl >= 2
            and a_tk >= 2 and b_tk >= 2
            and a_pr >= 1 and b_pr >= 1
            and a_y == 0 and b_y == 0,
            f"fairness within 10% tolerance: slices {a_sl}/{b_sl} diff={sl_diff}<={tol_sl}, "
            f"ticks {a_tk}/{b_tk} diff={tk_diff}<={tol_tk}, preemptions {a_pr}/{b_pr}, yields 0/0",
        )
        print(
            f"  fairness figures: busy-a pid={a_pid} slices={a_sl} run-ticks={a_tk} "
            f"preemptions={a_pr}; busy-b pid={b_pid} slices={b_sl} run-ticks={b_tk} "
            f"preemptions={b_pr}; slice-diff={sl_diff}<={tol_sl} tick-diff={tk_diff}<={tol_tk}"
        )
        checks.ok(
            "FORGEFRAME: m2c user busy done" in text
            and text.count("FORGEFRAME: m2c user busy done") >= 2,
            "both non-yielding busy processes wrote their completion message",
        )

    # --- Fairness negative control (deliberately unequal slice lengths) -----
    neg = search(
        r"FORGEFRAME: m2c fairness-negative-control unfair-a-pid=([0-9]+) "
        r"unfair-b-pid=([0-9]+) a-slices=([0-9]+) b-slices=([0-9]+) "
        r"slice-diff=([0-9]+) a-run-ticks=([0-9]+) b-run-ticks=([0-9]+) "
        r"tick-diff=([0-9]+) tolerance-slices=([0-9]+) tolerance-ticks=([0-9]+) "
        r"unfair-slice-ticks=4,1 fair=no rejected=yes",
        text,
    )
    if neg is None:
        checks.ok(False, "fairness negative-control line")
    else:
        n_a_pid, n_b_pid = int(neg.group(1)), int(neg.group(2))
        n_a_sl, n_b_sl, n_sl_diff = (int(neg.group(i)) for i in (3, 4, 5))
        n_tol_sl = int(neg.group(9))
        checks.ok(
            n_a_pid == spawn_pids[31] and n_b_pid == spawn_pids[32],
            "negative-control pids match unfair-a and unfair-b spawns",
        )
        checks.ok(
            n_sl_diff == abs(n_a_sl - n_b_sl) > n_tol_sl
            and n_tol_sl == max(4, max(n_a_sl, n_b_sl) * 10 // 100),
            f"deliberately unfair scheduler rejected: slices {n_a_sl}/{n_b_sl} "
            f"diff={n_sl_diff}>{n_tol_sl}",
        )
        print(
            f"  fairness negative control: unfair-a pid={n_a_pid} slices={n_a_sl} "
            f"run-ticks={int(neg.group(6))}; unfair-b pid={n_b_pid} slices={n_b_sl} "
            f"run-ticks={int(neg.group(7))}; slice-diff={n_sl_diff}>{n_tol_sl}"
        )

    # --- Fault containment --------------------------------------------------
    fault = search(
        r"FORGEFRAME: m2c fault-containment survivor-pid=([0-9]+) "
        r"survivor-status=0 survivor-killed=no survivor-run-ticks=([0-9]+) "
        r"crasher-pid=([0-9]+) crasher-status=0x([0-9a-f]+) crasher-killed=yes "
        r"reason=divide-error kernel-alive=yes survivor-continued=yes pass=yes",
        text,
    )
    if fault is None:
        checks.ok(False, "fault containment line")
    else:
        survivor_pid, crash_pid = int(fault.group(1)), int(fault.group(3))
        checks.ok(
            survivor_pid == spawn_pids[2]
            and crash_pid == spawn_pids[3]
            and int(fault.group(2)) > 0
            and fault.group(4) == CRASH_DIVIDE_STATUS,
            "survivor ran and exited 0; crasher has crash status base|7 and reason divide-error",
        )
        checks.ok(
            search(
                rf"FORGEFRAME: m2a user fault pid={crash_pid} kind=divide-error "
                rf"vector=0 .* reason=divide-error cs=0x0023",
                text,
            )
            is not None
            and search(
                rf"FORGEFRAME: m2a process killed pid={crash_pid} name=crasher reason=divide-error",
                text,
            )
            is not None
            and search(
                rf"FORGEFRAME: m2a process exit pid={survivor_pid} name=survivor status=0",
                text,
            )
            is not None,
            "crash was handled in ring 3 and only crasher was killed; survivor exited normally",
        )
        checks.ok(
            "FORGEFRAME: m2c user survivor done" in text,
            "survivor wrote its completion message after the crash",
        )

    # --- wait normal, crash, bad pointer, non-child ------------------------
    wait_completes = {
        int(m.group(2)): (int(m.group(1)), m.group(3), m.group(4), m.group(5))
        for m in re.finditer(
            r"FORGEFRAME: m2c wait complete parent=([0-9]+) child=([0-9]+) "
            r"status=0x([0-9a-f]+) result=0x([0-9a-f]+) ptr=0x[0-9a-f]+ "
            r"path=([a-z]+) copy=ok",
            text,
        )
    }
    wait_normal = search(
        r"FORGEFRAME: m2c wait-normal parent-pid=([0-9]+) parent-status=0 "
        r"child-pid=([0-9]+) child-status=7 child-reaped=wait "
        r"parent-wait-blocked=yes pass=yes",
        text,
    )
    if wait_normal is None:
        checks.ok(False, "wait-normal line")
    else:
        parent_pid, child_pid = int(wait_normal.group(1)), int(wait_normal.group(2))
        complete = wait_completes.get(child_pid)
        checks.ok(
            parent_pid == spawn_pids[4]
            and child_pid == spawn_pids[5]
            and complete == (parent_pid, "7", "7", "blocked"),
            "wait on normal child blocked, copied status 7 through the validated helper, and reaped it",
        )
    wait_crash = search(
        r"FORGEFRAME: m2c wait-crash parent-pid=([0-9]+) parent-status=0 "
        r"child-pid=([0-9]+) child-status=0x([0-9a-f]+) expected=0x([0-9a-f]+) "
        r"child-reason=divide-error child-reaped=wait parent-wait-blocked=yes pass=yes",
        text,
    )
    if wait_crash is None:
        checks.ok(False, "wait-crash line")
    else:
        parent_pid, child_pid = int(wait_crash.group(1)), int(wait_crash.group(2))
        status, expected = wait_crash.group(3), wait_crash.group(4)
        complete = wait_completes.get(child_pid)
        checks.ok(
            parent_pid == spawn_pids[6]
            and child_pid == spawn_pids[7]
            and status == expected == CRASH_DIVIDE_STATUS
            and complete == (parent_pid, CRASH_DIVIDE_STATUS, CRASH_DIVIDE_STATUS, "blocked"),
            "wait on crashed child returned status 0x4000000000000007 and reaped it",
        )
    bad_pointer = search(
        r"FORGEFRAME: m2c wait-bad-pointer parent-pid=([0-9]+) parent-status=0 "
        r"child-pid=([0-9]+) child-status=9 child-reaped=orphan "
        r"wait-result=-2 immediate=yes pass=yes",
        text,
    )
    if bad_pointer is None:
        checks.ok(False, "wait-bad-pointer line")
    else:
        parent_pid, child_pid = int(bad_pointer.group(1)), int(bad_pointer.group(2))
        checks.ok(
            parent_pid == spawn_pids[8]
            and child_pid == spawn_pids[9]
            and search(
                rf"FORGEFRAME: m2c wait refused parent={parent_pid} target={child_pid} "
                r"reason=unmapped-range ret=-2 immediate=yes",
                text,
            )
            is not None,
            "wait with a bad status pointer returned -2 immediately; child later orphan-reaped",
        )
    nonchild = search(
        r"FORGEFRAME: m2c wait-nonchild waiter-pid=([0-9]+) waiter-status=0 "
        r"target-pid=([0-9]+) target-status=0 wait-result=-3 immediate=yes "
        r"waiter-blocked=no pass=yes",
        text,
    )
    if nonchild is None:
        checks.ok(False, "wait-nonchild line")
    else:
        waiter_pid, target_pid = int(nonchild.group(1)), int(nonchild.group(2))
        checks.ok(
            waiter_pid == spawn_pids[11]
            and target_pid == spawn_pids[10]
            and search(
                rf"FORGEFRAME: m2c wait refused parent={waiter_pid} target={target_pid} "
                r"reason=not-child ret=-3 immediate=yes",
                text,
            )
            is not None,
            "wait on a non-child returned -3 immediately without blocking",
        )
    checks.ok(
        text.count("FORGEFRAME: m2c user wait ok") >= 5,
        "all five wait-parent processes reported their expected wait result",
    )

    yield_proof = search(
        r"FORGEFRAME: m2c yield-proof yield-a-pid=([0-9]+) yield-b-pid=([0-9]+) "
        r"a-status=0 b-status=0 a-yields=([0-9]+) b-yields=([0-9]+) "
        r"a-slices=([0-9]+) b-slices=([0-9]+) round=4 pass=yes",
        text,
    )
    if yield_proof is None:
        checks.ok(False, "yield-proof line")
    else:
        a_pid, b_pid = int(yield_proof.group(1)), int(yield_proof.group(2))
        a_y, b_y = int(yield_proof.group(3)), int(yield_proof.group(4))
        a_sl, b_sl = int(yield_proof.group(5)), int(yield_proof.group(6))
        checks.ok(
            a_pid == spawn_pids[26]
            and b_pid == spawn_pids[27]
            and a_y == 4 and b_y == 4
            and a_sl >= 5 and b_sl >= 5,
            f"explicit yield returned 0 and surrendered the slice (yields {a_y}/{b_y}, slices {a_sl}/{b_sl})",
        )
        checks.ok(
            text.count("FORGEFRAME: m2c user yield ok") >= 2,
            "both yield workers verified yield returned 0 and wrote their marker",
        )

    wait_immediate = search(
        r"FORGEFRAME: m2c wait-immediate parent-pid=([0-9]+) parent-status=0 "
        r"child-pid=([0-9]+) child-status=7 child-reaped=wait "
        r"parent-wait-blocked=no path=immediate spawn-while-zombie-pid=([0-9]+) "
        r"spawn-pid-unique=yes zombies-before-spawn=1 pass=yes",
        text,
    )
    if wait_immediate is None:
        checks.ok(False, "wait-immediate line")
    else:
        parent_pid, child_pid, extra_pid = (
            int(wait_immediate.group(1)),
            int(wait_immediate.group(2)),
            int(wait_immediate.group(3)),
        )
        complete = wait_completes.get(child_pid)
        checks.ok(
            parent_pid == spawn_pids[28]
            and child_pid == spawn_pids[29]
            and complete == (parent_pid, "7", "7", "immediate"),
            "wait on an already-zombie child copied status 7, reaped it immediately and did not block",
        )
        checks.ok(
            extra_pid == spawn_pids[30]
            and extra_pid not in (parent_pid, child_pid),
            f"spawn while zombie pid={child_pid} existed got distinct pid={extra_pid}",
        )

    # --- FPU / SSE isolation ------------------------------------------------
    fpu = search(
        r"FORGEFRAME: m2c fpu-isolation fpu-a-pid=([0-9]+) fpu-b-pid=([0-9]+) "
        r"a-status=0 b-status=0 a-preemptions=([0-9]+) b-preemptions=([0-9]+) "
        r"a-slices=([0-9]+) b-slices=([0-9]+) xmm-registers=16 "
        r"mxcsr-distinct=yes mismatch=0 many-switches=yes pass=yes",
        text,
    )
    if fpu is None:
        checks.ok(False, "fpu-isolation line")
    else:
        a_pid, b_pid = int(fpu.group(1)), int(fpu.group(2))
        a_pre, b_pre = int(fpu.group(3)), int(fpu.group(4))
        a_sl, b_sl = int(fpu.group(5)), int(fpu.group(6))
        checks.ok(
            a_pid == spawn_pids[12]
            and b_pid == spawn_pids[13]
            and a_pre >= 4 and b_pre >= 4
            and a_sl >= 4 and b_sl >= 4,
            f"FPU workers retained 16 XMM registers and distinct MXCSR across "
            f"{a_pre}/{b_pre} preemptions with mismatch=0",
        )
        checks.ok(
            text.count("FORGEFRAME: m2c user fpu ok") >= 2,
            "both FPU workers verified their own values and wrote their marker",
        )

    # --- Syscall stack safety ----------------------------------------------
    stack = search(
        r"FORGEFRAME: m2c syscall-stack-safety a-pid=([0-9]+) b-pid=([0-9]+) "
        r"a-status=0 b-status=0 a-syscalls=([0-9]+) b-syscalls=([0-9]+) "
        r"a-preemptions=([0-9]+) b-preemptions=([0-9]+) "
        r"a-slices=([0-9]+) b-slices=([0-9]+) "
        r"depths=8,3 canaries=ok wrong-rsp=no pass=yes",
        text,
    )
    if stack is None:
        checks.ok(False, "syscall-stack-safety line")
    else:
        a_pid, b_pid = int(stack.group(1)), int(stack.group(2))
        a_sys, b_sys = int(stack.group(3)), int(stack.group(4))
        a_pre, b_pre = int(stack.group(5)), int(stack.group(6))
        a_sl, b_sl = int(stack.group(7)), int(stack.group(8))
        checks.ok(
            a_pid == spawn_pids[14]
            and b_pid == spawn_pids[15]
            and a_sys >= 8000 and b_sys >= 8000
            and a_pre >= 4 and b_pre >= 4
            and a_sl >= 4 and b_sl >= 4,
            f"deep-stack writers made {a_sys}/{b_sys} syscalls with "
            f"{a_pre}/{b_pre} preemptions and intact canaries",
        )
        checks.ok(
            text.count("FORGEFRAME: m2c user writer done") >= 2,
            "both stack writers reported completion after their syscall loops",
        )

    # --- Table full ---------------------------------------------------------
    table = search(
        r"FORGEFRAME: m2c table-full max-processes=8 spawned=8 occupied=8 "
        r"refused=yes reason=table-full free-frames-before=([0-9]+) "
        r"free-frames-after-refusal=([0-9]+) frames-unchanged=yes "
        r"heap-in-use-before=([0-9]+) heap-in-use-after-refusal=([0-9]+) "
        r"heap-unchanged=yes pass=yes",
        text,
    )
    if table is None:
        checks.ok(False, "table-full line")
    else:
        before, after = int(table.group(1)), int(table.group(2))
        heap_before, heap_after = int(table.group(3)), int(table.group(4))
        checks.ok(
            before == after and heap_before == heap_after == base_heap
            and before < base_free,
            f"ninth process refused with table full; frames {before}=={after} and heap unchanged",
        )
        checks.ok(
            "FORGEFRAME: m2c create refused reason=table-full max-processes=8 "
            "frames-unchanged=yes heap-unchanged=yes" in text,
            "kernel logged the table-full refusal with unchanged frames and heap",
        )

    # --- Orphan, idle, final no-leak ---------------------------------------
    orphan = search(
        r"FORGEFRAME: m2c orphan parent-pid=([0-9]+) parent-status=3 "
        r"parent-reaped=orphan child-pid=([0-9]+) child-status=5 "
        r"child-reaped=orphan zombies-left=0 live-left=0 pass=yes",
        text,
    )
    if orphan is None:
        checks.ok(False, "orphan line")
    else:
        checks.ok(
            int(orphan.group(1)) == spawn_pids[24]
            and int(orphan.group(2)) == spawn_pids[25],
            "orphan child was reaped by the kernel after its parent exited; no zombie remained",
        )

    idle = search(
        r"FORGEFRAME: m2c idle-task live=0 zombies=0 table-occupied=0 "
        r"ticks-before=([0-9]+) ticks-after=([0-9]+) delta=([0-9]+) "
        r"min-ticks=5 halts=([0-9]+) instructed=hlt ticks-advanced=yes pass=yes",
        text,
    )
    if idle is None:
        checks.ok(False, "idle-task line")
    else:
        before, after, delta, halts = (int(idle.group(i)) for i in (1, 2, 3, 4))
        checks.ok(
            after > before and delta == after - before and delta >= 5 and halts >= 1,
            f"idle task executed hlt {halts} times while ticks advanced by {delta}",
        )

    noleak = search(
        r"FORGEFRAME: m2c NO-LEAK free-frames-before=([0-9]+) "
        r"free-frames-after=([0-9]+) free-frames-equal=yes "
        r"frames-allocated-before=([0-9]+) frames-allocated-after=([0-9]+) "
        r"heap-in-use-before=([0-9]+) heap-in-use-after=([0-9]+) "
        r"heap-in-use-equal=yes table-occupied=0 live=0 zombies=0",
        text,
    )
    if noleak is None:
        checks.ok(False, "final NO-LEAK line")
    else:
        fb, fa, ab, aa, hb, ha = (int(noleak.group(i)) for i in range(1, 7))
        checks.ok(
            fb == fa == base_free and ab == aa == base_alloc and hb == ha == base_heap,
            f"final free frames {fb}->{fa}, allocated {ab}->{aa}, heap {hb}->{ha} match baseline",
        )

    # --- Final summary ------------------------------------------------------
    final = search(
        r"FORGEFRAME: M2C PASS checks=([0-9]+)/([0-9]+) processes=([0-9]+) "
        r"hello=yes fairness=yes non-yielding=yes fault-containment=yes "
        r"wait-normal=yes wait-crash=yes wait-nonchild=yes wait-bad-pointer=yes "
        r"wait-immediate=yes yield=yes "
        r"fpu-isolation=yes syscall-stack-safety=yes table-full=yes orphan=yes "
        r"idle-hlt=yes no-leaks=yes max-processes=8 time-slice-ticks=2 "
        r"total-switches=([0-9]+)",
        text,
    )
    if final is None:
        checks.ok(False, "final M2C PASS summary line")
    else:
        checks.ok(
            int(final.group(1)) == int(final.group(2)) and int(final.group(1)) > 0,
            f"kernel gate checks passed: {final.group(1)}/{final.group(2)}",
        )
        checks.ok(
            int(final.group(3)) == len(EXPECTED_SPAWN_NAMES)
            and int(final.group(4)) > 0,
            f"final summary reports {final.group(3)} scheduled processes and "
            f"{final.group(4)} context switches",
        )
        checks.ok(
            0 <= text.find(PASS_MARKER) < boot_complete,
            "M2C PASS appears before BOOT COMPLETE",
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
    print(f"M2C gate: scheduler and multiple processes ({args.memory})")
    run = subprocess.run(command)
    if run.returncode != 0:
        print("M2C GATE: FAIL (markers, timeout, exit status, or forbidden line)")
        return 1
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2
    checks = Checks()
    print("")
    print("M2C host build-target check")
    check_host_target_no_sse(checks)
    print("")
    print("M2C gate assertions")
    check_gate(text, checks)
    print("")
    if checks.failures:
        print(f"M2C GATE: FAIL ({checks.failures} failed check(s))")
        return 1
    print(f"M2C GATE: PASS ({args.memory})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--kind", default="gate", choices=("gate",))
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=None)
    args = parser.parse_args()
    return run_gate(args)


if __name__ == "__main__":
    sys.exit(main())
