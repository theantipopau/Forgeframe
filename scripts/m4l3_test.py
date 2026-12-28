#!/usr/bin/env python3
"""Milestone 4L-3 Terminal programs and network UI gate.

Boots the desktop image at 256 MiB with a real 1280x800 display, a fresh
64 MiB FAT32 scratch disk seeded from build/user/m4l3-disk and QEMU user-mode
networking (10.0.2.15, gateway 10.0.2.2, DNS 10.0.2.3).

Part 1 checks Terminal running real /disk/bin programs over pipes:
  * hostname, ipconfig, ipconfig /all and nslookup show the same output as
    the serial shell;
  * bigout drains 12288 bytes into the bounded 512-line scrollback;
  * stdin receives typed lines through the child's stdin pipe and echoes them;
  * crashout prints the 100 pattern bytes and `killed: divide-error`;
  * Ctrl+C kills `ping -t` with `killed: killed-by-parent`;
  * a failing spawn (bin/notelf) closes all four pipe ends;
  * closing the Terminal window while ping -t runs kills the child, reaps it
    and exits cleanly with no pipe leaks.

Part 2 checks the display-only network UI from sysinfo fields 30..39 and
net_info:
  * slirp boot: tray/Quick Settings/tooltip show Ethernet and 10.0.2.15,
    with pixel checks on the tooltip and the Quick Settings tile;
  * boot without a network device: no-link state in the tray, tooltip and tile;
  * socket-only boot with no DHCP server: no-ip while link is up, then the
    kernel fallback address moves the UI to connected.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import evidence  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4i_test as m4i  # noqa: E402
import qemu as qemu_mod  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = evidence.staging_dir("m4l3-disk")
SCRATCH_BYTES = 64 * 1024 * 1024
W, H = 1280, 800
TERM_CLOSE = (80 + 564 - 18, 80 + 18)


def generate_scratch(path: str) -> None:
    if not os.path.isdir(STAGE_DIR):
        raise RuntimeError(f"M4L3 staging directory missing: {STAGE_DIR}")
    bin_dir = os.path.join(STAGE_DIR, "bin")
    for name in (
        "files",
        "editor",
        "terminal",
        "settings",
        "stdin",
        "bigout",
        "crashout",
        "ping",
        "ipconfig",
        "nslookup",
        "hostname",
        "notelf",
    ):
        if not os.path.isfile(os.path.join(bin_dir, name)):
            raise RuntimeError(f"M4L3 staged file missing: m4l3-disk/bin/{name}")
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


def wait_regex(driver: m4c.Driver, offset: int, pattern: str, timeout: float = 25.0) -> str:
    compiled = re.compile(pattern)
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        driver.guest.read_serial(0.03)
        match = compiled.search(driver.log()[offset:])
        if match:
            return match.group(0)
        if driver.guest.process.poll() is not None:
            break
    tail = driver.log()[-4000:]
    raise RuntimeError(f"pattern not seen after offset: {pattern!r}\n--- log tail ---\n{tail}")


def run_command(driver: m4c.Driver, text: str) -> int:
    offset = m4i.mark(driver)
    m4i.send_text(driver.guest, driver.harness, text)
    m4i.tap_key(driver.guest, driver.harness, "ret")
    m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4h terminal command={text}", 10.0)
    return offset


def wait_done(driver: m4c.Driver, offset: int, timeout: float = 40.0) -> None:
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", timeout)


def check_connected_network(
    checks: m4a.Checks, driver: m4c.Driver, w: int, h: int, g0: dict
) -> None:
    log = driver.log()
    checks.ok(
        re.search(
            r"FORGEFRAME: m4c shell network state=connected link=1 config=(bound|fallback) "
            r"ip=10\.0\.2\.15 netmask=255\.255\.255\.0 gateway=10\.0\.2\.2 dns=10\.0\.2\.3 "
            r"name=Ethernet sysinfo=\d+ net-info=0",
            log,
        )
        is not None,
        "shell read sysinfo fields 30..39 and net_info to log the connected state",
    )
    checks.ok(
        "FORGEFRAME: m4c shell network state=" not in log.replace(
            "FORGEFRAME: m4c shell network state=connected", ""
        ),
        "connected boot did not flap to another network state",
    )

    # Tooltip on hovering the tray Quick Settings button.
    qs = g0["qs"]
    offset = m4i.mark(driver)
    driver.move(qs[0] + 32, qs[1] + 20)
    m4i.must_wait_after(
        driver,
        offset,
        "FORGEFRAME: m4c shell network-tooltip show state=connected name=Ethernet address=10.0.2.15",
        8.0,
    )
    _, _, _, px = driver.capture("net-tooltip", "", w, h)
    tx, ty = w - 8 - 160, h - 48 - 8 - 44
    checks.ok(
        count_region(px, w, (tx, ty, 160, 44), m4c.SURFACE) > 4000,
        "tooltip surface shows the panel fill",
    )
    checks.ok(
        count_region(px, w, (tx + 10, ty + 7, 140, 16), m4c.TEXT) > 20,
        "tooltip draws the Ethernet name in color_text",
    )
    checks.ok(
        count_region(px, w, (tx + 10, ty + 24, 140, 16), m4c.MUTED) > 20,
        "tooltip draws the IPv4 address in color_text_muted",
    )
    # Quick Settings tile.
    offset = m4i.mark(driver)
    m4i.click_c(driver, qs[0] + 32, qs[1] + 20)
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 8.0)
    m4i.must_wait_after(
        driver,
        offset,
        "FORGEFRAME: m4c shell network-tooltip hide reason=button",
        8.0,
    )
    m4i.must_wait_after(
        driver,
        offset,
        "FORGEFRAME: m4c shell network-tile name=Ethernet state=connected address=10.0.2.15",
        8.0,
    )
    _, _, _, px = driver.capture("net-qs", "", w, h)
    qx, qy = m4c.qs_geom(w, h)
    actual = m4a.pixel_at(px, w, qx + 166, qy + 100)
    checks.ok(actual == m4c.LIST_BG, f"Quick Settings network tile fill color_list_bg (got {actual})")
    checks.ok(
        count_region(px, w, (qx + 16, qy + 44, 172, 64), m4c.TEXT) > 20,
        "Quick Settings network tile shows the Ethernet name",
    )
    checks.ok(
        count_region(px, w, (qx + 16, qy + 44, 172, 64), m4c.MUTED) > 20,
        "Quick Settings network tile shows the IPv4 address",
    )
    offset = m4i.mark(driver)
    m4i.click_c(driver, qs[0] + 32, qs[1] + 20)
    m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-close name=quick-settings ", 8.0)
    driver.move(w // 2, h // 2)
    time.sleep(0.1)
    log = driver.log()
    checks.ok(
        "FORGEFRAME: m4c shell network-tooltip hide reason=button" in log,
        "tooltip hid when Quick Settings opened",
    )
    checks.ok("FORGEFRAME: m4c shell network state=no-" not in log, "connected boot never logged no-link/no-ip")


def count_region(pixels: bytes, width: int, rect: tuple[int, int, int, int], color: tuple[int, int, int]) -> int:
    return m4c.count_region(pixels, width, rect, color)


def free_port() -> int:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


def run_network_boot(
    checks: m4a.Checks,
    args: argparse.Namespace,
    w: int,
    h: int,
    tag: str,
    network: dict | None,
    expected_state: str,
    expect_fallback: bool,
) -> None:
    log_path = f"{args.log_prefix}-{tag}.log"
    png_prefix = f"{args.png_prefix}-{tag}"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(png_prefix, exist_ok=True)
    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(w, h),
        virtio_blk_disk=args.scratch,
        rtc_base=qemu_mod.GATE_RTC_BASE,
        network=network,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, png_prefix)
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 60.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 20.0)
        g = m4c.taskbar_geom(w, h, 0)
        if expected_state == "no-link":
            m4i.must_wait(
                driver,
                "FORGEFRAME: m4c shell network state=no-link link=0 config=unconfigured ip=none",
                10.0,
            )
            offset = m4i.mark(driver)
            driver.move(g["qs"][0] + 32, g["qs"][1] + 20)
            m4i.must_wait_after(
                driver,
                offset,
                "FORGEFRAME: m4c shell network-tooltip show state=no-link name=Ethernet address=none",
                8.0,
            )
            offset = m4i.mark(driver)
            m4i.click_c(driver, g["qs"][0] + 32, g["qs"][1] + 20)
            m4i.must_wait_after(
                driver,
                offset,
                "FORGEFRAME: m4c shell network-tile name=Ethernet state=no-link address=none",
                8.0,
            )
            log = driver.log()
            checks.ok(
                "FORGEFRAME: m4c shell network state=connected" not in log,
                "boot without a network device never reports connected",
            )
            checks.ok(
                "FORGEFRAME: m4c shell network state=no-ip" not in log,
                "boot without a network device never reports no-ip",
            )
        else:
            m4i.must_wait(
                driver,
                "FORGEFRAME: m4c shell network state=no-ip link=1 config=",
                15.0,
            )
            m4i.must_wait(
                driver,
                "FORGEFRAME: m4c shell network state=connected link=1 config=fallback ip=10.0.2.15",
                25.0,
            )
            checks.ok(
                "FORGEFRAME: m4c shell network state=no-ip link=1 config=" in driver.log()
                and "FORGEFRAME: m4c shell network state=connected link=1 config=fallback ip=10.0.2.15"
                in driver.log(),
                "socket-only boot moves from link-up no-ip to the fallback address",
            )
            checks.ok(
                expect_fallback
                and "FORGEFRAME: m5b dhcp fallback ip=10.0.2.15" in driver.log(),
                "kernel logged the DHCP fallback that gives the interface an address",
            )
    finally:
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--resolution", default="1280x800")
    parser.add_argument("--log-prefix", default="build/logs/m4l3-gate")
    parser.add_argument("--png-prefix", default="build/screenshots/m4l3-gate")
    parser.add_argument("--scratch", default="build/logs/m4l3-scratch.img")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()
    try:
        width, height = (int(part) for part in args.resolution.lower().split("x", 1))
    except ValueError:
        raise SystemExit(f"bad --resolution {args.resolution!r}")
    if (width, height) != (1280, 800):
        raise SystemExit("M4L3 gate uses fixed 1280x800 coordinates")
    if args.memory != "256M":
        raise SystemExit("M4L3 gate uses 256M")

    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(args.png_prefix, exist_ok=True)
    generate_scratch(args.scratch)
    checks = m4a.Checks()
    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=args.scratch,
        rtc_base=qemu_mod.GATE_RTC_BASE,
        network={"net_user": True, "net_socket": False},
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, args.png_prefix)
    stop_logger = threading.Event()

    def serial_logger() -> None:
        while not stop_logger.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    logger_thread = threading.Thread(target=serial_logger, daemon=True)
    logger_thread.start()
    g0 = m4c.taskbar_geom(width, height, 0)
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
        # DHCP on slirp finishes quickly; the static fallback also gives
        # 10.0.2.15 if the lease is still pending.
        time.sleep(3.5)

        print("phase: network connected UI", flush=True)
        check_connected_network(checks, driver, width, height, g0)

        print("phase: terminal launch", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g0["pin1"][0] + 20, g0["pin1"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1", 20.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, 300, 250)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
        term_pid = int(re.search(r"click-focus owner=(\d+)", driver.log()[offset:]).group(1))
        checks.ok(term_pid > 0, f"Terminal focused with pid {term_pid}")

        # ---- hostname ----
        print("phase: hostname", flush=True)
        offset = run_command(driver, "hostname")
        m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4k terminal job-start pid=", 8.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-line forgeframe", 8.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-eof total=12", 8.0)
        wait_done(driver, offset, 15.0)
        seg = driver.log()[offset:]
        checks.ok("FORGEFRAME: m4k terminal job-reap pid=" in seg and "status=0x0" in seg,
                  "hostname exited with status 0")
        checks.ok("FORGEFRAME: m4k terminal job-start" in seg and "path=/disk/bin/hostname" in seg,
                  "hostname ran as /disk/bin/hostname")
        checks.ok("FORGEFRAME: m4k terminal job-status exit 0" in seg, "hostname status logged as exit 0")

        # ---- ipconfig ----
        print("phase: ipconfig", flush=True)
        offset = run_command(driver, "ipconfig")
        wait_done(driver, offset, 15.0)
        seg = driver.log()[offset:]
        checks.ok("FORGEFRAME: m4k terminal job-line Forgeframe IP Configuration" in seg,
                  "ipconfig shows the IP Configuration heading in Terminal")
        checks.ok("Ethernet adapter Forgeframe Ethernet:" in seg,
                  "ipconfig shows the Ethernet adapter in Terminal")
        checks.ok("IPv4 Address. . . . . . . . . . . : 10.0.2.15" in seg
                  and "Subnet Mask . . . . . . . . . . . : 255.255.255.0" in seg
                  and "Default Gateway . . . . . . . . . : 10.0.2.2" in seg,
                  "ipconfig shows address, mask and gateway like the serial shell")
        checks.ok("DHCP Server" not in seg and "(Preferred)" not in seg,
                  "plain ipconfig omits /all-only fields in Terminal")
        checks.ok("status=0x0" in seg, "ipconfig exited with status 0")

        # ---- ipconfig /all ----
        print("phase: ipconfig /all", flush=True)
        offset = run_command(driver, "ipconfig /all")
        wait_done(driver, offset, 15.0)
        seg = driver.log()[offset:]
        checks.ok("Host Name . . . . . . . . . . . . : forgeframe" in seg
                  and "Physical Address. . . . . . . . . : 52-54-00-12-34-56" in seg,
                  "ipconfig /all shows host name and MAC address in Terminal")
        checks.ok("DHCP Enabled. . . . . . . . . . . : Yes" in seg
                  and "DHCP Server . . . . . . . . . . . : 10.0.2.2" in seg
                  and "DNS Servers . . . . . . . . . . . : 10.0.2.3" in seg,
                  "ipconfig /all shows DHCP and DNS details in Terminal")
        checks.ok(re.search(re.escape("Lease Obtained. . . . . . . . . . : ") + r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}", seg) is not None,
                  "ipconfig /all shows lease timestamps in Terminal")
        checks.ok("IPv4 Address. . . . . . . . . . . : 10.0.2.15(Preferred)" in seg,
                  "ipconfig /all marks the IPv4 address Preferred")

        # ---- nslookup ----
        print("phase: nslookup", flush=True)
        offset = run_command(driver, "nslookup example.com")
        wait_done(driver, offset, 60.0)
        seg = driver.log()[offset:]
        checks.ok("Server:  forgeframe-dns" in seg and "Address:  10.0.2.3" in seg,
                  "nslookup shows server name and address in Terminal")
        checks.ok("Name:    example.com" in seg, "nslookup resolved example.com in Terminal")
        checks.ok("status=0x0" in seg, "nslookup exited with status 0")

        # ---- bigout > 10 KB ----
        print("phase: bigout", flush=True)
        offset = run_command(driver, "bigout")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-eof total=12288", 20.0)
        wait_done(driver, offset, 20.0)
        seg = driver.log()[offset:]
        checks.ok("cap=512" in seg, "bigout scrollback is bounded by the 512-line cap")
        checks.ok("status=0x0" in seg, "bigout drained all 12288 bytes and exited 0")
        reads = [int(m.group(1)) for m in re.finditer(r"m4k terminal job-read bytes=(\d+) total=(\d+)", seg)]
        checks.ok(len(reads) >= 3, f"bigout output arrived in multiple pipe reads ({len(reads)})")

        # ---- stdin echo program ----
        print("phase: stdin program", flush=True)
        offset = run_command(driver, "stdin")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-start pid=", 8.0)
        checks.ok("path=/disk/bin/stdin" in driver.log()[offset:], "stdin probe started over pipes")
        m4i.send_text(driver.guest, driver.harness, "hello world")
        m4i.tap_key(driver.guest, driver.harness, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-write bytes=12", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-line hello world", 10.0)
        # Child is silent while blocked on stdin: Terminal must stay responsive.
        time.sleep(1.0)
        m4i.send_text(driver.guest, driver.harness, "second")
        m4i.tap_key(driver.guest, driver.harness, "ret")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-line second", 10.0)
        checks.ok(True, "Terminal stayed responsive while the child was silent for a second")
        m4i.combo(driver.guest, driver.harness, ["ctrl"], "c")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-reap pid=", 10.0)
        m4i.must_wait_after(driver, offset, "status=0x400000000000000d", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-status killed: killed-by-parent", 10.0)
        wait_done(driver, offset, 10.0)
        seg = driver.log()[offset:]
        checks.ok("m4k terminal job-kill" in seg, "Ctrl+C killed the direct stdin child")

        # ---- crashout ----
        print("phase: crashout", flush=True)
        offset = run_command(driver, "crashout")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-reap pid=", 10.0)
        m4i.must_wait_after(driver, offset, "status=0x4000000000000007", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-status killed: divide-error", 10.0)
        wait_done(driver, offset, 10.0)
        seg = driver.log()[offset:]
        checks.ok("job-eof total=100" in seg, "crashout's 100 bytes were drained before EOF")
        checks.ok("killed: divide-error" in seg, "Terminal reported killed: divide-error")

        # ---- failing spawn closes four pipe ends ----
        print("phase: failing spawn", flush=True)
        before_creates = driver.log().count(f"FORGEFRAME: m5a pipe create pid={term_pid} ")
        offset = run_command(driver, "notelf")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-spawn-fail path=/disk/bin/notelf", 8.0)
        wait_done(driver, offset, 10.0)
        time.sleep(0.2)
        seg = driver.log()[offset:]
        closes = re.findall(rf"FORGEFRAME: m5a pipe close pid={term_pid} .*", seg)
        creates = seg.count(f"FORGEFRAME: m5a pipe create pid={term_pid} ")
        checks.ok(creates == 2, f"failing spawn created two pipes ({creates})")
        checks.ok(
            len(closes) == 4
            and all(any(f"pipe={pipe} " in line and "active=no" in line for line in closes) for pipe in (0, 1)),
            f"failing spawn closed all four pipe ends ({len(closes)} close lines)",
        )
        checks.ok("error: spawn notelf" in seg, "failing spawn printed the spawn error")
        checks.ok(driver.log().count(f"FORGEFRAME: m5a pipe create pid={term_pid} ") == before_creates + 2,
                  "failing spawn left no pipe behind")

        # ---- ping -t and Ctrl+C ----
        print("phase: ping -t ctrl-c", flush=True)
        offset = run_command(driver, "ping -t 10.0.2.2")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-start pid=", 8.0)
        m4i.must_wait_after(driver, offset, "path=/disk/bin/ping", 8.0)
        ping_pid_match = re.search(r"job-start pid=(\d+) path=/disk/bin/ping", driver.log()[offset:])
        checks.ok(ping_pid_match is not None, "ping -t started as a direct child")
        wait_regex(driver, offset, r"m4k terminal job-line Reply from 10\.0\.2\.2", 25.0)
        m4i.combo(driver.guest, driver.harness, ["ctrl"], "c")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-status killed: killed-by-parent", 12.0)
        wait_done(driver, offset, 12.0)
        seg = driver.log()[offset:]
        checks.ok("status=0x400000000000000d" in seg, "Ctrl+C ping -t reaped as killed-by-parent")
        checks.ok("Ping statistics" not in seg, "ping -t was killed before printing statistics")
        checks.ok(driver.log()[offset:].count("Reply from 10.0.2.2") >= 1,
                  "ping -t replies reached Terminal output")

        # ---- close during running program ----
        print("phase: close during ping -t", flush=True)
        offset = run_command(driver, "ping -t 10.0.2.2")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-start pid=", 8.0)
        wait_regex(driver, offset, r"m4k terminal job-line (Reply from|Request timed out)", 25.0)
        close_offset = m4i.mark(driver)
        m4i.click_c(driver, *TERM_CLOSE)
        m4i.must_wait_after(driver, close_offset, "FORGEFRAME: m4h terminal close-request window=1", 10.0)
        m4i.must_wait_after(driver, close_offset, "FORGEFRAME: m4k terminal job-close pid=", 5.0)
        m4i.must_wait_after(driver, close_offset, "FORGEFRAME: m4h terminal window-destroy ret=0", 10.0)
        m4i.must_wait_after(
            driver,
            close_offset,
            f"FORGEFRAME: m4a compositor window-destroy owner={term_pid} id=1",
            10.0,
        )
        ok_exit = harness.wait_log(
            lambda data: f"FORGEFRAME: m2a process exit pid={term_pid} ".encode() in data[close_offset:],
            15.0,
        )
        checks.ok(ok_exit, "Terminal process exited after closing with a running child")
        ok_teardown = harness.wait_log(
            lambda data: f"FORGEFRAME: m2a process teardown pid={term_pid} ".encode() in data[close_offset:],
            15.0,
        )
        teardown_text = driver.log()[close_offset:]
        teardown_match = re.search(rf"FORGEFRAME: m2a process teardown pid={term_pid} [^\r\n]*", teardown_text)
        checks.ok(ok_teardown and teardown_match is not None and "failed=0" in teardown_match.group(0),
                  "Terminal teardown reported failed=0")
        seg = driver.log()[close_offset:]
        checks.ok("job-reap pid=" in seg and "status=0x400000000000000d" in seg,
                  "closing Terminal reaped the killed child")
        time.sleep(0.4)
        log = driver.log()
        created = set(re.findall(rf"FORGEFRAME: m5a pipe create pid={term_pid} pipe=(\d+)", log))
        closed = set(
            re.findall(
                rf"FORGEFRAME: m5a pipe close pid={term_pid} pipe=(\d+) .* active=no",
                log,
            )
        )
        checks.ok(bool(created) and created <= closed,
                  f"every Terminal pipe was released (created={sorted(created)}, closed={sorted(closed)})")
        checks.ok("m5a pipe create refused" not in log, "no pipe-create refusal in the serial log")
        checks.ok(
            f"m5a pipe block pid={term_pid} " not in log,
            "no pipe read/write blocked the Terminal",
        )
        checks.ok("m5a pipe write refused" not in log, "no pipe write refusal in the serial log")
        checks.ok("recv-error" not in log, "Terminal never logged recv-error")
        checks.ok("FORGEFRAME: PANIC" not in log, "no kernel panic in serial log")
        print("guest flow complete", flush=True)
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()

    print("phase: network no-link boot", flush=True)
    run_network_boot(
        checks,
        args,
        width,
        height,
        "nolink",
        {"net_none": True},
        "no-link",
        False,
    )
    print("phase: network no-ip fallback boot", flush=True)
    run_network_boot(
        checks,
        args,
        width,
        height,
        "noip",
        {"net_user": False, "net_socket": True, "net_socket_port": free_port()},
        "no-ip",
        True,
    )

    print(f"\nM4L3 gate: {checks.passed} passed, {checks.failures} failed", flush=True)
    if checks.failures != 0:
        print("M4L3 GATE: FAIL", flush=True)
        return 1
    print("ALL M4L3 CHECKS PASSED", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
