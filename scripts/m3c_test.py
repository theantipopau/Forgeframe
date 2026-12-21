#!/usr/bin/env python3
"""Milestone 3C PCI enumeration and modern virtio-blk gate.

Builds nothing and never writes the boot image. For each --memory size the
harness:
  * creates a fresh, zeroed 4 MiB scratch disk image in a temporary directory,
  * boots `m3c-gate-test` twice with that same scratch disk attached as a
    modern virtio-blk PCI device (cold write/read/compare, then warm reboot
    persistence check),
  * boots once with no virtio-blk device (absent, no fault),
  * checks the real serial logs for MCFG parsing/fixtures, the PCI device
    list, BAR page-walker results, feature negotiation, polled completion,
    bounded DMA errors, user syscall results, teardown, no leaks and the
    PASS summary,
  * verifies the boot image hash is unchanged and that the scratch disk is
    only written by the cold boot.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import ovmf  # noqa: E402
import qemu as qemu_mod  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 65  # (0x20 << 1) | 1
SCRATCH_BYTES = 4 * 1024 * 1024
SCRATCH_SECTORS = SCRATCH_BYTES // 512

MCFG_FIXTURES = [
    ("bad-signature", "mcfg-bad-signature"),
    ("bad-checksum", "mcfg-bad-checksum"),
    ("truncated", "mcfg-truncated"),
    ("bad-length", "mcfg-truncated"),
    ("bad-reserved", "mcfg-bad-reserved"),
    ("misaligned-base", "mcfg-misaligned-base"),
    ("zero-base", "mcfg-bad-base"),
    ("bad-bus-range", "mcfg-bad-bus-range"),
    ("bad-allocation-reserved", "mcfg-bad-allocation-reserved"),
    ("bad-allocation-size", "mcfg-bad-allocation-size"),
    ("no-allocations", "mcfg-no-allocations"),
    ("too-many-allocations", "mcfg-too-many-allocations"),
    ("valid", "ok"),
]


class Checks:
    def __init__(self) -> None:
        self.failures = 0

    def ok(self, condition: bool, description: str) -> None:
        print(f"  [{'ok' if condition else 'FAIL':4}] {description}")
        if not condition:
            self.failures += 1


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run_boot(
    *,
    image: str,
    memory: str,
    log_path: str,
    timeout: float,
    scratch: str | None,
    machine: str | None = None,
    no_reboot: bool = True,
) -> tuple[int | None, bool, str]:
    """Run one QEMU boot to the test-exit device; return (status, timed_out, error)."""
    qemu_path = qemu_mod.find_qemu(None)
    ovmf_code = ovmf.find_code(None)
    ovmf_vars = ovmf.find_vars(None)
    temp_dir = tempfile.mkdtemp(prefix="forgeframe-m3c-ovmf-")
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    stderr_path = os.path.join(temp_dir, "qemu-stderr.txt")
    try:
        ovmf.prepare_vars(ovmf_vars, vars_path)
        command = [
            qemu_path,
            *qemu_mod.guest_arguments(
                image=image,
                ovmf_code=ovmf_code,
                ovmf_vars=vars_path,
                serial_path=log_path,
                test_exit=True,
                memory=memory,
                virtio_blk_disk=scratch,
                machine=machine,
                rtc_base=qemu_mod.GATE_RTC_BASE,
                no_reboot=no_reboot,
            ),
        ]
        with open(stderr_path, "w", encoding="utf-8", errors="replace") as stderr:
            process = subprocess.Popen(
                command,
                stdout=subprocess.DEVNULL,
                stderr=stderr,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            try:
                status = process.wait(timeout=timeout)
                return status, False, ""
            except subprocess.TimeoutExpired:
                process.kill()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    pass
                return process.poll(), True, f"QEMU timed out after {timeout:.0f}s"
    except OSError as error:
        return None, False, str(error)
    finally:
        try:
            with open(stderr_path, "r", encoding="utf-8", errors="replace") as handle:
                stderr_text = handle.read().strip()
        except OSError:
            stderr_text = ""
        if stderr_text and os.environ.get("M3C_SHOW_QEMU_STDERR"):
            print(f"  qemu stderr: {stderr_text}")
        shutil.rmtree(temp_dir, ignore_errors=True)


def read_log(path: str) -> str:
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        return handle.read()


def parse_kv(line: str) -> dict[str, str]:
    return {m.group(1): m.group(2) for m in re.finditer(r"([a-z0-9-]+)=([^ \r\n]+)", line)}


def parse_pci_devices(text: str) -> list[dict[str, str]]:
    devices: list[dict[str, str]] = []
    pattern = re.compile(
        r"FORGEFRAME: m3c pci device address=([0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]) "
        r"vendor=0x([0-9a-f]{4}) device=0x([0-9a-f]{4}) "
        r"subsystem=0x([0-9a-f]{4}):0x([0-9a-f]{4}) class=0x([0-9a-f]{2}) "
        r"subclass=0x([0-9a-f]{2}) prog-if=0x([0-9a-f]{2}) header=0x([0-9a-f]{2}) "
        r"state=(bound|unbound|failed) driver=([a-z0-9-]+) reason=([a-z0-9-]+)"
    )
    for match in pattern.finditer(text):
        devices.append(
            {
                "address": match.group(1),
                "vendor": match.group(2),
                "device": match.group(3),
                "subsystem": f"{match.group(4)}:{match.group(5)}",
                "class": match.group(6),
                "subclass": match.group(7),
                "prog-if": match.group(8),
                "header": match.group(9),
                "state": match.group(10),
                "driver": match.group(11),
                "reason": match.group(12),
            }
        )
    return devices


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
    checks.ok("m3c gate failed" not in text, f"{label}: no m3c gate failure line")


def check_common_boot(text: str, checks: Checks, label: str) -> str:
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: kernel entry",
        "FORGEFRAME: m1c page tables active",
        "FORGEFRAME: m1e interrupts enabled if=yes",
        "FORGEFRAME: INTERRUPT READY",
        "FORGEFRAME: BOOT COMPLETE",
    ):
        checks.ok(marker in text, f"{label}: boot marker present: {marker}")
    check_no_faults(text, checks, label)
    return text


def check_mcfg_and_pci(text: str, checks: Checks, label: str, expect_bound: bool) -> dict:
    mcfg_match = re.search(
        r"FORGEFRAME: m3c acpi mcfg-address=0x([0-9a-f]+) mcfg-length=([0-9]+) "
        r"allocations=([0-9]+) checksums=ok",
        text,
    )
    absent_match = re.search(r"FORGEFRAME: m3c acpi mcfg=absent action=legacy-fallback", text)
    invalid_match = re.search(
        r"FORGEFRAME: m3c acpi mcfg-invalid reason=([a-z0-9-]+) action=legacy-fallback", text
    )
    checks.ok(
        (mcfg_match is not None) ^ (absent_match is not None),
        f"{label}: ACPI MCFG table parsed with checksum or logged absent (no invalid table)",
    )
    checks.ok(invalid_match is None, f"{label}: boot MCFG is not invalid")
    expected_source = "ecam" if mcfg_match is not None else "legacy"

    enumerate_match = re.search(
        r"FORGEFRAME: m3c pci enumerate source=(ecam|legacy) bus-scan=0\.\.255", text
    )
    source = enumerate_match.group(1) if enumerate_match else ""
    checks.ok(
        enumerate_match is not None and source == expected_source,
        f"{label}: PCI enumerate used {expected_source} source (got {source or 'missing'})",
    )
    if expected_source == "ecam":
        ecam_map = re.search(
            r"FORGEFRAME: m3c pci ecam map base=0x[0-9a-f]+ virt=0x[0-9a-f]+ bytes=[0-9]+ "
            r"pages-2m=[0-9]+ segment=[0-9]+ bus-range=[0-9]+\.\.=?[0-9]+ "
            r"pcd=yes pwt=yes nx=yes user=no walker=verified",
            text,
        )
        checks.ok(ecam_map is not None, f"{label}: ECAM window mapped uncached/NX and walker-verified")
    else:
        ecam_unavailable = re.search(
            r"FORGEFRAME: m3c pci ecam-unavailable reason=[a-z0-9-]+ action=legacy-fallback",
            text,
        )
        checks.ok(
            ecam_unavailable is not None or mcfg_match is None,
            f"{label}: unavailable ECAM logged as a legacy fallback",
        )

    devices = parse_pci_devices(text)
    raw_device_lines = re.findall(r"FORGEFRAME: m3c pci device ", text)
    checks.ok(
        len(devices) >= 1 and len(devices) == len(raw_device_lines),
        f"{label}: every PCI device has a vendor/device/class/driver-or-reason log line "
        f"({len(devices)} devices)",
    )
    for device in devices:
        checks.ok(
            len(device["vendor"]) == 4 and len(device["device"]) == 4 and len(device["class"]) == 2,
            f"{label}: device {device['address']} {device['vendor']}:{device['device']} "
            f"class {device['class']}.{device['subclass']} state={device['state']} "
            f"driver={device['driver']} reason={device['reason']}",
        )
    virtio = [
        device for device in devices if device["vendor"] == "1af4" and device["device"] == "1042"
    ]
    if expect_bound:
        checks.ok(
            len(virtio) == 1
            and virtio[0]["state"] == "bound"
            and virtio[0]["driver"] == "virtio-blk"
            and virtio[0]["reason"] == "ok",
            f"{label}: modern virtio-blk (1af4:1042) is bound to the virtio-blk driver",
        )
        others = [d for d in devices if d is not virtio[0]]
        checks.ok(
            all(d["state"] == "unbound" and d["driver"] == "none" and d["reason"] == "no-driver" for d in others),
            f"{label}: all {len(others)} other PCI devices are logged as unbound/no-driver",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m3c mmio device=[0-9a-f:.]{12} bar=[0-5] phys=0x[0-9a-f]+ "
                r"virt=0x[0-9a-f]+ pages=[0-9]+ pcd=yes pwt=yes nx=yes user=no "
                r"uncached=yes verified=yes",
                text,
            )
            is not None,
            f"{label}: BAR mapped in the higher-half MMIO window with PCD/PWT/NX verified by page walk",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m3c pci command address=[0-9a-f:.]{12} "
                r"memory=yes bus-master=yes readback=yes",
                text,
            )
            is not None,
            f"{label}: PCI memory space and bus mastering enabled and read back",
        )
        checks.ok(
            "FORGEFRAME: m3c virtio-blk absent" not in text,
            f"{label}: no absent-device log when virtio-blk is attached",
        )
    else:
        checks.ok(len(virtio) == 0, f"{label}: no modern virtio-blk device is present")
        checks.ok(
            all(d["state"] == "unbound" and d["driver"] == "none" for d in devices),
            f"{label}: with no virtio-blk every logged device is unbound",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m3c virtio-blk absent reason=no-device "
                r"driver=none-first-probe source=(ecam|legacy)",
                text,
            )
            is not None,
            f"{label}: absent virtio-blk is logged at probe without a fault",
        )
        checks.ok(
            "FORGEFRAME: m3c virtio-blk init" not in text
            and "FORGEFRAME: m3c virtio-blk teardown" not in text,
            f"{label}: no driver init or teardown runs when the device is absent",
        )
    return {
        "mcfg_present": mcfg_match is not None,
        "mcfg_allocations": int(mcfg_match.group(3)) if mcfg_match else 0,
        "source": source,
        "devices": devices,
    }


def check_mcfg_fixtures(text: str, checks: Checks, label: str) -> None:
    fixture_lines = re.findall(
        r"FORGEFRAME: m3c mcfg fixture name=([a-z0-9-]+) expected=([a-z0-9-]+) "
        r"actual=([a-z0-9-]+) pass=(yes|no)",
        text,
    )
    checks.ok(
        [(row[0], row[1], row[2]) for row in fixture_lines]
        == [(name, expected, expected) for name, expected in MCFG_FIXTURES]
        and all(row[3] == "yes" for row in fixture_lines),
        f"{label}: all 13 malformed/positive MCFG fixtures parse safely with expected reasons",
    )
    checks.ok(
        "FORGEFRAME: m3c mcfg fixtures passed=13 total=13 all-safe=yes" in text,
        f"{label}: MCFG fixture summary passed=13 total=13",
    )


def check_driver_lifecycle(text: str, checks: Checks, label: str) -> None:
    init_match = re.search(
        r"FORGEFRAME: m3c virtio-blk init address=([0-9a-f:.]{12}) transport=modern-pci "
        r"device-features=0x([0-9a-f]{16}) guest-features=0x([0-9a-f]{16}) "
        r"feature-version-1=yes queue=0 queue-size=([0-9]+) desc=0x([0-9a-f]+) "
        r"avail=0x([0-9a-f]+) used=0x([0-9a-f]+) control=0x([0-9a-f]+) data=0x([0-9a-f]+) "
        r"capacity-sectors=([0-9]+) completion=(msix|intx|polled) polled=(yes|no) "
        r"dma-frames=([0-9]+) owned=yes",
        text,
    )
    checks.ok(init_match is not None, f"{label}: virtio-blk init logged with negotiated features and queue")
    if init_match is not None:
        checks.ok(
            int(init_match.group(2), 16) & (1 << 32) != 0,
            f"{label}: device offers VIRTIO_F_VERSION_1 (bit 32)",
        )
        checks.ok(
            int(init_match.group(3), 16) == 1 << 32,
            f"{label}: guest accepted only VIRTIO_F_VERSION_1 (modern 1.x transport)",
        )
        queue_size = int(init_match.group(4))
        checks.ok(
            4 <= queue_size <= 16 and (queue_size & (queue_size - 1)) == 0,
            f"{label}: one virtqueue with power-of-two queue-size={init_match.group(4)}",
        )
        frame_addresses = {init_match.group(i) for i in range(5, 10)}
        checks.ok(
            len(frame_addresses) == 5 and all(int(addr, 16) != 0 for addr in frame_addresses),
            f"{label}: five distinct driver-owned DMA frame physical addresses recorded",
        )
        checks.ok(
            int(init_match.group(10)) == SCRATCH_SECTORS,
            f"{label}: device capacity {init_match.group(10)} sectors equals scratch disk {SCRATCH_SECTORS}",
        )
        checks.ok(
            (init_match.group(11) == "polled") == (init_match.group(12) == "yes"),
            f"{label}: completion mode and polled flag agree",
        )
        checks.ok(
            init_match.group(11) in ("msix", "intx") and init_match.group(12) == "no",
            f"{label}: virtio-blk completes through MSI-X or INTx interrupts",
        )
        checks.ok(
            int(init_match.group(13)) == 12,
            f"{label}: driver records ownership of 12 DMA frames",
        )
    teardown = re.search(
        r"FORGEFRAME: m3c virtio-blk teardown address=[0-9a-f:.]{12} reset=yes "
        r"device-status=0 frames-freed=([0-9]+) owned-remaining=0 pass=yes",
        text,
    )
    checks.ok(
        teardown is not None and int(teardown.group(1)) == 12,
        f"{label}: teardown resets the device and frees all 12 owned DMA frames",
    )
    errors = re.search(
        r"FORGEFRAME: m3c gate errors zero-length=yes past-end=yes misaligned=yes pass=yes",
        text,
    )
    checks.ok(errors is not None, f"{label}: driver rejects zero-length, past-end and misaligned requests")


def check_noleak_and_summary(
    text: str,
    checks: Checks,
    label: str,
    info: dict,
    *,
    expect_bound: bool,
    expect_cold: bool | None,
) -> None:
    noleak = re.search(
        r"FORGEFRAME: m3c NO-LEAK free-frames-before=([0-9]+) free-frames-after=([0-9]+) "
        r"free-frames-equal=yes frames-allocated-before=([0-9]+) frames-allocated-after=([0-9]+) "
        r"heap-in-use-before=([0-9]+) heap-in-use-after=([0-9]+) heap-in-use-equal=yes "
        r"table-occupied=0 live=0 zombies=0 pass=yes",
        text,
    )
    if noleak is None:
        checks.ok(False, f"{label}: final NO-LEAK line present and clean")
    else:
        values = [int(noleak.group(i)) for i in range(1, 7)]
        checks.ok(
            values[0] == values[1] and values[2] == values[3] and values[4] == values[5],
            f"{label}: free frames {values[0]}, allocated {values[2]}, heap {values[4]} "
            f"return to baseline after driver teardown",
        )
    summary = re.search(
        r"FORGEFRAME: M3C PASS checks=([0-9]+)/([0-9]+) mcfg-fixtures=13/13 "
        r"pci-source=(ecam|legacy) pci-devices=([0-9]+) virtio-blk=(bound|absent) "
        r"driver=([a-z0-9-]+) queue-size=([0-9]+) completion=(?:polled|msix|intx) polled=(yes|no) "
        r"dma-frames=([0-9]+) capacity-sectors=([0-9]+) errors=([a-z-]+) "
        r"persistence=([a-z-]+) no-leaks=yes baseline-free-frames=([0-9]+) "
        r"free-frames=([0-9]+) baseline-allocated=([0-9]+) allocated=([0-9]+) "
        r"baseline-heap=([0-9]+) heap=([0-9]+) live=0 zombies=0 occupied=0",
        text,
    )
    if summary is None:
        checks.ok(False, f"{label}: final M3C PASS summary present")
    else:
        passed, total = int(summary.group(1)), int(summary.group(2))
        checks.ok(passed == total and passed > 0, f"{label}: kernel checks passed {passed}/{total}")
        checks.ok(
            summary.group(3) == info["source"],
            f"{label}: summary PCI source matches enumeration ({info['source']})",
        )
        checks.ok(
            int(summary.group(4)) == len(info["devices"]),
            f"{label}: summary records all {len(info['devices'])} PCI devices",
        )
        if expect_bound:
            checks.ok(
                summary.group(5) == "bound"
                and summary.group(6) == "virtio-blk"
                and int(summary.group(7)) == 16
                and summary.group(8) == "yes"
                and int(summary.group(9)) == 12
                and int(summary.group(10)) == SCRATCH_SECTORS
                and summary.group(11) == "yes"
                and summary.group(12) == "user-tested",
                f"{label}: summary reports bound virtio-blk, queue 16, polled completion, "
                f"12 DMA frames, errors=yes, persistence=user-tested",
            )
        else:
            checks.ok(
                summary.group(5) == "absent"
                and summary.group(6) == "none"
                and int(summary.group(7)) == 0
                and summary.group(8) == "no"
                and int(summary.group(9)) == 0
                and int(summary.group(10)) == 0
                and summary.group(11) == "not-run"
                and summary.group(12) == "not-run",
                f"{label}: summary reports absent device, skipped errors and persistence, no leaks",
            )
        checks.ok(
            int(summary.group(13)) == int(summary.group(14))
            and int(summary.group(15)) == int(summary.group(16))
            and int(summary.group(17)) == int(summary.group(18)),
            f"{label}: summary baseline and final frame/heap figures are equal",
        )
    exit_marker = (
        "FORGEFRAME: m3c gate exit via port 0xf4 device=bound code=0x20"
        if expect_bound
        else "FORGEFRAME: m3c gate exit via port 0xf4 device=absent code=0x20"
    )
    checks.ok(exit_marker in text, f"{label}: M3C gate exit marker present")
    boot_pos = text.find("FORGEFRAME: BOOT COMPLETE")
    begin_pos = text.find("FORGEFRAME: m3c gate begin")
    pass_pos = text.find("FORGEFRAME: M3C PASS")
    exit_pos = text.find("FORGEFRAME: m3c gate exit via port 0xf4")
    checks.ok(
        0 <= boot_pos < begin_pos < pass_pos < exit_pos,
        f"{label}: BOOT COMPLETE, gate begin, PASS and exit are in order",
    )
    if expect_bound and expect_cold is not None:
        state = "cold" if expect_cold else "warm"
        if expect_cold:
            persistence = re.search(
                r"FORGEFRAME: m3c user persistence state=cold persisted=yes "
                r"marker=written pattern-a=verified pattern-b=verified",
                text,
            )
        else:
            persistence = re.search(
                r"FORGEFRAME: m3c user persistence state=warm persisted=yes "
                r"marker=verified pattern-a=verified pattern-b=verified",
                text,
            )
        checks.ok(persistence is not None, f"{label}: user persistence state={state} verified")
        checks.ok(
            "FORGEFRAME: m3c user errors past-end=-4 zero-length=-5 misaligned=-6 "
            "bad-buffer=-2 too-large=-10 pass=yes" in text,
            f"{label}: user syscall returns documented errors for every bad request",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m2a process exit pid=[0-9]+ name=m3c-user status=0",
                text,
            )
            is not None,
            f"{label}: m3c user process exited 0 through the ELF loader",
        )


def check_absent_user(text: str, checks: Checks, label: str) -> None:
    checks.ok(
        "FORGEFRAME: m3c user persistence" not in text
        and "FORGEFRAME: m3c syscall block" not in text,
        f"{label}: no user block program or syscall runs without a device",
    )
    checks.ok(
        "FORGEFRAME: m3c virtio-blk absent reason=no-device driver=none action=skip-tests" in text,
        f"{label}: gate logs skip-tests for the absent device",
    )


def run_gate(args: argparse.Namespace) -> int:
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    try:
        ovmf.find_code(None)
        ovmf.find_vars(None)
        qemu_mod.find_qemu(None)
    except SystemExit as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    os.makedirs(os.path.dirname(os.path.abspath(args.log_prefix)), exist_ok=True)
    boot_image_before = sha256_file(args.image)
    # Keep the FAT scratch image under the per-run log directory so its final
    # state is preserved as evidence even when the gate fails.
    log_dir = os.path.dirname(os.path.abspath(args.log_prefix))
    scratch_dir = os.path.join(log_dir, f"m3c-scratch-{os.path.basename(args.log_prefix)}")
    os.makedirs(scratch_dir, exist_ok=True)
    scratch_path = os.path.join(scratch_dir, "scratch.img")
    checks = Checks()
    info: dict = {}
    try:
        with open(scratch_path, "wb") as handle:
            handle.write(bytes(SCRATCH_BYTES))
        scratch_hash0 = sha256_file(scratch_path)
        boot1_log = f"{args.log_prefix}-boot1.log"
        boot2_log = f"{args.log_prefix}-boot2.log"
        absent_log = f"{args.log_prefix}-absent.log"

        print(f"M3C gate: {args.memory} cold boot with fresh scratch disk")
        status1, timeout1, error1 = run_boot(
            image=args.image,
            memory=args.memory,
            log_path=boot1_log,
            timeout=args.timeout,
            scratch=scratch_path,
            machine=args.machine,
        )
        checks.ok(
            status1 == GATE_EXIT and not timeout1,
            f"cold boot QEMU status {status1} equals M3C gate status {GATE_EXIT}"
            + (f" ({error1})" if error1 else ""),
        )
        text1 = check_common_boot(read_log(boot1_log), checks, "cold")
        info = check_mcfg_and_pci(text1, checks, "cold", expect_bound=True)
        check_mcfg_fixtures(text1, checks, "cold")
        if info["mcfg_present"]:
            checks.ok(
                info["mcfg_allocations"] >= 1 and info["source"] == "ecam",
                f"cold: MCFG allocation present with ECAM source ({info['mcfg_allocations']} allocation(s))",
            )
        check_driver_lifecycle(text1, checks, "cold")
        checks.ok(
            re.search(
                r"FORGEFRAME: m3c user pattern name=pattern-a lba=16 sectors=8 "
                r"write-ret=0 read-ret=0 verified=yes",
                text1,
            )
            is not None
            and re.search(
                r"FORGEFRAME: m3c user pattern name=pattern-b lba=24 sectors=1 "
                r"write-ret=0 read-ret=0 verified=yes",
                text1,
            )
            is not None
            and re.search(
                r"FORGEFRAME: m3c user pattern name=marker lba=128 sectors=1 "
                r"write-ret=0 read-ret=0 verified=yes",
                text1,
            )
            is not None,
            "cold: user wrote known patterns, read them back and compared them",
        )
        check_noleak_and_summary(text1, checks, "cold", info, expect_bound=True, expect_cold=True)
        scratch_hash1 = sha256_file(scratch_path)
        checks.ok(
            scratch_hash1 != scratch_hash0,
            f"cold: scratch disk changed by writes (sha256 {scratch_hash0[:12]}.. -> {scratch_hash1[:12]}..)",
        )

        print(f"M3C gate: {args.memory} warm reboot with the same scratch disk")
        status2, timeout2, error2 = run_boot(
            image=args.image,
            memory=args.memory,
            log_path=boot2_log,
            timeout=args.timeout,
            scratch=scratch_path,
            machine=args.machine,
        )
        checks.ok(
            status2 == GATE_EXIT and not timeout2,
            f"warm boot QEMU status {status2} equals M3C gate status {GATE_EXIT}"
            + (f" ({error2})" if error2 else ""),
        )
        text2 = check_common_boot(read_log(boot2_log), checks, "warm")
        info2 = check_mcfg_and_pci(text2, checks, "warm", expect_bound=True)
        check_mcfg_fixtures(text2, checks, "warm")
        check_driver_lifecycle(text2, checks, "warm")
        checks.ok(
            "FORGEFRAME: m3c user persistence state=cold" not in text2,
            "warm: reboot did not see an all-zero marker (cold path not taken)",
        )
        checks.ok(
            re.search(
                r"FORGEFRAME: m3c user pattern name=pattern-a lba=16 sectors=8 "
                r"read-ret=0 verified=yes",
                text2,
            )
            is not None
            and re.search(
                r"FORGEFRAME: m3c user pattern name=pattern-b lba=24 sectors=1 "
                r"read-ret=0 verified=yes",
                text2,
            )
            is not None
            and "FORGEFRAME: m3c user persistence state=warm persisted=yes "
            "marker=verified pattern-a=verified pattern-b=verified" in text2,
            "warm: data and marker written before reboot persisted and compared equal",
        )
        check_noleak_and_summary(text2, checks, "warm", info2, expect_bound=True, expect_cold=False)
        scratch_hash2 = sha256_file(scratch_path)
        checks.ok(
            scratch_hash2 == scratch_hash1,
            "warm: read-only reboot returned the scratch disk to the host unchanged",
        )

        print(f"M3C gate: {args.memory} boot without virtio-blk (absent)")
        status3, timeout3, error3 = run_boot(
            image=args.image,
            memory=args.memory,
            log_path=absent_log,
            timeout=args.timeout,
            scratch=None,
            machine=args.machine,
        )
        checks.ok(
            status3 == GATE_EXIT and not timeout3,
            f"absent boot QEMU status {status3} equals M3C gate status {GATE_EXIT}"
            + (f" ({error3})" if error3 else ""),
        )
        text3 = check_common_boot(read_log(absent_log), checks, "absent")
        info3 = check_mcfg_and_pci(text3, checks, "absent", expect_bound=False)
        check_mcfg_fixtures(text3, checks, "absent")
        check_absent_user(text3, checks, "absent")
        check_noleak_and_summary(text3, checks, "absent", info3, expect_bound=False, expect_cold=None)

        boot_image_after = sha256_file(args.image)
        checks.ok(
            boot_image_after == boot_image_before,
            f"boot image untouched across all three boots "
            f"(sha256 {boot_image_before[:16]}.. == {boot_image_after[:16]}..)",
        )
    finally:
        # The scratch/FAT snapshot is intentionally kept for evidence.
        pass

    print("")
    if info.get("devices"):
        print("PCI devices (cold boot):")
        for device in info["devices"]:
            print(
                                f"{device['address']} vendor=0x{device['vendor']} device=0x{device['device']} "
                f"subsystem=0x{device['subsystem']} class=0x{device['class']} "
                f"subclass=0x{device['subclass']} driver={device['driver']} reason={device['reason']}"
            )
        print(f"  source={info.get('source')} mcfg-present={info.get('mcfg_present')}")
        print("")
    if checks.failures:
        print(f"M3C GATE: FAIL ({checks.failures} failed check(s), {args.memory})")
        return 1
    print(f"M3C GATE: PASS ({args.memory})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default=None, help="QEMU machine override (for example q35)")
    parser.add_argument("--timeout", type=float, default=120.0)
    args = parser.parse_args()
    return run_gate(args)


if __name__ == "__main__":
    sys.exit(main())
