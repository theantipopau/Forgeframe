#!/usr/bin/env python3
"""Dedicated serial dropped-byte counter gate.

Boots the `serial-drop-test` normal shell image. At boot the kernel forces three
transmit waits to time out through the real bounded `serial::write_byte` path,
so exactly three bytes are dropped. This gate checks that the forced drops:
  * are reported by the boot probe line (`forced=3 delta=3`),
  * appear in the BOOT COMPLETE resource line as `serial-dropped=3`,
  * reach user space through `SYS_SYSINFO` (the shell `mem` command prints
    `serial-dropped=3`), and
  * no later normal output drops more bytes (the final count is still 3).
All other gates require `serial-dropped=0`; this is the only gate that allows a
non-zero count.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m3b_test  # noqa: E402
import serial_tail  # noqa: E402


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=90.0)
    args = parser.parse_args()
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    os.makedirs(os.path.dirname(os.path.abspath(args.log)), exist_ok=True)
    checks = m3b_test.Checks()
    guest = None
    try:
        guest = m3b_test.Guest(args.image, args.memory, args.timeout, args.log)
        guest.wait_prompt(timeout=45.0)
        mem_out = guest.run_command("mem")
        checks.ok(
            "serial-dropped=3" in mem_out,
            "sysinfo reports serial-dropped=3 through the shell mem command",
        )
        guest.pump(0)
    finally:
        if guest is not None:
            guest.close()
    log = ""
    if os.path.exists(args.log):
        with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
            log = handle.read()
    probe = re.search(
        r"FORGEFRAME: serial drop probe forced=3 dropped-before=(\d+) dropped-after=(\d+) delta=(\d+)",
        log,
    )
    checks.ok(
        probe is not None
        and int(probe.group(1)) == 0
        and int(probe.group(2)) == 3
        and int(probe.group(3)) == 3,
        f"boot probe forced 3 drops and counted 3 (got {probe.groups() if probe else None})",
    )
    resource = re.search(
        r"FORGEFRAME: resources at-boot-complete .*serial-dropped=(\d+)",
        log,
    )
    checks.ok(
        resource is not None and int(resource.group(1)) == 3,
        f"BOOT COMPLETE resource line reports serial-dropped=3 (got {resource.group(1) if resource else None})",
    )
    checks.ok(
        serial_tail.serial_dropped_count(log) == 3,
        f"final dropped-byte count stays exactly 3 (got {serial_tail.serial_dropped_count(log)})",
    )
    checks.ok("FORGEFRAME: BOOT COMPLETE" in log, "kernel boot completed")
    checks.ok("FORGEFRAME: FATAL" not in log, "no kernel FATAL line")
    checks.ok("FORGEFRAME: PANIC" not in log, "no kernel PANIC line")
    print(f"  log: {args.log}")
    print(f"  checks: {checks.passed} passed, {checks.failures} failed")
    if checks.failures:
        print("SERIAL DROP GATE: FAIL")
        return 1
    print("SERIAL DROP GATE: PASS (forced 3 drops; probe, resource line and sysinfo all report serial-dropped=3)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
