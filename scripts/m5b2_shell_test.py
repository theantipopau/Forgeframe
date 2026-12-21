#!/usr/bin/env python3
"""M5B-2 shell gate: run the /disk/bin network tools from the normal shell.

Seeds a fresh 64 MiB FAT32 scratch disk from the staged `m5b2-disk` directory,
boots the normal Forgeframe image with QEMU user-mode networking and a pcap on
the virtio-net port, then drives COM1: help, hostname, ipconfig, ipconfig /all,
nslookup example.com, ping -n 2 10.0.2.2 and ping -n 1 example.com. Outputs are
checked against the documented Windows-familiar formats; no Microsoft branding
or wording may appear.
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m3b_test  # noqa: E402
import serial_tail  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("m5b2-disk")
SCRATCH_BYTES = 64 * 1024 * 1024
TOOLS = ("ping", "ipconfig", "nslookup", "hostname")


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
        raise RuntimeError(f"M5B-2 staging directory missing: {STAGE_DIR}")
    bin_dir = os.path.join(STAGE_DIR, "bin")
    for name in TOOLS:
        if not os.path.isfile(os.path.join(bin_dir, name)):
            raise RuntimeError(f"M5B-2 staged tool missing: {bin_dir}/{name}")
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


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default=os.path.join(ROOT, "build", "forgeframe.img"))
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--timeout", type=float, default=90.0)
    args = parser.parse_args()

    checks = Checks()
    log_path = args.log_prefix + ".log"
    pcap_path = args.log_prefix + ".pcap"
    scratch = args.log_prefix + "-scratch.img"
    generate_scratch(scratch)
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    guest = m3b_test.Guest(
        args.image,
        "256M",
        min(args.timeout, 120.0),
        log_path,
        virtio_disk=scratch,
        net_pcap=pcap_path,
        net_user=True,
        net_socket=False,
    )
    transcript: list[tuple[str, str]] = []
    try:
        guest.wait_prompt(timeout=45.0)

        def run(command: str, timeout: float = 30.0) -> str:
            output = guest.run_command(command, timeout=timeout)
            transcript.append((command, output))
            return output

        help_out = run("help")
        checks.ok(
            all(name in help_out for name in TOOLS),
            "help lists ping, ipconfig, nslookup and hostname",
        )
        checks.ok(
            "send ICMP echoes (-n count, -t until killed)" in help_out
            and "show IPv4 configuration (adapter details)" in help_out
            and "resolve an IPv4 address through the DNS client" in help_out
            and "print this Forgeframe computer name" in help_out,
            "help describes the four network tools",
        )

        host_out = run("hostname")
        checks.ok("forgeframe" in host_out, "hostname prints forgeframe")

        ip_out = run("ipconfig")
        checks.ok("Forgeframe IP Configuration" in ip_out, "ipconfig heading")
        checks.ok(
            "Ethernet adapter Forgeframe Ethernet:" in ip_out,
            "ipconfig adapter name is Forgeframe Ethernet",
        )
        checks.ok(
            "IPv4 Address. . . . . . . . . . . : 10.0.2.15" in ip_out
            and "Subnet Mask . . . . . . . . . . . : 255.255.255.0" in ip_out
            and "Default Gateway . . . . . . . . . : 10.0.2.2" in ip_out,
            "ipconfig shows IPv4 address, subnet mask and default gateway",
        )
        checks.ok(
            "(Preferred)" not in ip_out and "DHCP Server" not in ip_out,
            "plain ipconfig omits /all-only fields",
        )

        all_out = run("ipconfig /all")
        checks.ok(
            "Host Name . . . . . . . . . . . . : forgeframe" in all_out
            and "Physical Address. . . . . . . . . : 52-54-00-12-34-56" in all_out,
            "ipconfig /all shows host name and MAC address",
        )
        checks.ok(
            "DHCP Enabled. . . . . . . . . . . : Yes" in all_out
            and "DHCP Server . . . . . . . . . . . : 10.0.2.2" in all_out
            and "DNS Servers . . . . . . . . . . . : 10.0.2.3" in all_out,
            "ipconfig /all shows DHCP enabled, DHCP server and DNS servers",
        )
        checks.ok(
            re.search(
                r"Lease Obtained\. \. \. \. \. \. \. \. \. \. : \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}",
                all_out,
            )
            is not None
            and re.search(
                r"Lease Expires \. \. \. \. \. \. \. \. \. \. : \d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}",
                all_out,
            )
            is not None,
            "ipconfig /all shows lease obtained and expiry times",
        )
        checks.ok(
            "IPv4 Address. . . . . . . . . . . : 10.0.2.15(Preferred)" in all_out,
            "ipconfig /all marks the IPv4 address Preferred",
        )

        ns_out = run("nslookup example.com", timeout=45.0)
        checks.ok(
            "Server:  forgeframe-dns" in ns_out and "Address:  10.0.2.3" in ns_out,
            "nslookup shows server name and DNS server address",
        )
        checks.ok("Name:    example.com" in ns_out, "nslookup shows queried name")
        ns_addresses = re.findall(
            r"(?m)^Address:  (\d+\.\d+\.\d+\.\d+)\s*$", ns_out
        )
        checks.ok(len(ns_addresses) >= 1, f"nslookup resolved {ns_addresses}")

        ping_out = run("ping -n 2 10.0.2.2", timeout=45.0)
        checks.ok(
            "Pinging 10.0.2.2 with 32 bytes of data:" in ping_out,
            "ping prints the Pinging header",
        )
        replies = re.findall(
            r"Reply from 10\.0\.2\.2: bytes=32 time=\d+ms TTL=\d+", ping_out
        )
        checks.ok(len(replies) == 2, f"ping got 2 replies with time and TTL ({len(replies)})")
        checks.ok(
            "Ping statistics for 10.0.2.2:" in ping_out
            and "Packets: Sent = 2, Received = 2, Lost = 0 (0% loss)," in ping_out
            and "Approximate round trip times in milli-seconds:" in ping_out
            and re.search(r"Minimum = \d+ms, Maximum = \d+ms, Average = \d+ms", ping_out)
            is not None,
            "ping prints packet and round-trip statistics",
        )

        named_ping = run("ping -n 1 example.com", timeout=45.0)
        checks.ok(
            "Pinging example.com with 32 bytes of data:" in named_ping
            and re.search(r"Reply from \d+\.\d+\.\d+\.\d+: bytes=32 time=\d+ms TTL=\d+", named_ping)
            is not None,
            "ping resolves a host name through DNS and gets a reply",
        )

        full_text = guest.text()
        checks.ok("Forgeframe" in full_text, "guest log readable")
        checks.ok("microsoft" not in full_text.lower(), "no Microsoft wording in tool output")
        checks.ok("FORGEFRAME: PANIC" not in full_text, "no kernel PANIC")
        checks.ok("FORGEFRAME: FATAL" not in full_text, "no kernel FATAL")
        checks.ok("FORGEFRAME: EXCEPTION!" not in full_text, "no ring-0 exception")
        checks.ok(
            serial_tail.serial_dropped_count(full_text) == 0,
            "no dropped serial bytes",
        )
        checks.ok(os.path.isfile(pcap_path) and os.path.getsize(pcap_path) > 24, "pcap evidence written")
    finally:
        guest.close()
        try:
            with open(log_path, "r", encoding="utf-8", errors="replace") as handle:
                final_text = handle.read()
        except OSError:
            final_text = ""
        checks.ok("FORGEFRAME: PANIC" not in final_text, "final log has no PANIC")
        checks.ok("FORGEFRAME: FATAL" not in final_text, "final log has no FATAL")
        checks.ok("microsoft" not in final_text.lower(), "final log has no Microsoft wording")
        for command, output in transcript:
            print(f"  -- {command}: {len(output)} bytes")

    print()
    print(
        f"M5B-2 SHELL GATE: {'PASS' if checks.failures == 0 else 'FAIL'} "
        f"checks={checks.passed}/{checks.passed + checks.failures} "
        f"log={log_path} pcap={pcap_path}"
    )
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
