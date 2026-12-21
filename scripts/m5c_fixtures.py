#!/usr/bin/env python3
"""Stage the M5C scratch-disk files: host fixture and helper programs."""

from __future__ import annotations

import argparse
import os
import shutil


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--child", required=True)
    parser.add_argument("--busy", required=True)
    args = parser.parse_args()

    out = args.out_dir
    if os.path.isdir(out):
        shutil.rmtree(out)
    os.makedirs(os.path.join(out, "bin"), exist_ok=True)
    with open(os.path.join(out, "host.txt"), "wb") as handle:
        handle.write(b"host original\n")
    shutil.copyfile(args.child, os.path.join(out, "bin", "child"))
    shutil.copyfile(args.busy, os.path.join(out, "bin", "busy"))
    print(f"staged M5C fixtures at {out}: host.txt, bin/child, bin/busy")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
