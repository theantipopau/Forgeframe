#!/usr/bin/env python3
"""Stage the M4L Files gate scratch directory.

The directory is mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal --add-dir`. Layout:

  bin/files          the built Files ELF
  docs/report.txt    17-byte report fixture used for copy/properties checks
  docs/notes.txt     moved to /work with Cut then Paste
  docs/archive.txt   deleted permanently with Shift+Delete
  docs/alpha.txt     moved to the Recycle Bin, then restored
  work/              empty folder for the move destination
"""

from __future__ import annotations

import argparse
import os
import shutil


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", required=True, help="built Files ELF")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    if not os.path.isfile(args.files):
        raise SystemExit(f"missing Files ELF: {args.files}")
    out = os.path.abspath(args.out_dir)
    os.makedirs(os.path.join(out, "bin"), exist_ok=False)
    os.makedirs(os.path.join(out, "docs"), exist_ok=False)
    os.makedirs(os.path.join(out, "work"), exist_ok=False)
    shutil.copyfile(args.files, os.path.join(out, "bin", "files"))
    docs = os.path.join(out, "docs")
    with open(os.path.join(docs, "report.txt"), "wb") as handle:
        handle.write(b"Quarterly report\n")
    with open(os.path.join(docs, "notes.txt"), "wb") as handle:
        handle.write(b"Meeting notes\n")
    with open(os.path.join(docs, "archive.txt"), "wb") as handle:
        handle.write(b"Old archive\n")
    with open(os.path.join(docs, "alpha.txt"), "wb") as handle:
        handle.write(b"alpha\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
