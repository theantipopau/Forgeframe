#!/usr/bin/env python3
"""Stage the M4L-2 input coalescing and Files parity gate scratch directory.

Layout mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal --add-dir`:

  bin/files             built Files ELF
  bin/editor            built Editor ELF
  bin/terminal          built Terminal ELF
  bin/settings          built Settings ELF
  bin/hung              slow-client probe ELF that never reads its channel
  docs/sample.txt       plain text fixture
  docs/delete-me.txt    deleted to the Recycle Bin then restored with Ctrl+Z
  docs/perm.txt         deleted permanently with Shift+Delete after confirm
  docs/edit200.txt      empty document; Editor types 200 characters and saves
  docs/tree/a.txt       recursive folder copy fixture (6000 bytes)
  docs/tree/sub/b.txt   nested recursive folder copy fixture (3000 bytes)
"""

from __future__ import annotations

import argparse
import os
import shutil

TYPED_200 = "abcdefghijklmnopqrstuvwxyz0123456789" * 5 + "abcdefghijklmnopqrst"
TREE_A = (b"tree file a line 0123456789abcdef\n" * 200)[:6000]
TREE_B = (b"tree nested b line fedcba9876543210\n" * 120)[:3000]
TREE_TOTAL = len(TREE_A) + len(TREE_B)
SAMPLE = b"Sample text\n"
DELETE_ME = b"Delete me then undo\n"
PERM = b"Permanent delete\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", required=True, help="built Files ELF")
    parser.add_argument("--editor", required=True, help="built Editor ELF")
    parser.add_argument("--terminal", required=True, help="built Terminal ELF")
    parser.add_argument("--settings", required=True, help="built Settings ELF")
    parser.add_argument("--hung", required=True, help="built hung-client ELF")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    for label, path in (
        ("Files", args.files),
        ("Editor", args.editor),
        ("Terminal", args.terminal),
        ("Settings", args.settings),
        ("Hung probe", args.hung),
    ):
        if not os.path.isfile(path):
            raise SystemExit(f"missing {label} ELF: {path}")
    out = os.path.abspath(args.out_dir)
    if os.path.exists(out):
        raise SystemExit(f"output directory already exists: {out}")
    os.makedirs(os.path.join(out, "bin"), exist_ok=False)
    os.makedirs(os.path.join(out, "docs", "tree", "sub"), exist_ok=False)
    shutil.copyfile(args.files, os.path.join(out, "bin", "files"))
    shutil.copyfile(args.editor, os.path.join(out, "bin", "editor"))
    shutil.copyfile(args.terminal, os.path.join(out, "bin", "terminal"))
    shutil.copyfile(args.settings, os.path.join(out, "bin", "settings"))
    shutil.copyfile(args.hung, os.path.join(out, "bin", "hung"))
    docs = os.path.join(out, "docs")
    with open(os.path.join(docs, "sample.txt"), "wb") as handle:
        handle.write(SAMPLE)
    with open(os.path.join(docs, "delete-me.txt"), "wb") as handle:
        handle.write(DELETE_ME)
    with open(os.path.join(docs, "perm.txt"), "wb") as handle:
        handle.write(PERM)
    with open(os.path.join(docs, "edit200.txt"), "wb") as handle:
        handle.write(b"")
    with open(os.path.join(docs, "tree", "a.txt"), "wb") as handle:
        handle.write(TREE_A)
    with open(os.path.join(docs, "tree", "sub", "b.txt"), "wb") as handle:
        handle.write(TREE_B)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
