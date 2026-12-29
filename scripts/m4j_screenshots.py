#!/usr/bin/env python3
"""Capture public README and site screenshots on a clean sample disk.

Builds a fresh clean sample FAT32 disk with no gate fixtures:
  bin/files, bin/editor, bin/terminal  (installed apps)
  docs/notes.txt, docs/readme.txt, docs/settings.cfg
  docs/program                         (one valid ELF program, 3.9 MB)
  pictures/                            (empty pictures folder)
Then boots the normal desktop image (~/.config host RTC, 1280x800) and captures
desktop, Start, Quick Settings, Notifications, Files, Terminal and Editor
screenshots, M4J context and arrow-key focused menu screenshots in dark,
light and high-contrast themes, and M4K Settings screenshots in dark, light
and high contrast plus the desktop with a non-default accent. A second 1600x1200 boot with
`forgeframe.scale=200` captures the 200% desktop. Images go to imgs/, and the
site/assets WebP mirrors are re-encoded losslessly.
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

import logo_asset  # noqa: E402
import m4a_test as m4a  # noqa: E402
import m4b_test as m4b  # noqa: E402
import m4c_test as m4c  # noqa: E402
import m4e_test as m4e  # noqa: E402
import m4h_test as m4h  # noqa: E402
import m4i_test as m4i  # noqa: E402
import m4j_test as m4j  # noqa: E402
import webp_lossless  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
MKIMAGE = os.path.join(HERE, "mkimage.py")
KERNEL = os.path.join(ROOT, "kernel", "target", "x86_64-unknown-none", "release", "forgeframe-kernel")
LIMINE = os.path.join(ROOT, "tools", "limine-binary", "limine-binary", "BOOTX64.EFI")
DESKTOP_CONFIG = os.path.join(ROOT, "boot", "limine-desktop.conf")
STAGE_DIR = os.path.join(ROOT, "build", "user", "m4j-public-disk")
SAMPLE = b"alpha\nbeta\ngamma\n"
PROGRAM_BYTES = 4089446  # 3.9 MiB rounded down so Files shows 3.9 MB

CONTEXT_BASES = ("files-context", "editor-context", "terminal-context")
CONTEXT_SUFFIXES = (
    "",
    "-light",
    "-high-contrast",
    "-focus",
    "-focus-light",
    "-focus-high-contrast",
)
PUBLIC_TAGS = (
    "desktop",
    "desktop-start",
    "desktop-quick-settings",
    "desktop-notification",
    "files-disk",
    "files-copy",
    "terminal-dir-args",
    "editor-open",
    "editor-unsaved",
    "desktop-200",
    "settings-dark",
    "settings-light",
    "settings-high-contrast",
    "desktop-accent",
) + tuple(base + suffix for base in CONTEXT_BASES for suffix in CONTEXT_SUFFIXES)
SITE_WEBPS = {
    "desktop": "desktop.webp",
    "desktop-start": "desktop-start.webp",
    "desktop-quick-settings": "desktop-quick-settings.webp",
    "desktop-notification": "desktop-notification.webp",
    "files-disk": "files-disk.webp",
    "files-copy": "files-copy.webp",
    "terminal-dir-args": "terminal-dir-args.webp",
    "desktop-200": "desktop-200.webp",
}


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
    ):
        shutil.copyfile(
            os.path.join(ROOT, "build", "user", source),
            os.path.join(STAGE_DIR, "bin", name),
        )
    # M4V per-scale UI font and FFICON2 icons: the desktop loads and shares
    # them read-only from /disk/system; without them it uses the old fallback.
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
        handle.write(SAMPLE)
    with open(os.path.join(docs, "readme.txt"), "wb") as handle:
        handle.write(b"Forgeframe sample disk\n\nA clean demo folder for screenshots.\n")
    with open(os.path.join(docs, "settings.cfg"), "wb") as handle:
        handle.write(b"key=one\r\nkey=two\r\n")
    source_program = os.path.join(ROOT, "build", "user", "m3e-args.elf")
    with open(source_program, "rb") as handle:
        program = handle.read()
    if len(program) >= PROGRAM_BYTES:
        raise RuntimeError(f"helper ELF is too large for the sample program: {len(program)} bytes")
    with open(os.path.join(docs, "program"), "wb") as handle:
        handle.write(program)
        handle.write(b"\x00" * (PROGRAM_BYTES - len(program)))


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


def build_scale_image() -> str:
    if not os.path.isfile(KERNEL):
        raise SystemExit(f"error: kernel ELF not found: {KERNEL}")
    if not os.path.isfile(LIMINE):
        raise SystemExit(f"error: limine binary not found: {LIMINE}")
    with open(DESKTOP_CONFIG, "r", encoding="utf-8") as handle:
        config_text = handle.read()
    if "cmdline: forgeframe.milestone=4a forgeframe.profile=desktop forgeframe.boot=limine" not in config_text:
        raise RuntimeError("desktop cmdline not found in limine-desktop.conf")
    config_text = config_text.replace(
        "cmdline: forgeframe.milestone=4a forgeframe.profile=desktop forgeframe.boot=limine",
        "cmdline: forgeframe.milestone=4a forgeframe.profile=desktop forgeframe.boot=limine forgeframe.scale=200",
    )
    run_dir = os.path.join(ROOT, "build", "logs", "m4j-screen")
    os.makedirs(run_dir, exist_ok=True)
    config_path = os.path.join(run_dir, "limine-desktop-200.conf")
    with open(config_path, "w", encoding="utf-8") as handle:
        handle.write(config_text)
    image_path = os.path.join(run_dir, "forgeframe-desktop-200.img")
    subprocess.run(
        [
            sys.executable,
            MKIMAGE,
            "--output",
            image_path,
            "--kernel",
            KERNEL,
            "--limine",
            LIMINE,
            "--config",
            config_path,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    return image_path


def scaled_p(value: int, scale: int) -> int:
    if value == 0:
        return 0
    scaled = (value * scale + 50) // 100
    return max(1, scaled) if value > 0 else -scaled


def scaled_taskbar_geom(w: int, h: int, scale: int) -> dict[str, tuple[int, int]]:
    total = scaled_p(40, scale) + scaled_p(8, scale) + scaled_p(96, scale) + scaled_p(8, scale) + scaled_p(128, scale)
    start_x = (w - total) // 2
    ty = h - scaled_p(48, scale)
    by = ty + scaled_p(4, scale)
    pin_x = start_x + scaled_p(40, scale) + scaled_p(8, scale) + scaled_p(96, scale) + scaled_p(8, scale)
    clock_x = w - scaled_p(8, scale) - scaled_p(64, scale)
    notif_x = clock_x - scaled_p(4, scale) - scaled_p(40, scale)
    qs_x = notif_x - scaled_p(4, scale) - scaled_p(64, scale)
    return {
        "start": (start_x, by),
        "pin0": (pin_x, by),
        "clock": (clock_x, by),
        "notif": (notif_x, by),
        "qs": (qs_x, by),
    }


def start_logger(guest: m4a.Guest, log_path: str, stop_logger: threading.Event) -> None:
    def serial_logger() -> None:
        while not stop_logger.wait(0.4):
            try:
                with open(log_path, "wb") as handle:
                    handle.write(bytes(guest.serial_bytes))
            except OSError:
                pass

    threading.Thread(target=serial_logger, daemon=True).start()


def capture_shot(
    driver: m4c.Driver,
    tag: str,
    width: int,
    height: int,
    shots: dict[str, str],
) -> bytes:
    png, w, h, pixels = m4j.capture(driver, tag, width, height)
    if (w, h) != (width, height):
        raise RuntimeError(f"capture {tag}: got {w}x{h}, expected {width}x{height}")
    shots[tag] = png
    return pixels


def capture_scale_200(
    args: argparse.Namespace,
    scale_image: str,
    scratch: str,
    shots: dict[str, str],
) -> None:
    width, height = 1600, 1200
    log_path = args.log_prefix + "-200.log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    guest = m4a.Guest(
        scale_image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, args.png_prefix)
    stop_logger = threading.Event()
    start_logger(guest, log_path, stop_logger)
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown", 30.0)
        time.sleep(0.8)
        g = scaled_taskbar_geom(width, height, 200)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g["pin0"][0] + 40, g["pin0"][1] + 40)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1", 25.0)
        root = m4i.wait_files_listing(driver, offset, "/disk", 3)
        if set(root) != {"bin", "docs", "pictures"}:
            raise RuntimeError(f"scale-200 clean disk root mismatch: {sorted(root)}")
        ox = scaled_p(80, 200) + scaled_p(2, 200)
        oy = scaled_p(48, 200) + scaled_p(2, 200) + scaled_p(32, 200)
        row_x = ox + scaled_p(150, 200)
        row_y = oy + scaled_p(110, 200) + root["docs"][0] * scaled_p(24, 200)
        offset = m4i.mark(driver)
        driver.move(row_x, row_y)
        time.sleep(0.2)
        driver.guest.read_serial(0.04)
        driver.double_click_at(row_x, row_y)
        time.sleep(0.2)
        driver.guest.read_serial(0.05)
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
        docs = m4i.wait_files_listing(driver, offset, "/disk/docs", 4)
        if set(docs) != {"notes.txt", "program", "readme.txt", "settings.cfg"}:
            raise RuntimeError(f"scale-200 clean docs mismatch: {sorted(docs)}")
        time.sleep(0.3)
        png, w, h, _ = m4j.capture(driver, "desktop-200", width, height)
        if (w, h) != (width, height):
            raise RuntimeError(f"capture desktop-200: got {w}x{h}")
        shots["desktop-200"] = png
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()


def update_site_webps(args: argparse.Namespace) -> None:
    os.makedirs(args.site_assets, exist_ok=True)
    for tag, name in SITE_WEBPS.items():
        source = os.path.join(args.out, tag + ".png")
        w, h, pixels = logo_asset.read_png_rgba(source)
        encoded = webp_lossless.encode_webp_lossless(w, h, pixels)
        target = os.path.join(args.site_assets, name)
        with open(target, "wb") as handle:
            handle.write(encoded)
        print(f"wrote {target} ({len(encoded)} bytes)", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", default="build/forgeframe-desktop.img")
    parser.add_argument("--memory", default="256M")
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--log-prefix", default="build/logs/m4j-screen/m4j-shots")
    parser.add_argument("--png-prefix", default="build/logs/m4j-screen/shots")
    parser.add_argument("--scratch", default="build/logs/m4j-public-clean.img")
    parser.add_argument("--out", default="imgs")
    parser.add_argument("--site-assets", default="site/assets")
    parser.add_argument("--skip-webp", action="store_true")
    parser.add_argument("--skip-scale-200", action="store_true")
    parser.add_argument("--only-existing", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.memory != "256M":
        raise SystemExit("M4J screenshots use 256M at 1280x800")
    width, height = 1280, 800
    log_path = args.log_prefix + ".log"
    os.makedirs(os.path.dirname(os.path.abspath(log_path)), exist_ok=True)
    os.makedirs(args.png_prefix, exist_ok=True)
    os.makedirs(args.out, exist_ok=True)
    stage_clean_disk()
    build_scratch(args.scratch)

    checks = m4a.Checks()
    guest = m4a.Guest(
        args.image,
        args.memory,
        args.timeout,
        log_path,
        test_exit=False,
        resolution=(width, height),
        virtio_blk_disk=args.scratch,
        rtc_base=None,
    )
    harness = m4b.Harness(guest)
    driver = m4c.Driver(guest, harness, args.png_prefix)
    stop_logger = threading.Event()
    start_logger(guest, log_path, stop_logger)
    g0 = m4c.taskbar_geom(width, height, 0)
    g1 = m4c.taskbar_geom(width, height, 1)
    pin_files = (g0["pin0"][0] + 20, g0["pin0"][1] + 20)
    pin_term = (g0["pin1"][0] + 20, g0["pin1"][1] + 20)
    pin_settings = (g0["pin2"][0] + 20, g0["pin2"][1] + 20)
    pin_term_ctx = (g1["pin1"][0] + 20, g1["pin1"][1] + 20)
    sx, sy = m4c.start_geom(width, height)
    shots: dict[str, str] = {}
    shared: dict = {}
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
        time.sleep(0.6)

        # Desktop, Start, Quick Settings and Notifications with no app running.
        capture_shot(driver, "desktop", width, height, shots)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g0["start"][0] + 20, g0["start"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        capture_shot(driver, "desktop-start", width, height, shots)
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-close reason=escape", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g0["qs"][0] + 32, g0["qs"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=quick-settings trigger=tray", 10.0)
        capture_shot(driver, "desktop-quick-settings", width, height, shots)
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-close name=quick-settings reason=escape", 10.0)

        # One notification from a failed Browser launch (Browser is not installed).
        offset = m4i.mark(driver)
        m4i.click_c(driver, g0["start"][0] + 20, g0["start"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell start-open trigger=button", 10.0)
        m4i.click_c(driver, sx + 20 + 3 * 88 + 40, sy + 88 + 38)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Browser result=-5", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell notification-add count=1", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, g0["notif"][0] + 20, g0["notif"][1] + 20)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-open name=notifications trigger=tray", 10.0)
        capture_shot(driver, "desktop-notification", width, height, shots)
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell panel-close name=notifications reason=escape", 10.0)

        # Terminal: built-in commands on the clean sample disk.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_term)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1 w=560 h=360", 20.0)
        m4i.click_c(driver, 280, 98)
        for command in ("dir /disk", "args alpha beta"):
            offset = m4i.mark(driver)
            m4i.send_text(guest, harness, command)
            m4i.tap_key(guest, harness, "ret")
            m4i.must_wait_after(driver, offset, f"FORGEFRAME: m4h terminal command={command}", 10.0)
            m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal command-done", 10.0)
        time.sleep(0.15)
        capture_shot(driver, "terminal-dir-args", width, height, shots)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *m4h.TERMINAL_CLOSE)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal close-request window=1", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal window-destroy ret=0", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Terminal", 10.0)
        time.sleep(0.25)

        # Files: clean sample disk, docs listing, context menus on notes.txt.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_files)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files ready window=1 w=512 h=384 title=Files", 25.0)
        root = m4i.wait_files_listing(driver, offset, "/disk", 3)
        if set(root) != {"bin", "docs", "pictures"}:
            raise RuntimeError(f"clean disk root mismatch: {sorted(root)}")
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, root["docs"][0])
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files nav path="/disk/docs" source=open', 15.0)
        docs = m4i.wait_files_listing(driver, offset, "/disk/docs", 4)
        if set(docs) != {"notes.txt", "program", "readme.txt", "settings.cfg"}:
            raise RuntimeError(f"clean docs listing mismatch: {sorted(docs)}")
        capture_shot(driver, "files-disk", width, height, shots)
        offset = m4i.mark(driver)
        m4j.right_click(driver, *m4j.files_row_point(docs["notes.txt"][0]))
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files menu open kind=context name="notes.txt"', 10.0)
        m4i.must_wait_after(driver, offset, "items=6", 5.0)
        files_menu_rect = (
            m4j.FILES_MENU_RECT[0],
            m4j.files_row_point(docs["notes.txt"][0])[1],
            m4j.FILES_MENU_RECT[2],
            m4j.FILES_MENU_RECT[3],
        )
        m4j.capture_context_themes(
            driver, "FORGEFRAME: m4e files ", "files-context", "files",
            width, height, shots, checks, files_menu_rect, 24, shared,
            m4j.files_row_point(docs["notes.txt"][0]),
            'FORGEFRAME: m4e files menu open kind=context name="notes.txt"',
            "FORGEFRAME: m4e files menu close reason=escape",
            0,
        )
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu close reason=escape", 10.0)

        # Editor: open notes.txt, capture the context menu.
        offset = m4i.mark(driver)
        m4i.double_click_files(driver, docs["notes.txt"][0])
        m4i.must_wait_after(
            driver, offset,
            f'FORGEFRAME: m4i editor open path="/disk/docs/notes.txt" bytes={len(SAMPLE)} lines=4 line-ending=lf invalid=0 readonly=no hash={m4i.fmt_hash(SAMPLE)}',
            25.0,
        )
        m4i.must_wait(driver, "FORGEFRAME: m4i editor ready window=1", 10.0)
        time.sleep(0.3)
        m4i.drag(
            guest, harness,
            m4i.editor_cell(0, 1)[0], m4i.editor_cell(0, 1)[1],
            m4i.editor_cell(4, 1)[0], m4i.editor_cell(4, 1)[1],
        )
        m4i.must_wait(driver, "FORGEFRAME: m4i editor select start=6 end=10 bytes=4", 10.0)
        offset = m4i.mark(driver)
        m4j.right_click(driver, *m4j.EDITOR_RIGHT)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu open kind=context", 10.0)
        m4j.capture_context_themes(
            driver, "FORGEFRAME: m4i editor ", "editor-context", "editor",
            width, height, shots, checks, m4j.EDITOR_MENU_RECT, 24, shared,
            m4j.EDITOR_RIGHT,
            "FORGEFRAME: m4i editor menu open kind=context",
            "FORGEFRAME: m4i editor menu close reason=escape",
        )
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu close reason=escape", 10.0)

        # Terminal: launch and capture its context menu.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_term_ctx)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1", 20.0)
        time.sleep(0.3)
        offset = m4i.mark(driver)
        m4j.right_click(driver, *m4j.TERM_RIGHT)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu open kind=context", 10.0)
        m4j.capture_context_themes(
            driver, "FORGEFRAME: m4j terminal ", "terminal-context", "terminal",
            width, height, shots, checks, m4j.TERMINAL_MENU_RECT, 24, shared,
            m4j.TERM_RIGHT,
            "FORGEFRAME: m4j terminal menu open kind=context",
            "FORGEFRAME: m4j terminal menu close reason=escape",
        )
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu close reason=escape", 10.0)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *m4h.TERMINAL_CLOSE)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal close-request window=1", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal window-destroy ret=0", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4a compositor window-destroy owner=", 10.0)
        time.sleep(0.25)

        # Editor with notes.txt open, then the unsaved-changes prompt.
        offset = m4i.mark(driver)
        m4i.click_c(driver, 400, 46)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4b compositor click-focus owner=", 10.0)
        m4i.click_c(driver, *m4i.editor_cell(0, 0))
        time.sleep(0.15)
        capture_shot(driver, "editor-open", width, height, shots)
        m4i.click_c(driver, *m4i.editor_cell(4, 1))
        m4i.combo(guest, harness, ["ctrl"], "end")
        m4i.send_text(guest, harness, " end")
        m4i.must_wait(driver, 'FORGEFRAME: m4i editor title name="notes.txt" dirty=yes', 10.0)
        m4i.must_wait(driver, "title=notes.txt *", 10.0)
        offset = m4i.mark(driver)
        m4i.close_editor(driver)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-request state=prompt dirty=yes", 10.0)
        capture_shot(driver, "editor-unsaved", width, height, shots)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *m4i.PROMPT_DISCARD)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor close-discard", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor window-destroy ret=0", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4a compositor window-destroy owner=", 10.0)
        time.sleep(0.25)

        # Files copy in progress: copy the 3.9 MB sample program in /disk/docs.
        offset = m4i.mark(driver)
        m4e.select_row(driver, docs["program"][0])
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files select name="program"', 10.0)
        m4e.click(driver, m4e.COPY)
        time.sleep(0.12)
        m4e.click(driver, m4e.PASTE)
        time.sleep(0.12)
        m4e.click(driver, m4e.CONFIRM)
        m4i.must_wait_after(
            driver, offset,
            'FORGEFRAME: m4e files copy-start src="program" dest="/disk/docs/program copy" size=4089446',
            15.0,
        )
        progress = m4e.wait_copy_progress(driver, offset, "/disk/docs/program copy", 65536, 20.0)
        if progress <= 0:
            raise RuntimeError("Files copy did not report 64 KiB progress")
        driver.park(width, height)
        time.sleep(0.02)
        png, w, h, _ = driver.capture("files-copy", args.png_prefix, width, height)
        if (w, h) != (width, height):
            raise RuntimeError(f"capture files-copy: got {w}x{h}")
        shots["files-copy"] = png
        print(f"captured {png} at {progress} bytes", flush=True)
        m4i.must_wait_after(
            driver, offset,
            'FORGEFRAME: m4e files copy-result dest="/disk/docs/program copy" bytes=4089446 fsync=0 result=ok',
            60.0,
        )

        # Close Files, then capture the Settings app in dark, light and high
        # contrast, plus the desktop with a non-default (orange) accent.
        print("phase: settings screenshots", flush=True)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *m4j.FILES_CLOSE)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files close-request state=closing", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files window-destroy ret=0", 10.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell taskbar-run state=none name=Files", 10.0)
        time.sleep(0.3)
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_settings)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings ready pid=", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4k settings theme theme=", 10.0)
        settings_pid = m4j.find_pid(driver.log()[offset:], r"m4k settings ready pid=(\d+)")
        for name, tag in (
            ("dark", "settings-dark"),
            ("light", "settings-light"),
            ("high-contrast", "settings-high-contrast"),
        ):
            co = m4i.mark(driver)
            m4i.click_c(driver, *m4j.SETTINGS_THEME_BUTTONS[name])
            if name == "dark":
                time.sleep(0.3)
            else:
                m4i.must_wait_after(
                    driver, co,
                    f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme={name} accent=blue wallpaper=default",
                    10.0,
                )
                m4i.must_wait_after(driver, co, "FORGEFRAME: m4k settings save result=", 10.0)
            time.sleep(0.3)
            capture_shot(driver, tag, width, height, shots)
        co = m4i.mark(driver)
        m4i.click_c(driver, *m4j.SETTINGS_THEME_BUTTONS["dark"])
        m4i.must_wait_after(
            driver, co,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=dark accent=blue wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, co, "FORGEFRAME: m4k settings save result=", 10.0)
        co = m4i.mark(driver)
        orange_swatch = (m4j.SETTINGS_ORIGIN[0] + 96 + 4 * 44 + 18, m4j.SETTINGS_ORIGIN[1] + 94)
        m4i.click_c(driver, *orange_swatch)
        m4i.must_wait_after(
            driver, co,
            f"FORGEFRAME: m4k compositor settings changed owner={settings_pid} theme=dark accent=orange wallpaper=default",
            10.0,
        )
        m4i.must_wait_after(driver, co, "FORGEFRAME: m4k settings save result=", 10.0)
        co = m4i.mark(driver)
        m4i.click_c(driver, *m4j.SETTINGS_CLOSE)
        m4i.must_wait_after(driver, co, "FORGEFRAME: m4k settings closed destroy=0", 10.0)
        m4i.must_wait_after(
            driver, co, f"FORGEFRAME: m4a compositor window-destroy owner={settings_pid}", 10.0
        )
        time.sleep(0.3)
        capture_shot(driver, "desktop-accent", width, height, shots)
        if checks.failures != 0:
            raise RuntimeError(f"menu pixel checks failed: {checks.failures}")
    finally:
        stop_logger.set()
        try:
            with open(log_path, "wb") as handle:
                handle.write(bytes(guest.serial_bytes))
        except OSError:
            pass
        guest.close()

    if not args.skip_scale_200:
        scale_image = build_scale_image()
        scale_scratch = os.path.splitext(args.scratch)[0] + "-200.img"
        build_scratch(scale_scratch)
        capture_scale_200(args, scale_image, scale_scratch, shots)

    copied = []
    for tag in PUBLIC_TAGS:
        if tag not in shots:
            raise RuntimeError(f"missing screenshot {tag}")
        source = os.path.join(args.png_prefix, tag + ".png")
        target = os.path.join(args.out, tag + ".png")
        shutil.copyfile(source, target)
        copied.append(target)
    for path in copied:
        print(f"wrote {path}", flush=True)
    if not args.skip_webp:
        update_site_webps(args)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
