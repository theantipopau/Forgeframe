#!/usr/bin/env python3
"""Headless boot smoke test for Forgeframe OS.

Runs QEMU with OVMF, captures COM1 to a log file, and enforces a hard timeout.
The test passes only when all of these hold:

  * every required marker appears in the serial log,
  * no forbidden marker appears (panic, fatal),
  * QEMU exits by itself with the expected status, which only happens because
    the kernel asked the test-only `isa-debug-exit` device to stop the VM.

A VM that still runs at the timeout is a failure, not a pass. A VM that exits
early without the markers is a failure. This is what makes the negative control
in scripts/test.sh meaningful: point it at a marker that does not exist and the
harness must fail even though the boot itself reached the kernel.

Exit status: 0 pass, 1 fail, 2 usage or environment error.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import time

import ovmf
import qemu as qemu_mod
import serial_tail

DEFAULT_EXPECT = (
    "FORGEFRAME: BOOT BEGIN",
    "FORGEFRAME: kernel entry",
    "FORGEFRAME: memmap entries=",
    "FORGEFRAME: memmap usable=",
    "FORGEFRAME: BOOT COMPLETE",
)

FORBIDDEN = (
    "FORGEFRAME: PANIC",
    "FORGEFRAME: FATAL",
)

# The normal boot writes 0x10 to the isa-debug-exit port; QEMU exits with
# (value << 1) | 1 = 33. An exception test writes 0x11 and exits with 35, so
# `--exit-code` lets one harness check both without confusing the two paths.
EXPECTED_EXIT_CODE = 33


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", default="build/logs/smoke.log")
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument(
        "--exit-code",
        type=int,
        default=EXPECTED_EXIT_CODE,
        help="QEMU exit status the kernel must request (default: 33 = normal boot)",
    )
    parser.add_argument("--expect", action="append", default=[])
    parser.add_argument("--forbid", action="append", default=[])
    parser.add_argument("--qemu")
    parser.add_argument("--ovmf-code")
    parser.add_argument("--ovmf-vars")
    parser.add_argument("--accel", default="tcg", choices=("tcg", "whpx"))
    parser.add_argument(
        "--memory", default=qemu_mod.MEMORY, help="guest RAM (default: %(default)s)"
    )
    parser.add_argument("--keep-vars", action="store_true", help="keep the temporary OVMF vars file")
    parser.add_argument(
        "--timestamps",
        help="write approximate first-seen host times of expected markers to this file",
    )
    args = parser.parse_args()

    qemu_path = qemu_mod.find_qemu(args.qemu)
    ovmf_code = ovmf.find_code(args.ovmf_code)
    ovmf_vars = ovmf.find_vars(args.ovmf_vars)
    expect = args.expect or list(DEFAULT_EXPECT)
    forbid = list(FORBIDDEN) + args.forbid

    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2

    log_dir = os.path.dirname(os.path.abspath(args.log))
    os.makedirs(log_dir, exist_ok=True)
    # Start from an empty log so a stale pass cannot be reused.
    with open(args.log, "wb"):
        pass

    temp_dir = tempfile.mkdtemp(prefix="forgeframe-smoke-")
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    vars_size = ovmf.prepare_vars(ovmf_vars, vars_path)

    command = [
        qemu_path,
        *qemu_mod.guest_arguments(
            image=args.image,
            ovmf_code=ovmf_code,
            ovmf_vars=vars_path,
            accel=args.accel,
            serial_path=args.log,
            test_exit=True,
            memory=args.memory,
            rtc_base=qemu_mod.GATE_RTC_BASE,
        ),
    ]

    print("smoke test")
    print(f"  guest   {qemu_mod.MACHINE}, {args.memory} RAM, {qemu_mod.SMP} vCPU")
    print(f"  qemu    {qemu_path}")
    print(f"  ovmf    {ovmf_code}")
    print(f"  nvram   {ovmf_vars} -> {vars_size} bytes")
    print(f"  image   {args.image}")
    print(f"  log     {args.log}")
    print(f"  timeout {args.timeout:.0f}s")
    print(f"  expect  {len(expect)} marker(s), exit status {args.exit_code}")
    if args.timestamps:
        print(f"  stamps  {args.timestamps}")

    # QEMU's own diagnostics go to a file: a full pipe could stall the VM, and
    # these lines are the first thing to look at when the guest never boots.
    stderr_path = os.path.join(temp_dir, "qemu-stderr.txt")
    stderr_handle = open(stderr_path, "w", encoding="utf-8", errors="replace")

    process = subprocess.Popen(
        command,
        stdout=subprocess.DEVNULL,
        stderr=stderr_handle,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )

    tail = serial_tail.SerialTail(args.log)
    started = time.monotonic()
    deadline = started + args.timeout
    seen: set[str] = set()
    seen_at: dict[str, float] = {}
    forbidden_hit: list[str] = []
    timed_out = False

    latest_text = ""

    def scan() -> None:
        nonlocal latest_text
        text = tail.snapshot().decode("utf-8", errors="replace")
        latest_text = text
        now = time.monotonic() - started
        for marker in expect:
            if marker in text:
                seen.add(marker)
                if marker not in seen_at:
                    seen_at[marker] = now
        for marker in forbid:
            if marker in text and marker not in forbidden_hit:
                forbidden_hit.append(marker)

    while True:
        scan()
        if forbidden_hit:
            # Let the complete forbidden line reach the serial log before the
            # harness stops QEMU. Killing on the first prefix bytes truncates
            # evidence such as the trailing explanation of a negative control.
            if any(
                latest_text.find(marker, 0) != -1
                and chr(10) in latest_text[latest_text.find(marker, 0):]
                for marker in forbidden_hit
            ):
                break
        if process.poll() is not None:
            scan()
            break
        if time.monotonic() > deadline:
            timed_out = True
            break
        time.sleep(0.05)

    elapsed = time.monotonic() - started
    exit_code = process.poll()
    if exit_code is None:
        process.kill()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass
        exit_code = process.poll()

    tail.stop()
    scan()
    stderr_handle.close()
    if args.timestamps:
        stamp_dir = os.path.dirname(os.path.abspath(args.timestamps))
        os.makedirs(stamp_dir, exist_ok=True)
        with open(args.timestamps, "w", encoding="utf-8") as handle:
            handle.write("# approximate host wall time from QEMU launch, in seconds\n")
            handle.write("# host poll interval 50 ms; includes OVMF boot; QEMU TCG\n")
            handle.write("# seconds\tmarker\n")
            for marker in expect:
                if marker in seen_at:
                    handle.write(f"{seen_at[marker]:.3f}\t{marker}\n")
    try:
        with open(stderr_path, "r", encoding="utf-8", errors="replace") as handle:
            qemu_stderr = handle.read().strip()
    except FileNotFoundError:
        qemu_stderr = ""

    print("")
    if exit_code == args.exit_code:
        print(f"  qemu exit status {exit_code} (kernel requested the test exit)")
    else:
        print(f"  qemu exit status {exit_code}")
    print(f"  wall time {elapsed:.1f}s (includes QEMU start and OVMF boot)")
    dropped = serial_tail.serial_dropped_count(latest_text)
    print(f"  serial dropped bytes {dropped if dropped is not None else 'unknown'}")

    passed = True
    for marker in expect:
        status = "found" if marker in seen else "MISSING"
        if marker not in seen:
            passed = False
        print(f"  [{status:7}] {marker}")
    for marker in forbidden_hit:
        passed = False
        print(f"  [FORBIDDEN] {marker}")
    if dropped is not None and dropped > 0:
        passed = False
        print(f"  [DROPPED] serial dropped bytes={dropped}")

    if timed_out:
        passed = False
        print(f"  [TIMEOUT] no clean exit within {args.timeout:.0f}s")
    if exit_code != args.exit_code and not timed_out:
        passed = False
        print(f"  [BAD EXIT] expected {args.exit_code}, got {exit_code}")

    if not passed and qemu_stderr:
        print("")
        print("--- qemu stderr ---")
        for line in qemu_stderr.splitlines()[-10:]:
            print(line)
        print("--- end of qemu stderr ---")

    if not passed:
        print("")
        print("--- serial log tail ---")
        try:
            with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
                lines = handle.read().splitlines()
            for line in lines[-40:]:
                print(line)
        except FileNotFoundError:
            print("(no log file was created)")
        print("--- end of log ---")
        print("RESULT: FAIL")
        if not args.keep_vars:
            shutil.rmtree(temp_dir, ignore_errors=True)
        return 1

    if not args.keep_vars:
        shutil.rmtree(temp_dir, ignore_errors=True)
    print("RESULT: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
