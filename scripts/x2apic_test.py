#!/usr/bin/env python3
"""M1D x2APIC transition gate.

The production disable path must leave x2APIC with **one** write that clears
EXTD and EN together. A two-step clear (EXTD first, EN second) is the illegal
x2APIC-to-xAPIC transition and raises #GP on hardware.

This gate boots a dedicated image with `-cpu max` (the default `qemu64` model
does not report x2APIC):

  * enter: CPUID says x2APIC, the image sets EN and EXTD and reads both back;
  * leave: `cpu::disable_local_apic` runs, and the image reads back EN=0 and
    EXTD=0;
  * exit status 43 means the transition passed.

If the CPU model reports no x2APIC, the image prints `NOT VERIFIED` and exits 45.
That is reported as NOT VERIFIED, never as a pass: the path was not exercised.

Exit status: 0 pass, 3 not verified, 1 fail, 2 usage or environment error.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile

import ovmf
import qemu as qemu_mod

PASS_EXIT = 43  # (0x15 << 1) | 1
UNVERIFIED_EXIT = 45  # (0x16 << 1) | 1

REQUIRED = (
    "FORGEFRAME: BOOT BEGIN",
    "FORGEFRAME: m1c page tables active",
    "FORGEFRAME: M1D X2APIC TEST begin",
)


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", default="build/logs/x2apic.log")
    parser.add_argument("--cpu", default="max", help="QEMU CPU model (default: %(default)s)")
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument("--qemu")
    parser.add_argument("--ovmf-code")
    parser.add_argument("--ovmf-vars")
    args = parser.parse_args()

    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2

    os.makedirs(os.path.dirname(os.path.abspath(args.log)), exist_ok=True)
    with open(args.log, "wb"):
        pass

    temp_dir = tempfile.mkdtemp(prefix="forgeframe-x2apic-")
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    ovmf.prepare_vars(ovmf.find_vars(args.ovmf_vars), vars_path)

    command = [
        qemu_mod.find_qemu(args.qemu),
        *qemu_mod.guest_arguments(
            image=args.image,
            ovmf_code=ovmf.find_code(args.ovmf_code),
            ovmf_vars=vars_path,
            serial_path=args.log,
            test_exit=True,
            memory="256M",
            cpu=args.cpu,
            rtc_base=qemu_mod.GATE_RTC_BASE,
        ),
    ]

    print("x2APIC transition test")
    print(f"  cpu     {args.cpu}")
    print(f"  image   {args.image}")
    print(f"  log     {args.log}")

    process = subprocess.Popen(
        command,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    try:
        exit_code = process.wait(timeout=args.timeout)
        timed_out = False
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()
        exit_code = None
        timed_out = True
    shutil.rmtree(temp_dir, ignore_errors=True)

    with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
        text = handle.read()

    missing = [marker for marker in REQUIRED if marker not in text]
    print(f"  exit    {exit_code}{' (timeout)' if timed_out else ''}")
    for marker in REQUIRED:
        print(f"  [{'ok' if marker in text else 'MISSING':7}] {marker}")

    if timed_out or missing:
        print("")
        print("X2APIC: FAIL (the image did not reach its result)")
        return 1

    if exit_code == PASS_EXIT and "FORGEFRAME: M1D X2APIC PASS" in text:
        entered = "FORGEFRAME: M1D X2APIC entered extd=yes en=yes" in text
        cleared = "FORGEFRAME: M1D X2APIC after-disable extd=no en=no" in text
        print(f"  [{'ok' if entered else 'FAIL':4}] x2APIC mode entered (EXTD=1, EN=1)")
        print(f"  [{'ok' if cleared else 'FAIL':4}] one write left x2APIC disabled (EXTD=0, EN=0)")
        if entered and cleared:
            print("")
            print("X2APIC: PASS (x2apic-to-disabled in one write)")
            return 0
        print("")
        print("X2APIC: FAIL (the read-backs do not match the log claim)")
        return 1

    if exit_code == UNVERIFIED_EXIT and "NOT VERIFIED" in text:
        print("  [note] the CPU model reports no x2APIC, so the path was not run")
        print("")
        print("X2APIC: NOT VERIFIED (no x2APIC on this CPU model)")
        return 3

    print("")
    print("X2APIC: FAIL (unexpected exit status)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
