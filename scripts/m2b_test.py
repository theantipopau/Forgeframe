#!/usr/bin/env python3
"""Milestone 2B static ELF64 loader gate.

Boots `m2b-gate-test` (exit status 57) and checks the real serial log:
  * the embedded ELF programs and malformed pack exist and are independently
    parsed by scripts/elf_check.py,
  * every malformed ELF is refused with its expected stable reason code while
    free frames and heap in-use bytes stay unchanged,
  * hello and all four M2A isolation cases, bad pointers, the forced
    non-canonical return and the ring-3 timer loop pass when loaded from ELF,
  * a program with .text/.rodata/.data/.bss passes its data, bss and whole-stack
    zero check; a write to .rodata and a jump into .data each kill only their
    process,
  * a fill-marker process is followed by a scan process that finds zero
    markers in writable image pages and its zero-filled stack,
  * the kernel's logged segment addresses, sizes and permissions match an
    independent host parse of every embedded ELF,
  * free frames and heap in-use bytes return to the pre-process baseline.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import elf_check  # noqa: E402
import m2b_fixtures  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 57  # (0x1C << 1) | 1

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
    "FORGEFRAME: m2b gate baseline free-frames=",
    "FORGEFRAME: m2b load pid=1 name=hello elf=hello.elf ",
    "FORGEFRAME: m2a hello PASS pid=1 name=hello status=0 continued-to-kernel=yes",
    "FORGEFRAME: m2b malformed PASS fixtures=",
    "FORGEFRAME: m2b data-bss-stack pid=",
    "FORGEFRAME: m2b zeroing phase=scan pid=",
    "FORGEFRAME: M2B PASS checks=",
)

PASS_MARKER = "FORGEFRAME: M2B PASS"

EXPECTED_NAMES = [
    "hello",
    "unmapped-write",
    "kernel-address-jump",
    "divide-zero",
    "stack-guard-overflow",
    "bad-pointers",
    "noncanonical-return",
    "timer-loop",
    "data-bss-stack",
    "rodata-write",
    "data-jump",
    "zero-fill",
    "zero-scan",
]

ISOLATION = {
    "unmapped-write": ("unmapped-write", "page-fault", 14, "cr2"),
    "kernel-address-jump": ("kernel-address", "page-fault", 14, "cr2"),
    "divide-zero": ("divide-error", "divide-error", 0, "rip"),
    "stack-guard-overflow": ("user-stack-guard", "page-fault", 14, "cr2"),
}

REQUIRED_MALFORMED_CODES = {
    "bad-magic",
    "bad-class",
    "bad-data",
    "bad-version",
    "bad-machine",
    "bad-type",
    "bad-ehsize",
    "bad-phentsize",
    "bad-shentsize",
    "too-many-program-headers",
    "phdr-table-overflow",
    "phdr-table-out-of-file",
    "too-many-segments",
    "too-many-total-bytes",
    "no-load-segments",
    "pt-interp",
    "pt-dynamic",
    "segment-wx",
    "segment-invalid-flags",
    "segment-empty",
    "segment-filesz-gt-memsz",
    "segment-offset-overflow",
    "segment-outside-file",
    "segment-vaddr-overflow",
    "segment-outside-user-half",
    "segment-bad-alignment",
    "segment-overlap",
    "overlaps-user-stack",
    "entry-outside-segments",
    "entry-not-executable",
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


def check_gate(text: str, args: argparse.Namespace, checks: Checks) -> None:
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

    hello_path = os.path.join(args.user_dir, "hello.elf")
    user_path = os.path.join(args.user_dir, "user.elf")
    try:
        hello_elf = elf_check.load_elf("hello.elf", hello_path)
        user_elf = elf_check.load_elf("user.elf", user_path)
    except (OSError, ValueError) as error:
        checks.ok(False, f"host can parse embedded ELF files: {error}")
        return

    # Host-side independent parse of every embedded ELF against kernel logs.
    specs = {"hello.elf": hello_path, "user.elf": user_path}
    host_failures, host_summary, _load_counts = elf_check.check_log_text(text, specs)
    for failure in host_failures[:10]:
        print(f"    host-elf-failure: {failure}")
    checks.ok(
        not host_failures,
        f"host ELF check matched every load and segment log against the ELF files "
        f"(loads={host_summary['loads']}, segments={host_summary['segments']}, "
        f"elfs={host_summary['elfs']})",
    )
    checks.ok(
        host_summary["loads"] == 13
        and host_summary["segments"] == 39
        and host_summary["elfs"] == 2,
        "host checked all 13 loads (hello.elf once, user.elf 12 times) and 39 segments",
    )

    sections = user_elf.sections
    for section in (".text", ".rodata", ".data", ".bss"):
        checks.ok(
            section in sections and sections[section]["size"] > 0,
            f"user.elf has a non-empty {section} section",
        )
    if all(section in sections for section in (".text", ".rodata", ".data", ".bss")):
        addresses = [
            sections[section]["addr"]
            for section in (".text", ".rodata", ".data", ".bss")
        ]
        checks.ok(len(set(addresses)) == 4, "the four user sections have distinct addresses")
    checks.ok(
        [segment.perms for segment in user_elf.segments] == ["r-x", "r--", "rw-"],
        "user.elf has distinct RX text, R rodata and RW data/bss PT_LOAD segments",
    )
    checks.ok(
        hello_elf.segments[0].perms == "r-x",
        "hello.elf has an RX executable entry segment",
    )

    # --- Malformed ELF fixtures --------------------------------------------
    malformed = re.findall(
        r"FORGEFRAME: m2b malformed index=([0-9]+) name=([a-z0-9-]+) "
        r"expected=([a-z0-9-]+) got=([a-z0-9-]+) refused=(yes|no) "
        r"frames-before=([0-9]+) frames-after=([0-9]+) frames-unchanged=(yes|no) "
        r"heap-before=([0-9]+) heap-after=([0-9]+) heap-unchanged=(yes|no)",
        text,
    )
    checks.ok(len(malformed) >= 12, f"malformed set has at least 12 fixtures ({len(malformed)})")
    checks.ok(
        [int(row[0]) for row in malformed] == list(range(len(malformed))),
        "malformed fixtures are logged in contiguous index order",
    )
    frames_pairs = [(int(row[5]), int(row[6])) for row in malformed]
    heap_pairs = [(int(row[8]), int(row[9])) for row in malformed]
    checks.ok(
        all(
            row[4] == "yes"
            and row[2] == row[3]
            and row[7] == "yes"
            and row[10] == "yes"
            and int(row[5]) == int(row[6])
            and int(row[8]) == int(row[9])
            for row in malformed
        ),
        "every malformed ELF was refused with the expected code and unchanged frames/heap",
    )
    checks.ok(
        len(set(frames_pairs)) <= 1 and len(set(heap_pairs)) <= 1,
        "malformed-file suite kept the same frame and heap baseline for every fixture",
    )
    expected_codes = {row[2] for row in malformed}
    missing_codes = sorted(REQUIRED_MALFORMED_CODES - expected_codes)
    checks.ok(
        not missing_codes,
        "malformed set covers every required refusal rule"
        + (f" (missing: {', '.join(missing_codes)})" if missing_codes else ""),
    )
    malformed_summary = search(
        r"FORGEFRAME: m2b malformed PASS fixtures=([0-9]+) all-refused=yes "
        r"all-codes-match=yes frames-unchanged=yes heap-unchanged=yes",
        text,
    )
    checks.ok(
        malformed_summary is not None
        and int(malformed_summary.group(1)) == len(malformed),
        "kernel logged the malformed PASS summary for every fixture",
    )
    pack_path = os.path.join(args.user_dir, "malformed.pack")
    try:
        pack = m2b_fixtures.parse_pack(pack_path)
    except (OSError, ValueError) as error:
        checks.ok(False, f"host can parse malformed fixture pack: {error}")
    else:
        checks.ok(
            len(pack) == len(malformed) and len(pack) >= 12,
            f"packed malformed ELFs match the logged set ({len(pack)} fixtures)",
        )
        checks.ok(
            [row[1] for row in malformed] == [item[0] for item in pack]
            and [row[2] for row in malformed] == [item[1] for item in pack],
            "logged fixture names and expected codes match the embedded pack",
        )

    # --- Baseline and no-leak accounting -----------------------------------
    baseline = search(
        r"FORGEFRAME: m2b gate baseline free-frames=([0-9]+) "
        r"heap-in-use-bytes=([0-9]+) next-process=hello",
        text,
    )
    noleak = search(
        r"FORGEFRAME: m2b NO-LEAK free-frames-before=([0-9]+) "
        r"free-frames-after=([0-9]+) free-frames-equal=([a-z]+) "
        r"heap-in-use-before=([0-9]+) heap-in-use-after=([0-9]+) "
        r"heap-in-use-equal=([a-z]+) frames-allocated-after=([0-9]+)",
        text,
    )
    resources = search(
        r"FORGEFRAME: resources at-boot-complete frames-allocated=([0-9]+) "
        r"frames-free=([0-9]+) frames-total=([0-9]+) consistent=yes "
        r"heap-mapped-bytes=([0-9]+) heap-in-use-bytes=([0-9]+)",
        text,
    )
    if baseline is None or noleak is None or resources is None:
        checks.ok(False, "baseline, NO-LEAK and resource report lines present")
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
            0 <= text.find("FORGEFRAME: m2b gate baseline")
            < text.find("FORGEFRAME: m2a process create pid=1 name=hello"),
            "baseline is recorded before the first (hello) process is created",
        )
        checks.ok(
            resources.group(2) == noleak.group(2)
            and resources.group(5) == noleak.group(5)
            and resources.group(1) == noleak.group(7),
            "BOOT COMPLETE resource report keeps the same frames, heap and allocated count",
        )

    # --- Process create/teardown sequence ----------------------------------
    creates = re.findall(
        r"FORGEFRAME: m2a process create pid=([0-9]+) name=([a-z-]+) "
        r"case=([0-9]+) elf=([a-z0-9.]+)",
        text,
    )
    checks.ok(len(creates) == 13, "thirteen processes ran (hello + twelve M2B gate cases)")
    if len(creates) == 13:
        checks.ok(
            [int(row[0]) for row in creates] == list(range(1, 14)),
            "process ids are sequential from 1 through 13",
        )
        checks.ok(
            [row[1] for row in creates] == EXPECTED_NAMES,
            "process names and order match the M2B gate sequence",
        )
        checks.ok(
            [row[3] for row in creates] == ["hello.elf"] + ["user.elf"] * 12,
            "hello loads hello.elf and every gate case loads user.elf",
        )
    creates_by_name = {row[1]: int(row[0]) for row in creates}

    teardowns = re.findall(
        r"FORGEFRAME: m2a process teardown pid=([0-9]+) freed-frames=([0-9]+) "
        r"user-frames=([0-9]+) kernel-stack-frames=([0-9]+) "
        r"table-frames=([0-9]+) failed=([0-9]+) frames-free=([0-9]+)",
        text,
    )
    checks.ok(len(teardowns) == 13, "thirteen processes tore down")
    checks.ok(
        all(int(row[5]) == 0 and int(row[1]) > 0 for row in teardowns),
        "every teardown freed frames with failed=0",
    )
    checks.ok(
        len({int(row[0]) for row in teardowns}) == len(teardowns)
        and {int(row[0]) for row in teardowns} == {int(row[0]) for row in creates},
        "each created process has exactly one teardown",
    )

    # --- Hello --------------------------------------------------------------
    hello_write = text.find("FORGEFRAME: m2a user hello")
    hello_pass = text.find(
        "FORGEFRAME: m2a hello PASS pid=1 name=hello status=0 continued-to-kernel=yes"
    )
    boot_complete = text.find("FORGEFRAME: BOOT COMPLETE")
    checks.ok(hello_write != -1, "hello wrote its message through write(1, ...)")
    checks.ok(hello_pass != -1, "hello exited with status 0 and the kernel continued")
    checks.ok(
        hello_write != -1 and hello_pass != -1 and boot_complete != -1
        and hello_write < hello_pass < boot_complete,
        "hello write and PASS appear before BOOT COMPLETE",
    )

    # --- M2A cases loaded from ELF -----------------------------------------
    isolation_matches = re.findall(
        r"FORGEFRAME: m2b isolation case=([a-z-]+) pid=([0-9]+) result=killed "
        r"reason=([a-z-]+) expected=([a-z-]+) kernel-continues=yes pass=yes",
        text,
    )
    by_case = {
        case: (int(pid), reason, expected)
        for case, pid, reason, expected in isolation_matches
    }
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
        if creates_by_name.get(name) != pid:
            checks.ok(False, f"isolation case {name}: pid matches its create line")
        fault = faults_by_pid.get(pid)
        if fault is None:
            checks.ok(False, f"isolation case {name}: prints fault kind, address and pid")
            continue
        _, kind, vector, _error, _rip, address, source, fault_reason, cs = fault
        address_value = int(address, 16)
        checks.ok(
            kind == want_kind
            and int(vector) == want_vector
            and source == want_source
            and fault_reason == want_reason
            and cs == "0023",
            f"isolation case {name}: ring-3 kind={want_kind} vector={want_vector} source={want_source}",
        )
        if name == "unmapped-write":
            checks.ok(address_value == 0x1000_0000, "unmapped write faults on 0x10000000")
        elif name == "kernel-address-jump":
            checks.ok(
                address_value == 0xffff_ffff_8000_0000,
                "kernel jump faults on kernel address 0xffffffff80000000",
            )
        elif name == "stack-guard-overflow":
            checks.ok(
                0x7E_F000 <= address_value < 0x7F_0000,
                "stack overflow faults inside the user stack guard page",
            )
    checks.ok(len(isolation_pids) == 4, "isolation cases ran as four separate pids")

    bad = search(
        r"FORGEFRAME: m2b bad-pointer case pid=([0-9]+) result=exited status=0 "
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
    unknown = search(r"FORGEFRAME: m2a syscall unknown pid=[0-9]+ number=99 ret=-1", text)
    checks.ok(unknown is not None, "unknown syscall number 99 returned -1 invalid argument")
    checks.ok(
        "FORGEFRAME: m2a user bad-pointers rejected" in text,
        "bad-pointer process reported its rejection and returned 0",
    )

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
                rf"FORGEFRAME: m2b noncanonical case pid={pid} result=killed "
                r"reason=noncanonical-return ring0-fault=no pass=yes",
                text,
            )
            is not None,
            "non-canonical return killed only that process without a ring-0 fault",
        )

    timer = search(
        r"FORGEFRAME: m2b timer-in-ring3 pid=([0-9]+) ticks-before=([0-9]+) "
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

    # --- Data / bss / stack, W^X isolation, zeroing -------------------------
    data_case = search(
        r"FORGEFRAME: m2b data-bss-stack pid=([0-9]+) result=exited status=0 "
        r"sections=text,rodata,data,bss data-values=yes bss-zero=yes stack-zero=yes pass=yes",
        text,
    )
    checks.ok(
        data_case is not None
        and "FORGEFRAME: m2b user data-bss-stack PASS" in text
        and search(
            rf"FORGEFRAME: m2a process exit pid={data_case.group(1) if data_case else 'x'} "
            r"name=data-bss-stack status=0",
            text,
        )
        is not None,
        "data/bss/stack program checked values, zero bss and zero whole stack, then exited 0",
    )

    rodata_segment = next(
        (segment for segment in user_elf.segments if segment.perms == "r--"), None
    )
    data_segment = next(
        (segment for segment in user_elf.segments if segment.perms == "rw-"), None
    )
    rodata_case = search(
        r"FORGEFRAME: m2b rodata-write pid=([0-9]+) result=killed "
        r"reason=user-write-denied kernel-continues=yes pass=yes",
        text,
    )
    if rodata_case is None or rodata_segment is None:
        checks.ok(False, "rodata write killed only its process with user-write-denied")
    else:
        pid = int(rodata_case.group(1))
        fault = faults_by_pid.get(pid)
        checks.ok(
            fault is not None
            and fault[1] == "page-fault"
            and int(fault[2]) == 14
            and fault[7] == "user-write-denied"
            and fault[8] == "0023"
            and rodata_segment.page_start <= int(fault[5], 16) < rodata_segment.page_end,
            "rodata write faulted in the R-only ELF page and killed only that process",
        )
        checks.ok(
            search(
                rf"FORGEFRAME: m2a process killed pid={pid} name=rodata-write "
                r"reason=user-write-denied",
                text,
            )
            is not None,
            "rodata-write process kill line names the expected reason",
        )

    data_jump_case = search(
        r"FORGEFRAME: m2b data-jump pid=([0-9]+) result=killed "
        r"reason=user-fetch-denied kernel-continues=yes pass=yes",
        text,
    )
    if data_jump_case is None or data_segment is None:
        checks.ok(False, "jump into data killed only its process with user-fetch-denied")
    else:
        pid = int(data_jump_case.group(1))
        fault = faults_by_pid.get(pid)
        checks.ok(
            fault is not None
            and fault[1] == "page-fault"
            and int(fault[2]) == 14
            and fault[7] == "user-fetch-denied"
            and fault[8] == "0023"
            and data_segment.page_start <= int(fault[5], 16) < data_segment.page_end,
            "jump into data faulted in the RW NX ELF page and killed only that process",
        )
        checks.ok(
            search(
                rf"FORGEFRAME: m2a process killed pid={pid} name=data-jump "
                r"reason=user-fetch-denied",
                text,
            )
            is not None,
            "data-jump process kill line names the expected reason",
        )

    fill = search(
        r"FORGEFRAME: m2b zeroing phase=fill pid=([0-9]+) marker=0xa5 "
        r"result=exited status=0 pass=yes",
        text,
    )
    scan = search(
        r"FORGEFRAME: m2b zeroing phase=scan pid=([0-9]+) marker=0xa5 matches=0 "
        r"result=exited status=0 previous-pid=([0-9]+) reused-frames=(yes|no) "
        r"fill-user-frames=([0-9]+) scan-user-frames=([0-9]+) pass=yes",
        text,
    )
    if fill is None or scan is None:
        checks.ok(False, "zeroing fill and scan lines present")
    else:
        fill_pid = int(fill.group(1))
        scan_pid = int(scan.group(1))
        checks.ok(
            int(scan.group(2)) == fill_pid
            and scan_pid == fill_pid + 1
            and 0 <= text.find("FORGEFRAME: m2b zeroing phase=fill")
            < text.find("FORGEFRAME: m2b zeroing phase=scan"),
            "zero-scan ran immediately after the zero-fill process that preceded it",
        )
        checks.ok(
            scan.group(3) == "yes"
            and scan.group(4) == scan.group(5)
            and scan.group(4) == "21",
            "zero-scan reused the same 21 physical user frames that zero-fill used",
        )
        checks.ok(
            "FORGEFRAME: m2b user zero-scan matches=0" in text
            and search(
                rf"FORGEFRAME: m2a process exit pid={scan_pid} name=zero-scan status=0",
                text,
            )
            is not None
            and search(
                rf"FORGEFRAME: m2a process exit pid={fill_pid} name=zero-fill status=0",
                text,
            )
            is not None,
            "fill and scan exited 0; scan reported zero marker matches in reused pages and stack",
        )

    # --- Final summary ------------------------------------------------------
    final = search(
        r"FORGEFRAME: M2B PASS checks=([0-9]+)/([0-9]+) processes=13 hello=yes "
        r"m2a-cases=yes isolation=4 bad-pointers=yes noncanonical=yes "
        r"timer-in-ring3=yes data-bss-stack=yes rodata-write=yes data-jump=yes "
        r"zeroing=yes malformed-fixtures=([0-9]+) no-leaks=yes smep=yes",
        text,
    )
    if final is None:
        checks.ok(False, "final M2B PASS summary line")
    else:
        checks.ok(
            int(final.group(1)) == int(final.group(2)) and int(final.group(1)) > 0,
            f"kernel gate checks passed: {final.group(1)}/{final.group(2)}",
        )
        checks.ok(
            int(final.group(3)) == len(malformed),
            f"final summary reports the {len(malformed)} malformed fixtures",
        )
        checks.ok(
            0 <= text.find(PASS_MARKER) < text.find("FORGEFRAME: BOOT COMPLETE"),
            "M2B PASS appears before BOOT COMPLETE",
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
    print(f"M2B gate: static ELF64 loader ({args.memory})")
    run = subprocess.run(command)
    if run.returncode != 0:
        print("M2B GATE: FAIL (markers, timeout, exit status, or forbidden line)")
        return 1
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2
    checks = Checks()
    print("")
    print("M2B gate assertions")
    check_gate(text, args, checks)
    print("")
    if checks.failures:
        print(f"M2B GATE: FAIL ({checks.failures} failed check(s))")
        return 1
    print(f"M2B GATE: PASS ({args.memory})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--kind", default="gate", choices=("gate",))
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--user-dir", default="build/user")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=None)
    args = parser.parse_args()
    return run_gate(args)


if __name__ == "__main__":
    sys.exit(main())
