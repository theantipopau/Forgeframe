#!/usr/bin/env python3
"""The one definition of the Forgeframe test VM.

`smoke_test.py` and `screenshot.py` both launch the same machine. Keeping the
arguments here means the automated test and the visual check cannot drift apart.
`scripts/run.sh` is the interactive launcher and uses the same values from the
shell.

If the machine type, memory size, firmware layout, or disk interface changes,
change it here once.
"""

from __future__ import annotations

import os
import shutil

MACHINE = "pc"
MEMORY = "256M"
SMP = "1"
# The default qemu64 model hides SMEP/SMAP. M2A enables SMEP (and SMAP when
# available) and fails closed without it, so the test VM requests the two
# features explicitly. x2apic_test.py passes --cpu max instead.
DEFAULT_CPU = "qemu64,+smep,+smap"
TEST_EXIT_DEVICE = ("-device", "isa-debug-exit,iobase=0xf4,iosize=0x04")
# Deterministic gate time. Only gate/test launchers pass this explicitly; the
# default leaves QEMU on the host RTC so normal boots and screenshot captures
# show real time.
GATE_RTC_BASE = "2026-12-17T00:00:00"


def find_qemu(explicit: str | None) -> str:
    """Locate the pinned QEMU, with explicit, environment, and PATH fallbacks."""
    candidates = []
    if explicit:
        candidates.append(explicit)
    if os.environ.get("QEMU"):
        candidates.append(os.environ["QEMU"])
    candidates.append(os.path.join("tools", "qemu", "qemu-system-x86_64.exe"))
    candidates.append(os.path.join("tools", "qemu", "qemu-system-x86_64"))
    found = shutil.which("qemu-system-x86_64")
    if found:
        candidates.append(found)
    for candidate in candidates:
        if candidate and os.path.isfile(candidate):
            return candidate
    raise SystemExit(
        "error: qemu-system-x86_64 not found. Run scripts/fetch-deps.sh, or pass --qemu."
    )


def guest_arguments(
    *,
    image: str,
    ovmf_code: str,
    ovmf_vars: str,
    accel: str = "tcg",
    serial_path: str | None = None,
    serial_tcp_port: int | None = None,
    qmp_port: int | None = None,
    test_exit: bool = False,
    memory: str | None = None,
    cpu: str | None = None,
    resolution: tuple[int, int] | None = None,
    virtio_blk_disk: str | None = None,
    nvme_disk: str | None = None,
    ahci_disk: str | None = None,
    ahci_serial: str = "FFSATA01",
    machine: str | None = None,
    rtc_base: str | None = None,
    net_socket_port: int | None = None,
    net_pcap: str | None = None,
    net_mac: str = "52:54:00:12:34:56",
    net_device: str = "virtio",
    net_user: bool = True,
    net_socket: bool | None = None,
    net_none: bool = False,
    no_reboot: bool = True,
    machine_options: str | None = None,
    usb_devices: list[str] | None = None,
) -> list[str]:
    """QEMU arguments for one Forgeframe boot.

    `serial_path` sends COM1 output to a per-run file (headless; the default for
    gates, tailed by `serial_tail.SerialTail` in a reader thread, so QEMU can
    never block on a full pipe or socket). `serial_tcp_port` exposes COM1 on a
    localhost TCP socket only for the gates that must type into COM1 (M3B/M3D/
    M3E shell tests and `screenshot --send`); the same reader thread drains that
    socket continuously into the per-run log. QMP always uses its own socket.
    Without both, serial is multiplexed onto stdio. `test_exit` adds the
    QEMU-only exit device, so only the test image should ask for it.
    `rtc_base` is opt-in: gate launchers pass `GATE_RTC_BASE` for a fixed
    deterministic clock; normal boots and screenshot captures keep the host
    RTC (real time).
    """
    machine_spec = f"{machine or MACHINE}{machine_options or ''},accel={accel}"
    arguments = [
        "-machine", machine_spec,
        "-m", memory or MEMORY,
        "-smp", SMP,
        "-drive", f"if=pflash,format=raw,readonly=on,file={ovmf_code}",
        "-drive", f"if=pflash,format=raw,file={ovmf_vars}",
        "-drive", f"file={image},format=raw,media=disk,if=ide,index=0",
        "-display", "none",
        "-serial",
        (
            f"tcp:127.0.0.1:{serial_tcp_port},server=on,wait=off"
            if serial_tcp_port is not None
            else (f"file:{serial_path}" if serial_path else "mon:stdio")
        ),
        "-monitor", "none",
    ]
    if no_reboot:
        arguments += ["-no-reboot"]
    if rtc_base is not None:
        arguments += ["-rtc", f"base={rtc_base},clock=vm"]
    arguments += ["-cpu", cpu or DEFAULT_CPU]
    if qmp_port is not None:
        arguments += ["-qmp", f"tcp:127.0.0.1:{qmp_port},server=on,wait=off"]
    if test_exit:
        arguments += list(TEST_EXIT_DEVICE)
    if usb_devices:
        for spec in usb_devices:
            arguments += ["-device", spec]
    if resolution is not None:
        width, height = resolution
        arguments += [
            "-vga", "none",
            "-device", f"VGA,xres={width},yres={height}",
        ]
    if virtio_blk_disk is not None:
        # Scratch data disk only. The boot image stays on the IDE controller;
        # this drive is never a boot candidate.
        arguments += [
            "-drive", f"file={virtio_blk_disk},format=raw,if=none,id=m3cscratch",
            "-device", "virtio-blk-pci,drive=m3cscratch,disable-legacy=on",
        ]
    if nvme_disk is not None:
        # Scratch data disk only. The boot image stays on the IDE controller;
        # this drive is never a boot candidate.
        arguments += [
            "-drive", f"file={nvme_disk},format=raw,if=none,id=nvmedisk",
            "-device", "nvme,drive=nvmedisk,serial=FFNVME01",
        ]
    if ahci_disk is not None:
        # Scratch SATA disk on a dedicated AHCI controller. The boot image stays
        # on the machine's default IDE controller (PIIX3 on pc), so the only
        # AHCI controller in the VM is this one.
        arguments += [
            "-device", "ahci,id=ahci0",
            "-drive", f"file={ahci_disk},format=raw,if=none,id=ahciscratch",
            "-device", f"ide-hd,drive=ahciscratch,bus=ahci0.0,serial={ahci_serial}",
        ]
    has_network = net_socket_port is not None or net_pcap is not None or net_socket is not None
    if net_none and has_network:
        raise ValueError("net_none cannot be combined with other network options")
    if has_network:
        # M5B/M5B-2: optional user-mode slirp (10.0.2.15, gateway 10.0.2.2)
        # and/or a localhost socket peer share a hub with the modern virtio-net
        # device. The pcap filter-dump sits on the device port so it records
        # both directions. `net_user=False` gives a socket-only hub (peer DHCP
        # and DNS fixtures, or a silent fallback run); `net_socket=False` gives
        # user-mode networking only.
        if net_socket is None:
            net_socket = net_socket_port is not None
        if net_socket and net_socket_port is None:
            raise ValueError("net_socket requires net_socket_port")
        if not net_user and not net_socket:
            raise ValueError("network needs net_user or net_socket")
        arguments += ["-netdev", "hubport,id=hp2,hubid=0"]
        if net_user:
            arguments += [
                "-netdev", "user,id=u0",
                "-netdev", "hubport,id=hp0,hubid=0,netdev=u0",
            ]
        if net_socket:
            arguments += [
                "-netdev", f"socket,id=s0,listen=127.0.0.1:{net_socket_port}",
                "-netdev", "hubport,id=hp1,hubid=0,netdev=s0",
            ]
        if net_pcap is not None:
            arguments += [
                "-object", f"filter-dump,id=f0,netdev=hp2,file={net_pcap}",
            ]
        device = {
            "virtio": "virtio-net-pci,disable-legacy=on",
            "e1000": "e1000",
            "e1000e": "e1000e",
        }.get(net_device)
        if device is None:
            raise ValueError(f"unknown net_device: {net_device}")
        arguments += [
            "-device", f"{device},netdev=hp2,mac={net_mac}",
        ]
    elif net_none:
        # QEMU adds a default user-mode e1000 NIC when no network option is
        # given. The e1000 driver binds it, so a boot that must have no NIC
        # needs an explicit `-nic none`.
        arguments += ["-nic", "none"]
    return arguments
