#!/usr/bin/env python3
"""Host-side confusable-glyph check for Forgeframe Console.

Rasterises both sides of 20 look-alike pairs in the 8x16 face and the
hand-drawn 16x32 ASCII face and requires a documented minimum pixel difference
for each pair in each face (table PAIRS below).

Each operand is rendered from the font source on its native cell grid (`#` is
ink, `.` is blank). Multi-letter operands (`rn`, `cl`, `vv`) are set side by
side in two cells. Both renders are aligned at the top-left; the narrower
render is padded with blank cells to the width of the wider one. The pixel
difference is the number of pixel positions that are ink in one render and
blank in the other (symmetric difference); pixels that are ink in both, or
blank in both, do not count.

The minimums catch look-alikes that read wrongly: the pre-review 16x32 face
fails on `a`/`o` (4 differing pixels < 12; `a` was an `o` with a notch) and
`f`/`F` (110 < 112; `f` had a capital-style top bar). The redrawn face passes
(`a`/`o` 16, `f`/`F` 116).

Exit status: 0 pass, 1 failure or validation error.
Usage: python scripts/font_confusables.py [--source PATH] [--high-source PATH]
"""

from __future__ import annotations

import argparse
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import font_asset as fa  # noqa: E402

# (left operand, right operand, 8x16 minimum differing pixels,
#  16x32 minimum differing pixels)
PAIRS: tuple[tuple[str, str, int, int], ...] = (
    ("a", "o", 5, 12),
    ("a", "e", 4, 10),
    ("c", "e", 4, 16),
    ("f", "F", 12, 112),
    ("f", "t", 16, 72),
    ("i", "l", 5, 16),
    ("l", "1", 5, 16),
    ("1", "I", 5, 10),
    ("l", "I", 5, 18),
    ("0", "O", 4, 60),
    ("o", "O", 16, 60),
    ("rn", "m", 20, 80),
    ("cl", "d", 16, 60),
    ("vv", "w", 16, 90),
    ("5", "S", 8, 48),
    ("8", "B", 10, 44),
    ("2", "Z", 10, 44),
    ("g", "q", 10, 32),
    ("u", "v", 8, 48),
    ("n", "h", 4, 16),
)


def render(glyphs: dict[int, list[str]], text: str) -> list[str]:
    """Render text as consecutive native cells; return one string per row."""
    cells = [glyphs[ord(ch)] for ch in text]
    return ["".join(cell[row] for cell in cells) for row in range(len(cells[0]))]


def pixel_difference(left: list[str], right: list[str]) -> int:
    """Count pixels whose ink state differs after top-left alignment."""
    width = max(max(len(row) for row in left), max(len(row) for row in right))
    height = max(len(left), len(right))
    diff = 0
    for row in range(height):
        left_row = left[row] if row < len(left) else ""
        right_row = right[row] if row < len(right) else ""
        for col in range(width):
            left_ink = col < len(left_row) and left_row[col] == "#"
            right_ink = col < len(right_row) and right_row[col] == "#"
            diff += left_ink != right_ink
    return diff


def check_face(
    label: str, glyphs: dict[int, list[str]], high: bool
) -> tuple[int, list[str]]:
    failures: list[str] = []
    for left, right, min_low, min_high in PAIRS:
        minimum = min_high if high else min_low
        got = pixel_difference(render(glyphs, left), render(glyphs, right))
        if got < minimum:
            failures.append(
                f"{label} {left!r} vs {right!r}: {got} differing pixels < minimum {minimum}"
            )
    return len(PAIRS), failures


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--source", default="fonts/console/forgeframe-console.txt")
    parser.add_argument("--high-source", default=fa.HIGH_SOURCE_DEFAULT)
    args = parser.parse_args()

    try:
        low = fa.parse_source(args.source)
    except fa.FontError as error:
        print(f"error: {args.source}: {error}", file=sys.stderr)
        return 1
    try:
        high = fa.parse_high_source(args.high_source)
    except fa.FontError as error:
        print(f"error: {args.high_source}: {error}", file=sys.stderr)
        return 1

    print(f"font confusable check: source={args.source} high-source={args.high_source}")
    failures: list[str] = []
    for label, glyphs, path, is_high in (
        ("8x16", low, args.source, False),
        ("16x32", high, args.high_source, True),
    ):
        count, face_failures = check_face(label, glyphs, is_high)
        print(f"{label}: {count} pairs checked, {len(face_failures)} failed, {path}")
        failures += face_failures

    if failures:
        for failure in failures:
            print(f"CONFUSABLE CHECK FAIL: {failure}", file=sys.stderr)
        print(f"confusable check: FAIL ({len(failures)} problems)", file=sys.stderr)
        return 1
    print(
        f"confusable check: PASS ({len(PAIRS)} pairs x 2 faces meet the documented "
        "minimum pixel difference)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
