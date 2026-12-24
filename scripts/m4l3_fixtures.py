#!/usr/bin/env python3
"""Stage the M4L-3 Terminal programs and network UI gate scratch directory.

Layout mirrored into a 64 MiB FAT32 scratch image by
`scripts/fat32_image.py --minimal --add-dir`:

  bin/files             built Files ELF
  bin/editor            built Editor ELF
  bin/terminal          built Terminal ELF
  bin/settings          built Settings ELF
  bin/bigout            prints 12288 deterministic pattern bytes (M5A probe)
  bin/stdin             echoes stdin to stdout until EOF (M5A cat probe)
  bin/crashout          writes 100 bytes then faults with divide-error
  bin/ping              network ping tool
  bin/ipconfig          network configuration tool
  bin/nslookup          DNS lookup tool
  bin/hostname          computer name tool
  bin/notelf            text file with an executable name (failing spawn)
"""

from __future__ import annotations

import argparse
import os
import shutil

NOTELF = b"not an ELF program\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--files", required=True, help="built Files ELF")
    parser.add_argument("--editor", required=True, help="built Editor ELF")
    parser.add_argument("--terminal", required=True, help="built Terminal ELF")
    parser.add_argument("--settings", required=True, help="built Settings ELF")
    parser.add_argument("--stdin", required=True, help="built stdin echo probe ELF")
    parser.add_argument("--bigout", required=True, help="built bigout probe ELF")
    parser.add_argument("--crashout", required=True, help="built crashout probe ELF")
    parser.add_argument("--ping", required=True, help="built ping ELF")
    parser.add_argument("--ipconfig", required=True, help="built ipconfig ELF")
    parser.add_argument("--nslookup", required=True, help="built nslookup ELF")
    parser.add_argument("--hostname", required=True, help="built hostname ELF")
    parser.add_argument("--out-dir", required=True, help="output staging directory")
    args = parser.parse_args()
    for label, path in (
        ("Files", args.files),
        ("Editor", args.editor),
        ("Terminal", args.terminal),
        ("Settings", args.settings),
        ("stdin probe", args.stdin),
        ("bigout probe", args.bigout),
        ("crashout probe", args.crashout),
        ("ping", args.ping),
        ("ipconfig", args.ipconfig),
        ("nslookup", args.nslookup),
        ("hostname", args.hostname),
    ):
        if not os.path.isfile(path):
            raise SystemExit(f"missing {label} ELF: {path}")
    out = os.path.abspath(args.out_dir)
    if os.path.exists(out):
        raise SystemExit(f"output directory already exists: {out}")
    os.makedirs(os.path.join(out, "bin"), exist_ok=False)
    copies = (
        (args.files, "files"),
        (args.editor, "editor"),
        (args.terminal, "terminal"),
        (args.settings, "settings"),
        (args.stdin, "stdin"),
        (args.bigout, "bigout"),
        (args.crashout, "crashout"),
        (args.ping, "ping"),
        (args.ipconfig, "ipconfig"),
        (args.nslookup, "nslookup"),
        (args.hostname, "hostname"),
    )
    for source, name in copies:
        shutil.copyfile(source, os.path.join(out, "bin", name))
    with open(os.path.join(out, "bin", "notelf"), "wb") as handle:
        handle.write(NOTELF)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
