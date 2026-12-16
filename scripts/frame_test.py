#!/usr/bin/env python3
"""Milestone 1B physical-frame allocator gate.

Boots the `m1b-frame-test` image at a chosen RAM size and checks two independent
things:

  1. The counts the kernel printed against a computation made here from the raw
     bootloader memory map. `eligible` is recomputed from the printed USABLE
     ranges (complete 4 KiB frames only), and `reserved` is the intersection of
     the kernel's reservation lines with that set. Nothing is compared with a
     second counter produced by the allocator itself.
  2. The in-kernel test observations: alignment, uniqueness, reserved exclusion,
     a verified HHDM read/write, invalid frees with no state change, count
     recovery and reuse, an unchanged CR3, and the bounded fixture.

A timeout, a reset (wrong exit status), a panic, a missing marker, an accounting
mismatch, or any object range that intersects the host-side free set fails.

Exit status: 0 pass, 1 fail, 2 usage or environment.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

FRAME_EXIT = 37
FRAME_SIZE = 4096

REQUIRED_OBJECTS = (
    "kernel-image",
    "framebuffer",
    "gdt",
    "tss",
    "idt",
    "ist",
    "nmi-ist",
    "boot-stack",
)


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1

    def decimal(self, actual: int | None, expected: int | None, description: str) -> None:
        self.ok(
            actual is not None and actual == expected,
            f"{description}: {actual} (expected {expected})",
        )


def integer(text: str, pattern: str, description: str, checks: Checks, base: int = 10) -> int | None:
    match = re.search(pattern, text)
    if match is None:
        checks.ok(False, f"{description}: not reported")
        return None
    return int(match.group(1), base)


def check_log(path: str) -> int:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except FileNotFoundError:
        print(f"error: no serial log at {path}", file=sys.stderr)
        return 2

    checks = Checks()
    print("")
    print("frame assertions")

    # ---- Raw map, straight from the serial log. ---------------------------
    entries = [
        (kind, int(base, 16), int(end, 16))
        for _index, kind, base, end in re.findall(
            r"FORGEFRAME: memmap \[(\d+)\] ([a-z-]+) 0x([0-9a-f]+)\.\.0x([0-9a-f]+)", text
        )
    ]
    usable = [(base, end) for kind, base, end in entries if kind == "usable"]
    checks.ok(bool(entries), f"raw map parsed ({len(entries)} entries, {len(usable)} usable)")
    if not entries or not usable:
        return finish(checks)

    def eligible(frame: int) -> bool:
        start = frame * FRAME_SIZE
        return any(base <= start and start + FRAME_SIZE <= end for base, end in usable)

    host_end = max(end for _, end in usable) & ~(FRAME_SIZE - 1)
    host_total = host_end // FRAME_SIZE
    host_eligible = {frame for frame in range(host_total) if eligible(frame)}

    # ---- Kernel summary. --------------------------------------------------
    summary = re.search(
        r"FORGEFRAME: frames summary managed=0x0\.\.0x([0-9a-f]+) total=(\d+) "
        r"eligible=(\d+) reserved=(\d+) free=(\d+) unavailable=(\d+) allocated=(\d+) "
        r"consistent=yes",
        text,
    )
    if summary is None:
        checks.ok(False, "kernel summary reported (consistent=yes)")
        return finish(checks)
    (k_end, k_total, k_eligible, k_reserved, k_free, k_unavailable, k_allocated) = (
        int(summary.group(1), 16),
        *(int(summary.group(index)) for index in range(2, 8)),
    )

    reservations = [
        (name, int(base, 16), int(count), int(excluded))
        for name, base, count, excluded in re.findall(
            r"FORGEFRAME: frames reserved object=([a-z-]+) base=0x([0-9a-f]+) "
            r"frames=(\d+) eligible=(\d+) source=explicit",
            text,
        )
    ]
    reserved_frames: set[int] = set()
    for _, base, count, _ in reservations:
        reserved_frames.update(range(base // FRAME_SIZE, base // FRAME_SIZE + count))
    host_reserved = reserved_frames & host_eligible
    host_free = host_eligible - reserved_frames

    # M1C allocates page tables from the free set before the allocator test
    # runs. Every count below is expressed relative to that baseline.
    m1c = re.search(
        r"FORGEFRAME: m1c page-tables frames=(\d+) pages=(\d+) free=(\d+) "
        r"unowned=(\d+) allocated=(yes|no) verified=yes",
        text,
    )
    if m1c is None:
        checks.ok(False, "M1C page tables reported after the switch")
        pt_frames = 0
    else:
        pt_frames = int(m1c.group(1))
        checks.ok(
            int(m1c.group(3)) == 0
            and int(m1c.group(4)) == 0
            and m1c.group(5) == "yes",
            "every page-table frame is allocated, owned, and none free",
        )
    # M1F allocates the 16-frame guarded kernel stack from the same free set
    # after the page tables. The kernel prints every frame; the host checks that
    # all 16 are distinct, aligned, owned, and inside the raw free set.
    stack_prepare = re.search(
        r"FORGEFRAME: m1f kernel stack prepare frames=(\d+) .*"
        r"guard-present=no .* owned=(\d+)",
        text,
    )
    stack_frame_lines = [
        int(value, 16)
        for value in re.findall(
            r"FORGEFRAME: m1f kernel stack frame=\d+ phys=0x([0-9a-f]+) owned=yes",
            text,
        )
    ]
    if stack_prepare is None:
        checks.ok(False, "M1F kernel stack frames reported")
        stack_frames = 0
    else:
        declared = int(stack_prepare.group(1))
        owned = int(stack_prepare.group(2))
        valid = (
            declared == 16
            and owned == 16
            and len(stack_frame_lines) == 16
            and len(set(stack_frame_lines)) == 16
            and all(frame % FRAME_SIZE == 0 for frame in stack_frame_lines)
            and all(frame // FRAME_SIZE in host_free for frame in stack_frame_lines)
        )
        checks.ok(
            declared == 16 and owned == 16,
            f"kernel stack is 16 owned frames (frames={declared} owned={owned})",
        )
        checks.ok(
            len(stack_frame_lines) == 16 and len(set(stack_frame_lines)) == 16,
            f"16 distinct kernel stack frames reported ({len(stack_frame_lines)} lines)",
        )
        checks.ok(
            all(frame % FRAME_SIZE == 0 for frame in stack_frame_lines),
            "every kernel stack frame is page aligned",
        )
        checks.ok(
            all(frame // FRAME_SIZE in host_free for frame in stack_frame_lines),
            "every kernel stack frame comes from the host-side free set",
        )
        stack_frames = declared if valid else 0

    fixed_allocated = pt_frames + stack_frames
    free_after_tables = len(host_free) - fixed_allocated
    checks.ok(free_after_tables >= 0, "page tables and the kernel stack fit in the free set")

    print(
        f"  host: end={host_end:#x} total={host_total} eligible={len(host_eligible)} "
        f"reserved={len(host_reserved)} free={len(host_free)} tables={pt_frames} stack={stack_frames}"
    )
    print(
        f"  kernel: end={k_end:#x} total={k_total} eligible={k_eligible} "
        f"reserved={k_reserved} free={k_free} unavailable={k_unavailable} "
        f"allocated={k_allocated}"
    )

    checks.decimal(k_end, host_end, "managed end matches the raw map")
    checks.decimal(k_total, host_total, "total frames match the raw map")
    checks.decimal(k_eligible, len(host_eligible), "eligible frames match the raw map")
    checks.decimal(k_reserved, len(host_reserved), "reserved frames match the reported reservations")
    checks.decimal(k_free, len(host_free), "free frames match eligible minus reserved")
    checks.decimal(k_unavailable, host_total - len(host_eligible), "unavailable frames match")
    checks.decimal(k_allocated, 0, "nothing allocated after initialisation")
    checks.ok(
        k_eligible == k_reserved + k_free + k_allocated,
        "eligible == reserved + free + allocated",
    )

    # ---- Bitmap placement. ------------------------------------------------
    checks.ok(
        "FORGEFRAME: frames bitmap" in text
        and "hhdm=verified" in text
        and "writable=yes" in text,
        "bitmap placed via a verified writable direct-map alias",
    )
    checks.ok(
        any(name == "bitmap" for name, _, _, _ in reservations),
        "bitmap frames are reserved explicitly",
    )

    # ---- Frame 0 and low memory. -----------------------------------------
    low = next((entry for entry in reservations if entry[0] == "low-memory"), None)
    checks.ok(
        low is not None and low[1] == 0 and low[2] * FRAME_SIZE == 1024 * 1024,
        "frames below 1 MiB are reserved explicitly, starting at frame 0",
    )
    bitmap = next((entry for entry in reservations if entry[0] == "bitmap"), None)
    checks.ok(
        bitmap is not None and bitmap[1] >= 1024 * 1024,
        "bitmap is placed at or above 1 MiB",
    )
    checks.ok(
        all(frame >= 1024 * 1024 // FRAME_SIZE for frame in host_free),
        "no frame below 1 MiB is in the host-side free set",
    )
    if low is not None:
        checks.decimal(
            sum(1 for frame in range(low[2]) if frame in host_eligible),
            low[3],
            "low-memory eligible intersection matches the raw map",
        )
    if reservations:
        checks.ok(
            all(excluded == len([f for f in range(base // FRAME_SIZE, base // FRAME_SIZE + count) if f in host_eligible])
                for _, base, count, excluded in reservations),
            "each reservation reports the host-computed eligible intersection",
        )

    # ---- Protected objects. ----------------------------------------------
    verify_lines = re.findall(
        r"FORGEFRAME: frames verify object=([a-z-]+) base=0x([0-9a-f]+) bytes=(\d+) "
        r"frames=(\d+) map-type=([a-z-]+) map-type-last=([a-z-]+) free=(\d+) "
        r"all-unavailable=(yes|no) source=([a-z]+)",
        text,
    )
    seen_objects = {line[0] for line in verify_lines}
    for name in REQUIRED_OBJECTS:
        checks.ok(name in seen_objects, f"object {name} was verified")
    for name, base_hex, bytes_text, frames_text, _, _, free_text, unavailable, _ in verify_lines:
        base = int(base_hex, 16)
        byte_count = int(bytes_text)
        span = set(range(base // FRAME_SIZE, (base + byte_count - 1) // FRAME_SIZE + 1))
        checks.ok(
            int(free_text) == 0 and unavailable == "yes" and int(frames_text) == len(span),
            f"{name}: no free frame in {len(span)} frame(s)",
        )
        checks.ok(
            not (span & host_free),
            f"{name}: no frame intersects the host-side free set",
        )

    # Page tables are not one contiguous range, so they have their own line.
    tables = re.search(
        r"FORGEFRAME: frames verify object=page-tables tables=(\d+) walked=(\d+) "
        r"free=(\d+) all-unavailable=(yes|no)",
        text,
    )
    if tables is None:
        checks.ok(False, "page tables were verified")
    else:
        checks.ok(int(tables.group(1)) > 0, "at least one page table was walked")
        checks.ok(
            tables.group(1) == tables.group(2),
            "every visited page table was checked",
        )
        checks.ok(
            int(tables.group(3)) == 0 and tables.group(4) == "yes",
            "no page-table frame is free",
        )

    for kind in ("bootloader-reclaimable", "acpi-reclaimable", "acpi-nvs"):
        match = re.search(
            r"FORGEFRAME: frames excluded type=" + kind + r" entries=(\d+) bytes=(\d+) reclaimed=no",
            text,
        )
        host_bytes = sum(end - base for entry, base, end in entries if entry == kind)
        if match is None:
            checks.ok(False, f"excluded {kind} reported")
        else:
            checks.decimal(int(match.group(2)), host_bytes, f"excluded {kind} bytes match the map")
            checks.ok("reclaimed=no" in match.group(0), f"{kind} is not reclaimed")

    # ---- In-kernel observations. -----------------------------------------
    fixture = re.search(r"FORGEFRAME: m1b fixture pass=(\d+)/(\d+)", text)
    if fixture is None:
        checks.ok(False, "fixture result reported")
    else:
        checks.decimal(int(fixture.group(1)), int(fixture.group(2)), "fixture assertions passed")

    sample = re.search(
        r"FORGEFRAME: m1b sample count=(\d+) aligned=(yes|no) unique=(yes|no) "
        r"managed-and-owned=(yes|no) no-reserved=(yes|no) free=(\d+) \(was (\d+)\)",
        text,
    )
    if sample is None:
        checks.ok(False, "allocation sample reported")
    else:
        checks.decimal(int(sample.group(1)), 32, "sample size")
        checks.ok(
            sample.group(2) == "yes"
            and sample.group(3) == "yes"
            and sample.group(4) == "yes"
            and sample.group(5) == "yes",
            "sample is aligned, unique, managed and none reserved",
        )
        checks.decimal(
            int(sample.group(6)) + 32,
            int(sample.group(7)),
            "sample allocation removed exactly 32 free frames",
        )
        checks.decimal(int(sample.group(7)), free_after_tables, "pre-sample free count")

    low_memory = re.search(
        r"FORGEFRAME: m1b low-memory frames=(\d+) free=(\d+) "
        r"frame0-free-refused=(yes|no) frame0-in-sample=(yes|no) pass=(yes|no)",
        text,
    )
    if low_memory is None:
        checks.ok(False, "low-memory exclusion reported")
    else:
        checks.decimal(int(low_memory.group(1)), 256, "low-memory frame count")
        checks.decimal(int(low_memory.group(2)), 0, "no low-memory frame is free")
        checks.ok(
            low_memory.group(3) == "yes"
            and low_memory.group(4) == "no"
            and low_memory.group(5) == "yes",
            "frame 0 is refused and never allocated",
        )

    reentry = re.search(
        r"FORGEFRAME: m1b reentry nested-alloc=blocked nested-stats=blocked "
        r"nested-free=busy nested-query=blocked pass=(yes|no)",
        text,
    )
    checks.ok(
        reentry is not None and reentry.group(1) == "yes",
        "nested allocator access fails closed instead of aliasing",
    )

    checks.ok(
        "FORGEFRAME: m1b hhdm" in text
        and "mapped=yes" in text
        and "writable=yes" in text
        and "write-read-back=yes" in text,
        "HHDM alias verified before the frame was written and read back",
    )

    reserved = re.search(
        r"FORGEFRAME: m1b reserved base=0x([0-9a-f]+) frames=(\d+) free-refused=(\d+) "
        r"in-sample=(\d+) state-unchanged=yes",
        text,
    )
    if reserved is None:
        checks.ok(False, "reserved-frame test reported")
    else:
        checks.decimal(int(reserved.group(3)), int(reserved.group(2)), "every reserved frame refused free")
        checks.decimal(int(reserved.group(4)), 0, "no reserved frame was allocated")
        base_frame = int(reserved.group(1), 16) // FRAME_SIZE
        host_bitmap = next((r for r in reservations if r[0] == "bitmap"), None)
        if host_bitmap is not None:
            checks.decimal(base_frame, host_bitmap[1] // FRAME_SIZE, "reserved base is the bitmap")

    invalid = re.search(
        r"FORGEFRAME: m1b invalid-frees unaligned=(yes|no) out-of-range=(yes|no) "
        r"not-eligible=(yes|no) already-free=(yes|no) reserved=(yes|no) state-unchanged=(yes|no)",
        text,
    )
    if invalid is None:
        checks.ok(False, "invalid-free test reported")
    else:
        checks.ok(
            all(invalid.group(index) == "yes" for index in range(1, 7)),
            "unaligned, out-of-range, not-eligible, already-free and reserved frees are rejected with no state change",
        )

    recovery = re.search(
        r"FORGEFRAME: m1b recovery freed=(\d+) free=(\d+) expected=(\d+) "
        r"reused-first=(yes|no) allocated=(\d+)",
        text,
    )
    if recovery is None:
        checks.ok(False, "recovery test reported")
    else:
        checks.decimal(int(recovery.group(1)), 32, "freed every sample frame")
        checks.decimal(int(recovery.group(3)), free_after_tables, "expected free count")
        checks.decimal(int(recovery.group(2)), free_after_tables, "free count recovered")
        checks.ok(recovery.group(4) == "yes", "the first freed frame is reused")
        checks.decimal(
            int(recovery.group(5)),
            fixed_allocated,
            "only page-table and kernel-stack frames remain allocated",
        )

    cr3 = re.search(
        r"FORGEFRAME: m1b cr3 before=0x([0-9a-f]+) after=0x([0-9a-f]+) unchanged=(yes|no)",
        text,
    )
    boot_cr3 = re.search(r"FORGEFRAME: frames cr3=0x([0-9a-f]+)", text)
    switch = re.search(
        r"FORGEFRAME: m1c cr3 old=0x([0-9a-f]+) new=0x([0-9a-f]+) switching=yes", text
    )
    if cr3 is None or boot_cr3 is None or switch is None:
        checks.ok(False, "CR3 reported before, during, and after the switch")
    else:
        checks.ok(
            cr3.group(1) == cr3.group(2) == switch.group(2) and cr3.group(3) == "yes",
            f"the frame test runs on the switched CR3 0x{cr3.group(1)}",
        )
        checks.ok(
            boot_cr3.group(1) == switch.group(1),
            "the pre-switch CR3 is the one M1B reported",
        )
        checks.ok(
            switch.group(1) != switch.group(2), "CR3 actually changed"
        )
    checks.ok(
        "FORGEFRAME: m1c CR3 SWITCHED" in text
        and "FORGEFRAME: m1c page tables active" in text,
        "the boot switched to kernel page tables and stayed there",
    )

    sweep = re.search(
        r"FORGEFRAME: m1b sweep allocated=(\d+) expected=(\d+) reserved-returned=(\d+) "
        r"frame-zero-returned=(\d+) freed=(\d+) protected=(\d+) free=(\d+) "
        r"expected-free=(\d+) exhausted=(yes|no) pass=(yes|no)",
        text,
    )
    if sweep is None:
        checks.ok(False, "full allocator sweep reported")
    else:
        checks.decimal(int(sweep.group(1)), free_after_tables, "sweep allocated every free frame")
        checks.decimal(int(sweep.group(2)), free_after_tables, "sweep expected free count")
        checks.decimal(int(sweep.group(3)), 0, "sweep never returned a reserved frame")
        checks.decimal(int(sweep.group(4)), 0, "sweep never returned frame 0")
        checks.decimal(int(sweep.group(5)), free_after_tables, "sweep freed every ordinary frame")
        checks.decimal(
            int(sweep.group(6)),
            fixed_allocated,
            "free rejected every page-table and kernel-stack frame as kernel-owned",
        )
        checks.decimal(int(sweep.group(7)), free_after_tables, "sweep recovered the free count")
        checks.ok(sweep.group(9) == "yes" and sweep.group(10) == "yes", "sweep passed")

    accounting = re.search(
        r"FORGEFRAME: m1b accounting eligible=(\d+) reserved=(\d+) free=(\d+) "
        r"allocated=(\d+) consistent=(yes|no)",
        text,
    )
    if accounting is None:
        checks.ok(False, "final accounting reported")
    else:
        checks.decimal(int(accounting.group(1)), k_eligible, "final eligible count")
        checks.decimal(int(accounting.group(2)), k_reserved, "final reserved count")
        checks.decimal(int(accounting.group(3)), free_after_tables, "final free count")
        checks.decimal(
            int(accounting.group(4)),
            fixed_allocated,
            "page-table and kernel-stack frames are the only allocation",
        )
        checks.ok(accounting.group(5) == "yes", "final accounting is consistent")

    checks.ok(
        "FORGEFRAME: m1b exit via port 0xf4 (test image, code 0x12)" in text,
        "test image asked for the frame exit status",
    )
    return finish(checks)


def finish(checks: Checks) -> int:
    print("")
    if checks.failures:
        print(f"FRAME ALLOCATOR: FAIL ({checks.failures} assertion(s))")
        return 1
    print("FRAME ALLOCATOR: PASS")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--image", help="required unless --log-only is given")
    parser.add_argument("--log", required=True)
    parser.add_argument("--memory", default="256M", help="guest RAM (default: 256M)")
    parser.add_argument("--timeout", type=float, default=120.0)
    parser.add_argument(
        "--log-only",
        action="store_true",
        help="check an existing log without booting (not a gate)",
    )
    args = parser.parse_args()

    if args.log_only:
        return check_log(args.log)
    if not args.image:
        print("error: --image is required unless --log-only is given", file=sys.stderr)
        return 2
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2

    print(f"frame gate: {args.memory}")
    command = [
        sys.executable,
        os.path.join(os.path.dirname(os.path.abspath(__file__)), "smoke_test.py"),
        "--image",
        args.image,
        "--log",
        args.log,
        "--timeout",
        str(args.timeout),
        "--memory",
        args.memory,
        "--exit-code",
        str(FRAME_EXIT),
        "--expect",
        "FORGEFRAME: BOOT BEGIN",
        "--expect",
        "FORGEFRAME: BOOT COMPLETE",
        "--expect",
        "FORGEFRAME: frames map validated",
        "--expect",
        "FORGEFRAME: frames summary",
        "--expect",
        "FORGEFRAME: m1c page tables active",
        "--expect",
        "FORGEFRAME: m1b frame-test PASS",
    ]
    run = subprocess.run(command)
    if run.returncode != 0:
        print(f"FRAME ALLOCATOR: FAIL (markers, timeout, reset, or exit status)")
        return 1
    return check_log(args.log)


if __name__ == "__main__":
    sys.exit(main())
