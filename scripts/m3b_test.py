#!/usr/bin/env python3
"""Milestone 3B interrupt routing, console input and built-in shell gate.

Boots `m3b-gate-test` (exit status 63) at the chosen RAM size with COM1 on a
localhost TCP socket and QMP enabled. The harness then:
  * checks the boot MADT summary, IOAPIC page-walker (uncached + NX) and routes,
  * types every shell command (including both Windows-style and Unix-style
    names) into COM1 and checks the output,
  * sends keyboard events through the QEMU monitor (`sendkey`) including Shift,
    Backspace, Caps Lock and Ctrl,
  * proves the idle shell waits without busy looping (ticks advance, idle halts
    are counted),
  * sends a serial burst during help output and checks overlong refusal with
    no fault or memory corruption; the deterministic 40-byte IRQ-path probe in
    the kernel proves overflow counting and ring integrity for the 32-byte ring,
  * tests overlong input refusal, backspace editing, missing files, unknown
    commands and syscall error contracts for bad lengths and pointers,
  * exits and crashes the shell, checks both restart with no frame/heap leaks,
    and checks the restart limit stops the crash loop and the kernel exits 63.

Exit status: 0 pass, 1 fail, 2 usage/environment.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import ovmf  # noqa: E402
import evidence  # noqa: E402
import qemu as qemu_mod  # noqa: E402
import serial_tail  # noqa: E402

GATE_EXIT = 63  # (0x1F << 1) | 1
PROMPT = b"forgeframe> "

FIXTURES = [
    "bad-rsdp-checksum",
    "valid-v1-rsdp",
    "sdt-entry-decode",
    "bad-madt-checksum",
    "truncated-table",
    "entry-past-end",
    "zero-ioapics",
    "override-missing-irq",
    "valid-control",
    "override-applies",
]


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


def free_port() -> int:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


class Guest:
    def __init__(
        self,
        image: str,
        memory: str,
        timeout: float,
        log_path: str,
        virtio_disk: str | None = None,
        net_pcap: str | None = None,
        net_user: bool = True,
        net_socket: bool | None = None,
    ) -> None:
        self.image = image
        self.memory = memory
        self.timeout = timeout
        self.log_path = log_path
        self.temp_dir = tempfile.mkdtemp(prefix="forgeframe-m3b-")
        self.qmp_id = 0
        self.exit_code: int | None = None
        self.timed_out = False
        self.started = time.monotonic()
        self.marker_times: dict[str, float] = {}
        self.timed_markers = (
            b"FORGEFRAME: kernel entry",
            b"FORGEFRAME: m3b shell ready",
            b"forgeframe> ",
        )

        qemu_path = qemu_mod.find_qemu(None)
        ovmf_code = ovmf.find_code(None)
        ovmf_vars = ovmf.find_vars(None)
        vars_path = os.path.join(self.temp_dir, "ovmf-vars.fd")
        ovmf.prepare_vars(ovmf_vars, vars_path)
        self.stderr_path = os.path.join(self.temp_dir, "qemu-stderr.txt")
        self.stderr_handle = open(self.stderr_path, "w", encoding="utf-8", errors="replace")
        self.serial_port = free_port()
        self.qmp_port = free_port()
        # M3B/M3D/M3E shell gates type into COM1, so this gate needs a
        # bidirectional chardev. The socket is drained continuously by the
        # SerialTail reader thread into the per-run log file, so QEMU never
        # blocks on the harness; all output-only gates use a plain file.
        os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
        with open(log_path, "wb"):
            pass
        command = [
            qemu_path,
            *qemu_mod.guest_arguments(
                image=image,
                ovmf_code=ovmf_code,
                ovmf_vars=vars_path,
                serial_tcp_port=self.serial_port,
                qmp_port=self.qmp_port,
                test_exit=True,
                memory=memory,
                virtio_blk_disk=virtio_disk,
                net_pcap=net_pcap,
                net_user=net_user,
                net_socket=net_socket,
                rtc_base=qemu_mod.GATE_RTC_BASE,
            ),
        ]
        self.process = subprocess.Popen(
            command,
            stdout=subprocess.DEVNULL,
            stderr=self.stderr_handle,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        deadline = time.monotonic() + 20.0
        self.serial = None
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                break
            try:
                self.serial = socket.create_connection(("127.0.0.1", self.serial_port), timeout=0.3)
                self.serial.settimeout(0.05)
                break
            except OSError:
                time.sleep(0.05)
        if self.serial is None:
            self._kill()
            raise RuntimeError("could not connect to the QEMU serial TCP socket")
        self.tail = serial_tail.SerialTail(log_path, sock=self.serial)
        self.qmp = socket.create_connection(("127.0.0.1", self.qmp_port), timeout=5.0)
        self.qmp_file = self.qmp.makefile("rb")
        qmp_log_path = evidence.qmp_log_for(log_path)
        os.makedirs(os.path.dirname(os.path.abspath(qmp_log_path)), exist_ok=True)
        self.qmp_log_handle = open(qmp_log_path, "a", encoding="utf-8", errors="replace")
        greeting = self.qmp_file.readline()
        if not greeting:
            raise RuntimeError("QEMU QMP did not send a greeting")
        self.qmp_log_handle.write(
            f"{time.monotonic():.6f} < {greeting.decode('utf-8', errors='replace').strip()}\n"
        )
        self.qmp_log_handle.flush()
        self.qmp_call("qmp_capabilities", {})

    def _kill(self) -> None:
        if self.process.poll() is None:
            self.process.kill()
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                pass
        self.exit_code = self.process.poll()

    @property
    def serial_bytes(self) -> bytes:
        return self.tail.snapshot()

    def close(self) -> None:
        if self.process.poll() is None:
            self._kill()
        self.tail.stop()
        try:
            if self.serial is not None:
                self.serial.close()
        except OSError:
            pass
        try:
            if hasattr(self, "qmp_log_handle"):
                self.qmp_log_handle.close()
            if hasattr(self, "qmp_file"):
                self.qmp_file.close()
            if hasattr(self, "qmp"):
                self.qmp.close()
        except OSError:
            pass
        self.stderr_handle.close()
        with open(self.log_path, "wb") as handle:
            handle.write(self.serial_bytes)
        shutil.rmtree(self.temp_dir, ignore_errors=True)

    def ping(self) -> None:
        if self.process.poll() is not None:
            raise RuntimeError(f"QEMU exited early with status {self.process.poll()}")

    def pump(self, wait: float = 0.02) -> None:
        now = time.monotonic() - self.started
        text = self.serial_bytes
        for marker in self.timed_markers:
            key = marker.decode("ascii")
            if key not in self.marker_times and text.find(marker) != -1:
                self.marker_times[key] = now
        if wait:
            time.sleep(wait)

    def text(self) -> str:
        return self.serial_bytes.decode("utf-8", errors="replace")

    def wait_for(self, needle: bytes, start: int = 0, timeout: float | None = None) -> int:
        limit = time.monotonic() + (timeout if timeout is not None else 20.0)
        while time.monotonic() < limit:
            self.pump(0.01)
            position = self.serial_bytes.find(needle, start)
            if position != -1:
                return position
            if self.process.poll() is not None:
                self.pump(0)
                position = self.serial_bytes.find(needle, start)
                if position != -1:
                    return position
                raise RuntimeError(
                    f"QEMU exited with status {self.process.poll()} before marker {needle!r}"
                )
        raise TimeoutError(f"timeout waiting for {needle!r}")

    def wait_prompt(self, start: int = 0, timeout: float = 20.0) -> int:
        return self.wait_for(PROMPT, start=start, timeout=timeout)

    def send(self, data: bytes) -> None:
        self.serial.sendall(data)

    def mark(self) -> int:
        self.pump(0)
        return len(self.serial_bytes)

    def run_command(self, command: str, timeout: float = 15.0) -> str:
        start = self.mark()
        self.send(command.encode("ascii") + b"\r")
        self.wait_prompt(start=start, timeout=timeout)
        self.pump(0)
        return self.serial_bytes[start:].decode("utf-8", errors="replace")

    def qmp_call(self, execute: str, arguments: dict):
        self.qmp_id += 1
        request = {"execute": execute, "arguments": arguments, "id": self.qmp_id}
        request_text = json.dumps(request)
        self.qmp_log_handle.write(f"{time.monotonic():.6f} > {request_text}\n")
        self.qmp_log_handle.flush()
        self.qmp.sendall((request_text + "\n").encode("utf-8"))
        while True:
            line = self.qmp_file.readline()
            if not line:
                raise RuntimeError("QMP connection closed")
            line_text = line.decode("utf-8", errors="replace").strip()
            self.qmp_log_handle.write(f"{time.monotonic():.6f} < {line_text}\n")
            self.qmp_log_handle.flush()
            try:
                message = json.loads(line_text)
            except json.JSONDecodeError:
                continue
            if message.get("id") == self.qmp_id:
                if "error" in message:
                    raise RuntimeError(f"QMP error: {message['error']}")
                return message.get("return")

    def send_key(self, key: str, hold_ms: int = 25, delay: float = 0.06) -> None:
        self.qmp_call(
            "human-monitor-command",
            {"command-line": f"sendkey {key} {hold_ms}"},
        )
        self.pump(delay)

    def send_keys(self, keys: list[str]) -> None:
        for key in keys:
            self.send_key(key)

    def wait_exit(self, timeout: float = 20.0) -> int:
        limit = time.monotonic() + timeout
        while time.monotonic() < limit:
            self.pump(0.05)
            if self.process.poll() is not None:
                self.exit_code = self.process.poll()
                return self.exit_code
        self._kill()
        self.timed_out = True
        return self.process.poll() or -1


def parse_kv(line: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for match in re.finditer(r"([a-z0-9-]+)=([^ \r\n]+)", line):
        values[match.group(1)] = match.group(2)
    return values


def parse_uptime(output: str) -> dict[str, str]:
    match = re.search(r"uptime ticks=([0-9]+) approx-seconds=([0-9]+\.[0-9]+) (.*)", output)
    if not match:
        return {}
    values = {"ticks": match.group(1), "approx-seconds": match.group(2)}
    values.update(parse_kv(match.group(3)))
    return values


def parse_mem(output: str) -> tuple[int, int, int, int] | None:
    match = re.search(
        r"mem free-frames=([0-9]+) total-frames=([0-9]+) allocated-frames=([0-9]+) "
        r"heap-in-use=([0-9]+) heap-mapped=([0-9]+)",
        output,
    )
    if not match:
        return None
    return (int(match.group(1)), int(match.group(2)), int(match.group(3)), int(match.group(4)))


def load_host_files() -> dict[str, bytes]:
    files: dict[str, bytes] = {}
    for name in ("hello.txt", "notes.txt"):
        with open(os.path.join(ROOT, "user", "ramfs", name), "rb") as handle:
            files[name] = handle.read()
    return files


def check_boot(gallery: Guest, checks: Checks) -> None:
    text = gallery.text()
    for marker in (
        "FORGEFRAME: BOOT BEGIN",
        "FORGEFRAME: m1c page tables active",
        "FORGEFRAME: m1e interrupts enabled if=yes",
        "FORGEFRAME: BOOT COMPLETE",
    ):
        checks.ok(marker in text, f"boot marker present: {marker}")

    summary = re.search(
        r"FORGEFRAME: m3b madt summary ioapics=([0-9]+) lapics=([0-9]+) "
        r"overrides=([0-9]+) ioapic0-id=([0-9]+) ioapic0-address=0x([0-9a-fA-F]+) "
        r"ioapic0-gsi-base=([0-9]+)",
        text,
    )
    if summary is None:
        checks.ok(False, "MADT summary line present")
        ioapics = overrides = 0
    else:
        ioapics = int(summary.group(1))
        lapics = int(summary.group(2))
        overrides = int(summary.group(3))
        checks.ok(
            ioapics >= 1 and lapics >= 1 and int(summary.group(5), 16) != 0,
            f"MADT recorded {lapics} local APIC(s), {ioapics} IOAPIC(s), "
            f"address 0x{summary.group(5)}, GSI base {summary.group(6)}",
        )
    override_lines = re.findall(
        r"FORGEFRAME: m3b madt override index=([0-9]+) bus=([0-9]+) source=([0-9]+) "
        r"gsi=([0-9]+) flags=0x([0-9a-fA-F]+)",
        text,
    )
    checks.ok(
        summary is not None and len(override_lines) == overrides and overrides >= 1,
        f"MADT recorded every interrupt source override ({len(override_lines)} lines, summary {overrides})",
    )

    walker = re.search(
        r"FORGEFRAME: m3b ioapic map index=0 phys=0x([0-9a-fA-F]+) "
        r"virt=0x([0-9a-fA-F]+) walked=yes mapped=yes physical-match=yes writable=yes "
        r"pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes",
        text,
    )
    checks.ok(walker is not None, "IOAPIC page walker shows uncached (PCD+PWT), NX, supervisor-only mapping")
    route1 = re.search(
        r"FORGEFRAME: m3b ioapic route irq=1 gsi=([0-9]+) vector=65 .* "
        r"dest-apic=([0-9]+) override=([0-9]+) readback=yes",
        text,
    )
    route4 = re.search(
        r"FORGEFRAME: m3b ioapic route irq=4 gsi=([0-9]+) vector=66 .* "
        r"dest-apic=([0-9]+) override=([0-9]+) readback=yes",
        text,
    )
    checks.ok(
        route1 is not None and route4 is not None,
        "IOAPIC routes IRQ1 to vector 65 and IRQ4 to vector 66 with read-back",
    )
    mask = re.search(
        r"FORGEFRAME: m3b ioapic mask ioapics=([0-9]+) total-entries=([0-9]+) "
        r"masked=([0-9]+) unmasked=2 entries-verified=yes walker-verified=yes",
        text,
    )
    checks.ok(
        mask is not None and int(mask.group(3)) == int(mask.group(2)) - 2 and int(mask.group(3)) > 0,
        "every other IOAPIC entry is masked and verified",
    )
    checks.ok(
        "FORGEFRAME: m3b idt gates vectors=65,66 present=2 handler-match=2" in text
        and "verified=yes" in text,
        "IDT gates for vectors 65 and 66 are installed and verified",
    )
    checks.ok(
        "FORGEFRAME: m3b serial com1 rx-irq=4 enabled=yes" in text
        and "FORGEFRAME: m3b keyboard init" in text
        and "ready=yes" in text,
        "COM1 receive interrupts and PS/2 keyboard initialised",
    )

    fixture_names = []
    for match in re.finditer(
        r"FORGEFRAME: m3b fixture name=([a-z0-9-]+) expected=([a-z0-9-]+) "
        r"actual=([a-z0-9-]+) pass=(yes|no)",
        text,
    ):
        fixture_names.append((match.group(1), match.group(4) == "yes"))
    checks.ok(
        [name for name, _ in fixture_names] == FIXTURES
        and all(ok for _, ok in fixture_names)
        and "FORGEFRAME: m3b fixtures passed=10 total=10 all-refused-or-parsed=yes" in text,
        "all 10 malformed/positive ACPI fixtures pass without a fault (including RSDT/override routing)",
    )
    probe = re.search(
        r"FORGEFRAME: m3b console overflow-probe burst=40 capacity=32 accepted=32 "
        r"dropped=8 overflow-before=0 overflow-after=8 pushed-delta=32 "
        r"ring-intact=yes empty-after=yes pass=yes",
        text,
    )
    checks.ok(
        probe is not None,
        "40-byte burst on the IRQ push path overflows the 32-byte ring: 8 counted drops, ring intact",
    )
    checks.ok(
        re.search(
            r"FORGEFRAME: boot screen rendered logo=yes downscale=1 mark=256x256 "
            r"wordmark=1064x163 status-scale=2 background=0x0c0f14 alpha=blended frame=1280x800",
            text,
        )
        is not None,
        "real logo boot screen renders at 1280x800 with alpha blending on the documented background",
    )
    checks.ok(
        "FORGEFRAME: boot-logo fixtures passed=3 total=3 layout-checks=3 "
        "total-layout-checks=3 all-safe=yes" in text,
        "boot logo refuses truncated, run-past-end and bad-dimension fixtures without a fault; layout checks pass",
    )


def run_gate(args: argparse.Namespace) -> int:
    if not os.path.isfile(args.image):
        print(f"error: image not found: {args.image}", file=sys.stderr)
        return 2
    try:
        files = load_host_files()
    except OSError as error:
        print(f"error: host RAM files unavailable: {error}", file=sys.stderr)
        return 2
    os.makedirs(os.path.dirname(os.path.abspath(args.log)), exist_ok=True)
    try:
        gallery = Guest(args.image, args.memory, args.timeout, args.log)
    except (OSError, RuntimeError) as error:
        print(f"M3B GATE: FAIL (QEMU start: {error})", file=sys.stderr)
        return 1

    checks = Checks()
    try:
        gallery.wait_prompt(timeout=45.0)
        gallery.pump(0)
        check_boot(gallery, checks)

        # --- Every command, both names where defined -----------------------
        out = gallery.run_command("help")
        checks.ok(
            all(
                word in out
                for word in (
                    "help", "ver", "uname", "echo", "dir", "ls", "type", "cat",
                    "cls", "clear", "mem", "uptime", "exit", "64",
                )
            ),
            "help lists every built-in command and the 64-byte line limit",
        )
        out = gallery.run_command("ver")
        checks.ok("Forgeframe version 0.3 (M3B) x86_64" in out, "ver prints version information")
        out = gallery.run_command("uname")
        checks.ok("Forgeframe uname: Forgeframe 0.3 M3B x86_64" in out, "uname prints version information")
        out = gallery.run_command("echo hello forgeframe")
        checks.ok("hello forgeframe" in out and "error" not in out, "echo prints its arguments")

        out = gallery.run_command("dir /ram")
        checks.ok(
            all(name in out for name in ("hello.txt", "notes.txt", "data.bin", "empty.txt")),
            "dir lists all four RAM files",
        )
        out = gallery.run_command("ls /ram")
        checks.ok(
            all(name in out for name in ("hello.txt", "notes.txt", "data.bin", "empty.txt")),
            "ls lists all four RAM files",
        )
        out = gallery.run_command("type /ram/hello.txt")
        checks.ok(
            files["hello.txt"].decode("utf-8", errors="replace") in out,
            "type prints /ram/hello.txt content",
        )
        out = gallery.run_command("cat /ram/notes.txt")
        checks.ok(
            files["notes.txt"].decode("utf-8", errors="replace") in out,
            "cat prints /ram/notes.txt content",
        )
        out = gallery.run_command("cat ram/notes.txt")
        checks.ok(
            files["notes.txt"].decode("utf-8", errors="replace") in out,
            "cat accepts a relative path against cwd / and prints ram/notes.txt",
        )
        out = gallery.run_command("cls")
        checks.ok("\x1b[2J\x1b[H" in out, "cls sends the clear-screen sequence")
        out = gallery.run_command("clear")
        checks.ok("\x1b[2J\x1b[H" in out, "clear sends the clear-screen sequence")

        out = gallery.run_command("mem")
        mem_baseline = parse_mem(out)
        checks.ok(
            mem_baseline is not None
            and mem_baseline[0] > 0
            and mem_baseline[1] > mem_baseline[0]
            and mem_baseline[3] >= 0,
            f"mem reports free frames and heap in use {mem_baseline}",
        )
        out = gallery.run_command("uptime")
        uptime0 = parse_uptime(out)
        checks.ok(
            bool(uptime0)
            and int(uptime0.get("ticks", "0")) > 0
            and "." in uptime0.get("approx-seconds", "")
            and uptime0.get("shell-restarts") == "0"
            and uptime0.get("max-restarts") == "3",
            f"uptime reports ticks, approximate seconds and counters (ticks={uptime0.get('ticks')})",
        )
        out = gallery.run_command("bogus")
        checks.ok(
            "error: unknown command: bogus" in out,
            "unknown command prints a clear error",
        )
        out = gallery.run_command("type /missing.txt")
        checks.ok("not found (error -5)" in out, "missing file on type prints documented error -5")
        out = gallery.run_command("cat /missing.txt")
        checks.ok("not found (error -5)" in out, "missing file on cat prints documented error -5")

        # --- Line editing: backspace, overlong refusal ---------------------
        start = gallery.mark()
        gallery.send(b"echp\x08o serial-backspace\r")
        gallery.wait_prompt(start=start)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok("serial-backspace" in out, "serial backspace edits the line before Enter")

        start = gallery.mark()
        for _ in range(70):
            gallery.send(b"a")
            time.sleep(0.004)
        gallery.send(b"\r")
        gallery.wait_prompt(start=start)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok(
            "error: line too long (max 64) - line refused" in out,
            "overlong serial input is refused cleanly with the 64-byte limit",
        )
        out = gallery.run_command("echo still-alive")
        checks.ok("still-alive" in out, "shell continues after an overlong line")
        out = gallery.run_command("syscheck")
        checks.ok(
            "syscheck readdir-eof=0 readdir-zero=-1 readdir-small=-1 readdir-badptr=-2 "
            "sysinfo-short=-1 sysinfo-badptr=-2 console-badptr=-2 console-long=-1 "
            "valid=320 block9=-1 block7f00=-1 pass=yes" in out,
            "readdir, sysinfo and console read reject bad lengths/pointers with documented errors",
        )

        # --- Idle wait: ticks advance, idle halts counted ------------------
        before = parse_uptime(gallery.run_command("uptime"))
        time.sleep(1.1)
        after = parse_uptime(gallery.run_command("uptime"))
        checks.ok(
            bool(before) and bool(after)
            and int(after["ticks"]) >= int(before["ticks"]) + 30
            and int(after.get("idle-halts", "0")) > int(before.get("idle-halts", "0"))
            and int(after.get("console-blocks", "0")) > 0,
            f"idle shell waits in hlt: ticks {before.get('ticks')}->{after.get('ticks')}, "
            f"idle-halts {before.get('idle-halts')}->{after.get('idle-halts')}",
        )

        # --- Keyboard through QEMU monitor sendkey -------------------------
        start = gallery.mark()
        gallery.send_keys(["e", "c", "h", "o", "spc", "shift-k", "e", "y", "ret"])
        gallery.wait_prompt(start=start)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok("Key" in out and "echo Key" in out, "PS/2 keyboard Shift produces uppercase Key")

        start = gallery.mark()
        gallery.send_keys(["e", "c", "h", "o", "spc", "x", "backspace", "o", "k", "ret"])
        gallery.wait_prompt(start=start)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok(
            "\x08 \x08" in out and "echo x\x08 \x08ok" in out and "ok" in out,
            "PS/2 keyboard Backspace edits echo ok",
        )

        start = gallery.mark()
        gallery.send_keys(
            ["e", "c", "h", "o", "spc", "caps_lock", "shift-a", "b", "caps_lock", "ret"]
        )
        gallery.wait_prompt(start=start)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok("aB" in out, "PS/2 keyboard Caps Lock plus Shift produces aB")

        start = gallery.mark()
        gallery.send_keys(["e", "c", "h", "o", "spc", "x", "ctrl-c"])
        gallery.wait_prompt(start=start)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok("^C" in out, "PS/2 keyboard Ctrl+C cancels the line")
        out = gallery.run_command("echo after-ctrl-c")
        checks.ok("after-ctrl-c" in out, "shell stays alive after Ctrl+C")

        # --- Console input overflow burst ----------------------------------
        # Send a line longer than the 32-byte ring in the same write as `help`:
        # while the shell is busy printing help it is not draining the ring, so
        # the COM1 IRQ handler fills it, counts and drops the excess, and the
        # shell then refuses the overlong line cleanly.
        before = parse_uptime(gallery.run_command("uptime"))
        start = gallery.mark()
        gallery.send(b"help\r" + b"x" * 200 + b"\r")
        error_pos = gallery.wait_for(b"error: line too long", start=start, timeout=20.0)
        gallery.wait_prompt(start=error_pos, timeout=20.0)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        after = parse_uptime(gallery.run_command("uptime"))
        baseline_overflow = int(before.get("console-overflow", "0"))
        overflow_after = int(after.get("console-overflow", "0"))
        checks.ok(
            bool(before) and bool(after)
            and baseline_overflow >= 8
            and overflow_after >= baseline_overflow
            and int(after.get("console-pushed", "0")) > int(before.get("console-pushed", "0")),
            f"serial burst arrives during help output without a fault; overflow counter "
            f"stays at {overflow_after} and pushes increase",
        )
        checks.ok(
            "error: line too long (max 64) - line refused" in out,
            "line containing the overflow burst is refused cleanly",
        )
        mem_after_burst = parse_mem(gallery.run_command("mem"))
        checks.ok(
            mem_baseline is not None and mem_after_burst == mem_baseline,
            "memory figures are unchanged after the console burst (no corruption/fault)",
        )
        checks.ok(
            "FORGEFRAME: PANIC" not in gallery.text()
            and "FORGEFRAME: FATAL" not in gallery.text()
            and "FORGEFRAME: EXCEPTION!" not in gallery.text(),
            "no kernel fault, panic or fatal report after the console burst",
        )

        # --- Exit restarts the shell ---------------------------------------
        start = gallery.mark()
        gallery.send(b"exit\r")
        gallery.wait_prompt(start=start, timeout=20.0)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok(
            "m3b shell ended shell=1" in out
            and "killed=no reason=exit" in out
            and "m3b shell restart n=1" in out
            and "NO-LEAK after=termination-1" in out
            and "pass=yes" in out,
            "shell exit is logged, reaped without leaks and restarted (restart 1)",
        )
        uptime1 = parse_uptime(gallery.run_command("uptime"))
        checks.ok(
            uptime1.get("shell-restarts") == "1",
            "fresh shell after exit reports shell-restarts=1",
        )
        mem1 = parse_mem(gallery.run_command("mem"))
        checks.ok(
            mem_baseline is not None and mem1 == mem_baseline,
            "shell memory returns to baseline after exit restart",
        )

        # --- Crash restarts the shell --------------------------------------
        start = gallery.mark()
        gallery.send(b"crash\r")
        gallery.wait_prompt(start=start, timeout=20.0)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok(
            "user fault" in out
            and "divide-error" in out
            and "m3b shell ended shell=2" in out
            and "killed=yes reason=divide-error" in out
            and "m3b shell restart n=2" in out
            and "NO-LEAK after=termination-2" in out
            and "pass=yes" in out,
            "shell crash is contained, logged and restarted (restart 2)",
        )
        uptime2 = parse_uptime(gallery.run_command("uptime"))
        checks.ok(
            uptime2.get("shell-restarts") == "2",
            "fresh shell after crash reports shell-restarts=2",
        )
        mem2 = parse_mem(gallery.run_command("mem"))
        checks.ok(
            mem_baseline is not None and mem2 == mem_baseline,
            "shell memory returns to baseline after crash restart",
        )

        start = gallery.mark()
        gallery.send(b"crash\r")
        gallery.wait_prompt(start=start, timeout=20.0)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok(
            "m3b shell ended shell=3" in out
            and "killed=yes reason=divide-error" in out
            and "m3b shell restart n=3" in out
            and "NO-LEAK after=termination-3" in out
            and "pass=yes" in out,
            "crash loop is allowed to restart until the documented limit (restart 3)",
        )
        uptime3 = parse_uptime(gallery.run_command("uptime"))
        checks.ok(
            uptime3.get("shell-restarts") == "3",
            "fresh shell after third crash reports shell-restarts=3",
        )
        mem3 = parse_mem(gallery.run_command("mem"))
        checks.ok(
            mem_baseline is not None and mem3 == mem_baseline,
            "shell memory returns to baseline after third restart",
        )

        # --- Next crash hits the restart limit and stops the loop ----------
        start = gallery.mark()
        gallery.send(b"crash\r")
        exit_code = gallery.wait_exit(timeout=20.0)
        gallery.pump(0)
        out = bytes(gallery.serial_bytes[start:]).decode("utf-8", errors="replace")
        checks.ok(
            "m3b shell ended shell=4" in out
            and "NO-LEAK after=termination-4" in out
            and "pass=yes" in out
            and "restart-limit reached terminations=4 restarts=3 max-restarts=3 action=stop" in out,
            "restart limit stops the crash loop after 3 restarts (4th termination)",
        )
        checks.ok(not gallery.timed_out, "QEMU exited cleanly instead of timing out")
        checks.ok(exit_code == GATE_EXIT, f"QEMU exit status {exit_code} equals M3B gate status {GATE_EXIT}")

        text = gallery.text()
        checks.ok(
            "FORGEFRAME: PANIC" not in text
            and "FORGEFRAME: FATAL" not in text
            and "FORGEFRAME: EXCEPTION!" not in text
            and "m3b gate failed" not in text,
            "no kernel PANIC, FATAL or ring-0 exception report in the whole run",
        )
        launches = re.findall(r"FORGEFRAME: m3b shell launch n=([0-9]+) ", text)
        checks.ok(launches == ["1", "2", "3", "4"], f"exactly four shell launches occurred ({launches})")
        checks.ok(
            len(re.findall(r"FORGEFRAME: m3b shell restart-limit reached", text)) == 1,
            "restart limit is logged once and loop stops",
        )
        noleaks = re.findall(
            r"FORGEFRAME: m3b shell NO-LEAK after=termination-([0-9]+) "
            r".*free-equal=yes.*allocated-equal=yes.*heap-equal=yes.*live=0 zombies=0 "
            r"table-occupied=0 pass=yes",
            text,
        )
        checks.ok(
            noleaks == ["1", "2", "3", "4"],
            f"all four terminations return frames and heap to baseline ({noleaks})",
        )
        passline = re.search(
            r"FORGEFRAME: M3B PASS checks=1/1 ring-probe=yes fixtures=10/10 madt-lapics=([0-9]+) "
            r"madt-ioapics=([0-9]+) ioapic-id=([0-9]+) ioapic-address=0x([0-9a-fA-F]+) "
            r"madt-overrides=([0-9]+) ioapic-masked=([0-9]+) ioapic-unmasked=2 "
            r"ioapic-map=uncached-nx ioapic-verified=yes restarts=3 max-restarts=3 "
            r"terminations=4 console-overflow=([0-9]+) console-pushed=([0-9]+) "
            r"idle-halts=([0-9]+) console-blocks=([0-9]+) baseline-free-frames=([0-9]+) "
            r"baseline-allocated=([0-9]+) baseline-heap=([0-9]+) leaks=no",
            text,
        )
        if passline is None:
            checks.ok(False, "final M3B PASS summary line present")
        else:
            checks.ok(
                int(passline.group(6)) > 0
                and int(passline.group(7)) > 0
                and int(passline.group(8)) > 0
                and int(passline.group(9)) > 0
                and int(passline.group(10)) > 0,
                "final summary reports overflow, pushes, idle halts and console blocks",
            )
        checks.ok(
            "FORGEFRAME: m3b gate exit via port 0xf4" in text
            and text.count("FORGEFRAME: M3B PASS") == 1,
            "single M3B PASS line and gate exit marker present",
        )
        checks.ok(
            serial_tail.serial_dropped_count(text) == 0,
            f"no dropped serial bytes (serial-dropped={serial_tail.serial_dropped_count(text)})",
        )
    except (TimeoutError, RuntimeError, OSError) as error:
        checks.ok(False, f"gate interaction failed: {error}")
        if gallery.process.poll() is None:
            gallery._kill()
        gallery.pump(0)
        text = gallery.text()
        checks.ok(
            "FORGEFRAME: PANIC" not in text and "FORGEFRAME: FATAL" not in text,
            "no kernel PANIC or FATAL line before failure",
        )
    finally:
        gallery.close()

    print("")
    if checks.failures:
        print(f"M3B GATE: FAIL ({checks.failures} failed check(s), {args.memory})")
        return 1
    print(f"M3B GATE: PASS ({args.memory})")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--image", required=True)
    parser.add_argument("--log", required=True)
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=120.0)
    args = parser.parse_args()
    return run_gate(args)


if __name__ == "__main__":
    sys.exit(main())
