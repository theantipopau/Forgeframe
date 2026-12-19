#!/usr/bin/env python3
"""Per-run serial log tail reader and serial dropped-byte accounting.

QEMU is given a plain per-run file for COM1 output (`-serial file:...`), so
the guest can never block on a full pipe or socket buffer. `SerialTail` follows
that file in a reader thread and keeps a thread-safe copy of every byte seen.

Gates that must type into COM1 (the M3B/M3D/M3E shell tests and `screenshot
--send`) still need a bidirectional chardev. Those use a socket that the same
reader thread drains continuously into the per-run log file, so QEMU still
never waits on the harness and QMP always stays on its own socket.

The kernel reports dropped serial bytes in the BOOT COMPLETE resource line
(`serial-dropped=N`, also exposed by sysinfo). `serial_dropped_count()` parses
that value so every gate can fail when it is non-zero.
"""

from __future__ import annotations

import os
import re
import socket
import threading
import time

SERIAL_DROPPED_RE = re.compile(
    r"FORGEFRAME: resources at-boot-complete .*?serial-dropped=(\d+)"
)


def serial_dropped_count(text: str) -> int | None:
    """Last serial-dropped value in a log, or None when the line is absent."""
    matches = SERIAL_DROPPED_RE.findall(text)
    return int(matches[-1]) if matches else None


class SerialTail:
    """Reader thread for a QEMU file chardev or a drained serial socket."""

    def __init__(self, path: str, sock: socket.socket | None = None) -> None:
        self.path = path
        os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        self._sock = sock
        self._log_handle = None
        if sock is not None:
            self._log_handle = open(path, "wb")
        self._bytes = bytearray()
        self._cached = b""
        self._cached_version = -1
        self._version = 0
        self._lock = threading.Lock()
        self._stop = threading.Event()
        self._offset = 0
        self._stopped = False
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._thread.start()

    def _append(self, chunk: bytes) -> None:
        with self._lock:
            self._bytes.extend(chunk)
            self._version += 1

    def _append_socket(self, chunk: bytes) -> None:
        self._append(chunk)
        if self._log_handle is not None:
            try:
                self._log_handle.write(chunk)
                self._log_handle.flush()
            except OSError:
                pass

    def _poll_file(self) -> None:
        try:
            size = os.path.getsize(self.path)
        except OSError:
            return
        if size < self._offset:
            # QEMU truncated the file when it opened the chardev.
            self._offset = 0
        if size <= self._offset:
            return
        try:
            with open(self.path, "rb") as handle:
                handle.seek(self._offset)
                chunk = handle.read()
        except OSError:
            return
        if chunk:
            self._offset += len(chunk)
            self._append(chunk)

    def _run(self) -> None:
        if self._sock is not None:
            try:
                self._sock.settimeout(0.05)
            except OSError:
                pass
            while not self._stop.is_set():
                try:
                    chunk = self._sock.recv(65536)
                except socket.timeout:
                    continue
                except OSError:
                    break
                if not chunk:
                    break
                self._append_socket(chunk)
            return
        while not self._stop.is_set():
            self._poll_file()
            self._stop.wait(0.002)

    def snapshot(self) -> bytes:
        with self._lock:
            if self._cached_version != self._version:
                self._cached = bytes(self._bytes)
                self._cached_version = self._version
            return self._cached

    def stop(self) -> None:
        if self._stopped:
            return
        self._stopped = True
        self._stop.set()
        self._thread.join(timeout=2.0)
        if self._sock is not None:
            try:
                self._sock.settimeout(0.05)
            except OSError:
                pass
            while True:
                try:
                    chunk = self._sock.recv(65536)
                except OSError:
                    break
                if not chunk:
                    break
                self._append_socket(chunk)
            if self._log_handle is not None:
                try:
                    self._log_handle.close()
                except OSError:
                    pass
                self._log_handle = None
        else:
            self._poll_file()

    def dropped_count(self) -> int | None:
        return serial_dropped_count(self.snapshot().decode("utf-8", errors="replace"))
