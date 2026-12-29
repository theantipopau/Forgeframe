#!/usr/bin/env python3
"""Release gate for the versioned Forgeframe preview image.

Checks:
  * the raw .img boots to the desktop in QEMU on NVMe, AHCI and virtio-blk
    disks, mounts the GPT data partition as /disk, loads the M4V UI font and
    FFICON2 icons read-only from /disk/system, and leaves the image
    unchanged (the preview data partition is read-only);
  * the .vdi converts back to an identical raw image (SHA-256 equal);
  * the .vmdk, when given, also converts back to an identical raw image.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import ovmf  # noqa: E402
import qemu as qemu_mod  # noqa: E402

DESKTOP_MARKERS = (
    "FORGEFRAME: boot profile=desktop",
    "FORGEFRAME: m3d fat mount source=gpt",
    "FORGEFRAME: m4v1 compositor ui-font path=/disk/system/fonts/forgeframe-sans-100.fffont scale=100 status=ok reason=ok source=shm ",
    "FORGEFRAME: m4v2 compositor ui-icons path=/disk/system/icons/forgeframe-icons-100.fficon scale=100 status=ok reason=ok source=shm ",
    "FORGEFRAME: m4c shell ui-font path=/disk/system/fonts/forgeframe-sans-100.fffont scale=100 status=ok reason=ok source=shm-ro ",
    "FORGEFRAME: m4v2 ui-icons path=/disk/system/icons/forgeframe-icons-100.fficon scale=100 status=ok reason=ok source=shm-ro ",
    "FORGEFRAME: m4c shell taskbar shown w=1280 h=48",
    "FORGEFRAME: m4c shell ready pid=",
)


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def find_qemu_img(qemu: str) -> str:
    directory = os.path.dirname(qemu)
    for name in ("qemu-img.exe", "qemu-img"):
        candidate = os.path.join(directory, name)
        if os.path.isfile(candidate):
            return candidate
    found = shutil.which("qemu-img")
    if found:
        return found
    raise SystemExit("error: qemu-img not found next to QEMU (run scripts/fetch-deps.sh)")


def boot_arguments(
    bus: str,
    image: str,
    qemu: str,
    ovmf_code: str,
    ovmf_vars: str,
    serial_log: str,
    memory: str,
) -> list[str]:
    args = [
        qemu,
        "-machine", "pc,accel=tcg",
        "-m", memory,
        "-smp", "1",
        "-cpu", "qemu64,+smep,+smap",
        "-drive", f"if=pflash,format=raw,readonly=on,file={ovmf_code}",
        "-drive", f"if=pflash,format=raw,file={ovmf_vars}",
        "-display", "none",
        "-vga", "none",
        "-device", "VGA,xres=1280,yres=800",
        "-serial", f"file:{serial_log}",
        "-monitor", "none",
        "-no-reboot",
        "-netdev", "user,id=u0",
        "-device", "e1000,netdev=u0,mac=52:54:00:12:34:56",
    ]
    if bus == "nvme":
        args += [
            "-drive", f"file={image},format=raw,if=none,id=ffboot",
            "-device", "nvme,drive=ffboot,serial=FFRELEASE1",
        ]
    elif bus == "ahci":
        args += [
            "-device", "ahci,id=ahci0",
            "-drive", f"file={image},format=raw,if=none,id=ffboot",
            "-device", "ide-hd,drive=ffboot,bus=ahci0.0,serial=FFRELEASE1",
        ]
    elif bus == "virtio":
        args += [
            "-drive", f"file={image},format=raw,if=none,id=ffboot",
            "-device", "virtio-blk-pci,drive=ffboot,disable-legacy=on",
        ]
    else:
        raise ValueError(f"unknown bus: {bus}")
    return args


def read_text(path: str) -> str:
    try:
        with open(path, "rb") as handle:
            return handle.read().decode("utf-8", "replace").replace("\r", "")
    except OSError:
        return ""


def boot_check(bus: str, image: str, args: argparse.Namespace, work_dir: str) -> bool:
    serial_log = os.path.join(work_dir, f"serial-{bus}.log")
    ovmf_vars = os.path.join(work_dir, f"vars-{bus}.fd")
    stderr_log = os.path.join(work_dir, f"stderr-{bus}.log")
    if os.path.exists(serial_log):
        os.remove(serial_log)
    ovmf.prepare_vars(ovmf.find_vars(None), ovmf_vars)
    command = boot_arguments(
        bus,
        image,
        qemu_mod.find_qemu(None),
        ovmf.find_code(None),
        ovmf_vars,
        serial_log,
        args.memory,
    )
    with open(stderr_log, "wb") as stderr_handle:
        process = subprocess.Popen(
            command,
            stdout=subprocess.DEVNULL,
            stderr=stderr_handle,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
    deadline = time.monotonic() + args.timeout
    text = ""
    try:
        while time.monotonic() < deadline:
            text = read_text(serial_log)
            if all(marker in text for marker in DESKTOP_MARKERS):
                break
            if process.poll() is not None:
                text = read_text(serial_log)
                break
            time.sleep(0.25)
    finally:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
    text = read_text(serial_log)
    missing = [marker for marker in DESKTOP_MARKERS if marker not in text]
    panic = "FORGEFRAME: PANIC" in text
    refused = "FORGEFRAME: m3d fat mount refused" in text
    ok = not missing and not panic and not refused
    if ok:
        print(f"  [ok  ] {bus}: boots to the desktop and mounts /disk from the GPT data partition", flush=True)
    else:
        print(f"  [FAIL] {bus}: boot check failed", flush=True)
        if missing:
            print(f"         missing marker(s): {missing}", flush=True)
        if panic:
            print("         serial log contains FORGEFRAME: PANIC", flush=True)
        if refused:
            print("         serial log contains m3d fat mount refused", flush=True)
        tail = "\n".join(text.splitlines()[-25:])
        print(f"         --- serial tail ---\n{tail}", flush=True)
        stderr = read_text(stderr_log)[-2000:]
        if stderr:
            print(f"         --- qemu stderr ---\n{stderr}", flush=True)
    return ok


def convert_back(qemu_img: str, source: str, fmt: str, destination: str) -> str:
    if os.path.exists(destination):
        os.remove(destination)
    subprocess.run(
        [qemu_img, "convert", "-f", fmt, "-O", "raw", source, destination],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    return sha256_file(destination)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, help="release .img file")
    parser.add_argument("--vdi", required=True, help="release .vdi file")
    parser.add_argument("--vmdk", default=None, help="release .vmdk file (optional)")
    parser.add_argument("--memory", default="512M")
    parser.add_argument("--timeout", type=float, default=180.0)
    args = parser.parse_args()

    for path in (args.image, args.vdi) + ((args.vmdk,) if args.vmdk else ()):
        if not os.path.isfile(path):
            raise SystemExit(f"error: missing release artefact: {path}")

    failures = 0
    image_hash = sha256_file(args.image)
    print(f"release image: {args.image} ({os.path.getsize(args.image)} bytes)", flush=True)
    print(f"sha256: {image_hash}", flush=True)

    work_dir = tempfile.mkdtemp(prefix="forgeframe-release-")
    try:
        for bus in ("nvme", "ahci", "virtio"):
            if not boot_check(bus, args.image, args, work_dir):
                failures += 1
        after_hash = sha256_file(args.image)
        if after_hash == image_hash:
            print("  [ok  ] raw image is byte-identical after the boot checks", flush=True)
        else:
            print("  [FAIL] raw image changed during the boot checks", flush=True)
            failures += 1

        qemu_img = find_qemu_img(qemu_mod.find_qemu(None))
        back_raw = os.path.join(work_dir, "from-vdi.raw")
        vdi_hash = convert_back(qemu_img, args.vdi, "vdi", back_raw)
        if vdi_hash == image_hash:
            print("  [ok  ] .vdi converts back to the identical raw image", flush=True)
        else:
            print(f"  [FAIL] .vdi converts back to {vdi_hash}, expected {image_hash}", flush=True)
            failures += 1

        if args.vmdk:
            back_raw = os.path.join(work_dir, "from-vmdk.raw")
            vmdk_hash = convert_back(qemu_img, args.vmdk, "vmdk", back_raw)
            if vmdk_hash == image_hash:
                print("  [ok  ] .vmdk converts back to the identical raw image", flush=True)
            else:
                print(f"  [FAIL] .vmdk converts back to {vmdk_hash}, expected {image_hash}", flush=True)
                failures += 1
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)

    if failures:
        print(f"\nRELEASE GATE: FAIL ({failures} check(s) failed)", flush=True)
        return 1
    print(
        "\nRELEASE GATE: PASS (NVMe, AHCI and virtio-blk desktop boots; "
        "M4V UI font and FFICON2 icons shared read-only; VDI and VMDK round trip identical)",
        flush=True,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
