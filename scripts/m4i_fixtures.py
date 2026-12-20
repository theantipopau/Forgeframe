#!/usr/bin/env python3
"""Stage the M4I Editor gate scratch directory.

The directory is mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal`. Layout:

  bin/files          built M4E Files ELF
  bin/editor         built M4I Editor ELF
  docs/sample.txt    LF text file edited by the gate
  docs/crlf.cfg      CRLF config file that keeps CRLF on save
  docs/invalid.txt   UTF-8 file with two invalid bytes (must be preserved)
  docs/big.txt       MAX+1 bytes (refused by the Editor size limit)
"""

from __future__ import annotations

import argparse
import os
import shutil

EDITOR_MAX_FILE = 65536


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", required=True, help="built Files ELF")
    parser.add_argument("--editor", required=True, help="built Editor ELF")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    for label, path in (("Files", args.files), ("Editor", args.editor)):
        if not os.path.isfile(path):
            raise SystemExit(f"missing {label} ELF: {path}")
    out = os.path.abspath(args.out_dir)
    # The caller removes its per-run staging directory first. Refuse an
    # existing directory instead of deleting it: a shared or unexpected path
    # must fail loudly, not race another build's cleanup.
    os.makedirs(os.path.join(out, "bin"), exist_ok=False)
    os.makedirs(os.path.join(out, "docs"), exist_ok=False)
    shutil.copyfile(args.files, os.path.join(out, "bin", "files"))
    shutil.copyfile(args.editor, os.path.join(out, "bin", "editor"))
    docs = os.path.join(out, "docs")
    with open(os.path.join(docs, "sample.txt"), "wb") as handle:
        handle.write(b"alpha\nbeta\ngamma\n")
    with open(os.path.join(docs, "crlf.cfg"), "wb") as handle:
        handle.write(b"key=one\r\nkey=two\r\n")
    with open(os.path.join(docs, "invalid.txt"), "wb") as handle:
        handle.write(b"ok \xff\xfe end\n")
    with open(os.path.join(docs, "big.txt"), "wb") as handle:
        handle.write(b"x" * (EDITOR_MAX_FILE + 1))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
