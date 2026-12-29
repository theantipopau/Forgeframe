#!/usr/bin/env python3
"""AHCI gate: block layer, AHCI (SATA) driver, MBR/GPT mounts and write protection.

For one --memory size the harness uses fresh 64 MiB FAT32 scratch images built
by `scripts/fat32_image.py` and boots the `ahci-gate-test` image on the `pc`
machine with `-device ahci` and an `ide-hd` scratch disk on port 0:

  * cold boot with `forgeframe.nvme_write=FFSATA01` on a GPT Forgeframe-GUID
    image: identify the ATA serial, mount read-write (dirty bit set in both FAT
    copies), run synthetic GPT and AHCI fixtures, raw 512-byte and 4096-byte
    write/read/flush/restore inside the partition, end-of-disk and past-end
    checks, write-window protection outside the partition (MBR/GPT bytes
    unchanged), injected timeout plus fail-closed refusal and reset/reinit
    recovery, user VFS create/readback, clean unmount (dirty bit cleared) and
    teardown/no-leak checks.
  * warm boot on the same image: the user file persists and verifies.
  * poll boot (`forgeframe.blk=poll`): completion=polled, irq-count=0.
  * MBR image boot: read-only by default (not a Forgeframe GPT partition), full
    directory walk, every write refused, whole image byte-identical.
  * read-only boots: the GPT read-only attribute (matching serial) and a
    mismatched `forgeframe.nvme_write` serial each mount read-only, run a full
    directory walk, refuse every write and leave the whole image
    byte-identical.
  * Windows-style layout boot (ESP, MSR, NTFS basic data, recovery; no
    Forgeframe type GUID): nothing is mounted, the refusal is logged, every
    write is refused and the whole image stays byte-identical.
  * absent boot: no AHCI controller, boot continues and the gate exits with the
    absent code.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import shutil
import struct
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import ovmf  # noqa: E402
import qemu as qemu_mod  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = (0x43 << 1) | 1  # 135
ABSENT_EXIT = (0x44 << 1) | 1  # 137
SCRATCH_BYTES = 64 * 1024 * 1024
SCRATCH_SECTORS = SCRATCH_BYTES // 512
PARTITION_LBA = 2048
GPT_PARTITION_SECTORS = SCRATCH_SECTORS - PARTITION_LBA - 33
MBR_PARTITION_SECTORS = SCRATCH_SECTORS - PARTITION_LBA
SATA_SERIAL = "FFSATA01"
WRITE_OPTION = f"forgeframe.nvme_write={SATA_SERIAL}"
CLEAN_SHUTDOWN_MASK = 0x08000000
FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
KERNEL = os.path.join(ROOT, "kernel", "target", "x86_64-unknown-none", "release", "forgeframe-kernel")
LIMINE = os.path.join(ROOT, "tools", "limine-binary", "limine-binary", "BOOTX64.EFI")
BASE_CONFIG = os.path.join(ROOT, "boot", "limine.conf")
MKIMAGE = os.path.join(HERE, "mkimage.py")

GPT_FIXTURE_NAMES = [
    "valid",
    "read-only-attribute",
    "bad-signature",
    "bad-revision",
    "bad-header-size",
    "bad-header-crc",
    "bad-reserved",
    "bad-current-lba",
    "bad-backup-lba",
    "bad-usable-range",
    "bad-entry-lba",
    "bad-entry-count",
    "bad-entry-size",
    "bad-entries-crc",
    "no-partition",
    "windows-layout",
    "esp-and-forgeframe",
    "multiple-partitions",
    "unsupported-type",
    "partition-out-of-range",
]
AHCI_FIXTURES = {
    "fis": [
        "read-dma-ext",
        "write-dma-ext",
        "lba48-high",
        "flush-cache-ext",
        "identify-device",
        "zero-sectors-refused",
        "lba-out-of-range-refused",
        "unsupported-command-refused",
        "flush-count-refused",
        "identify-count-refused",
        "identify-lba-refused",
    ],
    "completion": [
        "success-read",
        "success-flush",
        "command-still-busy",
        "task-file-error",
        "task-file-df",
        "interface-error",
        "fis-type",
        "fis-status",
        "fis-error",
        "prdbc-mismatch",
        "fis-short",
    ],
    "identify": [
        "valid-512",
        "high-capacity",
        "no-lba48",
        "bad-signature",
        "zero-capacity",
        "large-sector",
        "non-printable-serial",
        "capacity-too-large",
    ],
    "handoff": [
        "unsupported",
        "not-owned",
        "already-owned",
        "bios-owned",
        "bios-busy",
        "all-ones",
    ],
}
AHCI_FIXTURE_TOTAL = sum(len(names) for names in AHCI_FIXTURES.values())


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


def sha256_region(path: str, start: int, end: int) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        handle.seek(start)
        remaining = end - start
        while remaining > 0:
            chunk = handle.read(min(1024 * 1024, remaining))
            if not chunk:
                break
            digest.update(chunk)
            remaining -= len(chunk)
    return digest.hexdigest()


def outside_partition_hashes(path: str) -> tuple[str, str]:
    prefix_end = PARTITION_LBA * 512
    suffix_start = (PARTITION_LBA + GPT_PARTITION_SECTORS) * 512
    return (
        sha256_region(path, 0, prefix_end),
        sha256_region(path, suffix_start, SCRATCH_BYTES),
    )


def build_scratch(path: str, *, kind: str = "gpt", read_only: bool = False, windows_layout: bool = False) -> None:
    command = [sys.executable, FAT32_IMAGE, "--out", path]
    if kind == "gpt":
        command.insert(2, "--gpt")
    elif kind != "mbr":
        raise ValueError(f"unknown scratch kind: {kind}")
    if read_only:
        command.insert(2, "--gpt-read-only")
    if windows_layout:
        command.insert(2, "--gpt-windows-layout")
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"fat32_image.py failed: {result.stdout.strip()}")


def fat_clean_bits(path: str, partition_lba: int) -> tuple[bool, bool, bool] | None:
    """Host read of FAT entry 1 in both FAT copies of the partition."""
    try:
        with open(path, "rb") as handle:
            handle.seek(partition_lba * 512)
            boot = handle.read(512)
            if len(boot) != 512 or boot[510] != 0x55 or boot[511] != 0xAA:
                return None
            reserved = struct.unpack_from("<H", boot, 14)[0]
            num_fats = boot[16]
            fat_size = struct.unpack_from("<I", boot, 36)[0]
            if num_fats != 2 or fat_size == 0 or reserved == 0:
                return None
            bits = []
            for copy in range(2):
                lba = partition_lba + reserved + copy * fat_size
                handle.seek(lba * 512)
                sector = handle.read(512)
                if len(sector) != 512:
                    return None
                entry = struct.unpack_from("<I", sector, 4)[0] & 0x0FFFFFFF
                bits.append((entry & CLEAN_SHUTDOWN_MASK) != 0)
            return bits[0], bits[1], bits[0] == bits[1]
    except OSError:
        return None


def run_boot(
    *,
    image: str,
    memory: str,
    log_path: str,
    timeout: float,
    scratch: str | None,
) -> tuple[int | None, bool, str]:
    qemu_path = qemu_mod.find_qemu(None)
    ovmf_code = ovmf.find_code(None)
    ovmf_vars = ovmf.find_vars(None)
    temp_dir = os.path.join(os.path.dirname(os.path.abspath(log_path)), "ovmf-tmp")
    os.makedirs(temp_dir, exist_ok=True)
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    stderr_path = temp_dir + "/qemu-stderr.txt"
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
                ahci_disk=scratch,
                machine="pc",
                rtc_base=qemu_mod.GATE_RTC_BASE,
                no_reboot=True,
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
        shutil.rmtree(temp_dir, ignore_errors=True)


def read_log(path: str) -> str:
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        return handle.read()


def check_common(text: str, checks: Checks, label: str) -> None:
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: BOOT COMPLETE",
    ):
        checks.ok(marker in text, f"{label}: boot marker present: {marker}")
    checks.ok("FORGEFRAME: PANIC" not in text, f"{label}: no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, f"{label}: no kernel FATAL")
    checks.ok(
        "FORGEFRAME: EXCEPTION!" not in text and "FORGEFRAME: EXCEPTION rip=" not in text,
        f"{label}: no ring-0 exception report",
    )
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"{label}: no dropped serial bytes",
    )


def check_driver_and_mount(
    text: str, checks: Checks, label: str, expect_polled: bool, expect_mount: bool = True
) -> dict:
    pci = re.search(
        r"FORGEFRAME: m3c pci device address=([0-9a-f:.]{12}) .*?class=0x01 subclass=0x06 "
        r"prog-if=0x01 .*?state=bound driver=ahci reason=ok",
        text,
    )
    checks.ok(pci is not None, f"{label}: AHCI PCI function 01/06/01 bound to the ahci driver")
    mmio = re.search(
        r"FORGEFRAME: ahci mmio address=[0-9a-f:.]{12} bar=5 phys=0x[0-9a-f]+ virt=0x[0-9a-f]+ "
        r"pages=[12] pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes",
        text,
    )
    checks.ok(mmio is not None, f"{label}: AHCI BAR5 mapped uncached/NX and page-walk verified")
    command = re.search(
        r"FORGEFRAME: ahci pci command address=[0-9a-f:.]{12} memory=yes bus-master=yes readback=yes",
        text,
    )
    checks.ok(command is not None, f"{label}: PCI memory space and bus mastering enabled")
    port = re.search(
        r"FORGEFRAME: ahci port-select address=[0-9a-f:.]{12} ports=0x[0-9a-f]{8} "
        r"present-ports=0x[0-9a-f]{8} selected=([0-9]+) reason=ata-disk",
        text,
    )
    checks.ok(port is not None, f"{label}: AHCI port with an ATA disk selected for reset and identify")

    init = re.search(
        r"FORGEFRAME: ahci init address=([0-9a-f:.]{12}) class=01/06/01 bar5=0x[0-9a-f]+ "
        r"virt=0x[0-9a-f]+ pages=([12]) version=0x([0-9a-f]{8}) ports=0x([0-9a-f]{8}) "
        r"port=([0-9]+) cap=0x([0-9a-f]{8}) slots=([0-9]+) cmd-list=0x([0-9a-f]+) "
        r"fis=0x([0-9a-f]+) cmd-table=0x([0-9a-f]+) data=0x([0-9a-f]+) "
        r"capacity-sectors=([0-9]+) serial=([A-Za-z0-9._-]*) lba-bytes=512 "
        r"handoff=([a-z-]+) hba-reset=yes port-reset=yes completion=(msi|intx|polled) "
        r"polled=(yes|no) dma-frames=([0-9]+) owned=yes irq=[0-9]+ irq-vector=68 "
        r"fallback-reason=([a-z0-9-]+) msi=(present|absent)",
        text,
    )
    checks.ok(
        init is not None,
        f"{label}: AHCI init log has controller, port, frames, serial, handoff and completion mode",
    )
    info: dict = {}
    if init is not None:
        frames = {init.group(i) for i in range(8, 12)}
        checks.ok(
            len(frames) == 4 and all(int(value, 16) != 0 for value in frames),
            f"{label}: four distinct driver-owned DMA frame addresses recorded",
        )
        checks.ok(int(init.group(7)) >= 1, f"{label}: at least one command slot reported")
        checks.ok(
            int(init.group(12)) == SCRATCH_SECTORS,
            f"{label}: disk capacity {init.group(12)} sectors equals the 64 MiB scratch disk",
        )
        checks.ok(init.group(13) == SATA_SERIAL, f"{label}: Identify Device serial is {SATA_SERIAL}")
        checks.ok(init.group(14) != "none", f"{label}: BIOS/OS handoff state logged ({init.group(14)})")
        checks.ok(int(init.group(17)) == 4, f"{label}: driver records ownership of four DMA frames")
        completion = init.group(15)
        polled = init.group(16)
        checks.ok(
            (completion == "polled") == (polled == "yes"),
            f"{label}: completion mode and polled flag agree",
        )
        if expect_polled:
            checks.ok(
                completion == "polled" and polled == "yes" and init.group(18) == "option-poll",
                f"{label}: forgeframe.blk=poll forces completion=polled with option-poll reason",
            )
        else:
            checks.ok(
                completion in ("msi", "intx") and polled == "no",
                f"{label}: AHCI completes through MSI or INTx interrupts",
            )
        info["completion"] = completion
        info["polled"] = polled

    if not expect_mount:
        return info
    mount = re.search(
        r"FORGEFRAME: m3d fat mount source=(gpt|mbr|whole-disk) partition-type=0x([0-9a-f]{2}) "
        r"partition-lba=([0-9]+) partition-sectors=([0-9]+) total-sectors=([0-9]+) "
        r"bytes-per-sector=512 sectors-per-cluster=[0-9]+ clusters=([0-9]+) .*?"
        r"dirty=(yes|no) write-protect=(yes|no) .*? action=(read-only|read-write)",
        text,
    )
    checks.ok(mount is not None, f"{label}: FAT32 runtime mount log present")
    if mount is not None:
        info["partition_lba"] = int(mount.group(3))
        info["partition_sectors"] = int(mount.group(4))
    return info


def check_fixtures(text: str, checks: Checks, label: str) -> None:
    gpt_rows = re.findall(
        r"FORGEFRAME: ahci gpt fixture name=([a-z-]+) expected=([a-z-]+) actual=([a-z-]+) pass=(yes|no)",
        text,
    )
    names = [row[0] for row in gpt_rows]
    checks.ok(
        names == GPT_FIXTURE_NAMES
        and all(row[3] == "yes" and row[2] == row[1] for row in gpt_rows),
        f"{label}: all {len(GPT_FIXTURE_NAMES)} read-only GPT fixtures produce the expected result",
    )
    checks.ok(
        f"FORGEFRAME: ahci gpt fixtures passed={len(GPT_FIXTURE_NAMES)} total={len(GPT_FIXTURE_NAMES)} all-safe=yes"
        in text,
        f"{label}: GPT fixture summary {len(GPT_FIXTURE_NAMES)}/{len(GPT_FIXTURE_NAMES)}",
    )
    rows = re.findall(
        r"FORGEFRAME: ahci fixture group=([a-z]+) name=([a-z0-9-]+) expected=([a-z0-9-]+) actual=([a-z0-9-]+) pass=(yes|no)",
        text,
    )
    for group, expected_names in AHCI_FIXTURES.items():
        group_rows = [row for row in rows if row[0] == group]
        checks.ok(
            [row[1] for row in group_rows] == expected_names
            and all(row[4] == "yes" and row[3] == row[2] for row in group_rows),
            f"{label}: all {len(expected_names)} {group} AHCI fixtures produce the expected result",
        )
    checks.ok(
        f"FORGEFRAME: ahci fixtures passed={AHCI_FIXTURE_TOTAL} total={AHCI_FIXTURE_TOTAL} all-safe=yes"
        in text,
        f"{label}: AHCI fixture summary {AHCI_FIXTURE_TOTAL}/{AHCI_FIXTURE_TOTAL}",
    )


def check_normal_gate(
    text: str,
    checks: Checks,
    label: str,
    info: dict,
    *,
    expect_polled: bool,
    expect_cold: bool,
) -> None:
    check_driver_and_mount(text, checks, label, expect_polled)
    checks.ok(
        f"FORGEFRAME: ahci mount-rule source=gpt partition-lba=2048 partition-sectors={GPT_PARTITION_SECTORS} "
        f"forgeframe-guid=yes serial={SATA_SERIAL} option=present serial-match=yes "
        f"write-protect=no action=read-write reason=serial-match" in text,
        f"{label}: serial match plus Forgeframe type GUID select the read-write mount rule",
    )
    mount = re.search(
        rf"FORGEFRAME: m3d fat mount source=gpt partition-type=0xee partition-lba=2048 "
        rf"partition-sectors={GPT_PARTITION_SECTORS} total-sectors={GPT_PARTITION_SECTORS} .*? "
        r"dirty=no write-protect=no .*? action=read-write",
        text,
    )
    checks.ok(mount is not None, f"{label}: Forgeframe-GUID GPT partition mounted read-write at LBA 2048")
    checks.ok(
        "FORGEFRAME: ahci mount dirty-bit=set clean-copies=2 clean-before=no write-protect=no pass=yes"
        in text,
        f"{label}: the read-write mount clears the FAT clean bit in both copies",
    )
    baseline = re.search(
        r"FORGEFRAME: ahci gate baseline frames-allocated=([0-9]+) free-frames=([0-9]+) "
        r"heap-in-use-bytes=([0-9]+) mounted=yes read-only=no source=gpt completion=(msi|intx|polled) polled=(yes|no)",
        text,
    )
    checks.ok(baseline is not None, f"{label}: gate records the mounted frame/heap baseline")

    check_fixtures(text, checks, label)
    checks.ok(
        "FORGEFRAME: ahci past-end single=yes block-4k=yes zero-length=yes misaligned=yes too-large=yes pass=yes"
        in text,
        f"{label}: past-end, zero-length, misaligned and too-large requests are refused",
    )
    checks.ok(
        "FORGEFRAME: ahci end-of-disk sector-bytes=512 last-sector=yes last-4k-block=yes pass=yes" in text,
        f"{label}: last sector and last 4096-byte block of the disk read successfully",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: ahci write-protect mbr=yes gpt-header=yes gpt-entries=yes "
            r"backup-gpt=yes unchanged=yes pass=yes",
            text,
        )
        is not None
        and "FORGEFRAME: ahci write-protect end-of-disk=yes pass=yes" in text,
        f"{label}: writes outside the mounted partition are refused and MBR/GPT bytes are unchanged",
    )
    checks.ok(
        re.search(
            rf"FORGEFRAME: ahci block write-read-flush lba={PARTITION_LBA + GPT_PARTITION_SECTORS - 1} "
            r"save=yes write=yes read=yes flush=yes restore=yes flush-after=yes pass=yes",
            text,
        )
        is not None,
        f"{label}: raw 512-byte write/read/flush/restore inside the partition succeeds on AHCI",
    )
    checks.ok(
        re.search(
            rf"FORGEFRAME: ahci block 4096-byte lba={PARTITION_LBA + GPT_PARTITION_SECTORS - 8} sectors=8 "
            r"save=yes write=yes read=yes flush=yes restore=yes flush-after=yes pass=yes",
            text,
        )
        is not None,
        f"{label}: raw 4096-byte block write/read/flush/restore at the partition end succeeds on AHCI",
    )
    checks.ok(
        "FORGEFRAME: ahci timeout inject=yes timeout=yes refused-after-fault=yes teardown=ok reinit=ok recovered=yes"
        in text,
        f"{label}: injected timeout, fail-closed refusal and reinit recovery pass",
    )
    if expect_cold:
        checks.ok(
            "FORGEFRAME: ahci user state=cold created=yes write-ret=3000 fsync-ret=0 read-ret=3000 "
            "readback=yes bytes=3000 pass=yes" in text,
            f"{label}: user VFS create/write/fsync/readback through AHCI passes",
        )
    else:
        checks.ok(
            "FORGEFRAME: ahci user state=warm persisted=yes read-ret=3000 bytes=3000 pass=yes" in text,
            f"{label}: user file written before reboot persists and verifies",
        )
        checks.ok(
            "FORGEFRAME: ahci user state=cold" not in text,
            f"{label}: warm boot did not take the cold create path",
        )
    checks.ok(
        re.search(r"FORGEFRAME: ahci user-exit pid=[0-9]+ status=0 killed=no pass=yes", text) is not None,
        f"{label}: AHCI user process exited 0 through the ELF loader",
    )
    checks.ok(
        "FORGEFRAME: ahci unmount clean-bit=set clean-copies=2 dirty-bit-cleared=yes pass=yes" in text,
        f"{label}: clean unmount sets the FAT clean bit in both copies",
    )

    stats = re.findall(
        r"FORGEFRAME: ahci stats label=gate-end completion=(msi|intx|polled) polled=(yes|no) "
        r"irq-count=([0-9]+) irq-generation=([0-9]+) polled-ops=[0-9]+ completed-requests=([0-9]+) "
        r"completed-sectors=([0-9]+) faulted=(yes|no) initialized=(yes|no)",
        text,
    )
    checks.ok(len(stats) == 1, f"{label}: one AHCI gate-end stats line present")
    if stats:
        completion, polled, irq_count, _, requests, sectors, faulted, initialized = stats[0]
        checks.ok(
            (completion == "polled") == (polled == "yes") == expect_polled,
            f"{label}: stats completion mode matches the boot mode ({completion})",
        )
        checks.ok(int(requests) > 0 and int(sectors) > 0, f"{label}: AHCI completed requests and sectors")
        checks.ok(faulted == "no" and initialized == "yes", f"{label}: driver initialized and not faulted at gate end")
        if expect_polled:
            checks.ok(int(irq_count) == 0, f"{label}: polled boot delivered zero completion interrupts")
        else:
            checks.ok(int(irq_count) > 0, f"{label}: interrupt boot delivered completion interrupts")

    teardowns = re.findall(
        r"FORGEFRAME: ahci teardown address=[0-9a-f:.]{12} engine-stopped=yes port=0 "
        r"frames-freed=4 owned-remaining=0 pass=yes previous-completion=(msi|intx|polled)",
        text,
    )
    checks.ok(len(teardowns) >= 2, f"{label}: timeout teardown and final teardown stop the engine and free all 4 frames")
    checks.ok(
        re.search(
            r"FORGEFRAME: ahci NO-LEAK free-frames-before=([0-9]+) free-frames-after=([0-9]+) "
            r"free-frames-equal=yes frames-allocated-before=([0-9]+) frames-allocated-after=([0-9]+) "
            r"heap-in-use-before=([0-9]+) heap-in-use-after=([0-9]+) heap-in-use-equal=yes "
            r"table-occupied=0 live=0 zombies=0 pass=yes",
            text,
        )
        is not None,
        f"{label}: frame, heap and process table return to baseline with no leaks",
    )

    summary = re.search(
        r"FORGEFRAME: AHCI PASS checks=([0-9]+)/([0-9]+) gpt-fixtures=20/20 "
        rf"ahci-fixtures={AHCI_FIXTURE_TOTAL}/{AHCI_FIXTURE_TOTAL} "
        r"completion=(msi|intx|polled) polled=(yes|no) irq-count=([0-9]+) capacity-sectors=([0-9]+) "
        r"partition-lba=([0-9]+) partition-sectors=([0-9]+) dma-frames=4 write-protect=yes "
        r"timeout=yes user=tested no-leaks=yes baseline-free-frames=([0-9]+) free-frames=([0-9]+) "
        r"baseline-allocated=([0-9]+) allocated=([0-9]+) baseline-heap=([0-9]+) heap=([0-9]+) "
        r"live=0 zombies=0 occupied=0",
        text,
    )
    checks.ok(summary is not None, f"{label}: final AHCI PASS summary present")
    if summary is not None:
        passed, total = int(summary.group(1)), int(summary.group(2))
        checks.ok(passed == total and passed > 0, f"{label}: kernel checks passed {passed}/{total}")
        checks.ok(
            summary.group(3) == "polled" if expect_polled else summary.group(3) in ("msi", "intx"),
            f"{label}: summary completion mode is {summary.group(3)}",
        )
        checks.ok(summary.group(4) == ("yes" if expect_polled else "no"), f"{label}: summary polled flag")
        checks.ok(int(summary.group(6)) == SCRATCH_SECTORS, f"{label}: summary disk capacity")
        checks.ok(
            int(summary.group(7)) == PARTITION_LBA and int(summary.group(8)) == GPT_PARTITION_SECTORS,
            f"{label}: summary GPT partition geometry",
        )
        checks.ok(
            summary.group(9) == summary.group(10)
            and summary.group(11) == summary.group(12)
            and summary.group(13) == summary.group(14),
            f"{label}: summary baseline and final frame/heap figures are equal",
        )
    checks.ok(
        "FORGEFRAME: ahci gate exit via port 0xf4 device=bound code=0x43" in text,
        f"{label}: AHCI gate exit marker present",
    )
    boot_pos = text.find("FORGEFRAME: BOOT COMPLETE")
    begin_pos = text.find("FORGEFRAME: ahci gate begin")
    pass_pos = text.find("FORGEFRAME: AHCI PASS")
    exit_pos = text.find("FORGEFRAME: ahci gate exit via port 0xf4")
    checks.ok(
        0 <= boot_pos < begin_pos < pass_pos < exit_pos,
        f"{label}: BOOT COMPLETE, gate begin, PASS and exit are in order",
    )


def make_cmdline_image(log_prefix: str, tag: str, options: list[str]) -> str:
    for path in (KERNEL, LIMINE, BASE_CONFIG):
        if not os.path.isfile(path):
            raise SystemExit(f"error: missing {tag} image input: {path}")
    with open(BASE_CONFIG, "r", encoding="utf-8") as handle:
        config_text = handle.read()
    anchor = "cmdline: forgeframe.milestone=0 forgeframe.boot=limine"
    extra = (" " + " ".join(options)) if options else ""
    replaced = config_text.replace(anchor, anchor + extra)
    if replaced == config_text:
        raise RuntimeError(f"could not append {options} to limine.conf")
    config_path = f"{log_prefix}-{tag}.conf"
    with open(config_path, "w", encoding="utf-8") as handle:
        handle.write(replaced)
    image_path = f"{log_prefix}-{tag}.img"
    subprocess.run(
        [
            sys.executable,
            MKIMAGE,
            "--output",
            image_path,
            "--kernel",
            KERNEL,
            "--limine",
            LIMINE,
            "--config",
            config_path,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    return image_path


def check_read_only_boot(
    text: str,
    checks: Checks,
    label: str,
    *,
    source: str,
    forgeframe_guid: bool,
    serial_match: bool,
    reason: str,
) -> None:
    check_driver_and_mount(text, checks, label, expect_polled=False)
    partition_sectors = GPT_PARTITION_SECTORS if source == "gpt" else MBR_PARTITION_SECTORS
    partition_type = "0xee" if source == "gpt" else "0x0c"
    checks.ok(
        re.search(
            rf"FORGEFRAME: m3d fat mount source={source} partition-type={partition_type} partition-lba=2048 "
            rf"partition-sectors={partition_sectors} total-sectors={partition_sectors} .*? "
            r"dirty=no write-protect=yes .*? action=read-only",
            text,
        )
        is not None,
        f"{label}: FAT32 mounts read-only with write-protect=yes action=read-only",
    )
    expected_rule = (
        f"FORGEFRAME: ahci mount-rule source={source} partition-lba=2048 partition-sectors={partition_sectors} "
        f"forgeframe-guid={'yes' if forgeframe_guid else 'no'} serial={SATA_SERIAL} option=present "
        f"serial-match={'yes' if serial_match else 'no'} write-protect=yes action=read-only reason={reason}"
    )
    checks.ok(expected_rule in text, f"{label}: mount rule selects read-only with reason={reason}")
    checks.ok(
        f"FORGEFRAME: ahci read-only mount source={source} partition-lba=2048 partition-sectors={partition_sectors} "
        f"total-sectors={partition_sectors} write-protect=yes action=read-only" in text,
        f"{label}: gate logs the read-only mount path",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: ahci read-only walk dirs=[1-9][0-9]* files=[1-9][0-9]* "
            r"entries=[1-9][0-9]* bytes=[1-9][0-9]* pass=yes",
            text,
        )
        is not None,
        f"{label}: full directory walk succeeds without writing",
    )
    checks.ok(
        "FORGEFRAME: ahci read-only write-protected inside=yes outside=yes partition-lba=2048 pass=yes"
        in text,
        f"{label}: writes inside and outside the partition are refused with WriteProtected",
    )
    checks.ok(
        f"FORGEFRAME: AHCI RO PASS checks=3/3 source={source} read-only=yes write-protect=yes pass=yes" in text,
        f"{label}: AHCI RO PASS summary present (3/3)",
    )
    checks.ok(
        "FORGEFRAME: ahci gate exit via port 0xf4 device=bound read-only=yes code=0x43" in text,
        f"{label}: gate exit marker present",
    )


def check_unmounted_boot(text: str, checks: Checks, label: str) -> None:
    check_driver_and_mount(text, checks, label, expect_polled=False, expect_mount=False)
    checks.ok(
        re.search(
            r"FORGEFRAME: m3d fat mount refused reason=gpt-no-forgeframe-partition "
            r"clusters=[0-9]+ capacity-sectors=[0-9]+ action=unmounted",
            text,
        )
        is not None,
        f"{label}: Windows-style GPT layout mounts nothing and logs reason=gpt-no-forgeframe-partition",
    )
    checks.ok(
        "FORGEFRAME: m3d fat mount source=" not in text,
        f"{label}: no FAT32 volume is mounted",
    )
    checks.ok(
        "FORGEFRAME: ahci gate unmounted reason=gpt-no-forgeframe-partition mount=no "
        "write-protect=yes write-refused=yes pass=yes" in text,
        f"{label}: gate confirms no mount and every write refused",
    )
    checks.ok(
        "FORGEFRAME: ahci gate exit via port 0xf4 device=bound read-only=yes unmounted=yes code=0x43" in text,
        f"{label}: gate exit marker present",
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
    log_dir = os.path.dirname(os.path.abspath(args.log_prefix))
    os.makedirs(log_dir, exist_ok=True)
    work_dir = args.log_prefix + "-scratch"
    os.makedirs(work_dir, exist_ok=True)
    checks = Checks()
    boot_image_before = sha256_file(args.image)
    cold_scratch = os.path.join(work_dir, "cold.img")
    poll_scratch = os.path.join(work_dir, "poll.img")
    mbr_scratch = os.path.join(work_dir, "mbr.img")
    ro_scratch = os.path.join(work_dir, "ro.img")
    mismatch_scratch = os.path.join(work_dir, "mismatch.img")
    windows_scratch = os.path.join(work_dir, "windows.img")
    try:
        rw_image = make_cmdline_image(args.log_prefix, "write", [WRITE_OPTION])
        build_scratch(cold_scratch, kind="gpt")
        cold_outside0 = outside_partition_hashes(cold_scratch)
        cold_full0 = sha256_file(cold_scratch)

        print(f"AHCI gate: {args.memory} cold boot with matching serial and fresh GPT scratch disk")
        cold_log = args.log_prefix + "-cold.log"
        status, timed_out, error = run_boot(
            image=rw_image,
            memory=args.memory,
            log_path=cold_log,
            timeout=args.timeout,
            scratch=cold_scratch,
        )
        checks.ok(
            status == GATE_EXIT and not timed_out,
            f"cold: QEMU status {status} equals AHCI gate status {GATE_EXIT}" + (f" ({error})" if error else ""),
        )
        text = read_log(cold_log)
        check_common(text, checks, "cold")
        check_normal_gate(text, checks, "cold", {}, expect_polled=False, expect_cold=True)
        checks.ok(
            sha256_file(cold_scratch) != cold_full0,
            "cold: SATA disk changed by the user file and FAT metadata writes",
        )
        checks.ok(
            outside_partition_hashes(cold_scratch) == cold_outside0,
            "cold: MBR, primary GPT and backup GPT regions are byte-identical after the boot",
        )
        checks.ok(
            fat_clean_bits(cold_scratch, PARTITION_LBA) == (True, True, True),
            "cold: host reads the FAT clean bit set in both copies after clean shutdown",
        )

        print(f"AHCI gate: {args.memory} warm reboot with the same GPT scratch disk")
        warm_log = args.log_prefix + "-warm.log"
        status, timed_out, error = run_boot(
            image=rw_image,
            memory=args.memory,
            log_path=warm_log,
            timeout=args.timeout,
            scratch=cold_scratch,
        )
        checks.ok(
            status == GATE_EXIT and not timed_out,
            f"warm: QEMU status {status} equals AHCI gate status {GATE_EXIT}" + (f" ({error})" if error else ""),
        )
        warm_text = read_log(warm_log)
        check_common(warm_text, checks, "warm")
        check_normal_gate(warm_text, checks, "warm", {}, expect_polled=False, expect_cold=False)
        checks.ok(
            outside_partition_hashes(cold_scratch) == cold_outside0,
            "warm: MBR, primary GPT and backup GPT regions are still byte-identical",
        )
        checks.ok(
            fat_clean_bits(cold_scratch, PARTITION_LBA) == (True, True, True),
            "warm: host reads the FAT clean bit set in both copies after clean shutdown",
        )

        print(f"AHCI gate: {args.memory} polling boot with forgeframe.blk=poll")
        build_scratch(poll_scratch, kind="gpt")
        poll_image = make_cmdline_image(
            args.log_prefix, "poll", ["forgeframe.blk=poll", WRITE_OPTION]
        )
        poll_log = args.log_prefix + "-pollb.log"
        status, timed_out, error = run_boot(
            image=poll_image,
            memory=args.memory,
            log_path=poll_log,
            timeout=args.timeout,
            scratch=poll_scratch,
        )
        checks.ok(
            status == GATE_EXIT and not timed_out,
            f"poll: QEMU status {status} equals AHCI gate status {GATE_EXIT}" + (f" ({error})" if error else ""),
        )
        poll_text = read_log(poll_log)
        check_common(poll_text, checks, "poll")
        check_normal_gate(poll_text, checks, "poll", {}, expect_polled=True, expect_cold=True)

        print(f"AHCI gate: {args.memory} MBR image boot (read-only default)")
        build_scratch(mbr_scratch, kind="mbr")
        mbr_hash0 = sha256_file(mbr_scratch)
        mbr_log = args.log_prefix + "-mbr.log"
        status, timed_out, error = run_boot(
            image=rw_image,
            memory=args.memory,
            log_path=mbr_log,
            timeout=args.timeout,
            scratch=mbr_scratch,
        )
        checks.ok(
            status == GATE_EXIT and not timed_out,
            f"mbr: QEMU status {status} equals AHCI gate status {GATE_EXIT}" + (f" ({error})" if error else ""),
        )
        mbr_text = read_log(mbr_log)
        check_common(mbr_text, checks, "mbr")
        check_read_only_boot(
            mbr_text,
            checks,
            "mbr",
            source="mbr",
            forgeframe_guid=False,
            serial_match=True,
            reason="partition-type-not-forgeframe",
        )
        checks.ok(
            sha256_file(mbr_scratch) == mbr_hash0,
            "mbr: the whole MBR scratch image is byte-identical after the read-only boot",
        )
        checks.ok(
            fat_clean_bits(mbr_scratch, PARTITION_LBA) == (True, True, True),
            "mbr: the FAT clean bit stays set in both copies",
        )

        print(f"AHCI gate: {args.memory} read-only GPT attribute boot with matching serial")
        build_scratch(ro_scratch, kind="gpt", read_only=True)
        ro_hash0 = sha256_file(ro_scratch)
        ro_log = args.log_prefix + "-ro.log"
        status, timed_out, error = run_boot(
            image=rw_image,
            memory=args.memory,
            log_path=ro_log,
            timeout=args.timeout,
            scratch=ro_scratch,
        )
        checks.ok(
            status == GATE_EXIT and not timed_out,
            f"read-only-attribute: QEMU status {status} equals AHCI gate status {GATE_EXIT}" + (f" ({error})" if error else ""),
        )
        ro_text = read_log(ro_log)
        check_common(ro_text, checks, "read-only-attribute")
        check_read_only_boot(
            ro_text,
            checks,
            "read-only-attribute",
            source="gpt",
            forgeframe_guid=True,
            serial_match=True,
            reason="read-only-attribute",
        )
        checks.ok(
            sha256_file(ro_scratch) == ro_hash0,
            "read-only-attribute: the whole GPT scratch image is byte-identical after the read-only boot",
        )

        print(f"AHCI gate: {args.memory} mismatched serial boot (read-only default)")
        build_scratch(mismatch_scratch, kind="gpt")
        mismatch_hash0 = sha256_file(mismatch_scratch)
        mismatch_image = make_cmdline_image(
            args.log_prefix, "mismatch", ["forgeframe.nvme_write=FFSATA99"]
        )
        mismatch_log = args.log_prefix + "-mismatch.log"
        status, timed_out, error = run_boot(
            image=mismatch_image,
            memory=args.memory,
            log_path=mismatch_log,
            timeout=args.timeout,
            scratch=mismatch_scratch,
        )
        checks.ok(
            status == GATE_EXIT and not timed_out,
            f"mismatch: QEMU status {status} equals AHCI gate status {GATE_EXIT}" + (f" ({error})" if error else ""),
        )
        mismatch_text = read_log(mismatch_log)
        check_common(mismatch_text, checks, "mismatch")
        check_read_only_boot(
            mismatch_text,
            checks,
            "mismatch",
            source="gpt",
            forgeframe_guid=True,
            serial_match=False,
            reason="serial-mismatch",
        )
        checks.ok(
            sha256_file(mismatch_scratch) == mismatch_hash0,
            "mismatch: the whole GPT scratch image is byte-identical after the read-only boot",
        )

        print(f"AHCI gate: {args.memory} Windows-style GPT layout boot (no Forgeframe partition)")
        build_scratch(windows_scratch, kind="gpt", windows_layout=True)
        windows_hash0 = sha256_file(windows_scratch)
        windows_log = args.log_prefix + "-windows.log"
        status, timed_out, error = run_boot(
            image=rw_image,
            memory=args.memory,
            log_path=windows_log,
            timeout=args.timeout,
            scratch=windows_scratch,
        )
        checks.ok(
            status == GATE_EXIT and not timed_out,
            f"windows-layout: QEMU status {status} equals AHCI gate status {GATE_EXIT}" + (f" ({error})" if error else ""),
        )
        windows_text = read_log(windows_log)
        check_common(windows_text, checks, "windows-layout")
        check_unmounted_boot(windows_text, checks, "windows-layout")
        checks.ok(
            sha256_file(windows_scratch) == windows_hash0,
            "windows-layout: the whole GPT scratch image is byte-identical after the unmounted boot",
        )

        print(f"AHCI gate: {args.memory} absent-device boot")
        absent_log = args.log_prefix + "-absent.log"
        status, timed_out, error = run_boot(
            image=args.image,
            memory=args.memory,
            log_path=absent_log,
            timeout=args.timeout,
            scratch=None,
        )
        checks.ok(
            status == ABSENT_EXIT and not timed_out,
            f"absent: QEMU status {status} equals AHCI absent status {ABSENT_EXIT}" + (f" ({error})" if error else ""),
        )
        absent_text = read_log(absent_log)
        check_common(absent_text, checks, "absent")
        checks.ok(
            re.search(
                r"FORGEFRAME: ahci absent reason=no-device driver=none-first-probe source=(ecam|legacy)",
                absent_text,
            )
            is not None,
            "absent: missing AHCI controller is logged at probe without a fault",
        )
        checks.ok(
            "FORGEFRAME: ahci gate device=absent action=skip-tests" in absent_text
            and "FORGEFRAME: ahci gate exit via port 0xf4 device=absent code=0x44" in absent_text,
            "absent: gate skips tests and exits with the absent code",
        )
        checks.ok(
            "FORGEFRAME: ahci init" not in absent_text and "FORGEFRAME: ahci teardown" not in absent_text,
            "absent: no AHCI driver init or teardown runs without a device",
        )

        boot_image_after = sha256_file(args.image)
        checks.ok(
            boot_image_after == boot_image_before,
            "boot image untouched across all boots "
            f"(sha256 {boot_image_before[:16]}.. == {boot_image_after[:16]}..)",
        )
    except RuntimeError as error:
        checks.ok(False, f"harness setup failed: {error}")

    print("")
    if checks.failures:
        print(f"AHCI GATE: FAIL ({checks.failures} failed check(s), {args.memory})")
        return 1
    print(f"AHCI GATE: PASS ({args.memory})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=180.0)
    args = parser.parse_args()
    return run_gate(args)


if __name__ == "__main__":
    sys.exit(main())
