#!/usr/bin/env python3
"""Stage the M4J desktop usability gate scratch directory.

Layout mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal`:

  bin/files          built Files ELF
  bin/editor         built Editor ELF
  bin/terminal       built Terminal ELF
  docs/sample.txt    LF text file opened and edited by the gate
  docs/crlf.cfg      CRLF config file (Editor association)
  docs/helper        real ELF program (program launch association)
  docs/notes.exe     text file with an executable-looking extension
  docs/binary.txt    real ELF program named .txt (Editor association wins)
  docs/unknown.bin   unknown binary type (unsupported message)
  docs/delete-me.txt 1500-byte cluster-backed file deleted by the context menu
  docs/clip-probe    test-only clipboard-privacy probe ELF
"""

from __future__ import annotations

import argparse
import os
import shutil


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", required=True, help="built Files ELF")
    parser.add_argument("--editor", required=True, help="built Editor ELF")
    parser.add_argument("--terminal", required=True, help="built Terminal ELF")
    parser.add_argument("--helper", required=True, help="small ELF helper program")
    parser.add_argument("--probe", required=True, help="clipboard-privacy probe ELF")
    parser.add_argument("--settings", required=True, help="built Settings ELF")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    for label, path in (
        ("Files", args.files),
        ("Editor", args.editor),
        ("Terminal", args.terminal),
        ("Helper", args.helper),
        ("Probe", args.probe),
        ("Settings", args.settings),
    ):
        if not os.path.isfile(path):
            raise SystemExit(f"missing {label} ELF: {path}")
    out = os.path.abspath(args.out_dir)
    if os.path.exists(out):
        raise SystemExit(f"output directory already exists: {out}")
    os.makedirs(os.path.join(out, "bin"), exist_ok=True)
    os.makedirs(os.path.join(out, "docs"), exist_ok=True)
    shutil.copyfile(args.files, os.path.join(out, "bin", "files"))
    shutil.copyfile(args.editor, os.path.join(out, "bin", "editor"))
    shutil.copyfile(args.terminal, os.path.join(out, "bin", "terminal"))
    shutil.copyfile(args.settings, os.path.join(out, "bin", "settings"))
    docs = os.path.join(out, "docs")
    with open(os.path.join(docs, "sample.txt"), "wb") as handle:
        handle.write(b"alpha\nbeta\ngamma\n")
    with open(os.path.join(docs, "crlf.cfg"), "wb") as handle:
        handle.write(b"key=one\r\nkey=two\r\n")
    shutil.copyfile(args.helper, os.path.join(docs, "helper"))
    with open(os.path.join(docs, "notes.exe"), "wb") as handle:
        handle.write(b"Not a program: this text file only looks executable.\n")
    shutil.copyfile(args.helper, os.path.join(docs, "binary.txt"))
    with open(os.path.join(docs, "unknown.bin"), "wb") as handle:
        handle.write(b"\x00\x01\x02\x03 binary data \xff\xfe")
    with open(os.path.join(docs, "delete-me.txt"), "wb") as handle:
        handle.write((b"delete-me\n" * 167)[:1500])
    shutil.copyfile(args.probe, os.path.join(docs, "clip-probe"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
