#!/usr/bin/env python3
"""Capture the QEMU display to a PNG file, headless.

This is the visual-verification tool: it asks QEMU's QMP monitor for a
screendump of the emulated video device, so the image shows what the guest
actually put on the screen (firmware, bootloader menu, or kernel boot screen).

By default it waits for a serial marker before capturing, and captures anyway
after the timeout so a failed boot can still be inspected.

Usage:
    python scripts/screenshot.py --image build/forgeframe.img --png build/boot.png
    python scripts/screenshot.py --image build/forgeframe.img --png build/shell.png         --disk build/logs/capture-scratch.img --send "dir /disk/bin"

`--disk` attaches a raw FAT32 scratch image as the virtio-blk `/disk` drive.
The guest writes to that image; pass a fresh copy for each run.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib

import evidence
import ovmf
import qemu as qemu_mod
import serial_tail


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
    def __init__(self, port: int, timeout: float = 15.0, log_path: str | None = None):
        self.log_handle = None
        if log_path:
            os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
            self.log_handle = open(log_path, "a", encoding="utf-8", errors="replace")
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

    def _log(self, direction: str, line: str) -> None:
        if self.log_handle is not None:
            self.log_handle.write(f"{time.monotonic():.6f} {direction} {line}\n")
            self.log_handle.flush()

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass
        if self.log_handle is not None:
            self.log_handle.close()
            self.log_handle = None

    def _read_line(self) -> dict:
        while b"\n" not in self.buffer:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise SystemExit("error: QMP connection closed")
            self.buffer += chunk
        line, self.buffer = self.buffer.split(b"\n", 1)
        text = line.decode("utf-8", errors="replace")
        self._log("<", text)
        return json.loads(line)

    def command(self, name: str, arguments: dict | None = None) -> dict:
        payload = {"execute": name}
        if arguments:
            payload["arguments"] = arguments
        text = json.dumps(payload)
        self._log(">", text)
        self.sock.sendall(text.encode() + b"\n")
        while True:
            message = self._read_line()
            if "event" in message:
                continue
            return message


FRAME_RE = re.compile(rb"FORGEFRAME: m4a compositor frame=(\d+) ")
IDLE_MARKER_RE = re.compile(
    rb"FORGEFRAME: m4a compositor idle frames=(\d+) total-pixels=(\d+) "
    rb"action=input-read-block"
)


def compositor_settled(data: bytes, since: int = 0) -> bool:
    """True when the compositor has logged an idle marker at or after `since`
    that accounts for every frame drawn so far.

    The compositor logs `FORGEFRAME: m4a compositor idle frames=F
    total-pixels=P action=input-read-block` only after a nonblocking poll and
    a quiet grace period prove the input ring is empty and no channel work is
    queued, so the marker means every damage rectangle queued for the last
    flush has been copied to the framebuffer and the compositor is about to
    block in input_read. `since` is a serial-log byte offset recorded before
    the action that triggers the redraw, so an older idle marker cannot
    satisfy a later screenshot.
    """
    raw = bytes(data)
    frames = FRAME_RE.findall(raw)
    if not frames:
        return False
    latest = int(frames[-1])
    markers = IDLE_MARKER_RE.findall(raw[since:])
    if not markers:
        return False
    return int(markers[-1][0]) == latest


def wait_compositor_idle(guest, since: int = 0, timeout: float = 10.0) -> bool:
    """Wait for `compositor_settled` at or after `since`; False on timeout."""
    deadline = time.monotonic() + timeout
    while True:
        if compositor_settled(guest.serial_bytes, since):
            return True
        if time.monotonic() >= deadline:
            return compositor_settled(guest.serial_bytes, since)
        guest.read_serial(0.02)


def capture_settled(guest, png_path: str, since: int = 0, timeout: float = 10.0):
    """Wait for the compositor to copy all queued damage and block idle, then
    take the screenshot."""
    if not wait_compositor_idle(guest, since, timeout):
        raise RuntimeError(
            f"capture {png_path}: compositor did not log an idle marker for all "
            f"queued damage within {timeout:.1f}s (since byte {since})"
        )
    return guest.capture(png_path)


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
    parser.add_argument(
        "--resolution",
        default=None,
        help="framebuffer resolution WxH (for example 800x600); default uses QEMU's standard mode",
    )
    parser.add_argument(
        "--disk",
        default=None,
        help="attach a raw FAT32 scratch image as the virtio-blk /disk drive (the guest writes to it; use a fresh image)",
    )
    parser.add_argument(
        "--send",
        action="append",
        default=[],
        metavar="COMMAND",
        help="send a shell command over COM1 before capturing (repeatable; waits for the prompt)",
    )
    parser.add_argument(
        "--prompt",
        default="forgeframe> ",
        help="prompt marker awaited after each --send command",
    )
    args = parser.parse_args()
    resolution = None
    if args.resolution:
        try:
            width_text, height_text = args.resolution.lower().split("x", 1)
            resolution = (int(width_text), int(height_text))
            if resolution[0] <= 0 or resolution[1] <= 0:
                raise ValueError
        except ValueError:
            raise SystemExit(f"error: bad --resolution {args.resolution!r}; expected WxH")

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
    send_mode = bool(args.send)
    serial_port = free_port() if send_mode else None
    with open(args.log, "wb"):
        pass

    command = [
        qemu_path,
        *qemu_mod.guest_arguments(
            image=args.image,
            ovmf_code=ovmf_code,
            ovmf_vars=vars_path,
            accel=args.accel,
            serial_path=None if send_mode else args.log,
            serial_tcp_port=serial_port,
            qmp_port=port,
            resolution=resolution,
            virtio_blk_disk=args.disk,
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
    serial_socket = None
    tail = None
    if send_mode:
        while time.monotonic() < deadline and process.poll() is None:
            try:
                serial_socket = socket.create_connection(("127.0.0.1", serial_port), timeout=1.0)
                serial_socket.settimeout(0.2)
                break
            except OSError:
                time.sleep(0.1)
        if serial_socket is None:
            raise SystemExit("error: could not connect to the COM1 serial socket")
        tail = serial_tail.SerialTail(args.log, sock=serial_socket)
    else:
        tail = serial_tail.SerialTail(args.log)
    marker_bytes = args.wait_for.encode("utf-8")
    while time.monotonic() < deadline and process.poll() is None:
        if marker_bytes in tail.snapshot():
            seen = True
            break
        time.sleep(0.05)
    if send_mode and seen:
        prompt_bytes = args.prompt.encode("utf-8")
        # Wait for the initial prompt, then run each command and wait for the
        # next prompt before moving on.
        pending_deadline = min(deadline, time.monotonic() + 20.0)
        while prompt_bytes not in tail.snapshot() and time.monotonic() < pending_deadline:
            if process.poll() is not None:
                break
            time.sleep(0.05)
        for command_text in args.send:
            if prompt_bytes not in tail.snapshot():
                break
            start_index = len(tail.snapshot())
            serial_socket.sendall(command_text.encode("ascii") + b"\r")
            command_deadline = time.monotonic() + 20.0
            prompted = False
            while time.monotonic() < command_deadline:
                if prompt_bytes in tail.snapshot()[start_index:]:
                    prompted = True
                    break
                if process.poll() is not None:
                    break
                time.sleep(0.05)
            if not prompted:
                print(f"warning: no prompt after command {command_text!r}", file=sys.stderr)
                break
        # Serial is written before the framebuffer terminal for each byte;
        # allow the last glyphs to land before the screendump.
        time.sleep(1.0)
    if not seen:
        # Give the firmware a moment to paint something worth looking at.
        time.sleep(1.0)

    dropped = serial_tail.serial_dropped_count(
        tail.snapshot().decode("utf-8", errors="replace")
    )
    status = 0
    if dropped is not None and dropped > 0:
        print(f"error: serial dropped bytes={dropped}", file=sys.stderr)
        status = 1
    try:
        qmp = Qmp(port, log_path=evidence.qmp_log_for(args.log))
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
        tail.stop()
        if serial_socket is not None:
            try:
                serial_socket.close()
            except OSError:
                pass
        shutil.rmtree(temp_dir, ignore_errors=True)

    return status


if __name__ == "__main__":
    sys.exit(main())
