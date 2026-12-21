#!/usr/bin/env python3
"""Milestone 5A gate: FAT32 unlink without a scan, pipes, stdio and kill.

Boots the dedicated `m5a-gate-test` image at 256 MiB (or another size) with a
fresh 64 MiB FAT32 scratch disk seeded from build/user/m5a-disk and checks the
kernel gate log, the exit code and the scratch image with the independent host
FAT32 checker.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m3c_test  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 89  # (0x2c << 1) | 1
FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("m5a-disk")
SCRATCH_BYTES = 64 * 1024 * 1024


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


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M5A staging directory missing: {STAGE_DIR}")
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    if os.path.exists(path):
        os.remove(path)
    subprocess.run(
        [
            sys.executable,
            FAT32_IMAGE,
            "--minimal",
            "--out",
            path,
            "--add-dir",
            STAGE_DIR,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    size = os.path.getsize(path)
    if size != SCRATCH_BYTES:
        raise RuntimeError(f"scratch image is {size} bytes, expected {SCRATCH_BYTES}")


def read_log(path: str) -> str:
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        return handle.read()


def check_fat32(checks: Checks, scratch: str, log_path: str) -> dict:
    report_path = (
        log_path[:-4] + "-fat32.json" if log_path.endswith(".log") else log_path + "-fat32.json"
    )
    result = subprocess.run(
        [sys.executable, FAT32_CHECK, scratch, "--json", report_path],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    checks.ok(result.returncode == 0, "host FAT32 checker exits 0")
    try:
        with open(report_path, "r", encoding="utf-8") as handle:
            report = json.load(handle)
    except (OSError, ValueError) as error:
        checks.ok(False, f"host FAT32 checker JSON report readable ({error})")
        return {}
    checks.ok(
        report.get("ok") is True and not report.get("issues"),
        f"host FAT32 report ok with no issues (issues={report.get('issues')})",
    )
    checks.ok(report.get("clean_bit") is True, "host FAT32 clean-shutdown bit set")
    checks.ok(report.get("fat_copies_match") is True, "host FAT32 FAT copies match")
    checks.ok(report.get("lost_clusters") == 0, "host FAT32 lost clusters 0")
    checks.ok(
        report.get("fsinfo_free") == report.get("free_clusters"),
        f"host FAT32 FSInfo free ({report.get('fsinfo_free')}) == actual free ({report.get('free_clusters')})",
    )
    entries = {entry["path"]: entry for entry in report.get("entries", [])}
    bench_left = [path for path in entries if path.startswith("bench/")]
    checks.ok(not bench_left, f"all 200 /disk/bench files deleted (left={len(bench_left)})")
    for probe in ("bin/cat", "bin/bigout", "bin/crashout", "bin/killprobe"):
        if probe in entries:
            checks.ok(entries[probe].get("dir") is False, f"probe program {probe} present")
    return report


def bigout_fnv() -> str:
    value = 0xCBF29CE484222325
    for index in range(12288):
        value ^= (index * 31 + 17) & 0xFF
        value = (value * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{value:016x}"


def check_pipes(checks: Checks, text: str) -> None:
    driver = re.search(
        r"FORGEFRAME: m5a user driver checks=(\d+) passed=(\d+) pass=(yes|no)", text
    )
    checks.ok(driver is not None, "driver summary line present")
    if driver is not None:
        checks.ok(
            int(driver.group(1)) >= 11
            and driver.group(1) == driver.group(2)
            and driver.group(3) == "yes",
            f"driver checks all passed ({driver.group(2)}/{driver.group(1)})",
        )

    bigout = re.search(
        r"FORGEFRAME: m5a user bigout bytes=(\d+) fnv=0x([0-9a-f]{16}) "
        r"status=(\d+) match=(yes|no) pass=(yes|no)",
        text,
    )
    checks.ok(bigout is not None, "bigout >10 KiB result line present")
    if bigout is not None:
        checks.ok(
            bigout.group(1) == "12288"
            and bigout.group(2) == bigout_fnv()
            and bigout.group(3) == "0"
            and bigout.group(4) == "yes"
            and bigout.group(5) == "yes",
            f"bigout 12288 bytes, FNV-1a 0x{bigout_fnv()}, status 0, pass",
        )

    echo = re.search(
        r"FORGEFRAME: m5a user echo bytes=(\d+) written=(\d+) match=(yes|no) "
        r"status=(\d+) pass=(yes|no)",
        text,
    )
    checks.ok(echo is not None, "cat echo result line present")
    if echo is not None:
        checks.ok(
            echo.group(1) == "5000"
            and echo.group(2) == "5000"
            and echo.group(3) == "yes"
            and echo.group(4) == "0"
            and echo.group(5) == "yes",
            "cat echoed all 5000 bytes, match=yes, status 0",
        )

    checks.ok(
        re.search(r"FORGEFRAME: m5a user eof ret=0 pass=yes", text) is not None,
        "closed write end gives reader EOF",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a user reader-block written=12 status=0 pass=yes", text
        )
        is not None,
        "blocked reader woken and reaped cleanly",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a user broken-pipe-fast child-status=77 pass=yes", text
        )
        is not None,
        "writer with no readers gets -13 (fast path, exit 77)",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a user broken-pipe-blocked child-status=77 pass=yes", text
        )
        is not None,
        "blocked writer woken with -13 when reader closes (exit 77)",
    )
    crashout = re.search(
        r"FORGEFRAME: m5a user crashout bytes=(\d+) status=(0x[0-9a-f]{16}) pass=(yes|no)",
        text,
    )
    checks.ok(crashout is not None, "crashout result line present")
    if crashout is not None:
        checks.ok(
            crashout.group(1) == "100"
            and crashout.group(2) == "0x4000000000000007"
            and crashout.group(3) == "yes",
            "crashout delivered 100 bytes then divide-error status 0x4000000000000007",
        )
    kill_child = re.search(
        r"FORGEFRAME: m5a user kill-child ret=(-?\d+) status=(0x[0-9a-f]{16}) pass=(yes|no)",
        text,
    )
    checks.ok(kill_child is not None, "kill-child result line present")
    if kill_child is not None:
        checks.ok(
            kill_child.group(1) == "0"
            and kill_child.group(2) == "0x400000000000000d"
            and kill_child.group(3) == "yes",
            "parent kill child ret=0, status killed-by-parent 0x400000000000000d",
        )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a user kill-nonchild self-ret=-3 far-ret=-3 "
            r"probe-status=33 pass=yes",
            text,
        )
        is not None,
        "kill non-child (self, missing pid, child->parent) returns -3",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a user per-process-cap opened=4 extra-ret=-11 pass=yes", text
        )
        is not None,
        "per-process pipe cap (4 pipes / 8 ends) refused with -11",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a user fd-table-full opened=8 ret=-6 pass=yes", text
        )
        is not None,
        "pipe with full fd table refused with -6",
    )

    # Kernel-side blocking, wake and refusal evidence.
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe block pid=\d+ pipe=\d+ role=writer len=\d+ free=0 "
            r"readers=1 state=blocked-pipe-write",
            text,
        )
        is not None,
        "kernel blocked a writer on a full pipe (scheduler state blocked-pipe-write)",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe block pid=\d+ pipe=\d+ role=reader len=\d+ available=0 "
            r"writers=1 state=blocked-pipe-read",
            text,
        )
        is not None,
        "kernel blocked a reader on an empty pipe (scheduler state blocked-pipe-read)",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe write refused pid=\d+ pipe=\d+ reason=broken-pipe ret=-13",
            text,
        )
        is not None,
        "kernel refused write with no readers: ret=-13",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe wake-complete pid=\d+ pipe=\d+ role=writer bytes=0 "
            r"ret=-13 reason=broken-pipe",
            text,
        )
        is not None,
        "kernel woke blocked writer with broken-pipe -13 after reader close",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe eof pid=\d+ pipe=\d+ role=reader bytes=0 ret=0", text
        )
        is not None,
        "kernel logged EOF when every write end closed",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a spawn-stdio pid=\d+ child=\d+ stdin=pipe-read "
            r"stdout=pipe-write stderr=console-out state=ready",
            text,
        )
        is not None,
        "spawn_stdio bound pipe-read stdin and pipe-write stdout",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m2a user fault pid=\d+ kind=divide-error .*reason=divide-error",
            text,
        )
        is not None
        and re.search(
            r"FORGEFRAME: m2a process killed pid=\d+ name=disk-program reason=divide-error",
            text,
        )
        is not None,
        "crashing child recorded divide-error kill reason",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a kill parent=\d+ child=\d+ result=killed "
            r"status=0x400000000000000d reason=killed-by-parent ret=0",
            text,
        )
        is not None,
        "kernel kill logged killed-by-parent status",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a kill refused parent=\d+ target=\d+ reason=not-child ret=-3",
            text,
        )
        is not None,
        "kernel refused non-child kill with -3",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe create refused pid=\d+ reason=per-process-pipe-limit "
            r"open=8 max=8 ret=-11",
            text,
        )
        is not None,
        "kernel logged per-process pipe end limit refusal",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe create refused pid=\d+ reason=fd-table-full "
            r"max-fds=8 ret=-6",
            text,
        )
        is not None,
        "kernel logged fd table full refusal for pipe()",
    )

    pipe_full = re.search(
        r"FORGEFRAME: m5a pipe-full helpers=4 active=(\d+) ends=(\d+) max-pipes=16 "
        r"max-pipe-ends-per-process=8 state=all-blocked",
        text,
    )
    checks.ok(pipe_full is not None, "pipe-full helper wave filled the pipe table")
    if pipe_full is not None:
        checks.ok(
            pipe_full.group(1) == "16" and pipe_full.group(2) == "32",
            "pipe table full: 16 pipes, 32 ends held by 4 blocked helpers",
        )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe create refused pid=\d+ reason=system-pipe-limit "
            r"max-pipes=16 ret=-11",
            text,
        )
        is not None
        and re.search(
            r"FORGEFRAME: m5a user pipe-full ret=-11 expected=-11 pass=yes", text
        )
        is not None,
        "system pipe table full refused cleanly with -11",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a pipe-full-wave refused-process-status=0 "
            r"active-before-terminate=16 released-active=0 released-ends=0 pass=yes",
            text,
        )
        is not None,
        "pipe-full wave released all 16 pipes after helper termination",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: m5a user exit-open pid=\d+ child=\d+ open-pipe-fds=4 "
            r"exit-with-open=yes pass=yes",
            text,
        )
        is not None
        and re.search(
            r"FORGEFRAME: m5a exit-open-wave active=0 ends=0 live=0 zombies=0 pass=yes",
            text,
        )
        is not None,
        "parent exit with open pipes left no pipe or process leaks",
    )

    no_leak = re.search(
        r"FORGEFRAME: m5a NO-LEAK .*pipes-active=(\d+) pipe-ends=(\d+) "
        r"pipes-created=(\d+) pipes-released=(\d+) fat-full-scans=(\d+) pass=(yes|no)",
        text,
    )
    checks.ok(no_leak is not None, "NO-LEAK final pipe and FAT-scan line present")
    if no_leak is not None:
        checks.ok(
            no_leak.group(1) == "0"
            and no_leak.group(2) == "0"
            and no_leak.group(3) == no_leak.group(4)
            and int(no_leak.group(3)) > 0
            and no_leak.group(5) == "1"
            and no_leak.group(6) == "yes",
            f"no pipe leaks (created={no_leak.group(3)} released={no_leak.group(4)}), "
            f"fat-full-scans={no_leak.group(5)} (mount only)",
        )

    summary = re.search(r"FORGEFRAME: M5A PASS checks=(\d+)/(\d+) waves=(\d+)", text)
    checks.ok(summary is not None, "M5A PASS summary present")
    if summary is not None:
        checks.ok(
            summary.group(1) == summary.group(2) and int(summary.group(3)) >= 4,
            f"kernel gate checks {summary.group(1)}/{summary.group(2)}, waves={summary.group(3)}",
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default="q35")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--scratch", required=True)
    args = parser.parse_args()

    checks = Checks()
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    generate_scratch(args.scratch)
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
        f"gate boot exits with code {GATE_EXIT} (status={status}, timeout={timed_out}, error={error})",
    )
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: kernel entry",
        "FORGEFRAME: BOOT COMPLETE",
        "FORGEFRAME: m5a gate begin",
        "FORGEFRAME: m5a gate baseline",
    ):
        checks.ok(marker in text, f"gate marker present: {marker}")
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL")
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )

    clock = re.search(
        r"FORGEFRAME: m5a clock source=(rtc|fixed) valid=(yes|no) .*timezone-minutes=(-?\d+)",
        text,
    )
    checks.ok(clock is not None, "boot logged the M5A RTC wall clock")
    if clock is not None:
        checks.ok(clock.group(1) == "rtc" and clock.group(2) == "yes", "RTC clock source=rtc valid=yes")
        checks.ok(
            int(clock.group(3)) == 600,
            "boot clock used the default +10:00 (Sydney) offset (timezone-minutes=600)",
        )

    bench = re.search(
        r"FORGEFRAME: m5a user fat-bench files=200 deleted=(\d+) failed=(\d+) ticks=(\d+) "
        r"tick-hz=(\d+) started=(\d+) ended=(\d+) pass=(yes|no)",
        text,
    )
    checks.ok(bench is not None, "fat-bench result line present")
    if bench is not None:
        checks.ok(bench.group(1) == "200" and bench.group(2) == "0", "fat-bench deleted all 200 files")
        checks.ok(bench.group(7) == "yes", "fat-bench pass=yes")
        print(
            f"M5A FAT-BENCH files=200 ticks={bench.group(3)} "
            f"tick-hz={bench.group(4)} elapsed-seconds={int(bench.group(3)) / max(1, int(bench.group(4))):.3f}"
        )

    check_pipes(checks, text)

    fsinfo = re.search(
        r"FORGEFRAME: m3d fat unmount clean-bit=set clean-copies=2 fsinfo-free=(\d+) fsinfo-next-free=(\d+)",
        text,
    )
    checks.ok(fsinfo is not None, "clean unmount logged FSInfo free/next values")
    checks.ok("FORGEFRAME: M5A PASS" in text, "M5A PASS summary present")

    report = check_fat32(checks, args.scratch, log_path)
    if fsinfo is not None and report:
        checks.ok(
            int(fsinfo.group(1)) == report.get("free_clusters"),
            f"kernel unmount FSInfo free ({fsinfo.group(1)}) == host actual free ({report.get('free_clusters')})",
        )

    print(
        f"\nM5A GATE: {'PASS' if checks.failures == 0 else 'FAIL'} "
        f"checks={checks.passed}/{checks.passed + checks.failures} memory={args.memory} machine={args.machine}",
        flush=True,
    )
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
