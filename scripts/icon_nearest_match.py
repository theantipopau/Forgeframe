#!/usr/bin/env python3
"""Host-side 16 px nearest-match check for the Forgeframe icon set.

For every icon, the 16 px mask is compared with every other icon's 16 px mask.
Two distances are checked:

* High-contrast mask (binary, alpha 0 or 15): Hamming distance over all 256
  pixels (the count of pixels where one icon has ink and the other does not).
* Normal mask (4-bit alpha 0..15): L1 distance over all 256 pixels (the sum
  of |a - b|, range 0..3840).

Each icon must be closer to itself (distance 0) than to any other icon by at
least MIN_MARGIN_HC pixels on the high-contrast mask and at least
MIN_MARGIN_NORMAL alpha units on the normal mask. The margin is the distance
to the nearest other icon minus the distance to itself (0), so the check
requires every icon's nearest other icon to be at least that far away. A
duplicate icon (distance 0) fails.

The margins are 16 px and 200 alpha units. The current set has a minimum
high-contrast margin of 20 pixels (editor vs document) and a minimum normal
margin of 250 alpha units (editor vs document), so both have headroom.

Tie handling: when two other icons have the same distance, the lower icon ID
is listed first. A tie between two other icons only changes which look-alike
is named, not the pass/fail result.

Exit status: 0 pass, 1 failure or validation error, 2 usage error.
Usage: python scripts/icon_nearest_match.py [--blob PATH] [--icon NAME ...]
"""

from __future__ import annotations

import argparse
import os
import sys
from typing import Iterable

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SCRIPT_DIR)
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)
import icon_asset  # noqa: E402
import icon_blob  # noqa: E402

MIN_MARGIN_HC = 16
MIN_MARGIN_NORMAL = 200
SIZE_INDEX_16 = 0


def hamming(left: list[int], right: list[int]) -> int:
    """Count 16 px pixels whose ink state differs (alpha > 0 vs alpha == 0)."""
    return sum(1 for a, b in zip(left, right) if (a > 0) != (b > 0))


def l1(left: list[int], right: list[int]) -> int:
    """Sum the absolute 4-bit alpha differences over all 16 px pixels."""
    return sum(abs(a - b) for a, b in zip(left, right))


def nearest_matches(
    pixels: list[int], others: dict[int, list[int]], self_id: int, distance
) -> list[tuple[int, int]]:
    """Return every other icon sorted by (distance, icon_id)."""
    matches = [(distance(pixels, other_pixels), other_id) for other_id, other_pixels in others.items() if other_id != self_id]
    matches.sort(key=lambda item: (item[0], item[1]))
    return matches


def check_glyphs(
    glyphs: dict[tuple[int, int, int], list[int]],
    names: list[str],
    min_margin_hc: int = MIN_MARGIN_HC,
    min_margin_normal: int = MIN_MARGIN_NORMAL,
) -> tuple[list[dict], list[str]]:
    """Check every 16 px icon against all others.

    glyphs maps (icon_id, size_index, variant) to pixels, as returned by
    icon_blob.decode_icon_blob. Returns (results, failures); each result has
    icon_id, name, hc (distance, other_id), normal (distance, other_id),
    margin_hc, margin_normal and passed.
    """
    hc_by_id = {icon_id: glyphs[(icon_id, SIZE_INDEX_16, 1)] for icon_id in range(len(names))}
    normal_by_id = {icon_id: glyphs[(icon_id, SIZE_INDEX_16, 0)] for icon_id in range(len(names))}
    results: list[dict] = []
    failures: list[str] = []
    for icon_id, name in enumerate(names):
        hc_matches = nearest_matches(hc_by_id[icon_id], hc_by_id, icon_id, hamming)
        normal_matches = nearest_matches(normal_by_id[icon_id], normal_by_id, icon_id, l1)
        hc_distance, hc_other = hc_matches[0]
        normal_distance, normal_other = normal_matches[0]
        margin_hc = hc_distance
        margin_normal = normal_distance
        passed = margin_hc >= min_margin_hc and margin_normal >= min_margin_normal
        message = ""
        if not passed:
            message = (
                f"{name} (id {icon_id}): nearest high-contrast {names[hc_other]} (id {hc_other}) "
                f"= {hc_distance} px, margin {margin_hc} < required {min_margin_hc}; "
                f"nearest normal {names[normal_other]} (id {normal_other}) "
                f"= {normal_distance} alpha units, margin {margin_normal} < required {min_margin_normal}"
            )
            failures.append(message)
        results.append(
            {
                "icon_id": icon_id,
                "name": name,
                "hc": (hc_distance, hc_other),
                "normal": (normal_distance, normal_other),
                "margin_hc": margin_hc,
                "margin_normal": margin_normal,
                "passed": passed,
                "message": message,
            }
        )
    return results, failures


def parse_icon_args(icons: Iterable[str], names: list[str]) -> list[str]:
    selected: list[str] = []
    for value in icons:
        if value not in names:
            raise ValueError(f"unknown icon name: {value!r}")
        selected.append(value)
    return selected


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--blob", default=os.path.join(ROOT, "assets/icons/forgeframe-icons.bin"))
    parser.add_argument(
        "--icon",
        action="append",
        default=[],
        metavar="NAME",
        help="check only this icon (repeatable)",
    )
    args = parser.parse_args()

    names = [name for name, _desc in icon_asset.ICONS]
    try:
        selected = parse_icon_args(args.icon, names)
    except ValueError as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
    if not selected:
        selected = names

    try:
        with open(args.blob, "rb") as handle:
            blob = handle.read()
    except OSError as error:
        print(f"error: cannot read blob: {error}", file=sys.stderr)
        return 1
    try:
        decoded = icon_blob.decode_icon_blob(blob)
    except icon_blob.BlobError as error:
        print(f"error: invalid blob: {error.reason}", file=sys.stderr)
        return 1
    if decoded["icon_count"] != len(names):
        print(f"error: blob has {decoded['icon_count']} icons, expected {len(names)}", file=sys.stderr)
        return 1

    results, failures = check_glyphs(decoded["glyphs"], names)
    selected_ids = {names.index(name) for name in selected}
    selected_results = [result for result in results if result["icon_id"] in selected_ids]
    selected_failures = [result["message"] for result in selected_results if not result["passed"]]

    blob_label = os.path.relpath(args.blob, ROOT) if os.path.abspath(args.blob).startswith(os.path.abspath(ROOT)) else args.blob
    print(
        f"icon nearest-match check: blob={blob_label} minimum-margin-hc={MIN_MARGIN_HC} "
        f"minimum-margin-normal={MIN_MARGIN_NORMAL}"
    )
    for result in selected_results:
        hc_distance, hc_other = result["hc"]
        normal_distance, normal_other = result["normal"]
        status = "ok" if result["passed"] else "FAIL"
        print(
            f"  {result['icon_id']:02d} {result['name']}: hc {hc_distance:3d} px vs {names[hc_other]} "
            f"(margin {result['margin_hc']:3d}), normal {normal_distance:4d} vs {names[normal_other]} "
            f"(margin {result['margin_normal']:4d}) [{status}]"
        )
    for failure in selected_failures:
        print(f"NEAREST-MATCH CHECK FAIL: {failure}")

    checked_label = "icon" if len(selected_results) == 1 else "icons"
    print(
        f"16 px: {len(selected_results)} {checked_label} checked against {len(names) - 1} other icons, "
        f"{len(selected_failures)} failed"
    )
    if selected_failures:
        print(
            f"nearest-match check: FAIL ({len(selected_failures)} {checked_label}, "
            f"minimum margin {MIN_MARGIN_HC} px high contrast and {MIN_MARGIN_NORMAL} alpha units normal)",
            file=sys.stderr,
        )
        return 1
    closest_hc = min(selected_results, key=lambda result: (result["margin_hc"], result["icon_id"]))
    closest_normal = min(selected_results, key=lambda result: (result["margin_normal"], result["icon_id"]))
    print(
        f"closest high-contrast pair: {closest_hc['name']} vs {names[closest_hc['hc'][1]]} "
        f"= {closest_hc['margin_hc']} px (margin >= {MIN_MARGIN_HC})"
    )
    print(
        f"closest normal pair: {closest_normal['name']} vs {names[closest_normal['normal'][1]]} "
        f"= {closest_normal['margin_normal']} alpha units (margin >= {MIN_MARGIN_NORMAL})"
    )
    print(
        f"nearest-match check: PASS ({len(selected_results)} 16 px {checked_label}; nearest match is the icon "
        f"itself, margin >= {MIN_MARGIN_HC} px high contrast and >= {MIN_MARGIN_NORMAL} alpha units normal)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
