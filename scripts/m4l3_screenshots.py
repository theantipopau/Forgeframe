#!/usr/bin/env python3
"""Capture M4L-3 Terminal programs and network UI screenshots.

Builds a clean sample FAT32 disk with installed apps plus the network tools
(ping, ipconfig, hostname, nslookup) and the usual sample docs. Boots the
normal desktop image at 1280x800 with QEMU user-mode networking (10.0.2.15)
and the host RTC. Captures light and dark screenshots of Terminal running
ping -t (stopped with Ctrl+C) and ipconfig, the network tray tooltip, and the
Quick Settings network tile.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
sys.path.insert(0, HERE)

import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4i_test as m4i  # noqa: E402
import m4j_screenshots as m4j_shots  # noqa: E402
import m4j_test as m4j  # noqa: E402
import m4l3_test as m4l3  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = os.path.join(ROOT, "build", "user", "m4l3-public-disk")


def stage_clean_disk() -> None:
    if os.path.exists(STAGE_DIR):
        shutil.rmtree(STAGE_DIR)
    os.makedirs(os.path.join(STAGE_DIR, "bin"))
    os.makedirs(os.path.join(STAGE_DIR, "docs"))
    os.makedirs(os.path.join(STAGE_DIR, "pictures"))
    os.makedirs(os.path.join(STAGE_DIR, "system", "fonts"))
    os.makedirs(os.path.join(STAGE_DIR, "system", "icons"))
    for name, source in (
        ("files", "m4c-files.elf"),
        ("editor", "editor.elf"),
        ("terminal", "terminal.elf"),
        ("settings", "settings.elf"),
        ("ping", "ping.elf"),
        ("ipconfig", "ipconfig.elf"),
        ("hostname", "hostname.elf"),
        ("nslookup", "nslookup.elf"),
    ):
        shutil.copyfile(
            os.path.join(ROOT, "build", "user", source),
            os.path.join(STAGE_DIR, "bin", name),
        )
    # M4V per-scale UI font and FFICON2 icons, shared read-only from /disk.
    for percent in (100, 125, 150, 200):
        shutil.copyfile(
            os.path.join(ROOT, "build", "generated", f"ui_font-{percent}.fffont"),
            os.path.join(STAGE_DIR, "system", "fonts", f"forgeframe-sans-{percent}.fffont"),
        )
        shutil.copyfile(
            os.path.join(ROOT, "build", "generated", "icons", f"forgeframe-icons-{percent}.fficon"),
            os.path.join(STAGE_DIR, "system", "icons", f"forgeframe-icons-{percent}.fficon"),
        )
    docs = os.path.join(STAGE_DIR, "docs")
    with open(os.path.join(docs, "notes.txt"), "wb") as handle:
        handle.write(b"alpha\nbeta\ngamma\n")
    with open(os.path.join(docs, "readme.txt"), "wb") as handle:
        handle.write(b"Forgeframe sample disk\n\nA clean demo folder for screenshots.\n")
    with open(os.path.join(docs, "settings.cfg"), "wb") as handle:
        handle.write(b"key=one\r\nkey=two\r\n")


def build_scratch(path: str) -> None:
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


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--log-prefix", default="build/logs/m4l3-screen/shots")
    parser.add_argument("--png-prefix", default="build/logs/m4l3-screen/png")
    parser.add_argument("--scratch", default="build/logs/m4l3-public-clean.img")
    parser.add_argument("--out", default="imgs")
    args = parser.parse_args()
    if args.memory != "256M":
        raise SystemExit("M4L3 screenshots use 256M at 1280x800")
    width, height = 1280, 800
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(args.png_prefix, exist_ok=True)
    stage_clean_disk()
    build_scratch(args.scratch)
    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=args.scratch,
        rtc_base=None,
        network={"net_user": True, "net_socket": False},
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, args.png_prefix)
    stop_logger = threading.Event()
    m4j_shots.start_logger(guest, log_path, stop_logger)
    g = m4c.taskbar_geom(width, height, 0)
    g0 = g
    shots: dict[str, str] = {}

    def save(tag: str, image: str, park: bool = True) -> None:
        if park:
            driver.park(width, height)
            time.sleep(0.12)
            png, _, _, _ = driver.capture(tag, "", width, height)
        else:
            time.sleep(0.15)
            png, _, _, _ = driver.capture(tag, "", width, height)
        shots[tag] = png
        target_tag = image
        shots[target_tag] = png
        print(f"captured {png} as {image}", flush=True)

    def wait_tooltip(offset: int) -> None:
        m4i.must_wait_after(
            driver,
            offset,
            "FORGEFRAME: m4c shell network-tooltip show state=connected name=Ethernet address=10.0.2.15",
            10.0,
        )

    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(
            driver,
            "FORGEFRAME: m4c shell ui-font path=/disk/system/fonts/forgeframe-sans-100.fffont scale=100 status=ok reason=ok source=shm-ro ",
            20.0,
        )
        m4i.must_wait(
            driver,
            "FORGEFRAME: m4v2 ui-icons path=/disk/system/icons/forgeframe-icons-100.fficon scale=100 status=ok reason=ok source=shm-ro ",
            20.0,
        )
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell clock source=rtc", 20.0)
        m4i.must_wait(
            driver,
            "FORGEFRAME: m4c shell network state=connected link=1 config=",
            30.0,
        )
        time.sleep(0.8)

        # Terminal: ping -t stopped with Ctrl+C, then ipconfig.
        print("phase: terminal dark", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["pin1"][0] + 20, g["pin1"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1", 20.0)
        m4i.click_c(driver, 300, 250)
        offset = m4l3.run_command(driver, "ping -t 10.0.2.2")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-start pid=", 8.0)
        m4l3.wait_regex(driver, offset, r"m4k terminal job-line Reply from 10\.0\.2\.2", 20.0)
        time.sleep(1.3)
        m4i.combo(guest, harness, ["ctrl"], "c")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k terminal job-status killed: killed-by-parent", 10.0)
        m4l3.wait_done(driver, offset, 10.0)
        offset = m4l3.run_command(driver, "ipconfig")
        m4l3.wait_regex(driver, offset, r"m4k terminal job-line +Default Gateway", 20.0)
        m4l3.wait_done(driver, offset, 15.0)
        save("terminal-ping-ipconfig-dark", "terminal-ping-ipconfig")

        # Tooltip hover above the tray Quick Settings button.
        print("phase: tooltip dark", flush=True)
        offset = m4i.mark(driver)
        driver.move(g0["qs"][0] + 32, g0["qs"][1] + 20)
        wait_tooltip(offset)
        save("tray-tooltip-dark", "network-tray-tooltip", park=False)

        # Quick Settings network tile.
        print("phase: quick settings dark", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g0["qs"][0] + 32, g0["qs"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 10.0)
        m4i.must_wait_after(
            driver, offset,
            "FORGEFRAME: m4c shell network-tile name=Ethernet state=connected address=10.0.2.15",
            10.0,
        )
        save("quick-settings-network-dark", "quick-settings-network")

        # Light theme via Settings.
        print("phase: light theme", flush=True)
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-close name=quick-settings reason=escape", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["pin2"][0] + 20, g["pin2"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings theme theme=", 10.0)
        settings_pid = m4j.find_pid(driver.log()[offset:], r"m4k settings ready pid=(\d+)")
        offset = m4i.mark(driver)
        m4i.click_c(driver, *m4j.SETTINGS_THEME_BUTTONS["light"])
        m4i.must_wait_after(
            driver, offset,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=light accent=blue wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings save result=", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *m4j.SETTINGS_CLOSE)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings closed destroy=0", 10.0)
        time.sleep(0.4)

        save("terminal-ping-ipconfig-light", "terminal-ping-ipconfig-light")
        print("phase: tooltip light", flush=True)
        offset = m4i.mark(driver)
        driver.move(g0["qs"][0] + 32, g0["qs"][1] + 20)
        wait_tooltip(offset)
        save("tray-tooltip-light", "network-tray-tooltip-light", park=False)
        print("phase: quick settings light", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g0["qs"][0] + 32, g0["qs"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 10.0)
        m4i.must_wait_after(
            driver, offset,
            "FORGEFRAME: m4c shell network-tile name=Ethernet state=connected address=10.0.2.15",
            10.0,
        )
        save("quick-settings-network-light", "quick-settings-network-light")
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()

    for tag, name in (
        ("terminal-ping-ipconfig-dark", "terminal-ping-ipconfig"),
        ("terminal-ping-ipconfig-light", "terminal-ping-ipconfig-light"),
        ("tray-tooltip-dark", "network-tray-tooltip"),
        ("tray-tooltip-light", "network-tray-tooltip-light"),
        ("quick-settings-network-dark", "quick-settings-network"),
        ("quick-settings-network-light", "quick-settings-network-light"),
    ):
        if tag not in shots:
            raise RuntimeError(f"missing screenshot {tag}")
        source = os.path.join(args.png_prefix, tag + ".png")
        target = os.path.join(args.out, name + ".png")
        shutil.copyfile(source, target)
        print(f"wrote {target}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
