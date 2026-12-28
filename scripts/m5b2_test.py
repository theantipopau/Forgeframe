#!/usr/bin/env python3
"""Milestone 5B-2 gate: DHCP client, kernel UDP, DNS resolver and syscalls.

Three host-selected runs, each with a pcap on the virtio-net device port:
  online   QEMU user-mode slirp supplies a real DHCP lease and resolver;
  peer     a socket-only hub with a peer acting as DHCP server (short leases
           and malformed replies), DNS fixture server, UDP/ICMP peer and
           frame flood source;
  fallback a socket-only hub with no peer proves the static fallback and
           acquire timeout.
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

import m5b_test as m5b  # noqa: E402
import ovmf  # noqa: E402
import qemu as qemu_mod  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 97  # (0x30 << 1) | 1
GUEST_MAC = "52:54:00:12:34:56"
GUEST_MAC_BYTES = m5b.mac_bytes(GUEST_MAC)
HOST_MAC_BYTES = bytes.fromhex("525400aabbcc")
HOST_IP = "10.0.2.2"
DNS_IP = "10.0.2.53"
GUEST_IP_PEER = "10.0.2.60"
FLOOD_FRAMES = 4000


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


def build_udp(
    src_ip: bytes,
    dst_ip: bytes,
    src_port: int,
    dst_port: int,
    payload: bytes,
    *,
    bad_checksum: bool = False,
    src_mac: bytes = HOST_MAC_BYTES,
    dst_mac: bytes = GUEST_MAC_BYTES,
) -> bytes:
    udp_len = 8 + len(payload)
    header = bytearray(struct.pack(">HHHH", src_port, dst_port, udp_len, 0))
    pseudo = src_ip + dst_ip + struct.pack(">BBH", 0, 17, udp_len)
    checksum = m5b.inet_checksum(pseudo + bytes(header) + payload)
    if checksum == 0:
        checksum = 0xFFFF
    if bad_checksum:
        checksum = 0xDEAD
    struct.pack_into(">H", header, 6, checksum)
    udp = bytes(header) + payload
    return m5b.build_eth(dst_mac, src_mac, 0x0800, m5b.build_ipv4(src_ip, dst_ip, 17, udp))


def parse_udp(body: bytes):
    if len(body) < 8:
        return None
    sport, dport, length, checksum = struct.unpack(">HHHH", body[:8])
    if length < 8 or length > len(body):
        return None
    return sport, dport, checksum, body[8:length]


def build_dns_message(
    query_id: int,
    qname: bytes,
    *,
    answer_ip: bytes | None = None,
    ttl: int = 300,
    fixture: str | None = None,
) -> bytes:
    """Build a DNS response for the given query name and fixture kind."""
    labels = qname.split(b".")
    question_name = b""
    for label in labels:
        question_name += bytes([len(label)]) + label
    question_name += b"\x00"
    question = question_name + struct.pack(">HH", 1, 1)

    def pointer_to_question() -> bytes:
        return b"\xc0\x0c"

    flags = 0x8180
    answers: list[bytes] = []
    if fixture in (None, "normal", "wrongid"):
        ip = answer_ip or bytes([10, 0, 2, 80])
        answers.append(pointer_to_question() + struct.pack(">HHIH", 1, 1, ttl, 4) + ip)
    elif fixture in ("loop", "forward"):
        answer_offset = 12 + len(question)
        if fixture == "loop":
            name = struct.pack(">H", 0xC000 | (answer_offset & 0x3FFF))
        else:
            name = struct.pack(">H", 0xC000 | ((answer_offset + 2) & 0x3FFF))
        answers.append(name + struct.pack(">HHIH", 1, 1, 300, 4) + bytes([10, 0, 2, 99]))
    elif fixture == "truncated":
        answers.append(pointer_to_question() + struct.pack(">HHIH", 1, 1, 300, 4) + b"\x0a\x00")
    elif fixture == "oversizename":
        name = b"".join(bytes([63]) + b"a" * 63 for _ in range(4)) + b"\x00"
        answers.append(name + struct.pack(">HHIH", 1, 1, 300, 4) + bytes([10, 0, 2, 99]))
    elif fixture == "cnamechain":
        for _ in range(9):
            answers.append(
                pointer_to_question()
                + struct.pack(">HHIH", 5, 1, 300, 3)
                + b"\x01x\x00"
            )
    elif fixture == "normal":
        ip = answer_ip or bytes([10, 0, 2, 80])
        answers.append(pointer_to_question() + struct.pack(">HHIH", 1, 1, ttl, 4) + ip)
    else:
        raise ValueError(fixture)
    header = struct.pack(">HHHHHH", query_id, flags, 1, len(answers), 0, 0)
    message = header + question + b"".join(answers)
    if fixture == "wrongid":
        message = struct.pack(">H", query_id ^ 0xFFFF) + message[2:]
    return message


def parse_dns_question(payload: bytes):
    if len(payload) < 16:
        return None
    query_id = struct.unpack(">H", payload[:2])[0]
    offset = 12
    labels = []
    while offset < len(payload):
        length = payload[offset]
        offset += 1
        if length == 0:
            break
        if offset + length > len(payload):
            return None
        labels.append(payload[offset : offset + length])
        offset += length
    if offset + 4 > len(payload):
        return None
    return query_id, b".".join(labels).lower()


class PeerServer:
    """Socket-hub peer that answers ARP, DHCP, DNS and ICMP and sends frames."""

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
        self._send_lock = threading.Lock()
        self._stop = threading.Event()
        self.guest_mac = GUEST_MAC_BYTES
        self.guest_ip = m5b.ip_bytes(GUEST_IP_PEER)
        self.fixtures_sent = False
        self.offers = 0
        self.acks = 0
        self.renewal_acked = False
        self.reacquire = False
        self.offered: dict[str, object] = {}
        self.frames_seen: list[bytes] = []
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
                self.frames_seen.append(frame)
                try:
                    self._handle_frame(frame)
                except Exception as error:  # keep the peer alive on malformed fixtures
                    print(f"  peer frame error: {error}", flush=True)

    def send(self, frame: bytes) -> None:
        with self._send_lock:
            self.sock.sendall(struct.pack(">I", len(frame)) + frame)

    def send_many(self, frames: list[bytes]) -> None:
        blob = b"".join(struct.pack(">I", len(frame)) + frame for frame in frames)
        with self._send_lock:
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

    # --- protocol responders -------------------------------------------------

    def _dhcp_reply(self, payload: bytes, dst_mac: bytes, dst_ip: bytes) -> None:
        self.send(
            build_udp(
                m5b.ip_bytes(HOST_IP),
                dst_ip,
                67,
                68,
                payload,
                src_mac=HOST_MAC_BYTES,
                dst_mac=dst_mac,
            )
        )

    def _dhcp_options(
        self,
        msg_type: int,
        lease: int,
        t1: int,
        t2: int,
    ) -> bytes:
        return bytes(
            [53, 1, msg_type, 54, 4]
            + list(m5b.ip_bytes(HOST_IP))
            + [51, 4]
            + list(struct.pack(">I", lease))
            + [58, 4]
            + list(struct.pack(">I", t1))
            + [59, 4]
            + list(struct.pack(">I", t2))
            + [1, 4, 255, 255, 255, 0, 3, 4]
            + list(m5b.ip_bytes(HOST_IP))
            + [6, 4]
            + list(m5b.ip_bytes(DNS_IP))
            + [255]
        )

    def _dhcp_header(self, xid: bytes, chaddr: bytes, yiaddr: bytes) -> bytearray:
        packet = bytearray(240)
        packet[0] = 2
        packet[1] = 1
        packet[2] = 6
        packet[4:8] = xid
        packet[10:12] = struct.pack(">H", 0x8000)
        packet[16:20] = yiaddr
        packet[28:34] = chaddr
        packet[236:240] = bytes([99, 130, 83, 99])
        return packet

    def _dhcp_malformed(self, xid: bytes, chaddr: bytes, yiaddr: bytes) -> list[bytes]:
        valid_opts = self._dhcp_options(2, 15, 5, 10)
        frames: list[bytes] = []

        def add(payload: bytes) -> None:
            frames.append(
                build_udp(
                    m5b.ip_bytes(HOST_IP),
                    b"\xff\xff\xff\xff",
                    67,
                    68,
                    payload,
                    src_mac=HOST_MAC_BYTES,
                    dst_mac=b"\xff" * 6,
                )
            )

        # Wrong xid: a valid OFFER with a different transaction ID.
        bad_xid = self._dhcp_header(xid, chaddr, yiaddr)
        bad_xid[4:8] = struct.pack(">I", struct.unpack(">I", xid)[0] ^ 0xFFFFFFFF)
        add(bytes(bad_xid) + valid_opts + b"\x00" * 10)
        # Wrong MAC in chaddr with the correct xid.
        bad_mac = chaddr[:1] + bytes([chaddr[1] ^ 0x5A]) + chaddr[2:]
        add(bytes(self._dhcp_header(xid, bad_mac, yiaddr)) + valid_opts + b"\x00" * 10)
        # Truncated options (< 240 bytes, cookie missing).
        add(bytes(self._dhcp_header(xid, chaddr, yiaddr))[:239])
        # Option length past the end of the packet.
        past = self._dhcp_header(xid, chaddr, yiaddr) + bytes([53, 1, 2, 1, 200, 255])
        add(bytes(past))
        # Oversize packet (> 576 bytes but inside the UDP queue bound).
        oversize = self._dhcp_header(xid, chaddr, yiaddr) + valid_opts
        oversize = bytes(oversize) + b"\x00" * (700 - len(oversize))
        add(oversize)
        # Missing END option.
        missing_end = self._dhcp_header(xid, chaddr, yiaddr) + bytes(
            [53, 1, 2, 1, 4, 255, 255, 255, 0]
        )
        add(bytes(missing_end))
        # Bad DHCP message type (9 is not OFFER/ACK/NAK).
        bad_type = self._dhcp_header(xid, chaddr, yiaddr) + bytes([53, 1, 9, 255])
        add(bytes(bad_type))
        return frames

    def _dhcp_handle(self, payload: bytes) -> None:
        if len(payload) < 240 or payload[0] != 1:
            return
        xid = payload[4:8]
        ciaddr = payload[12:16]
        chaddr = payload[28:34]
        self.guest_mac = chaddr
        msg_type = 0
        offset = 240
        while offset < len(payload):
            code = payload[offset]
            offset += 1
            if code == 0:
                continue
            if code == 255 or offset >= len(payload):
                break
            length = payload[offset]
            offset += 1
            if offset + length > len(payload):
                break
            data = payload[offset : offset + length]
            if code == 53 and length == 1:
                msg_type = data[0]
            offset += length
        if msg_type == 1:  # DISCOVER
            if self.reacquire:
                lease, t1, t2 = 120, 40, 80
            else:
                lease, t1, t2 = 15, 5, 10
            yiaddr = self.guest_ip
            if not self.fixtures_sent:
                self.fixtures_sent = True
                for frame in self._dhcp_malformed(xid, chaddr, yiaddr):
                    self.send(frame)
            self.offered = {"lease": lease, "t1": t1, "t2": t2, "ip": yiaddr}
            packet = self._dhcp_header(xid, chaddr, yiaddr) + self._dhcp_options(
                2, lease, t1, t2
            )
            self.offers += 1
            self._dhcp_reply(bytes(packet), b"\xff" * 6, b"\xff\xff\xff\xff")
            print(f"  peer DHCP OFFER lease={lease} offers={self.offers}", flush=True)
        elif msg_type == 3:  # REQUEST
            if ciaddr == b"\x00\x00\x00\x00":
                lease = int(self.offered.get("lease", 15))
                t1 = int(self.offered.get("t1", 5))
                t2 = int(self.offered.get("t2", 10))
                yiaddr = self.offered.get("ip", self.guest_ip)
                packet = self._dhcp_header(xid, chaddr, yiaddr) + self._dhcp_options(
                    5, lease, t1, t2
                )
                self.acks += 1
                self._dhcp_reply(bytes(packet), b"\xff" * 6, b"\xff\xff\xff\xff")
                print(f"  peer DHCP ACK lease={lease} acks={self.acks}", flush=True)
            elif not self.renewal_acked:
                self.renewal_acked = True
                self.reacquire = True
                packet = self._dhcp_header(xid, chaddr, self.guest_ip) + self._dhcp_options(
                    5, 4, 1, 2
                )
                self.acks += 1
                self._dhcp_reply(bytes(packet), b"\xff" * 6, b"\xff\xff\xff\xff")
                print(f"  peer DHCP renew ACK lease=4 acks={self.acks}", flush=True)
            # Ignore further renew/rebind requests so the short lease expires.

    def _handle_arp(self, payload: bytes) -> None:
        if len(payload) < 28:
            return
        opcode = struct.unpack(">H", payload[6:8])[0]
        if opcode != 1:
            return
        sha, spa, _tha, tpa = payload[8:14], payload[14:18], payload[18:24], payload[24:28]
        if tpa not in (m5b.ip_bytes(HOST_IP), m5b.ip_bytes(DNS_IP), self.guest_ip):
            return
        reply = m5b.build_eth(
            sha,
            HOST_MAC_BYTES,
            0x0806,
            m5b.build_arp(2, HOST_MAC_BYTES, tpa, sha, spa),
        )
        self.send(reply)

    def _handle_icmp(self, src_ip: bytes, dst_ip: bytes, src_mac: bytes, body: bytes) -> None:
        if src_ip != self.guest_ip:
            return
        if dst_ip not in (m5b.ip_bytes(HOST_IP), m5b.ip_bytes(DNS_IP)):
            return
        icmp = m5b.parse_icmp(body)
        if icmp is None:
            return
        kind, code, ident, seq, data = icmp
        if kind != 8 or code != 0:
            return
        reply = m5b.build_icmp(0, ident, seq, data)
        self.send(
            m5b.build_eth(
                src_mac,
                HOST_MAC_BYTES,
                0x0800,
                m5b.build_ipv4(dst_ip, src_ip, 1, reply),
            )
        )

    def _handle_dns(
        self, src_ip: bytes, dst_ip: bytes, src_mac: bytes, client_port: int, payload: bytes
    ) -> None:
        question = parse_dns_question(payload)
        if question is None:
            return
        query_id, qname = question
        fixture = None
        answer_ip = None
        ttl = 300
        if qname == b"loop.test":
            fixture = "loop"
        elif qname == b"forward.test":
            fixture = "forward"
        elif qname == b"truncated.test":
            fixture = "truncated"
        elif qname == b"oversizename.test":
            fixture = "oversizename"
        elif qname == b"cname.test":
            fixture = "cnamechain"
        elif qname == b"wrongid.test":
            fixture = "wrongid"
        elif qname == b"wrongsource.test":
            fixture = "normal"
            answer_ip = m5b.ip_bytes("10.0.2.90")
        elif qname == b"ttl.test":
            fixture = "normal"
            answer_ip = m5b.ip_bytes("10.0.2.62")
            ttl = 1
        elif qname == b"cap.test":
            fixture = "normal"
            answer_ip = m5b.ip_bytes("10.0.2.61")
            ttl = 999999
        elif qname.startswith(b"c") and qname.endswith(b".test") and len(qname) == 7:
            fixture = "normal"
            index = qname[1] - ord("0")
            answer_ip = m5b.ip_bytes(f"10.0.2.{70 + index}")
            ttl = 300
        message = build_dns_message(query_id, qname, answer_ip=answer_ip, ttl=ttl, fixture=fixture)
        if fixture == "wrongid":
            # Already has the wrong transaction ID; send from the right server.
            source_ip = m5b.ip_bytes(DNS_IP)
        elif qname == b"wrongsource.test":
            source_ip = m5b.ip_bytes("10.0.2.99")
        else:
            source_ip = m5b.ip_bytes(DNS_IP)
        self.send(
            build_udp(
                source_ip,
                src_ip,
                53,
                client_port,
                message,
                src_mac=HOST_MAC_BYTES,
                dst_mac=src_mac,
            )
        )

    def _handle_frame(self, frame: bytes) -> None:
        eth = m5b.parse_eth(frame)
        if eth is None:
            return
        dst, src, ethertype, payload = eth
        if ethertype == 0x0806:
            self._handle_arp(payload)
            return
        if ethertype != 0x0800:
            return
        ip = m5b.parse_ipv4_payload(payload)
        if ip is None:
            return
        protocol, src_ip, dst_ip, body = ip
        if src_ip == self.guest_ip:
            pass
        if protocol == 1:
            self._handle_icmp(src_ip, dst_ip, src, body)
        elif protocol == 17:
            udp = parse_udp(body)
            if udp is None:
                return
            sport, dport, _checksum, data = udp
            if sport == 68 and dport == 67:
                self._dhcp_handle(data)
            elif dport == 53:
                self._handle_dns(src_ip, dst_ip, src, sport, data)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def wait_for_text(tail: serial_tail.SerialTail, marker: str, timeout: float, proc) -> str:
    deadline = time.time() + timeout
    while time.time() < deadline:
        text = tail.snapshot().decode("utf-8", errors="replace")
        if marker in text:
            return text
        if proc.poll() is not None:
            break
        time.sleep(0.02)
    return tail.snapshot().decode("utf-8", errors="replace")


def parse_kv(line: str) -> dict[str, str]:
    return {m.group(1): m.group(2) for m in re.finditer(r"([a-z0-9-]+)=([^ \r\n]+)", line)}


def line_with(text: str, marker: str) -> dict[str, str]:
    for line in text.splitlines():
        if marker in line:
            return parse_kv(line)
    return {}


def log_has_dns_drop(text: str, reason: str) -> bool:
    return f"FORGEFRAME: m5b dns drop reason={reason}" in text


def pcap_frames(pcap_path: str) -> list[bytes]:
    return m5b.read_pcap(pcap_path) if os.path.isfile(pcap_path) else []


def check_pcap_common(checks: Checks, frames: list[bytes], mode: str) -> None:
    dhcp_discover = 0
    dhcp_offer = 0
    dhcp_request = 0
    dhcp_ack = 0
    dns_queries = 0
    dns_responses = 0
    echo_requests = 0
    echo_replies = 0
    unreachable = 0
    udp_to_7777 = 0
    udp_to_9999 = 0
    guest_ip = m5b.ip_bytes("10.0.2.15" if mode == "online" else GUEST_IP_PEER)
    for frame in frames:
        eth = m5b.parse_eth(frame)
        if eth is None:
            continue
        _dst, src, ethertype, payload = eth
        if ethertype != 0x0800:
            continue
        ip = m5b.parse_ipv4_payload(payload)
        if ip is None:
            continue
        protocol, src_ip, dst_ip, body = ip
        if protocol == 17:
            udp = parse_udp(body)
            if udp is None:
                continue
            sport, dport, _checksum, data = udp
            if sport == 68 and dport == 67 and len(data) >= 240 and data[0] == 1:
                msg_type = 0
                # Option parse: 53,1,type appears after the cookie.
                idx = 240
                while idx < len(data):
                    code = data[idx]
                    idx += 1
                    if code == 0:
                        continue
                    if code == 255 or idx >= len(data):
                        break
                    length = data[idx]
                    idx += 1
                    if idx + length > len(data):
                        break
                    if code == 53 and length == 1:
                        msg_type = data[idx]
                    idx += length
                if msg_type == 1:
                    dhcp_discover += 1
                elif msg_type == 3:
                    dhcp_request += 1
            elif sport == 67 and dport == 68 and len(data) >= 240 and data[0] == 2:
                msg_type = 0
                idx = 240
                while idx < len(data):
                    code = data[idx]
                    idx += 1
                    if code == 0:
                        continue
                    if code == 255 or idx >= len(data):
                        break
                    length = data[idx]
                    idx += 1
                    if idx + length > len(data):
                        break
                    if code == 53 and length == 1:
                        msg_type = data[idx]
                    idx += length
                if msg_type == 2:
                    dhcp_offer += 1
                elif msg_type == 5:
                    dhcp_ack += 1
            elif dport == 53 or sport == 53:
                if dport == 53:
                    dns_queries += 1
                if sport == 53:
                    dns_responses += 1
            if dst_ip == guest_ip and dport == 7777:
                udp_to_7777 += 1
            if dst_ip == guest_ip and dport == 9999:
                udp_to_9999 += 1
        elif protocol == 1 and len(body) >= 8:
            kind, code = body[0], body[1]
            if kind == 8 and src_ip == guest_ip:
                echo_requests += 1
            elif kind == 0 and src_ip != guest_ip:
                echo_replies += 1
            elif kind == 3 and code == 3 and src_ip == guest_ip:
                unreachable += 1
    checks.ok(dhcp_discover >= 1, f"pcap: {dhcp_discover} DHCP DISCOVER frames from guest")
    if mode == "online":
        checks.ok(dhcp_offer >= 1 and dhcp_ack >= 1, f"pcap: DHCP OFFER={dhcp_offer} ACK={dhcp_ack} from slirp")
        checks.ok(dhcp_request >= 1, f"pcap: {dhcp_request} DHCP REQUEST frames from guest")
        checks.ok(dns_queries >= 1 and dns_responses >= 1, f"pcap: real DNS query={dns_queries} response={dns_responses}")
        checks.ok(echo_requests >= 1 and echo_replies >= 1, f"pcap: ICMP echo request={echo_requests} reply={echo_replies}")
    elif mode == "peer":
        checks.ok(dhcp_offer >= 1 and dhcp_ack >= 1, f"pcap: peer DHCP OFFER={dhcp_offer} ACK={dhcp_ack}")
        checks.ok(echo_requests >= 1 and echo_replies >= 1, f"pcap: peer ICMP echo request={echo_requests} reply={echo_replies}")
        checks.ok(dns_queries >= 1 and dns_responses >= 1, f"pcap: DNS fixture query={dns_queries} response={dns_responses}")
        checks.ok(udp_to_7777 >= 1, f"pcap: {udp_to_7777} UDP frames to test port 7777")
        checks.ok(udp_to_9999 >= 1, f"pcap: {udp_to_9999} UDP frame to closed port 9999")
        checks.ok(unreachable >= 1, f"pcap: {unreachable} ICMP port-unreachable replies from guest")
    else:
        checks.ok(dhcp_offer == 0 and dhcp_ack == 0, f"pcap: no DHCP server replies (offer={dhcp_offer} ack={dhcp_ack})")


def check_online(checks: Checks, text: str, pcap_path: str) -> None:
    checks.ok("FORGEFRAME: m5b2 gate mode=online" in text, "guest ran the online scenario")
    bound = line_with(text, "FORGEFRAME: m5b2 gate dhcp-bound mode=online")
    checks.ok(bool(bound), "DHCP lease bound and logged from QEMU slirp")
    if bound:
        for key, expected in (
            ("ip", "10.0.2.15"),
            ("netmask", "255.255.255.0"),
            ("gateway", "10.0.2.2"),
            ("dns", "10.0.2.3"),
            ("server", "10.0.2.2"),
        ):
            checks.ok(bound.get(key) == expected, f"online DHCP {key}={bound.get(key)} == {expected}")
        checks.ok(int(bound.get("lease-seconds", "0")) >= 3600, f"online lease {bound.get('lease-seconds')} seconds")
        checks.ok(int(bound.get("offers", "0")) >= 1 and int(bound.get("acks", "0")) >= 1, "online OFFER/ACK counted")
    netinfo = line_with(text, "FORGEFRAME: m5b2 user net_info ret=")
    checks.ok(bool(netinfo) and netinfo.get("ret") == "0", "net_info syscall returned 0")
    if netinfo:
        for key, expected in (
            ("link", "1"),
            ("ipv4", "10.0.2.15"),
            ("netmask", "255.255.255.0"),
            ("gateway", "10.0.2.2"),
            ("dns", "10.0.2.3"),
            ("dhcp", "1"),
        ):
            checks.ok(netinfo.get(key) == expected, f"net_info {key}={netinfo.get(key)} == {expected}")
        checks.ok(int(netinfo.get("lease", "0")) >= 3600, f"net_info lease={netinfo.get('lease')} >= 3600")
        checks.ok(int(netinfo.get("remaining", "0")) > 0, f"net_info remaining={netinfo.get('remaining')} ticks > 0")
    errors = line_with(text, "FORGEFRAME: m5b2 user net_info_errors")
    checks.ok(errors.get("short") == "-1" and errors.get("badptr") == "-2", "net_info validates length (-1) and pointer (-2)")
    echo = line_with(text, "FORGEFRAME: m5b2 user icmp_echo ret=")
    checks.ok(bool(echo) and int(echo.get("ret", "-1")) >= 0, f"icmp_echo syscall returned RTT ticks ({echo.get('ret')})")
    echo_errors = line_with(text, "FORGEFRAME: m5b2 user icmp_errors")
    if echo_errors:
        checks.ok(echo_errors.get("payload") == "-1", "icmp_echo rejects payload > 1400")
        checks.ok(echo_errors.get("timeout") == "-1", "icmp_echo rejects zero timeout")
        checks.ok(echo_errors.get("addr") == "-1", "icmp_echo rejects non-IPv4 address value")
        checks.ok(echo_errors.get("dead") == "-21", f"icmp_echo timeout returns -21 (got {echo_errors.get('dead')})")
    dns = line_with(text, "FORGEFRAME: m5b2 user dns_resolve ret=")
    checks.ok(bool(dns) and int(dns.get("ret", "0")) >= 1, f"real DNS lookup through QEMU resolver returned {dns.get('ret')} address(es)")
    if dns and dns.get("addr0"):
        ip = dns.get("addr0", "")
        checks.ok(re.fullmatch(r"(\d{1,3}\.){3}\d{1,3}", ip) is not None, f"resolved address {ip}")
    dns_errors = line_with(text, "FORGEFRAME: m5b2 user dns_errors")
    if dns_errors:
        checks.ok(dns_errors.get("zero") == "-1", "dns_resolve rejects zero name length")
        checks.ok(dns_errors.get("bad-name-ptr") == "-2", "dns_resolve validates name pointer")
        checks.ok(dns_errors.get("bad-out-ptr") == "-2", "dns_resolve validates output pointer")
        checks.ok(dns_errors.get("bad-name") == "-24", f"dns_resolve rejects bad name (-24, got {dns_errors.get('bad-name')})")
    too_long = line_with(text, "FORGEFRAME: m5b2 user dns_too_long")
    checks.ok(too_long.get("ret") == "-1", "dns_resolve rejects a name over 253 bytes")
    sysinfo = line_with(text, "FORGEFRAME: m5b2 user sysinfo link=")
    checks.ok(bool(sysinfo), "SYS_SYSINFO exposes network configuration fields")
    if sysinfo:
        for key, expected in (
            ("link", "1"),
            ("ipv4", "10.0.2.15"),
            ("netmask", "255.255.255.0"),
            ("gateway", "10.0.2.2"),
            ("dns", "10.0.2.3"),
            ("dhcp-server", "10.0.2.2"),
            ("dhcp-enabled", "1"),
            ("net-info-ret", "0"),
            ("net-info-ipv4", "10.0.2.15"),
            ("net-info-mask", "255.255.255.0"),
            ("net-info-gateway", "10.0.2.2"),
            ("net-info-dns", "10.0.2.3"),
        ):
            checks.ok(sysinfo.get(key) == expected, f"sysinfo {key}={sysinfo.get(key)} == {expected}")
        checks.ok(int(sysinfo.get("lease-seconds", "0")) >= 3600, f"sysinfo lease-seconds={sysinfo.get('lease-seconds')}")
        checks.ok(int(sysinfo.get("lease-remaining-ticks", "0")) > 0, "sysinfo lease remaining ticks > 0")
    idle = line_with(text, "FORGEFRAME: m5b2 gate idle mode=online")
    checks.ok(bool(idle) and idle.get("tickless") == "yes" and int(idle.get("timer-irqs", "99")) <= 4,
              f"online idle tickless: timer-irqs={idle.get('timer-irqs')} over {idle.get('elapsed-ticks')} ticks")
    final = line_with(text, "FORGEFRAME: m5b2 counters label=final")
    checks.ok(int(final.get("icmp-echo-sent", "0")) >= 1 and int(final.get("icmp-echo-replies", "0")) >= 1, "online ICMP echo counters")
    checks.ok(int(final.get("dns-queries", "0")) >= 1 and int(final.get("dns-replies", "0")) >= 1, "online DNS counters")
    check_pcap_common(checks, pcap_frames(pcap_path), "online")


def check_peer(checks: Checks, text: str, pcap_path: str) -> None:
    checks.ok("FORGEFRAME: m5b2 gate mode=peer" in text, "guest ran the peer scenario")
    fixtures = line_with(text, "FORGEFRAME: m5b2 gate dhcp-fixtures")
    checks.ok(bool(fixtures), "DHCP malformed fixture summary present")
    if fixtures:
        for key, minimum in (
            ("bad-xid", 1),
            ("bad-mac", 1),
            ("bad-option", 2),
            ("oversize", 1),
            ("missing-end", 1),
            ("bad-type", 1),
            ("drops", 7),
        ):
            checks.ok(int(fixtures.get(key, "-1")) >= minimum, f"DHCP fixture {key}={fixtures.get(key)} >= {minimum}")
    renewal = line_with(text, "FORGEFRAME: m5b2 gate dhcp-renewal")
    checks.ok(bool(renewal) and int(renewal.get("renewals", "0")) >= 1 and renewal.get("lease-seconds") == "4",
              f"DHCP renewal at T1 ACKed with short lease (renewals={renewal.get('renewals')}, lease={renewal.get('lease-seconds')})")
    expired = line_with(text, "FORGEFRAME: m5b2 gate dhcp-expired")
    checks.ok(bool(expired) and int(expired.get("expired", "0")) >= 1 and int(expired.get("rebinds", "0")) >= 1,
              f"DHCP rebind at T2 then expiry (rebinds={expired.get('rebinds')}, expired={expired.get('expired')})")
    if expired:
        checks.ok(expired.get("state") == "0" and expired.get("ip") == "0.0.0.0",
                  f"expired lease returned to unconfigured (state={expired.get('state')}, ip={expired.get('ip')})")
    reacquired = line_with(text, "FORGEFRAME: m5b2 gate dhcp-reacquired")
    checks.ok(bool(reacquired) and int(reacquired.get("lease-seconds", "0")) >= 60,
              f"DHCP reacquired long lease={reacquired.get('lease-seconds')}")
    ready = line_with(text, "FORGEFRAME: m5b2 gate ready mac=")
    checks.ok(ready.get("ip") == GUEST_IP_PEER and ready.get("gateway") == HOST_IP and ready.get("dns") == DNS_IP,
              "peer scenario ready marker carries guest IP/gateway/DNS")
    sysinfo = line_with(text, "FORGEFRAME: m5b2 user sysinfo link=")
    checks.ok(bool(sysinfo), "peer sysinfo user line present")
    if sysinfo:
        for key, expected in (
            ("link", "1"),
            ("ipv4", GUEST_IP_PEER),
            ("netmask", "255.255.255.0"),
            ("gateway", HOST_IP),
            ("dns", DNS_IP),
            ("dhcp-server", HOST_IP),
            ("dhcp-enabled", "1"),
            ("net-info-ret", "0"),
            ("net-info-ipv4", GUEST_IP_PEER),
        ):
            checks.ok(sysinfo.get(key) == expected, f"peer sysinfo {key}={sysinfo.get(key)} == {expected}")
        checks.ok(int(sysinfo.get("lease-seconds", "0")) >= 60, f"peer sysinfo lease-seconds={sysinfo.get('lease-seconds')}")
    idle = line_with(text, "FORGEFRAME: m5b2 gate idle mode=peer")
    checks.ok(bool(idle) and idle.get("tickless") == "yes" and int(idle.get("timer-irqs", "99")) <= 4,
              f"peer idle tickless: timer-irqs={idle.get('timer-irqs')} over {idle.get('elapsed-ticks')} ticks")
    echo = line_with(text, "FORGEFRAME: m5b2 gate echo rtt-ticks=")
    checks.ok(bool(echo) and int(echo.get("rtt-ticks", "-1")) >= 0 and echo.get("timeout-ret") == "-21",
              f"ICMP echo reply rtt={echo.get('rtt-ticks')} ticks, timeout returns {echo.get('timeout-ret')}")
    fixture_lines = re.findall(r"FORGEFRAME: m5b2 gate dns-fixture name=(\S+) ret=(-?\d+)", text)
    checks.ok(len(fixture_lines) == 7 and all(ret == "-21" for _name, ret in fixture_lines),
              f"all 7 malformed DNS fixtures timed out cleanly ({fixture_lines})")
    summary = line_with(text, "FORGEFRAME: m5b2 gate dns-fixture-summary")
    checks.ok(int(summary.get("drops-format", "0")) >= 15, f"DNS format drops={summary.get('drops-format')} >= 15")
    checks.ok(int(summary.get("bad-id", "0")) >= 3, f"DNS wrong-ID drops={summary.get('bad-id')} >= 3")
    checks.ok(int(summary.get("bad-source", "0")) >= 3, f"DNS wrong-source drops={summary.get('bad-source')} >= 3")
    checks.ok(int(summary.get("retries", "0")) >= 12, f"DNS retries={summary.get('retries')} >= 12")
    checks.ok(int(summary.get("timeouts", "0")) >= 7, f"DNS timeouts={summary.get('timeouts')} >= 7")
    for reason in (
        "pointer-loop",
        "forward-pointer",
        "truncated-answer",
        "name-too-long",
        "cname-chain-too-long",
        "wrong-id",
        "wrong-source",
    ):
        checks.ok(log_has_dns_drop(text, reason), f"DNS drop reason logged: {reason}")
    cache = line_with(text, "FORGEFRAME: m5b2 gate dns-cache")
    checks.ok(bool(cache) and cache.get("entries") == "8" and cache.get("max") == "8",
              f"DNS cache bound holds {cache.get('entries')}/{cache.get('max')} entries")
    if cache:
        checks.ok(int(cache.get("evictions", "0")) >= 1, f"DNS cache evictions={cache.get('evictions')} >= 1")
        checks.ok(cache.get("hit-ip") == "10.0.2.73", f"DNS cache hit returns {cache.get('hit-ip')}")
        checks.ok(int(cache.get("hits", "0")) >= 1, "DNS cache hit counted")
        checks.ok(cache.get("last-ip") == "10.0.2.78", f"ninth distinct name resolved to {cache.get('last-ip')}")
    cap = line_with(text, "FORGEFRAME: m5b2 gate dns-cap")
    checks.ok(bool(cap) and cap.get("capped") == "yes" and int(cap.get("ttl-ticks", "999999")) <= int(cap.get("cap-ticks", "360000")),
              f"DNS TTL capped at {cap.get('cap-ticks')} ticks (got {cap.get('ttl-ticks')})")
    ttl = line_with(text, "FORGEFRAME: m5b2 gate dns-ttl")
    checks.ok(bool(ttl) and int(ttl.get("expired-delta", "0")) >= 1 and int(ttl.get("requery-queries", "0")) >= 1,
              f"DNS TTL expiry (expired-delta={ttl.get('expired-delta')}, requery-queries={ttl.get('requery-queries')})")
    udp = line_with(text, "FORGEFRAME: m5b2 gate udp-done")
    checks.ok(bool(udp), "UDP test summary present")
    if udp:
        checks.ok(udp.get("queued") == "8", f"UDP bounded queue drained exactly {udp.get('queued')} datagrams")
        checks.ok(int(udp.get("port-drops", "0")) >= 4, f"UDP port queue drops={udp.get('port-drops')} >= 4")
        checks.ok(int(udp.get("queue-drops", "0")) >= 4, f"UDP global queue drops={udp.get('queue-drops')} >= 4")
        checks.ok(int(udp.get("bad-checksum", "0")) >= 1, f"UDP bad checksum dropped={udp.get('bad-checksum')}")
        checks.ok(int(udp.get("no-port", "0")) >= 1, f"UDP closed port counted={udp.get('no-port')}")
        checks.ok(int(udp.get("unreachable-sent", "0")) >= 1, f"ICMP port unreachable sent={udp.get('unreachable-sent')}")
    flood = line_with(text, "FORGEFRAME: m5b2 gate flood-end")
    checks.ok(bool(flood), "flood scheduler summary present")
    if flood:
        checks.ok(int(flood.get("rx-delta", "0")) >= 100, f"flood frames received={flood.get('rx-delta')} >= 100")
        checks.ok(int(flood.get("dropped-delta", "0")) >= 1, f"flood drops counted={flood.get('dropped-delta')} >= 1")
        checks.ok(int(flood.get("queue-full-drops", "0")) >= 1, f"flood RX queue overflow drops={flood.get('queue-full-drops')} >= 1")
        checks.ok(flood.get("user-status") == "0" and flood.get("user-killed") == "no",
                  "user process exited 0 during flood")
        checks.ok(int(flood.get("user-slices", "0")) >= 8 and int(flood.get("elapsed-ticks", "0")) >= 200,
                  f"scheduler progress during flood: slices={flood.get('user-slices')} elapsed={flood.get('elapsed-ticks')}")
    final = line_with(text, "FORGEFRAME: m5b2 counters label=final")
    for key, minimum in (
        ("dhcp-drops", 7),
        ("udp-bad-checksum", 1),
        ("udp-queue-drops", 4),
        ("udp-no-port", 1),
        ("udp-unreachable-sent", 1),
        ("dns-drops-format", 15),
        ("dns-bad-id", 3),
        ("dns-bad-source", 3),
        ("dns-cache-evictions", 1),
        ("dns-cache-expired", 1),
        ("icmp-echo-sent", 1),
        ("icmp-echo-replies", 1),
    ):
        checks.ok(int(final.get(key, "-1")) >= minimum, f"final counter {key}={final.get(key)} >= {minimum}")
    check_pcap_common(checks, pcap_frames(pcap_path), "peer")


def check_fallback(checks: Checks, text: str, pcap_path: str) -> None:
    checks.ok("FORGEFRAME: m5b2 gate mode=fallback" in text, "guest ran the fallback scenario")
    fallback = line_with(text, "FORGEFRAME: m5b2 gate fallback ip=")
    checks.ok(bool(fallback), "static fallback logged after acquire timeout")
    if fallback:
        for key, expected in (
            ("ip", "10.0.2.15"),
            ("netmask", "255.255.255.0"),
            ("gateway", "10.0.2.2"),
            ("dns", "10.0.2.3"),
            ("dhcp-enabled", "0"),
            ("lease-seconds", "0"),
        ):
            checks.ok(fallback.get(key) == expected, f"fallback {key}={fallback.get(key)} == {expected}")
        checks.ok(int(fallback.get("fallbacks", "0")) >= 1 and int(fallback.get("timeouts", "0")) >= 1,
                  f"fallback counted (fallbacks={fallback.get('fallbacks')}, timeouts={fallback.get('timeouts')})")
    sysinfo = line_with(text, "FORGEFRAME: m5b2 user sysinfo link=")
    checks.ok(bool(sysinfo), "fallback sysinfo user line present")
    if sysinfo:
        for key, expected in (
            ("link", "1"),
            ("state", "6"),
            ("ipv4", "10.0.2.15"),
            ("netmask", "255.255.255.0"),
            ("gateway", "10.0.2.2"),
            ("dns", "10.0.2.3"),
            ("dhcp-server", "0.0.0.0"),
            ("lease-seconds", "0"),
            ("dhcp-enabled", "0"),
            ("net-info-ret", "0"),
            ("net-info-state", "6"),
            ("net-info-ipv4", "10.0.2.15"),
        ):
            checks.ok(sysinfo.get(key) == expected, f"fallback sysinfo {key}={sysinfo.get(key)} == {expected}")
    idle = line_with(text, "FORGEFRAME: m5b2 gate idle mode=fallback")
    checks.ok(bool(idle) and idle.get("tickless") == "yes" and int(idle.get("timer-irqs", "99")) <= 4,
              f"fallback idle tickless: timer-irqs={idle.get('timer-irqs')} over {idle.get('elapsed-ticks')} ticks")
    final = line_with(text, "FORGEFRAME: m5b2 counters label=final")
    checks.ok(int(final.get("dhcp-timeouts", "0")) >= 1 and int(final.get("dhcp-fallbacks", "0")) >= 1,
              "final counters record fallback and timeout")
    check_pcap_common(checks, pcap_frames(pcap_path), "fallback")


def check_e1000(checks: Checks, text: str, net_device: str, mode: str) -> None:
    """Checks for the Intel e1000/e1000e driver run of the M5B-2 gate."""
    family = "e1000e" if net_device == "e1000e" else "e1000"
    bound = [
        parse_kv(line)
        for line in text.splitlines()
        if "FORGEFRAME: m3c pci device" in line
        and "vendor=0x8086" in line
        and "driver=e1000" in line
        and "state=bound" in line
    ]
    checks.ok(bool(bound), f"PCI device bound with driver=e1000 ({net_device})")
    mmio = line_with(text, "FORGEFRAME: e1000 mmio")
    checks.ok(
        bool(mmio)
        and mmio.get("pcd") == "yes"
        and mmio.get("pwt") == "yes"
        and mmio.get("nx") == "yes"
        and mmio.get("user") == "no"
        and mmio.get("uncached") == "yes"
        and mmio.get("verified") == "yes",
        "e1000 BAR0 mapped uncached, NX, supervisor and verified",
    )
    pci_cmd = line_with(text, "FORGEFRAME: e1000 pci command")
    checks.ok(
        bool(pci_cmd)
        and pci_cmd.get("memory") == "yes"
        and pci_cmd.get("bus-master") == "yes"
        and pci_cmd.get("readback") == "yes",
        "e1000 PCI command memory and bus master set and read back",
    )
    init = line_with(text, "FORGEFRAME: e1000 init")
    checks.ok(bool(init), "e1000 init line present")
    if init:
        checks.ok(init.get("family") == family, f"e1000 family {init.get('family')} == {family}")
        checks.ok(init.get("link") == "up", f"e1000 link up (link-polls={init.get('link-polls')})")
        checks.ok(init.get("mac") == GUEST_MAC, f"e1000 MAC {init.get('mac')} == {GUEST_MAC}")
        checks.ok(init.get("mac-source") in ("eeprom", "ral-rah"), f"e1000 MAC source {init.get('mac-source')}")
        checks.ok(init.get("rx-count") == "128" and init.get("tx-count") == "8",
                  f"e1000 rings rx={init.get('rx-count')} tx={init.get('tx-count')}")
        checks.ok(init.get("rx-buffer-bytes") == "2048" and init.get("tx-buffer-bytes") == "2048",
                  "e1000 RX/TX buffers are 2048 bytes")
        checks.ok(init.get("dma-frames") == "70" and init.get("owned") == "yes",
                  f"e1000 owns driver DMA frames dma-frames={init.get('dma-frames')}")
        checks.ok(init.get("irq-vector") == "69", f"e1000 IRQ vector {init.get('irq-vector')} == 69")
        checks.ok(init.get("completion") in ("msi", "intx", "polled"),
                  f"e1000 completion={init.get('completion')}")
        checks.ok((init.get("polled") == "yes") == (init.get("completion") == "polled"),
                  "e1000 polled flag matches completion mode")
        checks.ok(init.get("msi") in ("present", "absent"), f"e1000 MSI capability {init.get('msi')}")
        if init.get("completion") == "msi":
            checks.ok(init.get("msi") == "present", "e1000 MSI completion needs the MSI capability")
    driver = line_with(text, "FORGEFRAME: m5b net driver")
    checks.ok(
        bool(driver)
        and driver.get("backend") == "e1000"
        and driver.get("rx-queue") == "128"
        and driver.get("tx-queue") == "8"
        and bool(init)
        and driver.get("mac-source") == init.get("mac-source"),
        "net stack bound to the e1000 backend with 128 RX and 8 TX descriptors",
    )
    fixtures = line_with(text, "FORGEFRAME: e1000 fixtures passed=")
    checks.ok(
        bool(fixtures)
        and fixtures.get("all-safe") == "yes"
        and fixtures.get("passed") == fixtures.get("total"),
        f"e1000 fixtures passed={fixtures.get('passed')}/{fixtures.get('total')} all-safe={fixtures.get('all-safe')}",
    )
    fixture_lines = [parse_kv(line) for line in text.splitlines() if "FORGEFRAME: e1000 fixture " in line]
    checks.ok(len(fixture_lines) >= 20, f"e1000 fixture case lines={len(fixture_lines)} >= 20")
    checks.ok(all(item.get("pass") == "yes" for item in fixture_lines), "every e1000 fixture case passed")
    checks.ok("FORGEFRAME: e1000 fault" not in text, "no e1000 driver fault")
    e1000_teardown = line_with(text, "FORGEFRAME: e1000 teardown")
    checks.ok(bool(e1000_teardown), "e1000 teardown line present")
    if e1000_teardown:
        checks.ok(e1000_teardown.get("pass") == "yes", "e1000 teardown pass=yes")
        checks.ok(e1000_teardown.get("reset") == "yes", "e1000 reset during teardown")
        checks.ok(e1000_teardown.get("frames-freed") == "70" and e1000_teardown.get("owned-remaining") == "0",
                  f"e1000 teardown freed {e1000_teardown.get('frames-freed')} DMA frames, remaining={e1000_teardown.get('owned-remaining')}")
        min_rx = 100 if mode == "peer" else 1
        checks.ok(int(e1000_teardown.get("rx-frames", "0")) >= min_rx,
                  f"e1000 RX frames={e1000_teardown.get('rx-frames')} >= {min_rx}")
        checks.ok(int(e1000_teardown.get("tx-frames", "0")) >= 1,
                  f"e1000 TX frames={e1000_teardown.get('tx-frames')} >= 1")
        checks.ok(int(e1000_teardown.get("tx-completed", "0")) >= 1,
                  f"e1000 TX completions={e1000_teardown.get('tx-completed')} >= 1")
        if mode == "peer":
            checks.ok(int(e1000_teardown.get("rx-queue-drops", "0")) >= 1,
                      f"e1000 RX queue drops={e1000_teardown.get('rx-queue-drops')} >= 1")
        if init and init.get("completion") != "polled":
            checks.ok(int(e1000_teardown.get("irq-count", "0")) >= 1,
                      f"e1000 interrupts delivered={e1000_teardown.get('irq-count')} >= 1")
            checks.ok(e1000_teardown.get("previous-completion") == init.get("completion"),
                      "e1000 teardown reports the previous completion mode")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True)
    parser.add_argument("--log-prefix", required=True)
    parser.add_argument("--mode", required=True, choices=("online", "peer", "fallback"))
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--machine", default="q35")
    parser.add_argument("--net-device", default="virtio", choices=("virtio", "e1000", "e1000e"))
    parser.add_argument("--timeout", type=float, default=300.0)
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
    temp_dir = tempfile.mkdtemp(prefix="forgeframe-m5b2-")
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    stderr_path = os.path.join(temp_dir, "qemu-stderr.txt")
    port = None if args.mode == "online" else free_port()
    status = None
    timed_out = False
    error = ""
    tail = None
    peer: PeerServer | None = None
    try:
        ovmf.prepare_vars(ovmf_vars, vars_path)
        network: dict[str, object] = {
            "net_pcap": pcap_path,
            "net_mac": GUEST_MAC,
            "net_device": args.net_device,
        }
        if args.mode == "online":
            network.update({"net_user": True, "net_socket": False})
        else:
            network.update({"net_user": False, "net_socket": True, "net_socket_port": port})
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
            if args.mode == "peer":
                peer = PeerServer(port, 10.0)
                checks.ok(True, "socket peer connected to the DHCP/DNS fixture hub")
                tail_text = wait_for_text(tail, "FORGEFRAME: m5b2 gate ready", min(args.timeout, 120.0), process)
                checks.ok("FORGEFRAME: m5b2 gate ready" in tail_text, "guest ready for UDP fixtures and flood")
                tail_text = wait_for_text(tail, "FORGEFRAME: m5b2 gate udp-ready", 30.0, process)
                checks.ok("FORGEFRAME: m5b2 gate udp-ready" in tail_text, "guest ready for UDP fixtures")
                guest_ip = m5b.ip_bytes(GUEST_IP_PEER)
                host_ip = m5b.ip_bytes(HOST_IP)
                frames: list[bytes] = []
                frames.append(
                    build_udp(
                        host_ip, guest_ip, 5555, 7777, b"bad-checksum", bad_checksum=True
                    )
                )
                for index in range(12):
                    frames.append(
                        build_udp(host_ip, guest_ip, 5555, 7777, f"seq:{index:02d}".encode("ascii"))
                    )
                frames.append(build_udp(host_ip, guest_ip, 5555, 9999, b"closed-port"))
                # Pace the fixtures so the guest's 8-slot RX queue drains each
                # frame; the drop must happen in the UDP port queue, not in the
                # driver ring.
                for frame in frames:
                    peer.send_many([frame])
                    time.sleep(0.03)
                tail_text = wait_for_text(tail, "FORGEFRAME: m5b2 gate flood-begin", 30.0, process)
                checks.ok("FORGEFRAME: m5b2 gate flood-begin" in tail_text, "guest started flood scheduler phase")
                flood = m5b.build_eth(
                    peer.guest_mac,
                    HOST_MAC_BYTES,
                    0x0800,
                    m5b.build_ipv4(
                        peer.guest_ip,
                        m5b.ip_bytes(HOST_IP),
                        1,
                        m5b.build_icmp(8, 0x3333, 10, b"flood-bad-checksum!"),
                        bad_checksum=True,
                    ),
                )
                chunk = 128
                for start in range(0, FLOOD_FRAMES, chunk):
                    peer.send_many([flood] * min(chunk, FLOOD_FRAMES - start))
                wait_for_text(tail, "FORGEFRAME: M5B2 PASS", min(args.timeout, 60.0), process)
            elif args.mode == "online":
                wait_for_text(tail, "FORGEFRAME: M5B2 PASS", min(args.timeout, 120.0), process)
            else:
                wait_for_text(tail, "FORGEFRAME: M5B2 PASS", min(args.timeout, 60.0), process)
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
        if peer is not None:
            peer.close()
        try:
            with open(stderr_path, "r", encoding="utf-8", errors="replace") as handle:
                stderr_text = handle.read().strip()
        except OSError:
            stderr_text = ""
        if stderr_text and os.environ.get("M5B2_SHOW_QEMU_STDERR"):
            print(f"  qemu stderr: {stderr_text}")
        shutil.rmtree(temp_dir, ignore_errors=True)

    try:
        with open(log_path, "r", encoding="utf-8", errors="replace") as handle:
            text = handle.read()
    except OSError:
        text = ""

    checks.ok(
        status == GATE_EXIT and not timed_out,
        f"QEMU exits with code {GATE_EXIT} (status={status}, timeout={timed_out}, error={error})",
    )
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: kernel entry",
        "FORGEFRAME: BOOT COMPLETE",
        "FORGEFRAME: m5b2 gate begin",
        "FORGEFRAME: M5B2 PASS",
    ):
        checks.ok(marker in text, f"marker present: {marker}")
    checks.ok("FORGEFRAME: PANIC" not in text, "no kernel PANIC")
    checks.ok("FORGEFRAME: FATAL" not in text, "no kernel FATAL")
    checks.ok("FORGEFRAME: EXCEPTION!" not in text, "no ring-0 exception")
    checks.ok(
        serial_tail.serial_dropped_count(text) == 0,
        f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
    )
    summary = re.search(r"FORGEFRAME: M5B2 PASS checks=(\d+)/(\d+) mode=(\w+)", text)
    checks.ok(summary is not None, "M5B2 PASS summary present")
    if summary is not None:
        checks.ok(
            summary.group(1) == summary.group(2) and int(summary.group(1)) >= 10,
            f"gate checks passed {summary.group(1)}/{summary.group(2)}",
        )
        checks.ok(summary.group(3) == args.mode, f"gate mode {summary.group(3)} == {args.mode}")
    leak = re.search(
        r"FORGEFRAME: m5b2 gate leak label=final .*free-equal=yes .*heap-equal=yes live=0 zombies=0 occupied=0 pass=yes",
        text,
    )
    checks.ok(leak is not None, "final no-leak line: frames, heap and process table equal baseline")
    expected_freed = 30 if args.net_device == "virtio" else 70
    teardown = line_with(text, "FORGEFRAME: m5b2 gate teardown")
    if teardown:
        checks.ok(
            int(teardown.get("frames-freed", "0")) == expected_freed
            and teardown.get("owned-remaining") == "0",
            f"teardown freed {teardown.get('frames-freed')} driver-owned DMA frames",
        )
    else:
        checks.ok(False, "teardown line present")
    if args.mode == "online":
        check_online(checks, text, pcap_path)
    elif args.mode == "peer":
        check_peer(checks, text, pcap_path)
    else:
        check_fallback(checks, text, pcap_path)
    if args.net_device != "virtio":
        check_e1000(checks, text, args.net_device, args.mode)
    checks.ok(os.path.isfile(pcap_path), f"pcap evidence exists: {pcap_path}")
    if os.path.isfile(pcap_path):
        print(f"  pcap frames={len(pcap_frames(pcap_path))} bytes={os.path.getsize(pcap_path)}", flush=True)

    print(
        f"\nM5B-2 GATE ({args.mode.upper()}): {'PASS' if checks.failures == 0 else 'FAIL'} "
        f"checks={checks.passed}/{checks.passed + checks.failures} memory={args.memory} "
        f"machine={args.machine} net-device={args.net_device} log={log_path} pcap={pcap_path}",
        flush=True,
    )
    return 0 if checks.failures == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
