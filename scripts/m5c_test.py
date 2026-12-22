#!/usr/bin/env python3
"""Milestone 5C parity gate: FAT32 timestamps/stat, ACPI shutdown/restart,
process list and kill rules. Two boots share one scratch disk: boot 1 runs the
driver and calls restart through the shell-only syscall; boot 2 leaves a copy
open and calls power off. The volume must be clean afterwards."""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import serial_tail  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
FAT32_CHECK = os.path.join(HERE, "fat32_check.py")
STAGE_DIR = evidence.staging_dir("m5c-disk")
HOST_DATE = 0x5864  # 2024-03-04
HOST_TIME = 0x28C4  # 05:06:08 (2s units)
HOST_DOS = (HOST_DATE << 16) | HOST_TIME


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
        raise RuntimeError(f"M5C staging directory missing: {STAGE_DIR}")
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
    # Patch the host-made file's short entry to a known 2024 date so the gate
    # proves host timestamps survive untouched.
    with open(path, "r+b") as handle:
        data = bytearray(handle.read())
        index = data.find(b"HOST    TXT")
        if index < 0:
            raise RuntimeError("HOST.TXT short entry not found in scratch image")
        data[index + 13] = 0
        struct.pack_into("<H", data, index + 14, HOST_TIME)
        struct.pack_into("<H", data, index + 16, HOST_DATE)
        struct.pack_into("<H", data, index + 18, HOST_DATE)
        struct.pack_into("<H", data, index + 22, HOST_TIME)
        struct.pack_into("<H", data, index + 24, HOST_DATE)
        handle.seek(0)
        handle.write(data)


def find_7z() -> str | None:
    for name in ("7z", "7zz", "7z.exe"):
        path = shutil.which(name)
        if path:
            return path
    for candidate in (
        r"C:\Program Files\7-Zip\7z.exe",
        r"C:\Program Files (x86)\7-Zip\7z.exe",
        "/usr/bin/7z",
        "/usr/bin/7zz",
    ):
        if os.path.exists(candidate):
            return candidate
    return None


def parse_7z_listing(text: str) -> dict[str, dict[str, str]]:
    entries: dict[str, dict[str, str]] = {}
    current: dict[str, str] = {}
    blocks: list[dict[str, str]] = []
    for raw_line in text.splitlines():
        line = raw_line.rstrip("\r")
        if not line.strip() or line.startswith("---"):
            if current:
                blocks.append(current)
                current = {}
            continue
        if " = " in line:
            key, value = line.split(" = ", 1)
            current[key.strip()] = value.strip()
    if current:
        blocks.append(current)
    for block in blocks:
        path = block.get("Path", "")
        if not path or ("Folder" not in block and "Size" not in block):
            continue
        entries[path.replace("\\", "/")] = block
    return entries


def check_7z(checks: Checks, scratch: str) -> None:
    seven = find_7z()
    checks.ok(seven is not None, "7-Zip is available for timestamp verification")
    if not seven:
        return
    result = subprocess.run(
        [seven, "l", "-slt", scratch],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        errors="replace",
    )
    checks.ok(result.returncode == 0, "7-Zip lists the scratch image (exit 0)")
    entries = parse_7z_listing(result.stdout)
    host = entries.get("host.txt", {})
    checks.ok(
        host.get("Modified", "").startswith("2024-03-04 05:06:08"),
        f"7-Zip shows host-made file original date (got {host.get('Modified')})",
    )
    new_a = entries.get("new-a.txt", {})
    checks.ok(
        new_a.get("Modified", "").startswith("2026-12-17 10:"),
        f"7-Zip shows plausible current date for new file (got {new_a.get('Modified')})",
    )
    second = entries.get("second.txt", {})
    renamed = entries.get("renamed.txt", {})
    checks.ok(
        second.get("Modified", "").startswith("2026-12-17 10:")
        and renamed.get("Modified", "").startswith("2026-12-17 10:"),
        "7-Zip shows current dates for second.txt and renamed.txt",
    )
    copy = entries.get("copy.bin", {})
    checks.ok(
        copy.get("Size") == "8192",
        f"7-Zip sees flushed copy.bin with 8192 bytes (got size={copy.get('Size')})",
    )
    new_attrs = new_a.get("Attributes", "")
    checks.ok(
        all(flag in new_attrs for flag in "RHSA"),
        f"7-Zip shows hidden+system+read-only on new-a.txt (got Attributes={new_attrs!r})",
    )
    dir_attrs = entries.get("newdir", {}).get("Attributes", "")
    checks.ok(
        all(flag in dir_attrs for flag in "RHSD"),
        f"7-Zip shows hidden+system+read-only on newdir (got Attributes={dir_attrs!r})",
    )
    workdir = tempfile.mkdtemp(prefix="forgeframe-m5c-extract-")
    try:
        xcode = subprocess.run(
            [seven, "x", "-y", f"-o{workdir}", scratch],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        ).returncode
        checks.ok(xcode == 0, "7-Zip extracts the scratch image without errors")
        copy_path = os.path.join(workdir, "copy.bin")
        if os.path.exists(copy_path):
            data = open(copy_path, "rb").read()
            expected = bytes(i & 0xFF for i in range(8192))
            checks.ok(data == expected, "copy.bin content matches the bytes written before shutdown")
        else:
            checks.ok(False, "copy.bin present in 7-Zip extraction")
    finally:
        shutil.rmtree(workdir, ignore_errors=True)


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
        report = json.load(open(report_path, "r", encoding="utf-8"))
    except (OSError, ValueError) as error:
        checks.ok(False, f"host FAT32 checker JSON report readable ({error})")
        return {}
    checks.ok(
        report.get("ok") is True and not report.get("issues"),
        f"host FAT32 report ok with no issues (issues={report.get('issues')})",
    )
    checks.ok(report.get("clean_bit") is True, "host FAT32 clean-shutdown bit set after shutdown")
    checks.ok(report.get("fat_copies_match") is True, "host FAT32 FAT copies match")
    checks.ok(report.get("lost_clusters") == 0, "host FAT32 lost clusters 0")
    checks.ok(
        report.get("fsinfo_free") == report.get("free_clusters"),
        f"FSInfo free ({report.get('fsinfo_free')}) == actual free ({report.get('free_clusters')})",
    )
    entries = {entry["path"]: entry for entry in report.get("entries", [])}
    for name in ("host.txt", "new-a.txt", "second.txt", "renamed.txt", "copy.bin"):
        checks.ok(name in entries, f"host checker sees {name}")
    host_entry = entries.get("host.txt", {})
    checks.ok(
        host_entry.get("modified_dos") == HOST_DOS,
        f"host checker shows preserved host.txt mtime 0x{HOST_DOS:08x} (got {host_entry.get('modified_dos')}, {host_entry.get('mtime')})",
    )
    new_a_entry = entries.get("new-a.txt", {})
    new_a_attr = new_a_entry.get("attr", 0)
    checks.ok(
        (new_a_attr & 0x27) == 0x27 and (new_a_attr & 0x10) == 0,
        f"host checker shows hidden+system+read-only+archive on new-a.txt (attr=0x{new_a_attr:02x})",
    )
    dir_entry = entries.get("newdir", {})
    dir_attr = dir_entry.get("attr", 0)
    checks.ok(
        (dir_attr & 0x17) == 0x17 and (dir_attr & 0x20) == 0,
        f"host checker shows hidden+system+read-only+directory on newdir (attr=0x{dir_attr:02x})",
    )
    host_attr = host_entry.get("attr", 0)
    checks.ok(
        (host_attr & 0x07) == 0,
        f"host checker shows refused set_attr bits left host.txt unchanged (attr=0x{host_attr:02x})",
    )
    return report


def launch(image: str, scratch: str, log_path: str, memory: str, machine: str, timeout: float):
    qemu_mod = __import__("qemu")
    ovmf = __import__("ovmf")
    qemu_path = qemu_mod.find_qemu(None)
    ovmf_code = ovmf.find_code(None)
    ovmf_vars = ovmf.find_vars(None)
    temp_dir = tempfile.mkdtemp(prefix="forgeframe-m5c-ovmf-")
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
                no_reboot=False,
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
        if os.environ.get("M5C_SHOW_QEMU_STDERR"):
            try:
                text = open(stderr_path, "r", encoding="utf-8", errors="replace").read().strip()
                if text:
                    print(f"  qemu stderr: {text}")
            except OSError:
                pass
        shutil.rmtree(temp_dir, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default="q35")
    parser.add_argument("--timeout", type=float, default=240.0)
    parser.add_argument("--scratch", required=True)
    args = parser.parse_args()

    log_path = args.log_prefix + ".log"
    generate_scratch(args.scratch)
    status, timed_out, error = launch(
        args.image, args.scratch, log_path, args.memory, args.machine, args.timeout
    )
    text = open(log_path, "r", encoding="utf-8", errors="replace").read() if os.path.exists(log_path) else ""
    checks = Checks()
    checks.ok(
        status == 0 and not timed_out,
        f"QEMU exits 0 on ACPI shutdown/restart path (status={status}, timeout={timed_out}, error={error})",
    )
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL")
    checks.ok("FORGEFRAME: EXCEPTION!" not in text, "no ring-0 exception")
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )
    for marker in (
        "FORGEFRAME: m5c gate begin",
        "FORGEFRAME: m5c gate facp-fixtures passed=6/6 pass=yes",
        "FORGEFRAME: m5c gate boot phase=first",
        "FORGEFRAME: m5c gate boot phase=second marker-present=yes",
        "FORGEFRAME: M5C PASS",
    ):
        checks.ok(marker in text, f"gate marker present: {marker}")
    checks.ok(
        re.search(r"FORGEFRAME: m5c acpi fadt .*shutdown-path=(pm1|qemu-fallback)", text) is not None,
        "ACPI FADT parsed and shutdown path logged",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5p acpi dsdt .*length=(\d+) max-bytes=1048576 checksum=ok s5=parsed", text) is not None
        and int(re.search(r"FORGEFRAME: m5p acpi dsdt .*length=(\d+)", text).group(1)) > 4096,
        "live DSDT larger than 4 KiB loaded with full checksum and _S5 parsed",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5c shutdown acpi path=pm1 source=dsdt-s5", text) is not None,
        "live QEMU power-off used the DSDT _S5 value (source=dsdt-s5)",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5c shutdown acpi .*source=qemu-fallback", text) is None,
        "live QEMU power-off did not use the QEMU fallback port",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5c restart acpi path=fadt-reset\b", text) is not None
        or re.search(r"FORGEFRAME: m5c restart acpi path=keyboard-controller\b", text) is not None,
        "restart used FADT reset register or keyboard-controller fallback",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5c shutdown prepared pid=\d+ mode=restart fat-flush=\S+ fat-clean=yes compositor-stopped=yes action=restart", text) is not None,
        "restart prepared: FAT clean, compositor stopped",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5c shutdown prepared pid=\d+ mode=power-off fat-flush=\S+ fat-clean=yes compositor-stopped=(yes|no) action=power-off", text) is not None,
        "power-off prepared: FAT clean and logged",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5c shutdown refused pid=\d+ reason=not-shell ret=-3", text) is not None,
        "non-shell shutdown refused with -3",
    )
    for pattern, label in (
        (r"FORGEFRAME: m5c user host-file .* preserved=yes", "host-made file dates preserved"),
        (r"FORGEFRAME: m5c user new-file .* pass=yes", "new file has plausible current dates and attrs"),
        (r"FORGEFRAME: m5c user readdir .* pass=yes", "readdir exposes modified time and attributes"),
        (r"FORGEFRAME: m5c user mkdir .* pass=yes", "mkdir sets directory dates and attr"),
        (r"FORGEFRAME: m5c user set-attr file-ret=0 dir-ret=0 file-attr=0x00000027 readdir-file-attr=0x00000027 dir-attr=0x00000017 readdir-dir-attr=0x00000017 .*host-unchanged=yes ram=-3 mount=-3 missing=-5 empty=-1 pass=yes", "set_attr sets hidden/system/read-only on file and folder and refuses other bits, /ram and missing paths"),
        (r"FORGEFRAME: m5c user ordering .* pass=yes", "files written seconds apart order correctly"),
        (r"FORGEFRAME: m5c user rename-created-before=\S+ after=\S+ .* created-kept=yes .* pass=yes", "rename keeps created time; write/truncate update modified"),
        (r"FORGEFRAME: m5c user process-list count=\d+ .* self-found=yes compositor=\d+ pass=yes", "process list matches known processes"),
        (r"FORGEFRAME: m5c user cpu-ticks pid=\d+ first=\d+ second=\d+ rose=yes pass=yes", "CPU ticks rise for busy process"),
        (r"FORGEFRAME: m5c user shell-kill target=\d+ ret=0 reaped=yes status=0x0000000e status-reason=14 pass=yes", "shell kills spawned program"),
        (r"FORGEFRAME: m5c user kill-compositor target=\d+ ret=-3 expected=-3 pass=yes", "shell cannot kill compositor"),
        (r"FORGEFRAME: m5c user non-shell-child pid=\d+ reaped=yes status=0 pass=yes", "non-shell child refused shutdown and system kill"),
        (r"FORGEFRAME: m5c user child self-found=yes shutdown-ret=-3 compositor=\d+ kill-compositor-ret=-3 pass=yes", "non-shell child logs both -3 refusals"),
        (r"FORGEFRAME: m5c user first-boot checks=(\d+) passed=(\d+) marker=yes pass=yes", "first-boot driver checks passed"),
        (r"FORGEFRAME: m5c user second-boot marker-present .*", "second boot reached driver after restart"),
        (r"FORGEFRAME: m5c user copy-in-progress path=/disk/copy.bin bytes=8192 fd-open=yes action=shutdown-poweroff", "file copy open during power off"),
        (r"FORGEFRAME: m5c acpi facp-fixture case=bad-signature expect=reject result=facp-bad-signature pass=yes", "malformed FADT signature rejected"),
        (r"FORGEFRAME: m5c acpi facp-fixture case=bad-checksum expect=reject result=facp-bad-checksum pass=yes", "malformed FADT checksum rejected"),
        (r'FORGEFRAME: m5c fs stat pid=\d+ path="/disk/new-a\.txt" .* modified-dos=0x[0-9a-f]{8} .* ret=0', "stat syscall logged metadata"),
    ):
        checks.ok(re.search(pattern, text) is not None, label)
    checks.ok(
        re.search(r"FORGEFRAME: m5a kill refused .* reason=system-process ret=-3", text) is not None,
        "kernel refused kill of compositor as system-process",
    )
    checks.ok(
        re.search(r"FORGEFRAME: m5a kill parent=\d+ child=\d+ result=killed status=0x[0-9a-f]+ reason=killed-by-shell ret=0", text) is not None,
        "kernel logged shell kill with killed-by-shell reason",
    )
    # CPU ticks must strictly rise between the two snapshots.
    cpu = re.search(r"FORGEFRAME: m5c user cpu-ticks pid=\d+ first=(\d+) second=(\d+) ", text)
    if cpu is not None:
        checks.ok(int(cpu.group(2)) > int(cpu.group(1)), "CPU tick snapshot increased")
    check_fat32(checks, args.scratch, log_path)
    check_7z(checks, args.scratch)
    print(
        f"\nM5C GATE: {'PASS' if checks.failures == 0 else 'FAIL'} "
        f"checks={checks.passed}/{checks.passed + checks.failures} memory={args.memory} machine={args.machine}",
        flush=True,
    )
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
