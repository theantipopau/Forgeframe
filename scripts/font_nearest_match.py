#!/usr/bin/env python3
"""Host-side nearest-match check for the hand-drawn 16x32 ASCII face.

For every hand-drawn 16x32 glyph (printable ASCII 0x20-0x7E) the glyph is
downsampled to 8x16: each 2x2 block becomes one ink pixel when 2 or more of
its 4 pixels are ink, otherwise one blank pixel. The 8x16 bitmap is then
compared by Hamming distance (over all 128 cell pixels) with every 8x16
glyph in printable ASCII. The nearest match must be the same character, and
it must beat the second-nearest character by at least MIN_MARGIN pixels.

MIN_MARGIN is 1: some 8x16 pairs differ by only one pixel (for example
`!` vs `|`, `,` vs `.`, `:` vs `;`), so a margin of 1 is the strongest
uniform minimum the 8x16 face can support. A tie at distance 0 or any other
distance has margin 0 and fails.

Tie handling: when two characters have the same distance and one is the
glyph being checked, the other character is listed first so the failure
names the nearest look-alike. For example, the round-2 16x32 `a` downsample
ties with `e` at 14 pixels (`e` listed first, `a` second, `o` third, margin
0), and the round-1 16x32 `a` ties with `o` at 12 pixels (`o` first, `a`
second, `q` third, margin 0). The fixed 16x32 `a` downsample matches the
8x16 `a` exactly (distance 0; next nearest `e` at 4, margin 4).

Exit status: 0 pass, 1 failure or validation error, 2 usage error.
Usage: python scripts/font_nearest_match.py [--source PATH]
       [--high-source PATH] [--glyph CHAR ...]
"""

from __future__ import annotations

import argparse
import os
import sys
from typing import Iterable

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import font_asset as fa  # noqa: E402

MIN_MARGIN = 1
ASCII = range(0x20, 0x7F)


def downsample(rows: list[str]) -> list[str]:
    """Downsample 16x32 rows to 8x16: 2x2 block ink when >= 2 pixels are ink."""
    out: list[str] = []
    for block_y in range(fa.CELL_H):
        row_chars: list[str] = []
        for block_x in range(fa.CELL_W):
            ink = 0
            for dy in range(fa.HI_SCALE):
                for dx in range(fa.HI_SCALE):
                    if rows[block_y * fa.HI_SCALE + dy][block_x * fa.HI_SCALE + dx] == "#":
                        ink += 1
            row_chars.append("#" if ink >= 2 else ".")
        out.append("".join(row_chars))
    return out


def hamming(left: list[str], right: list[str]) -> int:
    """Count pixel positions whose ink state differs between two bitmaps."""
    return sum(
        (a == "#") != (b == "#")
        for left_row, right_row in zip(left, right)
        for a, b in zip(left_row, right_row)
    )


def char_label(char: str) -> str:
    return f"U+{ord(char):04X} {char!r}"


def nearest_matches(
    bitmap: list[str], low: dict[int, list[str]], self_char: str
) -> list[tuple[int, str]]:
    """Return every printable-ASCII glyph sorted by distance, then character.

    On a distance tie the checked character is placed after other characters
    so a tie is reported with the look-alike as nearest.
    """
    matches = [
        (hamming(bitmap, low[code]), chr(code)) for code in ASCII
    ]
    matches.sort(key=lambda item: (item[0], item[1] == self_char, item[1]))
    return matches


def check_glyph(
    char: str, low: dict[int, list[str]], high: dict[int, list[str]]
) -> tuple[bool, str]:
    """Check one 16x32 glyph; return (passed, failure_message_if_failed)."""
    code = ord(char)
    downsampled = downsample(high[code])
    matches = nearest_matches(downsampled, low, char)
    nearest_distance, nearest_char = matches[0]
    second_distance, second_char = matches[1]
    margin = second_distance - nearest_distance
    if nearest_char == char and margin >= MIN_MARGIN:
        return True, ""
    third_distance, third_char = matches[2]
    message = (
        f"{char_label(char)}: nearest three "
        f"{char_label(nearest_char)}={nearest_distance}, "
        f"{char_label(second_char)}={second_distance}, "
        f"{char_label(third_char)}={third_distance}; "
        f"margin {margin} < required {MIN_MARGIN}"
    )
    return False, message


def parse_glyph_args(glyphs: Iterable[str]) -> list[str]:
    out: list[str] = []
    for value in glyphs:
        if len(value) != 1 or not (0x20 <= ord(value) <= 0x7E):
            raise ValueError(f"glyph must be one printable ASCII character: {value!r}")
        out.append(value)
    return out


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--source", default="fonts/console/forgeframe-console.txt")
    parser.add_argument("--high-source", default=fa.HIGH_SOURCE_DEFAULT)
    parser.add_argument(
        "--glyph",
        action="append",
        default=[],
        metavar="CHAR",
        help="check only this printable ASCII character (repeatable)",
    )
    args = parser.parse_args()

    try:
        selected = parse_glyph_args(args.glyph)
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    if not selected:
        selected = [chr(code) for code in ASCII]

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

    print(
        f"font nearest-match check: source={args.source} "
        f"high-source={args.high_source} minimum-margin={MIN_MARGIN}"
    )
    failures: list[str] = []
    for char in selected:
        passed, message = check_glyph(char, low, high)
        if not passed:
            failures.append(message)
            print(f"NEAREST-MATCH CHECK FAIL: {message}")

    checked_label = "glyph" if len(selected) == 1 else "glyphs"
    print(
        f"16x32: {len(selected)} {checked_label} checked against {len(list(ASCII))} "
        f"printable 8x16 glyphs, {len(failures)} failed"
    )
    if failures:
        failed_label = "glyph" if len(failures) == 1 else "glyphs"
        print(
            f"nearest-match check: FAIL ({len(failures)} {failed_label}, "
            f"minimum margin {MIN_MARGIN})",
            file=sys.stderr,
        )
        return 1
    print(
        f"nearest-match check: PASS ({len(selected)} hand-drawn 16x32 "
        f"{checked_label}; nearest 8x16 match is the same character, "
        f"margin >= {MIN_MARGIN})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
