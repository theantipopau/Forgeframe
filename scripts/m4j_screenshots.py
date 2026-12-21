#!/usr/bin/env python3
"""Capture clean-disk public screenshots for M4J context menus and focus states.

Builds a fresh clean sample FAT32 disk with no gate fixtures:
  bin/files, bin/editor, bin/terminal  (installed apps)
  docs/notes.txt, docs/readme.txt, docs/settings.cfg
  docs/program                         (one valid ELF program)
  pictures/                            (empty pictures folder)
Then boots the desktop image, opens Files, Editor and Terminal, and captures
dark, light, high-contrast and arrow-key focused menu screenshots into imgs/.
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
import m4j_test as m4j  # noqa: E402

FAT32_IMAGE = os.path.join(HERE, "fat32_image.py")
STAGE_DIR = os.path.join(ROOT, "build", "user", "m4j-public-disk")
SAMPLE = b"alpha\nbeta\ngamma\n"


def stage_clean_disk() -> None:
    if os.path.exists(STAGE_DIR):
        shutil.rmtree(STAGE_DIR)
    os.makedirs(os.path.join(STAGE_DIR, "bin"))
    os.makedirs(os.path.join(STAGE_DIR, "docs"))
    os.makedirs(os.path.join(STAGE_DIR, "pictures"))
    for name, source in (
        ("files", "m4c-files.elf"),
        ("editor", "editor.elf"),
        ("terminal", "terminal.elf"),
    ):
        shutil.copyfile(
            os.path.join(ROOT, "build", "user", source),
            os.path.join(STAGE_DIR, "bin", name),
        )
    docs = os.path.join(STAGE_DIR, "docs")
    with open(os.path.join(docs, "notes.txt"), "wb") as handle:
        handle.write(SAMPLE)
    with open(os.path.join(docs, "readme.txt"), "wb") as handle:
        handle.write(b"Forgeframe sample disk\n\nA clean demo folder for screenshots.\n")
    with open(os.path.join(docs, "settings.cfg"), "wb") as handle:
        handle.write(b"key=one\r\nkey=two\r\n")
    shutil.copyfile(
        os.path.join(ROOT, "build", "user", "m3e-args.elf"),
        os.path.join(docs, "program"),
    )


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
    parser.add_argument("--log-prefix", default="build/logs/m4j-screen/m4j-shots")
    parser.add_argument("--png-prefix", default="build/logs/m4j-screen/shots")
    parser.add_argument("--scratch", default="build/logs/m4j-public-clean.img")
    parser.add_argument("--out", default="imgs")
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

    threading.Thread(target=serial_logger, daemon=True).start()
    g0 = m4c.taskbar_geom(width, height, 0)
    g1 = m4c.taskbar_geom(width, height, 1)
    pin_files = (g0["pin0"][0] + 20, g0["pin0"][1] + 20)
    pin_term = (g1["pin1"][0] + 20, g1["pin1"][1] + 20)
    shots: dict[str, str] = {}
    shared: dict = {}
    try:
        m4i.must_wait(driver, "FORGEFRAME: m4c shell ready pid=", 100.0)
        m4i.must_wait(driver, "FORGEFRAME: m4c shell taskbar shown w=1280 h=48", 30.0)
        time.sleep(0.6)

        # Files: clean sample disk, docs listing, context menu on notes.txt.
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
        png, w, h, px = m4j.capture(driver, "files-disk", width, height)
        shots["files-disk"] = png
        offset = m4i.mark(driver)
        m4j.right_click(driver, *m4j.files_row_point(docs["notes.txt"][0]))
        m4i.must_wait_after(driver, offset, 'FORGEFRAME: m4e files menu open kind=context name="notes.txt"', 10.0)
        m4i.must_wait_after(driver, offset, "items=5", 5.0)
        files_menu_rect = (
            m4j.FILES_MENU_RECT[0],
            m4j.files_row_point(docs["notes.txt"][0])[1],
            m4j.FILES_MENU_RECT[2],
            m4j.FILES_MENU_RECT[3],
        )
        m4j.capture_context_themes(
            driver, "FORGEFRAME: m4e files ", "files-context", "files",
            width, height, shots, checks, files_menu_rect, 24, shared,
        )
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4e files menu close reason=escape", 10.0)

        # Editor: open notes.txt, select beta, capture the context menu.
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
        )
        offset = m4i.mark(driver)
        m4j.key(driver, "esc")
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4i editor menu close reason=escape", 10.0)

        # Terminal: launch and capture its context menu.
        offset = m4i.mark(driver)
        m4i.click_c(driver, *pin_term)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4c shell app-launch name=Terminal result=ok", 15.0)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4h terminal ready window=1", 20.0)
        time.sleep(0.3)
        offset = m4i.mark(driver)
        m4j.right_click(driver, *m4j.TERM_RIGHT)
        m4i.must_wait_after(driver, offset, "FORGEFRAME: m4j terminal menu open kind=context", 10.0)
        m4j.capture_context_themes(
            driver, "FORGEFRAME: m4j terminal ", "terminal-context", "terminal",
            width, height, shots, checks, m4j.TERMINAL_MENU_RECT, 24, shared,
        )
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

    copied = []
    for base in ("files-disk", "files-context", "editor-context", "terminal-context"):
        variants = [base] if base == "files-disk" else [
            base, base + "-light", base + "-high-contrast",
            base + "-focus", base + "-focus-light", base + "-focus-high-contrast",
        ]
        for tag in variants:
            if tag not in shots:
                raise RuntimeError(f"missing screenshot {tag}")
            source = os.path.join(args.png_prefix, tag + ".png")
            target = os.path.join(args.out, tag + ".png")
            shutil.copyfile(source, target)
            copied.append(target)
    for path in copied:
        print(f"wrote {path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
