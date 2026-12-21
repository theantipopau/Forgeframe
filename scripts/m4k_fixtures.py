#!/usr/bin/env python3
"""Stage the M4K Settings gate scratch directory.

The directory is mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal`. Layout:

  bin/files           built Files ELF
  bin/settings        built Settings ELF
  bin/terminal        built Terminal ELF (Settings launch coverage)
  bin/editor          built Editor ELF
  docs/sample.txt     small text file
  docs/settings-probe test-only settings-authorisation probe ELF
"""

from __future__ import annotations

import argparse
import os
import shutil


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", required=True, help="built Files ELF")
    parser.add_argument("--terminal", required=True, help="built Terminal ELF")
    parser.add_argument("--editor", required=True, help="built Editor ELF")
    parser.add_argument("--settings", required=True, help="built Settings ELF")
    parser.add_argument("--probe", required=True, help="settings-authorisation probe ELF")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    sources = (
        ("Files", args.files, "files"),
        ("Terminal", args.terminal, "terminal"),
        ("Editor", args.editor, "editor"),
        ("Settings", args.settings, "settings"),
    )
    for label, path, _ in sources:
        if not os.path.isfile(path):
            raise SystemExit(f"missing {label} ELF: {path}")
    if not os.path.isfile(args.probe):
        raise SystemExit(f"missing Probe ELF: {args.probe}")
    out = os.path.abspath(args.out_dir)
    os.makedirs(os.path.join(out, "bin"), exist_ok=False)
    os.makedirs(os.path.join(out, "docs"), exist_ok=False)
    for _, path, name in sources:
        shutil.copyfile(path, os.path.join(out, "bin", name))
    docs = os.path.join(out, "docs")
    with open(os.path.join(docs, "sample.txt"), "wb") as handle:
        handle.write(b"alpha\nbeta\ngamma\n")
    shutil.copyfile(args.probe, os.path.join(docs, "settings-probe"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
