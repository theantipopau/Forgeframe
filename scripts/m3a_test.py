#!/usr/bin/env python3
"""Milestone 3A read-only RAM filesystem gate.

Boots `m3a-gate-test` (exit status 61) at the chosen RAM size and checks the
real serial log against the host files and the documented interface:
  * the kernel validates the embedded FFRAMFS1 image at boot and refuses every
    malformed fixture without a kernel fault,
  * hello plus seven m3a.elf processes are created through the M2B ELF loader,
  * four files are read whole and in 7-byte chunks; byte counts and FNV-1a 64
    hashes match the host copies in user/ramfs/,
  * two processes open the same file and keep independent offsets,
  * bad paths, missing files, invalid/closed/double-closed descriptors, bad
    pointers and a write to a file return the documented errors (-1, -2, -5,
    -3, table full -6) with no kernel fault,
  * the ninth open on a full descriptor table is refused cleanly,
  * a process that faults with an open file and a process that exits with an
    open file have their descriptors closed by the kernel,
  * every wave and the final state return free frames, allocated frames and
    heap in-use bytes to baseline, with no live process, zombie or occupied
    process table slot.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

GATE_EXIT = 61  # (0x1E << 1) | 1

FNV_OFFSET = 0xCBF29CE484222325
FNV_PRIME = 0x100000001B3

EXPECTED_WAVES = [
    "read-files",
    "independent-offsets",
    "errors",
    "full-table",
    "fault-open",
    "exit-open",
]

EXPECTED_NAMES = [
    "read-files",
    "independent-a",
    "independent-b",
    "errors",
    "full-table",
    "fault-open",
    "exit-open",
]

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
    "FORGEFRAME: m3a ramfs image format=fframfs1",
    "FORGEFRAME: m3a bad-images passed=21 total=21 all-refused=yes",
    "FORGEFRAME: m3a gate baseline free-frames=",
    "FORGEFRAME: m3a gate begin",
    "FORGEFRAME: m3a wave name=read-files ",
    "FORGEFRAME: m3a wave name=independent-offsets ",
    "FORGEFRAME: m3a wave name=errors ",
    "FORGEFRAME: m3a wave name=full-table ",
    "FORGEFRAME: m3a wave name=fault-open ",
    "FORGEFRAME: m3a wave name=exit-open ",
    "FORGEFRAME: m3a file name=hello.txt ",
    "FORGEFRAME: m3a file name=notes.txt ",
    "FORGEFRAME: m3a file name=data.bin ",
    "FORGEFRAME: m3a file name=empty.txt ",
    "FORGEFRAME: m3a independent tag=a ",
    "FORGEFRAME: m3a independent tag=b ",
    "FORGEFRAME: m3a errors empty=-1 ",
    "FORGEFRAME: m3a full-table opened=8 ninth=-6 closed=8 pass=yes",
    "FORGEFRAME: m3a fault-open fd=",
    "FORGEFRAME: m3a exit-open fd=",
    "FORGEFRAME: m3a fds-closed ",
    "FORGEFRAME: m3a NO-LEAK ",
    "FORGEFRAME: M3A PASS checks=",
    "FORGEFRAME: m3a gate exit via port 0xf4",
)

PASS_MARKER = "FORGEFRAME: M3A PASS"


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1


def search(pattern: str, text: str):
    return re.search(pattern, text)


def fnv1a64(data: bytes) -> int:
    value = FNV_OFFSET
    for byte in data:
        value = ((value ^ byte) * FNV_PRIME) & 0xFFFFFFFFFFFFFFFF
    return value


def load_host_files() -> dict[str, bytes]:
    source = os.path.join(ROOT, "user", "ramfs")
    files: dict[str, bytes] = {}
    for name in ("hello.txt", "notes.txt", "data.bin", "empty.txt"):
        with open(os.path.join(source, name), "rb") as handle:
            files[name] = handle.read()
    return files


def check_gate(text: str, checks: Checks, files: dict[str, bytes]) -> None:
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC line")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL line")
    checks.ok("m3a gate failed" not in text, "no m3a gate failure line")
    checks.ok(
        "FORGEFRAME: EXCEPTION!" not in text
        and "FORGEFRAME: EXCEPTION rip=" not in text,
        "no ring-0 exception report",
    )

    boot_complete = text.find("FORGEFRAME: BOOT COMPLETE")
    hello_create = text.find("FORGEFRAME: m2a process create pid=1 name=hello")
    hello_pass = text.find(
        "FORGEFRAME: m2a hello PASS pid=1 name=hello status=0 continued-to-kernel=yes"
    )
    image_pos = text.find("FORGEFRAME: m3a ramfs image format=fframfs1")
    baseline_pos = text.find("FORGEFRAME: m3a gate baseline free-frames=")
    gate_begin = text.find("FORGEFRAME: m3a gate begin")
    pass_pos = text.find(PASS_MARKER)
    checks.ok(
        image_pos != -1
        and 0 <= image_pos < baseline_pos < hello_create < hello_pass
        < gate_begin < pass_pos < boot_complete,
        "image validation, baseline, hello, M3A gate and PASS are in order before BOOT COMPLETE",
    )

    # --- Image validation at boot ------------------------------------------
    image_line = search(
        r"FORGEFRAME: m3a ramfs image format=fframfs1 bytes=([0-9]+) "
        r"files=([0-9]+) validated=yes max-path-bytes=64 max-fds=8 "
        r"fd-base=3 max-read-bytes=4096",
        text,
    )
    image_path = os.path.join(ROOT, "build", "user", "ramfs.img")
    if image_line is None:
        checks.ok(False, "ramfs boot validation line")
        image_bytes = -1
    else:
        image_bytes = int(image_line.group(1))
        checks.ok(
            image_bytes == os.path.getsize(image_path)
            and int(image_line.group(2)) == len(files),
            f"embedded image bytes={image_bytes} files={image_line.group(2)} match host build",
        )

    bad_manifest_path = os.path.join(ROOT, "build", "user", "ramfs_bad_manifest.txt")
    expected_bad: list[tuple[str, str]] = []
    with open(bad_manifest_path, "r", encoding="utf-8") as handle:
        for line in handle:
            parts = line.split()
            if len(parts) == 2:
                expected_bad.append((parts[0], parts[1]))
    bad_lines = re.findall(
        r"FORGEFRAME: m3a bad-image index=([0-9]+) name=([a-z0-9-]+) "
        r"expected=([a-z0-9-]+) got=([a-z0-9-]+) pass=yes",
        text,
    )
    checks.ok(
        len(expected_bad) == 21 and len(bad_lines) == 21,
        f"21 malformed image fixtures were refused without fault ({len(bad_lines)})",
    )
    checks.ok(
        [(row[1], row[2]) for row in bad_lines] == expected_bad
        and all(row[2] == row[3] for row in bad_lines),
        "malformed fixtures report the expected stable reason codes",
    )
    bad_position = text.find("FORGEFRAME: m3a bad-image index=20")
    checks.ok(
        0 <= bad_position < hello_create
        and "FORGEFRAME: m3a bad-images passed=21 total=21 all-refused=yes" in text,
        "all malformed fixtures are refused during boot before any user process runs",
    )

    # --- Processes, ELF loader, teardown and reaps -------------------------
    spawns = re.findall(
        r"FORGEFRAME: m2c spawn pid=([0-9]+) name=([a-z0-9-]+) elf=m3a\.elf "
        r"slot=([0-9]+) parent=0 state=ready entry=0x([0-9a-f]+) "
        r"kernel-stack=0x([0-9a-f]+)\.\.0x([0-9a-f]+) scratch-zero=yes",
        text,
    )
    checks.ok(
        [row[1] for row in spawns] == EXPECTED_NAMES,
        f"seven m3a processes were spawned in order ({len(spawns)})",
    )
    pids = [int(row[0]) for row in spawns]
    checks.ok(
        pids == list(range(2, 2 + len(EXPECTED_NAMES))),
        f"spawn pids are sequential from 2 ({pids[:1]}..{pids[-1:]})",
    )
    pid_by_name = {row[1]: int(row[0]) for row in spawns}
    creates = re.findall(
        r"FORGEFRAME: m2a process create pid=([0-9]+) name=([a-z0-9-]+) "
        r"case=([0-9]+) elf=([a-z0-9.]+)",
        text,
    )
    checks.ok(
        len(creates) == 1 + len(EXPECTED_NAMES)
        and creates[0][1:4] == ("hello", "0", "hello.elf")
        and all(row[3] == "m3a.elf" for row in creates[1:])
        and [row[1] for row in creates[1:]] == EXPECTED_NAMES,
        "hello and all seven m3a processes were created through the ELF path",
    )
    checks.ok(
        len(re.findall(r"FORGEFRAME: m2b load pid=[0-9]+ name=[a-z0-9-]+ elf=m3a\.elf ", text))
        == len(EXPECTED_NAMES),
        "every m3a process logged an m3a.elf load through the M2B ELF loader",
    )

    teardowns = re.findall(
        r"FORGEFRAME: m2a process teardown pid=([0-9]+) freed-frames=([0-9]+) "
        r"user-frames=([0-9]+) kernel-stack-frames=4 table-frames=([0-9]+) "
        r"failed=([0-9]+) frames-free=([0-9]+)",
        text,
    )
    checks.ok(
        len(teardowns) == 1 + len(EXPECTED_NAMES)
        and all(int(row[1]) > 0 and int(row[4]) == 0 for row in teardowns),
        "every created process tore down and freed frames with failed=0",
    )
    reaps = re.findall(
        r"FORGEFRAME: m2c reap pid=([0-9]+) name=([a-z0-9-]+) reason=orphan "
        r"status=0x([0-9a-f]+) freed-frames=([0-9]+) failed=0 outside-interrupt=yes",
        text,
    )
    checks.ok(
        len(reaps) == len(EXPECTED_NAMES)
        and {int(row[0]) for row in reaps} == set(pids)
        and all(int(row[3]) > 0 for row in reaps),
        "all seven m3a processes were reaped outside interrupt context",
    )

    baseline = search(
        r"FORGEFRAME: m3a gate baseline free-frames=([0-9]+) "
        r"heap-in-use-bytes=([0-9]+) frames-allocated=([0-9]+) max-fds=8 fd-base=3",
        text,
    )
    if baseline is None:
        checks.ok(False, "gate baseline line")
        base_free = base_heap = base_alloc = -1
    else:
        base_free, base_heap, base_alloc = (int(baseline.group(i)) for i in (1, 2, 3))
        checks.ok(
            True,
            f"baseline free-frames={base_free} heap-in-use={base_heap} allocated={base_alloc}",
        )

    # --- Files read whole and in 7-byte chunks -----------------------------
    file_lines = re.findall(
        r"FORGEFRAME: m3a file name=([a-z0-9.]+) whole-bytes=([0-9]+) "
        r"whole-hash=0x([0-9a-f]{16}) chunk-bytes=([0-9]+) "
        r"chunk-hash=0x([0-9a-f]{16}) chunk-size=7",
        text,
    )
    checks.ok(
        [row[0] for row in file_lines] == ["hello.txt", "notes.txt", "data.bin", "empty.txt"],
        f"all four files were read whole and in 7-byte chunks ({len(file_lines)})",
    )
    file_ok = len(file_lines) == len(files)
    for name, whole_bytes, whole_hash, chunk_bytes, chunk_hash in file_lines:
        data = files.get(name)
        if data is None:
            file_ok = False
            continue
        expected_hash = format(fnv1a64(data), "016x")
        file_ok = (
            file_ok
            and int(whole_bytes) == len(data)
            and int(chunk_bytes) == len(data)
            and whole_hash == expected_hash
            and chunk_hash == expected_hash
        )
    checks.ok(
        file_ok,
        "whole and chunked byte counts and FNV-1a 64 hashes match the host files",
    )

    # --- Two processes keep independent offsets ----------------------------
    data = files["data.bin"]
    first_expected = format(fnv1a64(data[:8]), "016x")
    second_expected = format(fnv1a64(data[8:16]), "016x")
    independents = re.findall(
        r"FORGEFRAME: m3a independent tag=([ab]) first-bytes=([0-9]+) "
        r"first-hash=0x([0-9a-f]{16}) second-bytes=([0-9]+) "
        r"second-hash=0x([0-9a-f]{16})",
        text,
    )
    checks.ok(
        sorted(row[0] for row in independents) == ["a", "b"]
        and all(
            row[1] == "8" and row[3] == "8"
            and row[2] == first_expected and row[4] == second_expected
            for row in independents
        ),
        "both independent readers got bytes 0..8 then 8..16 with expected hashes",
    )
    independent_opens = re.findall(
        r'FORGEFRAME: m3d fs open pid=([0-9]+) path="/ram/data\.bin" fd=3 slot=0 size=272 ',
        text,
    )
    expected_readers = {
        pid_by_name.get("independent-a"), pid_by_name.get("independent-b")
    }
    checks.ok(
        None not in expected_readers
        and expected_readers <= {int(row) for row in independent_opens},
        "independent readers opened the same file as fd 3 in their own process tables",
    )

    # --- Documented errors --------------------------------------------------
    errors = search(
        r"FORGEFRAME: m3a errors empty=-1 long=-1 utf8=-1 dotdot=0 missing=-5 "
        r"not-absolute=-5 nul=-1 badptr-open=-2 badptr-read=-2 badfd=-1 "
        r"close-badfd=-1 close=0 read-closed=-1 double-close=-1 write-file=-3 pass=yes",
        text,
    )
    checks.ok(errors is not None, "documented error results returned for every bad request")
    refusal_reasons = [
        "reason=empty ret=-1",
        "reason=too-long len=129 max=128 ret=-1",
        "reason=invalid-utf8 len=2 ret=-1",
        'path="/ram/hello.txt" fd=3 slot=0 size=52 kind=file flags=0x1',
        'path="/missing.txt" reason=not-found ret=-5',
        'path="/hello.txt" reason=not-found ret=-5',
        "reason=nul len=11 ret=-1",
        "reason=bad-pointer detail=unmapped-range ptr=0x0000000000000010 len=1 ret=-2",
        "reason=unmapped-range ptr=0x0000000000000010 len=4 ret=-2",
        "reason=bad-fd fd=999 ret=-1",
        "reason=closed-fd fd=3 ret=-1",
        "reason=read-only-filesystem fd=3 ret=-3",
    ]
    errors_pid = pid_by_name.get("errors")
    error_lines = [
        line for line in text.splitlines()
        if errors_pid is not None and f"pid={errors_pid} " in line
    ]
    joined = "\n".join(error_lines)
    checks.ok(
        all(reason in joined for reason in refusal_reasons)
        and joined.count("m3d fs read refused") >= 3
        and joined.count("reason=bad-fd fd=999 ret=-1") == 2
        and joined.count("reason=closed-fd fd=3 ret=-1") == 2
        and "m3d fs close refused" in joined
        and "m3d fs close pid=" in joined,
        "kernel logged each bad path, pointer, descriptor, dotdot normalization and double close with its result",
    )
    checks.ok(
        errors_pid is not None
        and f"FORGEFRAME: m2a process exit pid={errors_pid} name=errors status=0" in text,
        "errors process returned normally with no kernel fault",
    )

    # --- Full descriptor table ---------------------------------------------
    full = search(
        r"FORGEFRAME: m3a full-table opened=8 ninth=-6 closed=8 pass=yes",
        text,
    )
    full_pid = pid_by_name.get("full-table")
    full_lines = [
        line for line in text.splitlines()
        if full_pid is not None and f"FORGEFRAME: m3d fs open pid={full_pid} " in line
    ]
    full_fds = [
        int(m.group(1))
        for line in full_lines
        for m in [re.search(r'path="/ram/hello\.txt" fd=([0-9]+) slot=[0-9]+ size=52 ', line)]
        if m is not None
    ]
    checks.ok(
        full is not None
        and full_fds == list(range(3, 11))
        and full_pid is not None
        and f'FORGEFRAME: m3d fs open refused pid={full_pid} path="/ram/hello.txt" '
        "reason=fd-table-full ret=-6" in text
        and len(re.findall(rf"FORGEFRAME: m3d fs close pid={full_pid} fd=[0-9]+ ok=yes", text)) == 8,
        "full table accepted fds 3..10, refused the ninth with -6, and closed all eight",
    )

    # --- Open file before fault and before normal exit ---------------------
    fault_pid = pid_by_name.get("fault-open")
    exit_pid = pid_by_name.get("exit-open")
    checks.ok(
        fault_pid is not None
        and f'FORGEFRAME: m3d fs open pid={fault_pid} path="/ram/notes.txt" fd=3 slot=0 size=221 ' in text
        and "FORGEFRAME: m3a fault-open fd=3 ready=yes" in text
        and re.search(
            rf"FORGEFRAME: m2a user fault pid={fault_pid} kind=divide-error "
            r"vector=0 .* reason=divide-error cs=0x0023",
            text,
        ) is not None
        and f"FORGEFRAME: m2a process killed pid={fault_pid} name=fault-open reason=divide-error" in text
        and f"FORGEFRAME: m3a fds-closed pid={fault_pid} open=1 reason=fault" in text,
        "faulting process had its one open file closed automatically",
    )
    checks.ok(
        exit_pid is not None
        and f'FORGEFRAME: m3d fs open pid={exit_pid} path="/ram/notes.txt" fd=3 slot=0 size=221 ' in text
        and "FORGEFRAME: m3a exit-open fd=3 leaving-open=yes" in text
        and f"FORGEFRAME: m2a process exit pid={exit_pid} name=exit-open status=0" in text
        and f"FORGEFRAME: m3a fds-closed pid={exit_pid} open=1 reason=exit" in text,
        "normally exiting process had its one open file closed automatically",
    )
    killed = re.findall(
        r"FORGEFRAME: m2a process killed pid=([0-9]+) name=([a-z0-9-]+) reason=([a-z-]+)",
        text,
    )
    checks.ok(
        [(int(row[0]), row[1], row[2]) for row in killed]
        == [(fault_pid, "fault-open", "divide-error")],
        "only the intended fault-open process was killed",
    )
    closed_lines = re.findall(
        r"FORGEFRAME: m3a fds-closed pid=([0-9]+) open=([0-9]+) reason=(exit|fault)",
        text,
    )
    checks.ok(
        len(closed_lines) == 2
        and all(int(row[1]) > 0 for row in closed_lines),
        "kernel logged automatic descriptor close only for the two open-at-end processes",
    )

    # --- Wave and final no-leak bookkeeping --------------------------------
    waves = re.findall(
        r"FORGEFRAME: m3a wave name=([a-z-]+) free-frames=([0-9]+) "
        r"free-baseline=([0-9]+) free-equal=yes frames-allocated=([0-9]+) "
        r"allocated-baseline=([0-9]+) heap-in-use=([0-9]+) heap-baseline=([0-9]+) "
        r"heap-equal=yes live=0 zombies=0 table-occupied=0 pass=yes",
        text,
    )
    checks.ok(
        [row[0] for row in waves] == EXPECTED_WAVES,
        f"all six gate waves report empty table and no leaks ({len(waves)})",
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
    noleak = search(
        r"FORGEFRAME: m3a NO-LEAK free-frames-before=([0-9]+) "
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
        r"FORGEFRAME: M3A PASS checks=([0-9]+)/([0-9]+) processes=([0-9]+) "
        r"hello=yes read-files=yes independent-offsets=yes errors=yes "
        r"full-table=yes fault-open=no-leak=yes exit-open=yes "
        r"bad-images-refused=([0-9]+) no-leaks=yes max-fds=8 fd-base=3 "
        r"max-path-bytes=64 image-bytes=([0-9]+)",
        text,
    )
    if final is None:
        checks.ok(False, "final M3A PASS summary line")
    else:
        checks.ok(
            int(final.group(1)) == int(final.group(2)) and int(final.group(1)) > 0,
            f"kernel gate checks passed: {final.group(1)}/{final.group(2)}",
        )
        checks.ok(
            int(final.group(3)) == len(EXPECTED_NAMES)
            and int(final.group(4)) == 21
            and int(final.group(5)) == image_bytes,
            f"final summary reports {final.group(3)} processes, 21 bad images and "
            f"image bytes {final.group(5)}",
        )
        checks.ok(
            0 <= pass_pos < boot_complete,
            "M3A PASS appears before BOOT COMPLETE",
        )


def run_gate(args: argparse.Namespace) -> int:
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    try:
        files = load_host_files()
    except OSError as error:
        print(f"error: host RAM files unavailable: {error}", file=sys.stderr)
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
    print(f"M3A gate: read-only RAM filesystem ({args.memory})")
    run = subprocess.run(command)
    if run.returncode != 0:
        print("M3A GATE: FAIL (markers, timeout, exit status, or forbidden line)")
        return 1
    try:
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {args.log}", file=sys.stderr)
        return 2
    checks = Checks()
    print("")
    print("M3A gate assertions")
    check_gate(text, checks, files)
    print("")
    if checks.failures:
        print(f"M3A GATE: FAIL ({checks.failures} failed check(s))")
        return 1
    print(f"M3A GATE: PASS ({args.memory})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=None)
    args = parser.parse_args()
    return run_gate(args)


if __name__ == "__main__":
    sys.exit(main())
