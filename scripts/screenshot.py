#!/usr/bin/env python3
"""Capture the QEMU display to a PNG file, headless.

This is the visual-verification tool: it asks QEMU's QMP monitor for a
screendump of the emulated video device, so the image shows what the guest
actually put on the screen (firmware, bootloader menu, or kernel boot screen).

By default it waits for a serial marker before capturing, and captures anyway
after the timeout so a failed boot can still be inspected.

Usage:
    python scripts/screenshot.py --image build/forgeframe.img --png build/boot.png
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

import ovmf
import qemu as qemu_mod


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def ppm_to_png(ppm_path: str, png_path: str) -> tuple[int, int]:
    with open(ppm_path, "rb") as handle:
        data = handle.read()
    if not data.startswith(b"P6"):
        raise SystemExit("error: screendump is not a binary PPM (P6)")
    # Header: P6 <width> <height> <maxval>\n, with whitespace or comments.
    index = 2
    fields: list[bytes] = []
    while len(fields) < 3:
        while index < len(data) and data[index : index + 1].isspace():
            index += 1
        if data[index : index + 1] == b"#":
            while index < len(data) and data[index : index + 1] != b"\n":
                index += 1
            continue
        start = index
        while index < len(data) and not data[index : index + 1].isspace():
            index += 1
        fields.append(data[start:index])
    index += 1  # single whitespace byte after maxval
    width, height, maxval = (int(field) for field in fields)
    if maxval != 255:
        raise SystemExit(f"error: unsupported PPM maxval {maxval}")
    pixels = data[index:]
    if len(pixels) < width * height * 3:
        raise SystemExit("error: truncated PPM pixel data")

    raw = bytearray()
    stride = width * 3
    for y in range(height):
        raw.append(0)  # PNG filter: none
        raw += pixels[y * stride : (y + 1) * stride]

    def chunk(kind: bytes, payload: bytes) -> bytes:
        body = kind + payload
        return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    png = bytearray(b"\x89PNG\r\n\x1a\n")
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    png += chunk(b"IEND", b"")
    with open(png_path, "wb") as handle:
        handle.write(png)
    return width, height


class Qmp:
    def __init__(self, port: int, timeout: float = 15.0):
        deadline = time.monotonic() + timeout
        while True:
            try:
                self.sock = socket.create_connection(("127.0.0.1", port), timeout=2)
                break
            except OSError:
                if time.monotonic() > deadline:
                    raise SystemExit("error: could not connect to the QMP socket")
                time.sleep(0.1)
        self.buffer = b""
        self._read_line()  # greeting

    def _read_line(self) -> dict:
        while b"\n" not in self.buffer:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise SystemExit("error: QMP connection closed")
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        return json.loads(line)

    def command(self, name: str, arguments: dict | None = None) -> dict:
        payload = {"execute": name}
        if arguments:
            payload["arguments"] = arguments
        self.sock.sendall(json.dumps(payload).encode() + b"\n")
        while True:
            message = self._read_line()
            if "event" in message:
                continue
            return message


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", default="build/forgeframe.img")
    parser.add_argument("--png", default="build/boot.png")
    parser.add_argument("--log", default="build/logs/screenshot-serial.log")
    parser.add_argument("--wait-for", default="FORGEFRAME: BOOT COMPLETE")
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument("--qemu")
    parser.add_argument("--ovmf-code")
    parser.add_argument("--ovmf-vars")
    parser.add_argument("--accel", default="tcg", choices=("tcg", "whpx"))
    args = parser.parse_args()

    qemu_path = qemu_mod.find_qemu(args.qemu)
    ovmf_code = ovmf.find_code(args.ovmf_code)
    ovmf_vars = ovmf.find_vars(args.ovmf_vars)
    if not os.path.isfile(args.image):
        raise SystemExit(f"error: image not found: {args.image}")
    os.makedirs(os.path.dirname(os.path.abspath(args.log)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(args.png)), exist_ok=True)

    temp_dir = tempfile.mkdtemp(prefix="forgeframe-shot-")
    vars_path = os.path.join(temp_dir, "ovmf-vars.fd")
    ovmf.prepare_vars(ovmf_vars, vars_path)

    port = free_port()
    ppm_path = os.path.join(temp_dir, "screen.ppm")
    with open(args.log, "wb"):
        pass

    command = [
        qemu_path,
        *qemu_mod.guest_arguments(
            image=args.image,
            ovmf_code=ovmf_code,
            ovmf_vars=vars_path,
            accel=args.accel,
            serial_path=args.log,
            qmp_port=port,
        ),
    ]

    process = subprocess.Popen(
        command,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )

    deadline = time.monotonic() + args.timeout
    seen = False
    while time.monotonic() < deadline and process.poll() is None:
        try:
            with open(args.log, "r", encoding="utf-8", errors="replace") as handle:
                if args.wait_for in handle.read():
                    seen = True
                    break
        except FileNotFoundError:
            pass
        time.sleep(0.25)
    if not seen:
        # Give the firmware a moment to paint something worth looking at.
        time.sleep(1.0)

    status = 0
    try:
        qmp = Qmp(port)
        qmp.command("qmp_capabilities")
        reply = qmp.command("screendump", {"filename": ppm_path})
        if "error" in reply:
            raise SystemExit(f"error: screendump failed: {reply['error']}")
        for _ in range(50):
            if os.path.isfile(ppm_path) and os.path.getsize(ppm_path) > 1024:
                break
            time.sleep(0.1)
        width, height = ppm_to_png(ppm_path, args.png)
        print(f"serial marker '{args.wait_for}': {'seen' if seen else 'NOT seen'}")
        print(f"wrote {args.png} ({width}x{height})")
        try:
            qmp.command("quit")
        except SystemExit:
            pass
    except SystemExit as error:
        print(str(error), file=sys.stderr)
        status = 1
    finally:
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
        shutil.rmtree(temp_dir, ignore_errors=True)

    return status


if __name__ == "__main__":
    sys.exit(main())
