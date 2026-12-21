#!/usr/bin/env python3
"""Milestone 5B gate: virtio-net, ARP and ICMP echo over QEMU user networking.

Present mode boots the `m5b-gate-test` image with user-mode slirp networking
(10.0.2.15, gateway 10.0.2.2), a localhost socket peer on the same hub and a
pcap filter-dump on the virtio-net port. The host peer waits for the guest's
`host-ready` marker, then injects real inbound ARP, echo requests, malformed
fixtures and a frame flood, and the harness checks serial counters, the socket
and the pcap evidence.

Absent mode boots the same image with no network device and expects the gate's
absent path (log and continue, exit 0x2e).
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import ovmf  # noqa: E402
import qemu as qemu_mod  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 91  # (0x2d << 1) | 1
ABSENT_EXIT = 93  # (0x2e << 1) | 1
GUEST_MAC = "52:54:00:12:34:56"
HOST_MAC_BYTES = bytes.fromhex("525400aabbcc")
HOST_MAC = "52:54:00:aa:bb:cc"
LOCAL_IP = "10.0.2.15"
GATEWAY_IP = "10.0.2.2"
PING_ID = 0x4D35
PING_SEQ = 1
HOST_ECHO_ID = 0x1234
MAGIC_SEQ = 0x00FF
FLOOD_DONE_SEQ = 0x00FE
FLOOD_FRAMES = 4000

FIXTURE_EXPECT = {
    "malformed": 9,
    "bad_checksum": 2,
    "fragments": 1,
    "arp_requests": 1,
    "echo_requests": 2,
    "echo_answered": 2,
}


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


def mac_bytes(text: str) -> bytes:
    return bytes(int(part, 16) for part in text.split(":"))


def mac_text(data: bytes) -> str:
    return ":".join(f"{byte:02x}" for byte in data)


def ip_bytes(text: str) -> bytes:
    return bytes(int(part) for part in text.split("."))


def ip_text(data: bytes) -> str:
    return ".".join(str(byte) for byte in data)


def inet_checksum(data: bytes) -> int:
    if len(data) % 2:
        data += b"\x00"
    total = 0
    for index in range(0, len(data), 2):
        total += (data[index] << 8) | data[index + 1]
    while total >> 16:
        total = (total & 0xFFFF) + (total >> 16)
    return (~total) & 0xFFFF


def build_eth(dst: bytes, src: bytes, ethertype: int, payload: bytes) -> bytes:
    return dst + src + struct.pack(">H", ethertype) + payload


def build_arp(
    opcode: int,
    sha: bytes,
    spa: bytes,
    tha: bytes,
    tpa: bytes,
    hlen: int = 6,
    plen: int = 4,
) -> bytes:
    return struct.pack(">HHBBH", 1, 0x0800, hlen, plen, opcode) + sha + spa + tha + tpa


def build_ipv4(
    src: bytes,
    dst: bytes,
    protocol: int,
    payload: bytes,
    *,
    identification: int = 0x1234,
    flags_fragment: int = 0x4000,
    total_len: int | None = None,
    bad_checksum: bool = False,
    options: bytes = b"",
) -> bytes:
    ihl = 5 + len(options) // 4
    total = 20 + len(options) + len(payload) if total_len is None else total_len
    header = bytearray(
        struct.pack(
            ">BBHHHBBH4s4s",
            (4 << 4) | ihl,
            0,
            total,
            identification,
            flags_fragment,
            64,
            protocol,
            0,
            src,
            dst,
        )
        + options
    )
    if bad_checksum:
        checksum = 0xDEAD
    else:
        checksum = inet_checksum(bytes(header[: 4 * ihl]))
    struct.pack_into(">H", header, 10, checksum)
    return bytes(header) + payload


def build_icmp(kind: int, ident: int, seq: int, payload: bytes, *, bad_checksum: bool = False) -> bytes:
    message = bytearray(struct.pack(">BBHHH", kind, 0, 0, ident, seq) + payload)
    checksum = 0xBEEF if bad_checksum else inet_checksum(bytes(message))
    struct.pack_into(">H", message, 2, checksum)
    return bytes(message)


def parse_eth(frame: bytes):
    if len(frame) < 14:
        return None
    return frame[0:6], frame[6:12], struct.unpack(">H", frame[12:14])[0], frame[14:]


def parse_arp_payload(payload: bytes):
    if len(payload) < 28:
        return None
    htype, ptype, hlen, plen, opcode = struct.unpack(">HHBBH", payload[:8])
    if hlen != 6 or plen != 4:
        return None
    return htype, ptype, opcode, payload[8:14], payload[14:18], payload[18:24], payload[24:28]


def parse_ipv4_payload(payload: bytes):
    if len(payload) < 20:
        return None
    version_ihl = payload[0]
    ihl = (version_ihl & 0x0F) * 4
    if version_ihl >> 4 != 4 or ihl < 20 or len(payload) < ihl:
        return None
    total = struct.unpack(">H", payload[2:4])[0]
    if total < ihl or total > len(payload):
        total = len(payload)
    protocol = payload[9]
    src = payload[12:16]
    dst = payload[16:20]
    return protocol, src, dst, payload[ihl:total]


def parse_icmp(message: bytes):
    if len(message) < 8:
        return None
    kind, code, _, ident, seq = struct.unpack(">BBHHH", message[:8])
    return kind, code, ident, seq, message[8:]


def read_pcap(path: str) -> list[bytes]:
    with open(path, "rb") as handle:
        data = handle.read()
    if len(data) < 24:
        return []
    magic = data[:4]
    if magic == b"\xd4\xc3\xb2\xa1":
        endian = "<"
        scale = 1
    elif magic == b"\xa1\xb2\xc3\xd4":
        endian = ">"
        scale = 1
    elif magic == b"\x4d\x3c\xb2\xa1":
        endian = "<"
        scale = 1
    elif magic == b"\xa1\xb2\x3c\x4d":
        endian = ">"
        scale = 1
    else:
        return []
    offset = 24
    frames: list[bytes] = []
    while offset + 16 <= len(data):
        _, _, incl_len, _ = struct.unpack(endian + "IIII", data[offset : offset + 16])
        offset += 16
        if incl_len > len(data) - offset:
            break
        frames.append(data[offset : offset + incl_len])
        offset += incl_len
    return frames


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


class SocketPeer:
    """Length-prefixed QEMU socket netdev peer: sends frames and drains replies."""

    def __init__(self, port: int, timeout: float) -> None:
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        deadline = time.time() + timeout
        while True:
            try:
                self.sock.connect(("127.0.0.1", port))
                break
            except OSError:
                if time.time() >= deadline:
                    self.sock.close()
                    raise
                time.sleep(0.05)
        self.sock.settimeout(0.2)
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self.frames: list[bytes] = []
        self._thread = threading.Thread(target=self._reader, daemon=True)
        self._thread.start()

    def _reader(self) -> None:
        buffer = bytearray()
        while not self._stop.is_set():
            try:
                chunk = self.sock.recv(65536)
            except socket.timeout:
                continue
            except OSError:
                break
            if not chunk:
                break
            buffer.extend(chunk)
            while len(buffer) >= 4:
                length = struct.unpack(">I", buffer[:4])[0]
                if len(buffer) < 4 + length:
                    break
                frame = bytes(buffer[4 : 4 + length])
                del buffer[: 4 + length]
                with self._lock:
                    self.frames.append(frame)

    def send(self, frame: bytes) -> None:
        with self._lock:
            self.sock.sendall(struct.pack(">I", len(frame)) + frame)

    def send_many(self, frames: list[bytes]) -> None:
        blob = b"".join(struct.pack(">I", len(frame)) + frame for frame in frames)
        with self._lock:
            self.sock.sendall(blob)

    def close(self) -> None:
        self._stop.set()
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass
        self._thread.join(timeout=1.0)


def wait_for_text(tail: serial_tail.SerialTail, marker: str, timeout: float, proc) -> str:
    deadline = time.time() + timeout
    while time.time() < deadline:
        text = tail.snapshot().decode("utf-8", errors="replace")
        if marker in text:
            return text
        if proc.poll() is not None:
            break
        time.sleep(0.01)
    return tail.snapshot().decode("utf-8", errors="replace")


def parse_kv(line: str) -> dict[str, str]:
    return {m.group(1): m.group(2) for m in re.finditer(r"([a-z0-9-]+)=([^ \r\n]+)", line)}


def host_fixtures(guest: bytes):
    """Return (arp request, echo requests, malformed fixtures) for the host peer."""
    bcast = b"\xff" * 6
    local_ip = ip_bytes(LOCAL_IP)
    gateway_ip = ip_bytes(GATEWAY_IP)
    arp_request = build_eth(
        bcast,
        HOST_MAC_BYTES,
        0x0806,
        build_arp(1, HOST_MAC_BYTES, gateway_ip, b"\x00" * 6, local_ip),
    )
    echo_256 = build_eth(
        guest,
        HOST_MAC_BYTES,
        0x0800,
        build_ipv4(
            gateway_ip,
            local_ip,
            1,
            build_icmp(8, HOST_ECHO_ID, 0x0100, b"forgeframe-echo!"),
            identification=0x2001,
        ),
    )
    echo_magic = build_eth(
        guest,
        HOST_MAC_BYTES,
        0x0800,
        build_ipv4(
            gateway_ip,
            local_ip,
            1,
            build_icmp(8, HOST_ECHO_ID, MAGIC_SEQ, b"magic-host-ready"),
            identification=0x2002,
        ),
    )
    echo_flood_done = build_eth(
        guest,
        HOST_MAC_BYTES,
        0x0800,
        build_ipv4(
            gateway_ip,
            local_ip,
            1,
            build_icmp(8, HOST_ECHO_ID, FLOOD_DONE_SEQ, b"magic-flood-done"),
            identification=0x2003,
        ),
    )

    # Malformed fixtures. Each is dropped and counted, never answered.
    fixtures: list[bytes] = []

    # 1. Short Ethernet frame (< 14 bytes).
    fixtures.append(guest[:6] + HOST_MAC_BYTES[:4])
    # 2. Truncated IPv4 header.
    fixtures.append(build_eth(guest, HOST_MAC_BYTES, 0x0800, b"\x45" + b"\x00" * 7))
    # 3. IPv4 total length larger than the received payload.
    fixtures.append(
        build_eth(
            guest,
            HOST_MAC_BYTES,
            0x0800,
            build_ipv4(gateway_ip, local_ip, 1, b"\x00" * 8, total_len=200),
        )
    )
    # 4. Bad IPv4 header checksum.
    fixtures.append(
        build_eth(
            guest,
            HOST_MAC_BYTES,
            0x0800,
            build_ipv4(
                gateway_ip,
                local_ip,
                1,
                build_icmp(8, 0x2222, 7, b"bad-ip-checksum!"),
                bad_checksum=True,
            ),
        )
    )
    # 5. IPv4 fragment: MF set with a valid header checksum; refused cleanly.
    fixtures.append(
        build_eth(
            guest,
            HOST_MAC_BYTES,
            0x0800,
            build_ipv4(
                gateway_ip,
                local_ip,
                1,
                build_icmp(8, 0x2223, 8, b"fragment-payload"),
                flags_fragment=0x2000,
            ),
        )
    )
    # 6. Truncated ARP payload.
    fixtures.append(build_eth(guest, HOST_MAC_BYTES, 0x0806, b"\x00" * 10))
    # 7. ARP hardware length 5 (wrong size).
    fixtures.append(
        build_eth(
            guest,
            HOST_MAC_BYTES,
            0x0806,
            build_arp(1, HOST_MAC_BYTES, gateway_ip, b"\x00" * 6, local_ip, hlen=5),
        )
    )
    # 8. ARP protocol length 8 (wrong size).
    fixtures.append(
        build_eth(
            guest,
            HOST_MAC_BYTES,
            0x0806,
            build_arp(1, HOST_MAC_BYTES, gateway_ip, b"\x00" * 6, local_ip, plen=8),
        )
    )
    # 9. Bad ICMP checksum.
    fixtures.append(
        build_eth(
            guest,
            HOST_MAC_BYTES,
            0x0800,
            build_ipv4(
                gateway_ip,
                local_ip,
                1,
                build_icmp(8, 0x2224, 9, b"bad-icmp-checksum", bad_checksum=True),
            ),
        )
    )
    # 10. Truncated ICMP message (4 bytes, below the 8-byte header).
    fixtures.append(
        build_eth(
            guest,
            HOST_MAC_BYTES,
            0x0800,
            build_ipv4(gateway_ip, local_ip, 1, b"\x08\x00\x00\x00", total_len=24),
        )
    )
    # 11. Oversize Ethernet frame (1520 bytes) with valid framing; parser rejects.
    fixtures.append(build_eth(guest, HOST_MAC_BYTES, 0x0800, b"\x00" * (1520 - 14)))
    # 12. Oversize frame beyond the 1600-byte RX slot (driver records Oversize).
    fixtures.append(build_eth(guest, HOST_MAC_BYTES, 0x0800, b"\x00" * (1600 - 14)))
    # 13. Unsupported ethertype (IPv6); dropped without a reply, not malformed.
    fixtures.append(build_eth(guest, HOST_MAC_BYTES, 0x86DD, b"\x60" + b"\x00" * 39))

    flood_frame = build_eth(
        guest,
        HOST_MAC_BYTES,
        0x0800,
        build_ipv4(
            gateway_ip,
            local_ip,
            1,
            build_icmp(8, 0x3333, 10, b"flood-bad-checksum!", bad_checksum=True),
            bad_checksum=True,
        ),
    )
    return arp_request, echo_256, echo_magic, echo_flood_done, fixtures, flood_frame


def drive_present(
    checks: Checks,
    tail: serial_tail.SerialTail,
    proc: subprocess.Popen,
    port: int,
    timeout: float,
) -> None:
    text = wait_for_text(tail, "FORGEFRAME: m5b gate host-ready", timeout, proc)
    ready = re.search(
        r"FORGEFRAME: m5b gate host-ready mac=([0-9a-f:]{17}) ip=([\d.]+) gateway=([\d.]+)",
        text,
    )
    checks.ok(ready is not None, "guest logged host-ready with MAC and addresses")
    guest_mac = ready.group(1) if ready else GUEST_MAC
    checks.ok(guest_mac == GUEST_MAC, f"guest MAC from device config is {GUEST_MAC} (got {guest_mac})")
    guest = mac_bytes(guest_mac)
    arp_request, echo_256, echo_magic, echo_flood_done, fixtures, flood_frame = host_fixtures(guest)

    peer: SocketPeer | None = None
    try:
        peer = SocketPeer(port, timeout=10.0)
        checks.ok(True, "socket peer connected to the QEMU netdev hub")
        peer.send(arp_request)
        time.sleep(0.15)
        peer.send(echo_256)
        time.sleep(0.15)
        for fixture in fixtures:
            peer.send(fixture)
            time.sleep(0.06)
        time.sleep(0.2)
        peer.send(echo_magic)
        wait_for_text(tail, "FORGEFRAME: m5b gate inbound-done", min(timeout, 20.0), proc)

        # Flood while the guest's user process is runnable.
        wait_for_text(tail, "FORGEFRAME: m5b gate flood-begin", 20.0, proc)
        # Every Ethernet frame gets its own length prefix. Send in chunks of
        # individual framed records so the host socket buffer stays bounded.
        chunk = 128
        for start in range(0, FLOOD_FRAMES, chunk):
            peer.send_many([flood_frame] * min(chunk, FLOOD_FRAMES - start))
        wait_for_text(tail, "FORGEFRAME: m5b user busy done", min(timeout, 30.0), proc)
        # Refresh the host's ARP entry for the gateway, then send the flood-done
        # magic echo request.
        time.sleep(0.1)
        peer.send(arp_request)
        time.sleep(0.1)
        peer.send(echo_flood_done)
        wait_for_text(tail, "FORGEFRAME: M5B PASS", min(timeout, 30.0), proc)
    except OSError as error:
        checks.ok(False, f"socket peer I/O failed ({error})")
    finally:
        if peer is not None:
            peer.close()


def check_present(checks: Checks, text: str, log_path: str, pcap_path: str) -> None:
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: kernel entry",
        "FORGEFRAME: BOOT COMPLETE",
        "FORGEFRAME: m5b virtio-net init",
        "FORGEFRAME: m5b net config mode=dhcp ip=0.0.0.0 netmask=0.0.0.0 gateway=0.0.0.0 dhcp=pending",
        "FORGEFRAME: m5b dhcp bound ip=10.0.2.15 netmask=255.255.255.0 gateway=10.0.2.2",
        "FORGEFRAME: m5b gate begin",
        "FORGEFRAME: m5b gate host-ready",
        "FORGEFRAME: M5B PASS",
    ):
        checks.ok(marker in text, f"marker present: {marker}")
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL")
    checks.ok("FORGEFRAME: m5b drop" in text, "malformed drops logged with FORGEFRAME:")
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )

    init_line = next(
        (line for line in text.splitlines() if "FORGEFRAME: m5b virtio-net init" in line), ""
    )
    init = parse_kv(init_line)
    checks.ok(init.get("feature-version-1") == "yes", "VIRTIO_F_VERSION_1 negotiated")
    checks.ok(init.get("queues") == "2", "two virtqueues configured (RX + TX)")
    checks.ok(
        init.get("completion") in ("msix", "intx") and init.get("polled") == "no",
        f"interrupt-driven completion ({init.get('completion')}, polled={init.get('polled')})",
    )
    checks.ok(init.get("irq-vector") == "69", "net IRQ routed to vector 69")
    checks.ok(
        init.get("mac-source") == "device-config" and init.get("mac") == GUEST_MAC,
        f"MAC read from device config ({init.get('mac')}, source={init.get('mac-source')})",
    )
    checks.ok(
        init.get("rx-buffers") == "16" and init.get("tx-buffers") == "8",
        "driver-owned DMA buffers: 16 RX + 8 TX",
    )
    checks.ok(init.get("owned") == "yes", "all DMA frames owned by the driver")

    driver_line = next(
        (line for line in text.splitlines() if "FORGEFRAME: m5b gate driver " in line), ""
    )
    driver = parse_kv(driver_line)
    checks.ok(driver.get("irq-vector") == "69", "gate driver reports IRQ vector 69")
    checks.ok(
        driver.get("completion") in ("msix", "intx"),
        f"gate driver completion is interrupt driven ({driver.get('completion')})",
    )

    resolved_lines = re.findall(
        r"FORGEFRAME: m5b arp resolved label=(\S+) ip=10\.0\.2\.2 mac=([0-9a-f:]{17})",
        text,
    )
    checks.ok(
        any(label == "gateway" for label, _ in resolved_lines),
        "ARP resolved gateway 10.0.2.2",
    )
    gateway_mac = next((mac for label, mac in resolved_lines if label == "gateway"), None)
    checks.ok(
        gateway_mac is not None and gateway_mac != GUEST_MAC,
        f"gateway MAC from ARP reply {gateway_mac}",
    )

    ping = re.search(
        r"FORGEFRAME: m5b icmp ping dst=10\.0\.2\.2 id=19765 seq=1 payload=32 "
        r"reply=yes reply-bytes=(\d+)",
        text,
    )
    checks.ok(ping is not None and ping.group(1) == "40", "ICMP echo to gateway got 40-byte reply")

    expired = re.search(
        r"FORGEFRAME: m5b gate arp-expired ip=10\.0\.2\.2 elapsed-ticks=(\d+) "
        r"timer-irqs=(\d+) tickless=(yes|no) expired-count=(\d+) lookup-miss=yes",
        text,
    )
    checks.ok(expired is not None, "ARP cache expiry and tickless idle line present")
    if expired is not None:
        checks.ok(int(expired.group(1)) >= 200, f"ARP expiry waited {expired.group(1)} ticks")
        checks.ok(int(expired.group(2)) <= 4, f"tickless idle during expiry: {expired.group(2)} timer IRQs")
        checks.ok(expired.group(3) == "yes", "tickless=yes during ARP expiry")
        checks.ok(int(expired.group(4)) >= 1, "expiry counted")

    expected = parse_kv(
        next((line for line in text.splitlines() if "FORGEFRAME: m5b gate stats label=sysinfo-expected" in line), "")
    )
    sysinfo = parse_kv(
        next((line for line in text.splitlines() if "FORGEFRAME: m5b user sysinfo net-rx-frames=" in line), "")
    )
    fields = [
        "net-rx-frames",
        "net-tx-frames",
        "net-rx-dropped",
        "net-bad-checksum",
        "net-malformed",
        "net-arp-requests",
        "net-arp-replies",
        "net-arp-cache-hits",
        "net-arp-cache-misses",
        "net-arp-expired",
        "net-fragments-refused",
    ]
    mapping = {
        "rx-frames": "net-rx-frames",
        "tx-frames": "net-tx-frames",
        "rx-dropped": "net-rx-dropped",
        "bad-checksum": "net-bad-checksum",
        "malformed": "net-malformed",
        "arp-requests": "net-arp-requests",
        "arp-replies": "net-arp-replies",
        "arp-cache-hits": "net-arp-cache-hits",
        "arp-cache-misses": "net-arp-cache-misses",
        "arp-expired": "net-arp-expired",
        "fragments-refused": "net-fragments-refused",
    }
    checks.ok(bool(expected) and bool(sysinfo), "sysinfo-expected and user sysinfo lines present")
    if expected and sysinfo:
        matches = all(
            sysinfo.get(user_key) == expected.get(gate_key)
            for gate_key, user_key in mapping.items()
        )
        checks.ok(matches, "SYS_SYSINFO exposes all 11 network counters unchanged")

    inbound = parse_kv(
        next((line for line in text.splitlines() if "FORGEFRAME: m5b gate inbound-done" in line), "")
    )
    checks.ok(bool(inbound), "inbound-done summary present")
    if inbound:
        checks.ok(
            int(inbound.get("malformed-delta", "-1")) == FIXTURE_EXPECT["malformed"],
            f"malformed fixtures counted: {inbound.get('malformed-delta')} == {FIXTURE_EXPECT['malformed']}",
        )
        checks.ok(
            int(inbound.get("bad-checksum-delta", "-1")) == FIXTURE_EXPECT["bad_checksum"],
            f"bad checksum frames counted: {inbound.get('bad-checksum-delta')} == {FIXTURE_EXPECT['bad_checksum']}",
        )
        checks.ok(
            int(inbound.get("fragments-delta", "-1")) == FIXTURE_EXPECT["fragments"],
            f"fragments refused and counted: {inbound.get('fragments-delta')} == {FIXTURE_EXPECT['fragments']}",
        )
        checks.ok(
            int(inbound.get("arp-requests-delta", "-1")) == FIXTURE_EXPECT["arp_requests"],
            f"inbound ARP requests handled: {inbound.get('arp-requests-delta')}",
        )
        checks.ok(
            int(inbound.get("echo-requests-delta", "-1")) == FIXTURE_EXPECT["echo_requests"],
            f"inbound echo requests parsed: {inbound.get('echo-requests-delta')}",
        )
        checks.ok(
            int(inbound.get("echo-answered-delta", "-1")) == FIXTURE_EXPECT["echo_answered"],
            f"inbound echo requests answered: {inbound.get('echo-answered-delta')}",
        )
        checks.ok(inbound.get("last-seq") == str(MAGIC_SEQ), "magic inbound echo seq 255 observed")

    flood = parse_kv(
        next((line for line in text.splitlines() if "FORGEFRAME: m5b gate flood-end" in line), "")
    )
    checks.ok(bool(flood), "flood-end summary present")
    if flood:
        checks.ok(int(flood.get("rx-delta", "0")) >= 100, f"flood frames received: {flood.get('rx-delta')}")
        checks.ok(int(flood.get("dropped-delta", "0")) >= 1, f"flood drops counted: {flood.get('dropped-delta')}")
        checks.ok(
            int(flood.get("queue-full-drops", "0")) >= 1,
            f"bounded RX queue overflow drops: {flood.get('queue-full-drops')}",
        )
        checks.ok(
            flood.get("user-status") == "0" and flood.get("user-killed") == "no",
            f"user process exited cleanly during flood (status={flood.get('user-status')}, killed={flood.get('user-killed')})",
        )
        checks.ok(
            int(flood.get("user-slices", "0")) >= 8,
            f"scheduler gave the user process {flood.get('user-slices')} slices during flood",
        )
        checks.ok(
            int(flood.get("elapsed-ticks", "0")) >= 200,
            f"flood phase kept the user process runnable {flood.get('elapsed-ticks')} ticks",
        )

    idle = parse_kv(
        next((line for line in text.splitlines() if "FORGEFRAME: m5b gate idle-after-flood" in line), "")
    )
    checks.ok(bool(idle), "idle-after-flood line present")
    if idle:
        checks.ok(
            int(idle.get("elapsed-ticks", "0")) >= 110 and int(idle.get("timer-irqs", "99")) <= 4,
            f"idle after flood tickless: {idle.get('timer-irqs')} timer IRQs over {idle.get('elapsed-ticks')} ticks",
        )

    leak = re.search(
        r"FORGEFRAME: m5b gate leak label=final free-frames=(\d+) free-baseline=(\d+) "
        r"free-equal=yes heap-in-use=(\d+) heap-baseline=(\d+) heap-equal=yes live=0 zombies=0 "
        r"occupied=0 pass=yes",
        text,
    )
    checks.ok(leak is not None, "final no-leak line: frames, heap and process table equal baseline")

    teardown = re.search(
        r"FORGEFRAME: m5b gate teardown free-frames-before=(\d+) free-frames-after=(\d+) "
        r"frames-freed=(\d+) owned-remaining=0 pass=yes",
        text,
    )
    checks.ok(teardown is not None, "teardown line present")
    if teardown is not None:
        checks.ok(
            int(teardown.group(2)) == int(teardown.group(1)) + int(teardown.group(3))
            and int(teardown.group(3)) > 0,
            f"teardown returned all {teardown.group(3)} driver-owned DMA frames",
        )
        checks.ok(int(teardown.group(3)) == 30, "driver owned 30 DMA frames (6 rings + 16 RX + 8 TX)")

    summary = re.search(r"FORGEFRAME: M5B PASS checks=(\d+)/(\d+)", text)
    checks.ok(summary is not None, "M5B PASS summary present")
    if summary is not None:
        checks.ok(
            summary.group(1) == summary.group(2) and int(summary.group(1)) >= 20,
            f"gate checks passed {summary.group(1)}/{summary.group(2)}",
        )

    final = parse_kv(
        next((line for line in text.splitlines() if line.startswith("FORGEFRAME: M5B PASS checks=")), "")
    )
    checks.ok(bool(final), "M5B PASS counters line present")
    if final:
        for key, minimum in (
            ("rx-frames", 100),
            ("tx-frames", 5),
            ("rx-dropped", 10),
            ("malformed", FIXTURE_EXPECT["malformed"]),
            ("fragments-refused", FIXTURE_EXPECT["fragments"]),
            ("arp-requests", 1),
            ("arp-replies", 2),
            ("arp-cache-hits", 1),
            ("arp-cache-misses", 1),
            ("arp-expired", 1),
            ("queue-drops", 1),
        ):
            checks.ok(
                int(final.get(key, "-1")) >= minimum,
                f"final counter {key}={final.get(key)} >= {minimum}",
            )
        checks.ok(
            int(final.get("bad-checksum", "-1")) >= FIXTURE_EXPECT["bad_checksum"],
            f"final bad-checksum={final.get('bad-checksum')}",
        )
        print(
            "M5B COUNTERS "
            + " ".join(
                f"{key}={final.get(key)}"
                for key in (
                    "rx-frames",
                    "tx-frames",
                    "rx-dropped",
                    "bad-checksum",
                    "malformed",
                    "fragments-refused",
                    "arp-requests",
                    "arp-replies",
                    "arp-cache-hits",
                    "arp-cache-misses",
                    "arp-expired",
                    "queue-drops",
                    "irq-count",
                )
            )
        )

    check_pcap(checks, pcap_path, gateway_mac, guest_mac_from_text(text))


def guest_mac_from_text(text: str) -> str:
    match = re.search(r"FORGEFRAME: m5b gate host-ready mac=([0-9a-f:]{17})", text)
    return match.group(1) if match else GUEST_MAC


def check_pcap(
    checks: Checks,
    pcap_path: str,
    gateway_mac: str | None,
    guest_mac: str,
) -> None:
    checks.ok(os.path.isfile(pcap_path), f"pcap evidence exists: {pcap_path}")
    if not os.path.isfile(pcap_path):
        return
    frames = read_pcap(pcap_path)
    size = os.path.getsize(pcap_path) if os.path.isfile(pcap_path) else 0
    checks.ok(len(frames) >= 100, f"pcap contains {len(frames)} frames ({size} bytes)")
    guest = mac_bytes(guest_mac)
    gateway = mac_bytes(gateway_mac) if gateway_mac else None
    gateway_ip = ip_bytes(GATEWAY_IP)
    local_ip = ip_bytes(LOCAL_IP)

    guest_arp_requests = 0
    gateway_arp_replies = 0
    host_arp_replies = 0
    guest_echo_requests: set[tuple[int, int]] = set()
    gateway_echo_replies: set[tuple[int, int]] = set()
    host_echo_replies: dict[int, tuple[int, bytes]] = {}
    host_bad_checksum = 0
    host_unicast_frames = 0

    for frame in frames:
        eth = parse_eth(frame)
        if eth is None:
            continue
        dst, src, ethertype, payload = eth
        if src == HOST_MAC_BYTES:
            host_unicast_frames += 1
        if ethertype == 0x0806:
            arp = parse_arp_payload(payload)
            if arp is None:
                continue
            htype, ptype, opcode, sha, spa, tha, tpa = arp
            if opcode == 1 and src == guest and spa == local_ip and tpa == gateway_ip:
                guest_arp_requests += 1
            if opcode == 2 and spa == gateway_ip and tha == guest:
                gateway_arp_replies += 1
                if gateway is not None:
                    checks.ok(sha == gateway, "pcap gateway ARP reply sender MAC matches guest cache")
            if opcode == 2 and src == guest and spa == local_ip and tha == HOST_MAC_BYTES:
                host_arp_replies += 1
        elif ethertype == 0x0800:
            ip = parse_ipv4_payload(payload)
            if ip is None:
                continue
            protocol, ip_src, ip_dst, body = ip
            if ip_src == gateway_ip and ip_dst == local_ip and src == HOST_MAC_BYTES:
                raw = payload
                if len(raw) >= 20:
                    stored = struct.unpack(">H", raw[10:12])[0]
                    header = bytearray(raw[:20])
                    struct.pack_into(">H", header, 10, 0)
                    if inet_checksum(bytes(header)) != stored:
                        host_bad_checksum += 1
            if protocol != 1 or len(body) < 8:
                continue
            icmp = parse_icmp(body)
            if icmp is None:
                continue
            kind, code, ident, seq, data = icmp
            if kind == 8 and src == guest and ip_src == local_ip and ip_dst == gateway_ip:
                guest_echo_requests.add((ident, seq))
            if kind == 8 and src == guest and ip_src == local_ip and ip_dst == gateway_ip and seq == 0 and ident == 0x2222:
                checks.ok(False, "malformed fixture was answered")
            if kind == 0 and src == gateway and ip_src == gateway_ip and ip_dst == local_ip:
                gateway_echo_replies.add((ident, seq))
            if kind == 0 and src == guest and ip_src == local_ip and ip_dst == gateway_ip:
                host_echo_replies[seq] = (ident, data)

    checks.ok(guest_arp_requests >= 2, f"pcap: {guest_arp_requests} guest ARP requests for gateway")
    checks.ok(gateway_arp_replies >= 2, f"pcap: {gateway_arp_replies} ARP replies from gateway 10.0.2.2")
    checks.ok((PING_ID, PING_SEQ) in guest_echo_requests, "pcap: guest echo request to gateway")
    checks.ok((PING_ID, PING_SEQ) in gateway_echo_replies, "pcap: gateway echo reply to guest")
    checks.ok(host_arp_replies >= 1, f"pcap: {host_arp_replies} ARP replies from kernel to host")
    checks.ok(
        host_echo_replies.get(0x0100, (0, b""))[0] == HOST_ECHO_ID
        and host_echo_replies.get(0x0100, (0, b""))[1] == b"forgeframe-echo!",
        "pcap: kernel answered host echo request seq 0x0100 with matching payload",
    )
    checks.ok(
        host_echo_replies.get(MAGIC_SEQ, (0, b""))[0] == HOST_ECHO_ID
        and host_echo_replies.get(MAGIC_SEQ, (0, b""))[1] == b"magic-host-ready",
        "pcap: kernel answered inbound magic echo seq 255",
    )
    checks.ok(
        host_echo_replies.get(FLOOD_DONE_SEQ, (0, b""))[0] == HOST_ECHO_ID
        and host_echo_replies.get(FLOOD_DONE_SEQ, (0, b""))[1] == b"magic-flood-done",
        "pcap: kernel answered flood-done echo seq 254 after the flood",
    )
    checks.ok(seq_absent(host_echo_replies, 7), "pcap: no reply to bad-IPv4-checksum fixture")
    checks.ok(seq_absent(host_echo_replies, 8), "pcap: no reply to fragment fixture")
    checks.ok(seq_absent(host_echo_replies, 9), "pcap: no reply to bad-ICMP-checksum fixture")
    checks.ok(
        host_bad_checksum >= FLOOD_FRAMES,
        f"pcap: {host_bad_checksum} bad-checksum flood/fixture frames captured (>= {FLOOD_FRAMES})",
    )


def seq_absent(replies: dict[int, tuple[int, bytes]], seq: int) -> bool:
    # Gateway reply seq for host fixtures would only appear if the kernel sent
    # an echo reply; host replies are keyed by the host's request seq.
    return seq not in replies


def check_absent(checks: Checks, text: str, pcap_path: str) -> None:
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: kernel entry",
        "FORGEFRAME: BOOT COMPLETE",
        "FORGEFRAME: m5b virtio-net absent reason=no-device action=continue",
        "FORGEFRAME: m5b gate begin",
        "FORGEFRAME: m5b gate absent device=no pass=yes",
    ):
        checks.ok(marker in text, f"absent marker present: {marker}")
    checks.ok("FORGEFRAME: PANIC" not in text, "absent boot: no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, "absent boot: no kernel FATAL")
    checks.ok(
        "FORGEFRAME: m5b gate driver" not in text,
        "absent boot: gate did not enter the present-device path",
    )
    checks.ok(not os.path.exists(pcap_path), "absent boot: no pcap created")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default="q35")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--absent", action="store_true")
    args = parser.parse_args()

    checks = Checks()
    log_path = args.log_prefix + ".log"
    pcap_path = args.log_prefix + ".pcap"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    for stale in (log_path, pcap_path):
        try:
            os.remove(stale)
        except OSError:
            pass

    qemu_path = qemu_mod.find_qemu(None)
    ovmf_code = ovmf.find_code(None)
    ovmf_vars = ovmf.find_vars(None)
    temp_dir = tempfile.mkdtemp(prefix="forgeframe-m5b-")
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    stderr_path = os.path.join(temp_dir, "qemu-stderr.txt")
    port = None if args.absent else free_port()
    status = None
    timed_out = False
    error = ""
    tail = None
    try:
        ovmf.prepare_vars(ovmf_vars, vars_path)
        network = {}
        if not args.absent:
            network = {"net_socket_port": port, "net_pcap": pcap_path, "net_mac": GUEST_MAC}
        command = [
            qemu_path,
            *qemu_mod.guest_arguments(
                image=args.image,
                ovmf_code=ovmf_code,
                ovmf_vars=vars_path,
                serial_path=log_path,
                test_exit=True,
                memory=args.memory,
                machine=args.machine,
                rtc_base=qemu_mod.GATE_RTC_BASE,
                **network,
            ),
        ]
        with open(stderr_path, "w", encoding="utf-8", errors="replace") as stderr:
            process = subprocess.Popen(
                command,
                stdout=subprocess.DEVNULL,
                stderr=stderr,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            tail = serial_tail.SerialTail(log_path)
            if not args.absent and port is not None:
                drive_present(checks, tail, process, port, args.timeout)
            try:
                status = process.wait(timeout=args.timeout)
            except subprocess.TimeoutExpired:
                timed_out = True
                process.kill()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    pass
                status = process.poll()
                error = f"QEMU timed out after {args.timeout:.0f}s"
            finally:
                if tail is not None:
                    tail.stop()
                    tail = None
    except OSError as exc:
        error = str(exc)
    finally:
        try:
            with open(stderr_path, "r", encoding="utf-8", errors="replace") as handle:
                stderr_text = handle.read().strip()
        except OSError:
            stderr_text = ""
        if stderr_text and os.environ.get("M5B_SHOW_QEMU_STDERR"):
            print(f"  qemu stderr: {stderr_text}")
        shutil.rmtree(temp_dir, ignore_errors=True)

    try:
        with open(log_path, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except OSError:
        text = ""

    expected_exit = ABSENT_EXIT if args.absent else GATE_EXIT
    checks.ok(
        status == expected_exit and not timed_out,
        f"QEMU exits with code {expected_exit} (status={status}, timeout={timed_out}, error={error})",
    )
    if args.absent:
        check_absent(checks, text, pcap_path)
    else:
        checks.ok(f"FORGEFRAME: m5b gate host-ready" in text, "host peer phase started")
        check_present(checks, text, log_path, pcap_path)

    mode = "ABSENT" if args.absent else "PRESENT"
    print(
        f"\nM5B GATE ({mode}): {'PASS' if checks.failures == 0 else 'FAIL'} "
        f"checks={checks.passed}/{checks.passed + checks.failures} memory={args.memory} "
        f"machine={args.machine} log={log_path}" + ("" if args.absent else f" pcap={pcap_path}"),
        flush=True,
    )
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
