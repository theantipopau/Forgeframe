#!/usr/bin/env python3
"""Stage the M5P scratch-disk files: /disk/bin/child for the gate driver."""

from __future__ import annotations

import argparse
import os
import shutil


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out-dir", required=True)
    parser.add_argument("--child", required=True)
    args = parser.parse_args()

    out = args.out_dir
    if os.path.isdir(out):
        shutil.rmtree(out)
    os.makedirs(os.path.join(out, "bin"), exist_ok=True)
    shutil.copyfile(args.child, os.path.join(out, "bin", "child"))
    print(f"staged M5P fixtures at {out}: bin/child")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
