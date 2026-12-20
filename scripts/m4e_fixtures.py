#!/usr/bin/env python3
"""Stage the M4E Files gate scratch directory.

The directory is mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal --fill-reserve`. Layout:

  bin/files          the built M4E Files ELF
  bin/readme.txt     non-ELF file in /disk/bin (must not spawn)
  docs/notes.txt     no-app file
  docs/copy-me.txt   source for the acceptance copy
  docs/rename-me.txt rename fixture
  docs/delete-me.txt delete fixture
  docs/large.bin     1 MiB file for cancel-during-copy
  docs/too-big.bin   2 MiB source for the disk-full copy

The scratch image adds filler/big.bin to fill the volume down to the reserved
free-cluster count (1024 clusters = 512 KiB). The 2 MiB copy fills that reserve
mid-copy and must fail with Disk full, so 512 KiB stays free for the earlier
large.bin cancel test.
"""

from __future__ import annotations

import argparse
import os
import shutil


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", required=True, help="built files ELF")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    if not os.path.isfile(args.files):
        raise SystemExit(f"missing Files ELF: {args.files}")
    out = os.path.abspath(args.out_dir)
    # The caller removes its per-run staging directory first. Refuse an
    # existing directory instead of deleting it: a shared or unexpected path
    # must fail loudly, not race another build's cleanup.
    os.makedirs(os.path.join(out, "bin"), exist_ok=False)
    os.makedirs(os.path.join(out, "docs"), exist_ok=False)
    shutil.copyfile(args.files, os.path.join(out, "bin", "files"))
    with open(os.path.join(out, "bin", "readme.txt"), "wb") as handle:
        handle.write(b"Not a program\n")
    docs = os.path.join(out, "docs")
    with open(os.path.join(docs, "notes.txt"), "wb") as handle:
        handle.write(b"Forgeframe notes\n")
    with open(os.path.join(docs, "copy-me.txt"), "wb") as handle:
        handle.write(b"copy me\n")
    with open(os.path.join(docs, "rename-me.txt"), "wb") as handle:
        handle.write(b"rename me\n")
    with open(os.path.join(docs, "delete-me.txt"), "wb") as handle:
        handle.write(b"delete me\n")
    with open(os.path.join(docs, "large.bin"), "wb") as handle:
        block = b"0123456789abcdef" * 256
        for _ in range(256):
            handle.write(block)
    with open(os.path.join(docs, "too-big.bin"), "wb") as handle:
        block = b"too-big\n" * 8192
        for _ in range(32):
            handle.write(block)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
