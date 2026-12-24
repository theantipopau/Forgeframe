#!/usr/bin/env python3
"""Milestone 3E exec-from-disk gate.

Gate mode (default):
  * creates a fresh 64 MiB FAT32 scratch image with the M3E staging directory
    merged into /disk/bin (two valid user ELFs, readme.txt, nine M2B
    malformed ELF fixtures and a 262145-byte oversize ELF),
  * boots `m3e-gate-test` at the requested memory size and requires QEMU exit
    status 71 (0x23), checks every log contract, refusal reason and no-leak
    equality.

Shell mode (--shell-image, normally with --skip-gate and --timestamps):
  * creates another fresh scratch image with the same /disk/bin files,
  * boots the normal image and drives the real shell over COM1: ls /disk/bin,
    args alpha beta exit=7, max argc 8, readfile success/missing, missing
    command, cwd-independent lookup after cd /disk/bin, crashing disk program
    (child killed, shell survives, no supervisor restart), and baseline mem
    equality.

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
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m3b_test  # noqa: E402
import m3c_test  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 71  # (0x23 << 1) | 1
SCRATCH_BYTES = 64 * 1024 * 1024
FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("m3e-disk")
README_BYTES = b"forgeframe m3e readme payload"
OVERSIZE_BYTES = 262145
MALFORMED = [
    ("bad-magic.elf", "bad-magic"),
    ("bad-class.elf", "bad-class"),
    ("bad-machine.elf", "bad-machine"),
    ("bad-type-pie.elf", "bad-type"),
    ("file-too-small.elf", "file-too-small"),
    ("segment-wx.elf", "segment-wx"),
    ("pt-dynamic.elf", "pt-dynamic"),
    ("segment-overlaps-stack.elf", "overlaps-user-stack"),
    ("segment-overlaps-arg.elf", "overlaps-user-stack"),
]
KERNEL_ENTRY_MARKER = "FORGEFRAME: kernel entry"
SHELL_READY_MARKER = "FORGEFRAME: m3b shell ready"


class Checks:
    def __init__(self) -> None:
        self.failures = 0
        self.passed = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if condition:
            self.passed += 1
        else:
            self.failures += 1


def read_log(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            return handle.read()
    except OSError:
        return ""


def fnv1a64(data: bytes) -> int:
    value = 0xCBF29CE484222325
    for byte in data:
        value = ((value ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def verify_staging() -> None:
    """Verify the staged files against manifest.txt before building the image."""
    bin_dir = os.path.join(STAGE_DIR, "bin")
    manifest_path = os.path.join(STAGE_DIR, "manifest.txt")
    if not os.path.isdir(bin_dir) or not os.path.isfile(manifest_path):
        raise RuntimeError(f"M3E staging is incomplete: {STAGE_DIR}")
    records: dict[str, tuple[int, str, str]] = {}
    with open(manifest_path, "r", encoding="utf-8") as handle:
        for line in handle:
            line = line.rstrip("\n")
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) != 4:
                raise RuntimeError(f"malformed staging manifest line: {line!r}")
            name, size_text, digest, reason = parts
            try:
                size = int(size_text)
            except ValueError as error:
                raise RuntimeError(f"bad manifest size for {name}: {size_text!r}") from error
            records[name] = (size, digest, reason)
    expected = {
        "args": "valid-elf",
        "readfile": "valid-elf",
        "readme.txt": "ok",
        "oversize.elf": "file-too-large",
    }
    expected.update({filename: reason for filename, reason in MALFORMED})
    if set(records) != set(expected):
        raise RuntimeError("M3E staging manifest does not list the expected files")
    if set(os.listdir(bin_dir)) != set(expected):
        raise RuntimeError("M3E staging bin directory does not match the manifest")
    for name, reason in expected.items():
        size, digest, recorded_reason = records[name]
        if recorded_reason != reason:
            raise RuntimeError(f"M3E staging manifest reason mismatch for {name}")
        with open(os.path.join(bin_dir, name), "rb") as handle:
            data = handle.read()
        if len(data) != size:
            raise RuntimeError(f"M3E staged file size mismatch for {name}")
        if f"{fnv1a64(data):016x}" != digest:
            raise RuntimeError(f"M3E staged file hash mismatch for {name}")
        if name == "readme.txt" and data != README_BYTES:
            raise RuntimeError("M3E staged readme.txt content mismatch")
        if name == "oversize.elf" and len(data) != OVERSIZE_BYTES:
            raise RuntimeError("M3E staged oversize.elf length mismatch")


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M3E staging directory missing: {STAGE_DIR}")
    verify_staging()
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    subprocess.run(
        [sys.executable, FAT32_IMAGE, "--out", path, "--add-dir", STAGE_DIR],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


def check_no_faults(text: str, checks: Checks, label: str) -> None:
    checks.ok("FORGEFRAME: PANIC" not in text, f"{label}: no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, f"{label}: no kernel FATAL")
    checks.ok(
        "FORGEFRAME: EXCEPTION!" not in text and "FORGEFRAME: EXCEPTION rip=" not in text,
        f"{label}: no ring-0 exception report",
    )
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"{label}: no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )
    checks.ok("m3e gate failed" not in text, f"{label}: no m3e gate failure line")


def run_gate_boot(args, checks: Checks) -> None:
    print(f"== M3E gate: fresh scratch at {args.scratch} ==")
    generate_scratch(args.scratch)
    log_path = args.log_prefix + "-gate.log"
    status, timed_out, error = m3c_test.run_boot(
        image=args.image,
        memory=args.memory,
        log_path=log_path,
        timeout=args.timeout,
        scratch=args.scratch,
        machine=args.machine,
    )
    text = read_log(log_path)
    checks.ok(
        status == GATE_EXIT and not timed_out,
        f"gate: boot exits with code {GATE_EXIT} (status={status}, timeout={timed_out}, error={error})",
    )
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: kernel entry",
        "FORGEFRAME: BOOT COMPLETE",
        "FORGEFRAME: m3e gate begin",
    ):
        checks.ok(marker in text, f"gate: boot marker present: {marker}")
    check_no_faults(text, checks, "gate")

    baseline = re.search(
        r"FORGEFRAME: m3e gate baseline frames-allocated=(\d+) free-frames=(\d+) "
        r"heap-in-use-bytes=(\d+) mounted=(yes|no) read-only=(yes|no) "
        r"max-argc=(\d+) max-arg-bytes=(\d+) max-file-bytes=(\d+)",
        text,
    )
    checks.ok(
        baseline is not None
        and baseline.group(4) == "yes"
        and baseline.group(5) == "no"
        and baseline.group(6) == "8"
        and baseline.group(7) == "2048"
        and baseline.group(8) == "262144",
        "gate: baseline recorded on a writable mounted disk with documented limits",
    )

    arg_pages = list(
        re.finditer(
            r"FORGEFRAME: m3e arg-page pid=(\d+) base=0x([0-9a-f]+) end=0x([0-9a-f]+) "
            r"perms=r-- user=yes nx=yes guard=0x([0-9a-f]+)\.\.0x([0-9a-f]+) "
            r"guard-present=no magic=FFARGV1 magic-ok=(yes|no) argc=(\d+) frame=0x([0-9a-f]+)",
            text,
        )
    )
    checks.ok(
        len(arg_pages) >= 1
        and all(
            int(m.group(2), 16) == 0x7EE000
            and int(m.group(3), 16) == 0x7EF000
            and int(m.group(4), 16) == 0x7EF000
            and int(m.group(5), 16) == 0x7F0000
            and m.group(6) == "yes"
            for m in arg_pages
        ),
        f"gate: argument page mapped read-only/NX/user below the unmapped stack guard ({len(arg_pages)} spawns)",
    )
    argcs = {int(m.group(7)) for m in arg_pages}
    checks.ok(0 in argcs and 4 in argcs and 8 in argcs, "gate: argument page observed for argc 0, 4 and 8")
    checks.ok(
        any("argc=4 " in line and "live=3 occupied=3 state=ready" in line for line in text.splitlines()),
        "gate: second concurrent disk program spawned while the first was live (live=3)",
    )
    full_table_spawn = re.search(
        r"FORGEFRAME: m3e spawn pid=\d+ parent=\d+ name=disk-program elf=disk\.elf argc=3 "
        r"bytes=\d+ entry=0x[0-9a-f]+ live=(\d+) occupied=8 state=ready",
        text,
    )
    table_full_refusal = re.search(
        r'FORGEFRAME: m3e spawn refused pid=\d+ path="/disk/bin/args" argc=3 reason=table-full ret=-11',
        text,
    )
    # Spawn is synchronous and the children block in yield, but the parent can
    # block on disk reads long enough for earlier children to finish and become
    # zombies. The table is full at 8 occupied slots (live plus zombies), so
    # require occupied=8 on a successful spawn before the refusal.
    checks.ok(
        full_table_spawn is not None
        and table_full_refusal is not None
        and 1 <= int(full_table_spawn.group(1)) <= 8
        and full_table_spawn.start() < table_full_refusal.start(),
        "gate: full process table reached 8 occupied slots before the table-full refusal",
    )

    malformed_ok = True
    for filename, expected_code in MALFORMED:
        path = f"/disk/bin/{filename}"
        pattern = (
            rf'FORGEFRAME: m3e spawn refused pid=\d+ path="{re.escape(path)}" '
            rf"argc=0 reason=elf-refused code={re.escape(expected_code)} ret=-1"
        )
        if re.search(pattern, text) is None:
            malformed_ok = False
        checks.ok(re.search(pattern, text) is not None, f"gate: {filename} refused with {expected_code} (-1)")
    checks.ok(malformed_ok, "gate: all nine /disk/bin malformed ELF fixtures refused with M2B reason codes")
    checks.ok(
        re.search(
            r'FORGEFRAME: m3e spawn refused pid=\d+ path="/disk/ReadMe-Long-File-Name-2026\.txt" '
            r"argc=0 reason=elf-refused code=bad-magic ret=-1",
            text,
        )
        is not None,
        "gate: non-ELF text file refused with M2B reason bad-magic (-1)",
    )
    checks.ok(
        re.search(
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=file-too-large path="/disk/bin/oversize\.elf" '
            r"size=262145 max=262144 ret=-12",
            text,
        )
        is not None,
        "gate: oversize ELF refused before read with file-too-large (-12)",
    )

    path_checks = [
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=empty-path path="" ret=-1',
            "empty path returns -1",
        ),
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=path-too-long path="\?" len=129 max=128 ret=-1',
            "129-byte path returns -1 path-too-long",
        ),
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=bad-path-pointer detail=[a-z-]+ path="\?" '
            r"ptr=0x0000000000000010 len=8 ret=-2",
            "bad path pointer returns -2",
        ),
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=invalid-name path="\?" len=18 ret=-1',
            "invalid path bytes return -1 invalid-name",
        ),
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=not-disk-path path="/ram/hello\.txt" ret=-3',
            "/ram path returns -3 not-disk-path",
        ),
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=not-disk-path path="/" ret=-3',
            "root path returns -3 not-disk-path",
        ),
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=not-found path="/disk/bin/nope" ret=-5',
            "missing file returns -5 not-found",
        ),
        (
            r'FORGEFRAME: m3e spawn refused pid=\d+ reason=is-a-directory path="/disk/bin" ret=-9',
            "directory path returns -9 is-a-directory",
        ),
    ]
    for pattern, description in path_checks:
        checks.ok(re.search(pattern, text) is not None, f"gate: {description}")

    checks.ok(
        re.search(
            r'FORGEFRAME: m3e spawn refused pid=\d+ path="\?" argc=9 reason=argc-too-large max=8 ret=-12',
            text,
        )
        is not None,
        "gate: argc 9 returns -12",
    )
    checks.ok(
        len(re.findall(r'FORGEFRAME: m3e spawn refused pid=\d+ path="\?" argc=1 reason=bad-argument-pointer ret=-2', text)) >= 2,
        "gate: bad argv array pointer and bad argument string pointer both return -2",
    )
    checks.ok(
        re.search(
            r'FORGEFRAME: m3e spawn refused pid=\d+ path="\?" argc=1 reason=arg-too-large ret=-12',
            text,
        )
        is not None,
        "gate: 2048-byte unterminated argument returns -12",
    )
    checks.ok(
        re.search(
            r'FORGEFRAME: m3e spawn refused pid=\d+ path="/disk/bin/args" argc=3 reason=table-full ret=-11',
            text,
        )
        is not None,
        "gate: ninth live process refused with table-full (-11)",
    )
    checks.ok(
        "FORGEFRAME: m3e user table children=7 eighth-ret=-11 pass=yes" in text,
        "gate: user driver observed full table and reaped all seven children",
    )

    for wave in ("errors", "args", "read", "concurrent", "crash"):
        checks.ok(
            re.search(
                rf"FORGEFRAME: m3e wave name={wave} free-frames=\d+ free-baseline=\d+ free-equal=yes "
                rf"frames-allocated=\d+ allocated-baseline=\d+ heap-in-use=\d+ heap-baseline=\d+ "
                rf"heap-equal=yes live=0 zombies=0 table-occupied=0 pass=yes",
                text,
            )
            is not None,
            f"gate: wave {wave} returned frames and heap to baseline",
        )

    user_waves = [
        "FORGEFRAME: m3e user wave=errors malformed=9 paths=yes pointers=yes limits=yes table-full=yes pass=yes",
        "FORGEFRAME: m3e user wave=args status7=yes status6=yes argc0=yes max8=yes pass=yes",
        "FORGEFRAME: m3e user wave=read file=readme.txt ok=yes missing-exit=3 pass=yes",
        "FORGEFRAME: m3e user wave=concurrent programs=2 both-finished=yes pass=yes",
        "FORGEFRAME: m3e user wave=crash child-status=0x4000000000000007 parent-survived=yes pass=yes",
    ]
    for line in user_waves:
        checks.ok(line in text, f"gate: user driver line present: {line.split('wave=')[1]}")

    args_lines = [
        "FORGEFRAME: m3e user args argc=4 argv=args alpha beta exit=7",
        "FORGEFRAME: m3e user args argc=2 argv=args exit=6",
        "FORGEFRAME: m3e user args argc=8 argv=args one two three four five six exit=5",
        "FORGEFRAME: m3e user args argc=4 argv=args one yield=5000 exit=4",
        "FORGEFRAME: m3e user args argc=4 argv=args two yield=5000 exit=5",
        "FORGEFRAME: m3e user args argc=2 argv=args crash",
    ]
    for line in args_lines:
        checks.ok(line in text, f"gate: disk program printed arguments: {line.split('argv=')[1]}")
    checks.ok(
        "FORGEFRAME: m3e user args argc=0 argv=\r\n" in text
        or "FORGEFRAME: m3e user args argc=0 argv=\n" in text,
        "gate: argc 0 disk program printed argc=0",
    )
    read_line = (
        "FORGEFRAME: m3e user readfile path=/disk/bin/readme.txt bytes=29 "
        "data=forgeframe m3e readme payload"
    )
    checks.ok(read_line in text, "gate: readfile program printed the named file contents")
    checks.ok(
        "FORGEFRAME: m3e user readfile path=/disk/bin/missing.txt open-code=-5 exit=3" in text,
        "gate: readfile program reported open error -5 and exited 3",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m2a process killed pid=\d+ name=disk-program reason=divide-error", text)
        is not None,
        "gate: crashing disk program killed with divide-error",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m3e user check crash-child pid=\d+ status=0x4000000000000007 "
            r"expected=0x4000000000000007 pass=yes",
            text,
        )
        is not None
        and re.search(
            r"FORGEFRAME: m3e user check crash-follow pid=\d+ status=4 expected=4 pass=yes",
            text,
        )
        is not None,
        "gate: parent survived the crashing child and reaped a following disk program",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m3e user concurrent child1=\d+ child2=\d+ status1=4 status2=5 both-live=yes pass=yes",
            text,
        )
        is not None,
        "gate: two concurrent disk programs both completed with their exit statuses",
    )

    final_leak = re.search(
        r"FORGEFRAME: m3e NO-LEAK .* free-frames-equal=yes .* heap-in-use-equal=yes "
        r"table-occupied=0 live=0 zombies=0 pass=yes",
        text,
    )
    checks.ok(final_leak is not None, "gate: final frames/heap/table back to baseline")
    summary = re.search(
        r"FORGEFRAME: M3E PASS checks=(\d+)/(\d+) waves=(\d+) arg-page=0x0*7ee000\.\.0x0*7ef000 "
        r"max-argc=8 max-arg-bytes=2048 max-file-bytes=262144 .*no-leaks=yes",
        text,
    )
    checks.ok(
        summary is not None
        and int(summary.group(1)) == int(summary.group(2))
        and int(summary.group(1)) >= 24
        and summary.group(3) == "5",
        "gate: kernel PASS summary checks=N/N waves=5 and no-leaks=yes",
    )
    checks.ok(
        "FORGEFRAME: m3e gate exit via port 0xf4 code=0x23" in text,
        "gate: kernel exited through the QEMU exit device with code 0x23",
    )


def parse_markers(text: str) -> tuple[float | None, float | None]:
    entry = None
    ready = None
    for line in text.splitlines():
        if not line or line.startswith("#") or "\t" not in line:
            continue
        parts = line.split("\t", 1)
        try:
            value = float(parts[0])
        except ValueError:
            continue
        key = parts[1].strip()
        if key == KERNEL_ENTRY_MARKER:
            entry = value
        elif key == SHELL_READY_MARKER:
            ready = value
    return entry, ready


def run_shell_checks(args, checks: Checks) -> None:
    print(f"== M3E normal-build shell gate: fresh scratch at {args.scratch} ==")
    generate_scratch(args.scratch)
    log_path = args.log_prefix + "-shell.log"
    guest = m3b_test.Guest(
        args.shell_image,
        "256M",
        min(args.timeout, 120.0),
        log_path,
        virtio_disk=args.scratch,
    )
    transcript: list[tuple[str, str]] = []
    baseline_mem = None
    try:
        guest.wait_prompt(timeout=45.0)

        def run(command: str) -> str:
            output = guest.run_command(command, timeout=min(args.timeout, 30.0))
            transcript.append((command, output))
            return output

        baseline_mem = m3b_test.parse_mem(run("mem"))
        checks.ok(baseline_mem is not None, "shell: baseline mem parsed")
        ls_out = run("ls /disk/bin")
        checks.ok(
            all(
                name in ls_out
                for name in (
                    "args",
                    "readfile",
                    "readme.txt",
                    "bad-magic.elf",
                    "oversize.elf",
                    "segment-overlaps-stack.elf",
                    "segment-overlaps-arg.elf",
                )
            ),
            "shell: ls /disk/bin lists the staged disk programs and fixtures",
        )
        args_out = run("args alpha beta exit=7")
        checks.ok(
            "FORGEFRAME: m3e user args argc=4 argv=args alpha beta exit=7" in args_out,
            "shell: args alpha beta exit=7 printed arguments",
        )
        checks.ok("exit status 7" in args_out, "shell: args exit status 7 printed")
        yield_out = run("args yield=5 exit=6")
        checks.ok(
            "FORGEFRAME: m3e user args argc=3 argv=args yield=5 exit=6" in yield_out
            and "exit status 6" in yield_out,
            "shell: args yield=5 exit=6 printed arguments and exit status 6",
        )
        max_out = run("args one two three four five six exit=5")
        checks.ok(
            "FORGEFRAME: m3e user args argc=8 argv=args one two three four five six exit=5" in max_out
            and "exit status 5" in max_out,
            "shell: max 8 tokens/argv passed to disk program, exit status 5 printed",
        )
        read_out = run("readfile /disk/bin/readme.txt")
        checks.ok(
            "FORGEFRAME: m3e user readfile path=/disk/bin/readme.txt bytes=29 "
            "data=forgeframe m3e readme payload" in read_out,
            "shell: readfile /disk/bin/readme.txt printed the file contents",
        )
        checks.ok("exit status" not in read_out, "shell: zero exit status is not printed")
        missing_out = run("readfile /disk/bin/missing.txt")
        checks.ok(
            "open-code=-5 exit=3" in missing_out and "exit status 3" in missing_out,
            "shell: readfile missing file printed error -5, child exited 3 and status was printed",
        )
        noarg_out = run("readfile")
        checks.ok(
            "error=missing-arg" in noarg_out and "exit status 2" in noarg_out,
            "shell: readfile without an argument exited 2 and status was printed",
        )
        unknown_out = run("nosuchprog")
        checks.ok(
            "error: unknown command: nosuchprog (error -5)" in unknown_out,
            "shell: missing /disk/bin name prints unknown command and error -5",
        )
        parent_out = run("../args")
        checks.ok(
            "error: invalid command name: ../args" in parent_out
            and "FORGEFRAME: m3e spawn" not in parent_out,
            "shell: parent-directory command component is refused before spawn",
        )
        cd_out = run("cd /disk/bin")
        checks.ok("error" not in cd_out, "shell: cd /disk/bin succeeded")
        cwd_out = run("args cwd-ok exit=4")
        checks.ok(
            "FORGEFRAME: m3e user args argc=3 argv=args cwd-ok exit=4" in cwd_out
            and "exit status 4" in cwd_out,
            "shell: /disk/bin lookup is independent of cwd after cd /disk/bin",
        )
        run("cd /")
        crash_out = run("args crash")
        checks.ok(
            "killed: divide-error" in crash_out and "exit status" not in crash_out,
            "shell: crashing disk program printed killed: divide-error (no hex exit status)",
        )
        follow_out = run("args after-crash exit=4")
        checks.ok(
            "FORGEFRAME: m3e user args argc=3 argv=args after-crash exit=4" in follow_out
            and "exit status 4" in follow_out,
            "shell: shell survived the crashing disk program and ran another one",
        )
        uptime_out = run("uptime")
        checks.ok("shell-restarts=0" in uptime_out, "shell: supervisor recorded 0 restarts after child crash")
        after_mem = m3b_test.parse_mem(run("mem"))
        checks.ok(
            baseline_mem is not None
            and after_mem is not None
            and after_mem[0] == baseline_mem[0]
            and after_mem[1] == baseline_mem[1]
            and after_mem[2] == baseline_mem[2]
            and after_mem[3] == baseline_mem[3],
            f"shell: mem free/allocated/heap equal before and after disk programs (before={baseline_mem}, after={after_mem})",
        )
        if args.timestamps:
            os.makedirs(os.path.dirname(os.path.abspath(args.timestamps)), exist_ok=True)
            with open(args.timestamps, "w", encoding="utf-8", newline="\n") as handle:
                handle.write("# host monotonic seconds from QEMU launch to serial marker\n")
                for marker in (
                    "FORGEFRAME: kernel entry",
                    "FORGEFRAME: m3b shell ready",
                    "forgeframe> ",
                ):
                    if marker in guest.marker_times:
                        handle.write(f"{guest.marker_times[marker]:.6f}\t{marker}\n")
                handle.write("")
            entry, ready = parse_markers(read_log(args.timestamps))
            checks.ok(
                entry is not None and ready is not None and ready >= entry,
                f"shell: kernel-entry-to-shell-ready markers recorded (entry={entry}, ready={ready})",
            )
    except Exception as error:  # noqa: BLE001 - report harness failures as checks
        checks.ok(False, f"shell: harness exception: {error}")
    finally:
        guest.close()
    log_text = read_log(log_path)
    checks.ok(
        "FORGEFRAME: BOOT COMPLETE" in log_text
        and "FORGEFRAME: FATAL" not in log_text
        and "FORGEFRAME: PANIC" not in log_text,
        "shell: normal boot reached the shell without a FATAL/PANIC line",
    )
    checks.ok(
        serial_tail.serial_dropped_count(log_text) == 0,
        f"shell: no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(log_text)})",
    )
    checks.ok(
        "FORGEFRAME: m3b shell launch n=1 " in log_text
        and "FORGEFRAME: m3b shell restart " not in log_text,
        "shell: shell stayed on launch 1 with no supervisor restart",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m2a process killed pid=\d+ name=disk-program reason=divide-error", log_text)
        is not None,
        "shell: log records only the disk child killed with divide-error",
    )

    print("== M3E shell transcript (commands sent over COM1) ==")
    for command, output in transcript:
        if command in (
            "ls /disk/bin",
            "args alpha beta exit=7",
            "args one two three four five six exit=5",
            "readfile /disk/bin/readme.txt",
            "readfile /disk/bin/missing.txt",
            "nosuchprog",
            "args cwd-ok exit=4",
            "args crash",
            "args after-crash exit=4",
            "mem",
            "uptime",
        ):
            cleaned = output.replace("\r\n", "\n").strip()
            print(f"forgeframe> {command}")
            for line in cleaned.splitlines():
                if line.startswith("forgeframe> "):
                    line = line[len("forgeframe> "):]
                if line.strip():
                    print(line)
    if args.timestamps:
        entry, ready = parse_markers(read_log(args.timestamps))
        if entry is not None and ready is not None:
            print(f"kernel-entry-to-shell-ready-seconds={ready - entry:.3f} (host wall marker difference)")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default="q35")
    parser.add_argument("--timeout", type=float, default=240.0)
    parser.add_argument("--scratch", default=os.path.join(ROOT, "build", "m3e-scratch.img"))
    parser.add_argument("--shell-image", default=None)
    parser.add_argument("--skip-gate", action="store_true", help="skip the gate boot (use with --shell-image)")
    parser.add_argument("--timestamps", default=None, help="write shell-ready marker timestamps here")
    args = parser.parse_args()
    checks = Checks()
    os.makedirs(os.path.dirname(os.path.abspath(args.log_prefix)), exist_ok=True)
    try:
        if not args.skip_gate:
            run_gate_boot(args, checks)
        if args.shell_image:
            run_shell_checks(args, checks)
    except Exception as error:  # noqa: BLE001 - environment errors fail the gate cleanly
        print(f"error: {error}", file=sys.stderr)
        return 2
    print("")
    print(
        f"M3E GATE: {'PASS' if checks.failures == 0 else 'FAIL'} "
        f"checks={checks.passed}/{checks.passed + checks.failures} memory={args.memory} machine={args.machine}"
    )
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
