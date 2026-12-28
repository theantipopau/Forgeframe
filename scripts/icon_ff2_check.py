#!/usr/bin/env python3
"""Check FFICON2 asset blobs, malformed fixtures and Pillow renders.

Host-side reference check. Uses the strict shared decoder in icon_ff2_blob.py
and a fresh Pillow build from assets/icons/src. Python standard library and
Pillow only. Exit status 0 pass, 1 fail.
"""

from __future__ import annotations

import argparse
import os
import sys
import tempfile

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SCRIPT_DIR)
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import icon_ff2_asset  # noqa: E402
from icon_ff2_blob import BlobError, decode_icon_blob  # noqa: E402


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--src", default=os.path.join(ROOT, "assets/icons/src"))
    parser.add_argument("--blob-dir", default=os.path.join(ROOT, "build/generated/icons"))
    parser.add_argument("--fixtures-dir", default=os.path.join(ROOT, "assets/icons/fficon2-fixtures"))
    args = parser.parse_args()

    def fail(message: str) -> int:
        print(f"FFICON2 CHECK: FAIL ({message})")
        return 1

    manifest_path = os.path.join(args.fixtures_dir, "manifest.txt")
    try:
        with open(manifest_path, "r", encoding="utf-8") as handle:
            lines = [line.strip() for line in handle if line.strip() and not line.startswith("#")]
    except OSError as error:
        return fail(f"cannot read fixture manifest: {error}")
    listed = set()
    for line in lines:
        parts = [part.strip() for part in line.split("|")]
        if len(parts) != 3:
            return fail(f"bad manifest line: {line!r}")
        name, expected, _note = parts
        listed.add(name)
        path = os.path.join(args.fixtures_dir, name)
        try:
            with open(path, "rb") as handle:
                data = handle.read()
        except OSError as error:
            return fail(f"missing fixture {name}: {error}")
        try:
            decode_icon_blob(data)
        except BlobError as error:
            if error.reason != expected:
                return fail(f"fixture {name}: got {error.reason}, expected {expected}")
        else:
            return fail(f"fixture {name}: accepted malformed blob")
    on_disk = sorted(f for f in os.listdir(args.fixtures_dir) if f.endswith(".bin"))
    if sorted(listed) != on_disk:
        return fail("fixture manifest does not match fixture files")

    total_blob = 0
    total_glyphs = 0
    for scale in icon_ff2_asset.SCALES:
        path = os.path.join(args.blob_dir, f"forgeframe-icons-{scale}.fficon")
        try:
            with open(path, "rb") as handle:
                blob = handle.read()
        except OSError as error:
            return fail(f"cannot read {path}: {error}")
        try:
            decoded = decode_icon_blob(blob)
        except BlobError as error:
            return fail(f"valid {scale}% blob rejected: {error.reason}")
        if decoded["sizes"] != list(icon_ff2_asset.SCALE_SIZES[scale]):
            return fail(f"{scale}% sizes mismatch: {decoded['sizes']}")
        if decoded["icon_count"] != len(icon_ff2_asset.ICONS):
            return fail(f"{scale}% icon count mismatch")
        fresh, glyphs = icon_ff2_asset.build_scale(scale, args.src)
        if fresh != blob:
            return fail(f"{scale}% blob differs from a fresh Pillow build")
        partial = 0
        for glyph in glyphs:
            key = (glyph["icon_id"], glyph["size_index"], glyph["theme"])
            pixels = decoded["glyphs"].get(key)
            if pixels != glyph["pixels"]:
                return fail(f"{scale}% glyph {key} differs from the Pillow render")
            if glyph["theme"] == 2:
                if any((p & 0xFF) not in (0, 255) for p in pixels):
                    return fail(f"{scale}% high contrast glyph {key} has partial alpha")
            else:
                partial += sum(1 for p in pixels if 0 < (p & 0xFF) < 255)
        if partial == 0:
            return fail(f"{scale}% dark/light glyphs have no partial alpha")
        # Full-colour check: at least one dark/light icon must carry a hue
        # other than the theme's neutral ink (Start ember and app tiles).
        colours = set()
        for (icon_id, size_index, theme), pixels in decoded["glyphs"].items():
            if theme in (0, 1):
                colours.update(p >> 8 for p in pixels if (p & 0xFF) > 8)
        if len(colours) < 4:
            return fail(f"{scale}% full-colour glyphs have too few colours ({len(colours)})")
        total_blob += len(blob)
        total_glyphs += len(decoded["glyphs"])

    print(
        f"FFICON2 CHECK: PASS (scales={len(icon_ff2_asset.SCALES)} blobs={total_blob} bytes "
        f"glyphs={total_glyphs} fixtures={len(lines)} sources={len(icon_ff2_asset.ICONS)})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
