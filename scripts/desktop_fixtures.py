#!/usr/bin/env python3
"""Stage the combined desktop gate scratch directory.

The directory is mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal`. Layout:

  bin/files       built M4E Files ELF
  bin/terminal    built M4H Terminal ELF
  bin/editor      built M4I Editor ELF
  bin/silent      built M4H silent close probe (ignores MSG_WINDOW_CLOSE)
  bin/m4v1-probe  built M4V-1 read-only font write probe
  system/fonts/forgeframe-sans-{100,125,150,200}.fffont  per-scale FFFONT2 UI fonts
  system/icons/forgeframe-icons-{100,125,150,200}.fficon  per-scale FFICON2 icons
  docs/sample.txt small text file
  docs/large.bin  1 MiB file for the Files close-during-copy checks
  docs/large2.bin second 1 MiB file with different content

The M4K settings probe stays in the separate `m4k-disk` staging so older gates
(M4H) that stage `desktop-disk` keep their exact docs listing.
"""

from __future__ import annotations

import argparse
import os
import shutil


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--font", required=True, help="built FFFONT2 UI font blob")
    parser.add_argument("--files", required=True, help="built Files ELF")
    parser.add_argument("--terminal", required=True, help="built Terminal ELF")
    parser.add_argument("--editor", required=True, help="built Editor ELF")
    parser.add_argument("--silent", required=True, help="built silent close probe ELF")
    parser.add_argument("--settings", required=True, help="built Settings ELF")
    parser.add_argument("--probe", required=True, help="built M4V-1 font write probe ELF")
    parser.add_argument("--scales-dir", default=None, help="directory with ui_font-<scale>.fffont (default: next to --font)")
    parser.add_argument("--icons-dir", default=None, help="directory with forgeframe-icons-<scale>.fficon (default: icons under the font directory)")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    sources = (
        ("Files", args.files, "files"),
        ("Terminal", args.terminal, "terminal"),
        ("Editor", args.editor, "editor"),
        ("silent probe", args.silent, "silent"),
        ("Settings", args.settings, "settings"),
        ("M4V-1 probe", args.probe, "m4v1-probe"),
    )
    for label, path, _ in sources:
        if not os.path.isfile(path):
            raise SystemExit(f"missing {label} ELF: {path}")
    if not os.path.isfile(args.font):
        raise SystemExit(f"missing UI font blob: {args.font}")
    out = os.path.abspath(args.out_dir)
    # The caller removes its per-run staging directory first. Refuse an
    # existing directory instead of deleting it: a shared or unexpected path
    # must fail loudly, not race another build's cleanup.
    os.makedirs(os.path.join(out, "bin"), exist_ok=False)
    os.makedirs(os.path.join(out, "docs"), exist_ok=False)
    os.makedirs(os.path.join(out, "system", "fonts"), exist_ok=False)
    os.makedirs(os.path.join(out, "system", "icons"), exist_ok=False)
    for _, path, name in sources:
        shutil.copyfile(path, os.path.join(out, "bin", name))
    scales_dir = args.scales_dir or os.path.dirname(os.path.abspath(args.font))
    icon_dir = args.icons_dir or os.path.join(scales_dir, "icons")
    for percent in (100, 125, 150, 200):
        src = os.path.join(scales_dir, f"ui_font-{percent}.fffont")
        if not os.path.isfile(src):
            raise SystemExit(f"missing per-scale UI font: {src}")
        shutil.copyfile(src, os.path.join(out, "system", "fonts", f"forgeframe-sans-{percent}.fffont"))
        icons = os.path.join(icon_dir, f"forgeframe-icons-{percent}.fficon")
        if not os.path.isfile(icons):
            raise SystemExit(f"missing per-scale FFICON2 blob: {icons}")
        shutil.copyfile(icons, os.path.join(out, "system", "icons", f"forgeframe-icons-{percent}.fficon"))
    docs = os.path.join(out, "docs")
    with open(os.path.join(docs, "sample.txt"), "wb") as handle:
        handle.write(b"alpha\nbeta\ngamma\n")
    with open(os.path.join(docs, "large.bin"), "wb") as handle:
        block = b"0123456789abcdef" * 256
        for _ in range(256):
            handle.write(block)
    with open(os.path.join(docs, "large2.bin"), "wb") as handle:
        block = b"fedcba9876543210" * 256
        for _ in range(256):
            handle.write(block)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
