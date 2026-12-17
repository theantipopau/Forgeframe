#!/usr/bin/env python3
"""Check the Forgeframe icon set: blob, fixtures, sources, sheet and contrast.

This is the host-side reference check for the FFICON1 format. It uses the
shared strict decoder in scripts/icon_blob.py, which follows the parser rules
in docs/specs/icons.md, rejects every malformed fixture with its expected reason,
accepts the valid blob, compares the decoded glyphs with a fresh render of the
SVG sources, checks the high-contrast opacity rule, checks the 16 px
nearest-match margin, checks theme ink contrast against docs/specs/tokens.md,
checks the sheet and Start options sheet pixels match fresh renders, checks
the icon table in docs/specs/icons.md, and proves the SVG source validator
rejects bad sources.

Python standard library only. Exit status 0 pass, 1 fail.
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import sys
import tempfile

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SCRIPT_DIR)
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)
import icon_asset  # noqa: E402
import icon_nearest_match  # noqa: E402
import logo_asset  # noqa: E402
from icon_blob import (  # noqa: E402
    GLYPH_BYTES,
    HEADER_BYTES,
    MAGIC,
    MAX_ICONS,
    SIZE_BYTES,
    SIZE_COUNT,
    SIZES,
    THEME_BYTES,
    THEME_COUNT,
    VARIANT_COUNT,
    VERSION,
    BlobError,
    decode_icon_blob,
)


def _relative_luminance(rgb: int) -> float:
    channels = []
    for shift in (16, 8, 0):
        value = ((rgb >> shift) & 0xFF) / 255.0
        channels.append(value / 12.92 if value <= 0.04045 else ((value + 0.055) / 1.055) ** 2.4)
    return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]


def contrast_ratio(a: int, b: int) -> float:
    la, lb = _relative_luminance(a), _relative_luminance(b)
    lighter, darker = max(la, lb), min(la, lb)
    return (lighter + 0.05) / (darker + 0.05)


def parse_token_colours(tokens_path: str) -> dict[str, tuple[int, int, int]]:
    """Read colour token rows from docs/specs/tokens.md: name -> (dark, light, hc)."""
    tokens: dict[str, tuple[int, int, int]] = {}
    row_re = re.compile(
        r"^\|\s*`(color_[a-z_]+)`\s*\|\s*`#([0-9a-fA-F]{6})`\s*\|\s*`#([0-9a-fA-F]{6})`\s*\|\s*`#([0-9a-fA-F]{6})`\s*\|"
    )
    with open(tokens_path, "r", encoding="utf-8") as handle:
        for line in handle:
            match = row_re.match(line)
            if match:
                tokens[match.group(1)] = tuple(int(match.group(i), 16) for i in (2, 3, 4))
    return tokens


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--src", default=os.path.join(ROOT, "assets/icons/src"))
    parser.add_argument("--blob", default=os.path.join(ROOT, "assets/icons/forgeframe-icons.bin"))
    parser.add_argument("--fixtures", default=os.path.join(ROOT, "assets/icons/fixtures"))
    parser.add_argument("--sheet", default=os.path.join(ROOT, "assets/icons/sheet.png"))
    parser.add_argument("--start-options", default=os.path.join(ROOT, "assets/icons/start_options.png"))
    parser.add_argument("--start-options-src", default=os.path.join(ROOT, "assets/icons/start-options"))
    parser.add_argument("--tokens", default=os.path.join(ROOT, "docs/specs/tokens.md"))
    parser.add_argument("--docs", default=os.path.join(ROOT, "docs/specs/icons.md"))
    args = parser.parse_args()

    def fail(message: str) -> int:
        print(f"ICONS CHECK: FAIL ({message})")
        return 1

    try:
        with open(args.blob, "rb") as handle:
            blob = handle.read()
    except OSError as error:
        return fail(f"cannot read blob: {error}")

    # 1. Valid blob must decode.
    try:
        decoded = decode_icon_blob(blob)
    except BlobError as error:
        return fail(f"valid blob rejected: {error.reason}")
    if decoded["icon_count"] != len(icon_asset.ICONS):
        return fail(f"icon count {decoded['icon_count']} != {len(icon_asset.ICONS)}")
    if decoded["sizes"] != list(SIZES):
        return fail(f"sizes {decoded['sizes']} != {list(SIZES)}")

    # 2. Every malformed fixture must be rejected with its expected reason.
    manifest_path = os.path.join(args.fixtures, "manifest.txt")
    try:
        with open(manifest_path, "r", encoding="utf-8") as handle:
            lines = [line.strip() for line in handle if line.strip() and not line.startswith("#")]
    except OSError as error:
        return fail(f"cannot read fixture manifest: {error}")
    listed = set()
    fixture_count = 0
    for line in lines:
        parts = [part.strip() for part in line.split("|")]
        if len(parts) != 3:
            return fail(f"bad fixture manifest line: {line!r}")
        name, expected, _note = parts
        listed.add(name)
        fixture_count += 1
        path = os.path.join(args.fixtures, name)
        try:
            with open(path, "rb") as handle:
                data = handle.read()
        except OSError as error:
            return fail(f"missing fixture {name}: {error}")
        try:
            decode_icon_blob(data)
        except BlobError as error:
            if error.reason != expected:
                return fail(f"fixture {name}: got reason {error.reason}, expected {expected}")
        else:
            return fail(f"fixture {name}: accepted malformed blob")
    on_disk = sorted(f for f in os.listdir(args.fixtures) if f.endswith(".bin"))
    if sorted(listed) != on_disk:
        return fail("fixture manifest does not match fixture files on disk")
    if fixture_count != 33:
        return fail(f"expected 33 malformed fixtures, found {fixture_count}")

    # 3. Theme inks match tokens.md color_text and meet contrast on color_surface.
    try:
        tokens = parse_token_colours(args.tokens)
    except OSError as error:
        return fail(f"cannot read tokens: {error}")
    for required in ("color_text", "color_surface", "color_surface_alt", "color_border", "color_text_muted"):
        if required not in tokens:
            return fail(f"tokens.md is missing {required}")
    expected_inks = tokens["color_text"]
    surfaces = tokens["color_surface"]
    contrasts = []
    for index, (ink, variant) in enumerate(decoded["themes"]):
        if ink != expected_inks[index]:
            return fail(f"theme {index} ink #{ink:06X} != color_text #{expected_inks[index]:06X}")
        ratio = contrast_ratio(ink, surfaces[index])
        if ratio < 4.5:
            return fail(f"theme {index} ink contrast {ratio:.2f} < 4.5")
        contrasts.append(ratio)
    if [variant for _ink, variant in decoded["themes"]] != [0, 0, 1]:
        return fail("theme variants are not [normal, normal, high-contrast]")

    # 4. Decoded glyphs must equal a fresh render of the SVG sources.
    try:
        glyphs = icon_asset.build_glyphs(args.src)
        fresh_blob = icon_asset.build_blob(glyphs, expected_inks)
    except icon_asset.IconError as error:
        return fail(f"source error: {error}")
    if fresh_blob != blob:
        return fail("committed blob differs from a fresh compile of the SVG sources")
    for glyph in glyphs:
        key = (glyph["icon_id"], glyph["size_index"], glyph["variant"])
        if decoded["glyphs"].get(key) != glyph["pixels"]:
            return fail(f"decoded glyph {key} differs from the SVG render")

    # 5. High-contrast masks are opaque; normal masks carry antialiasing.
    partial_normal = 0
    for (icon_id, size_index, variant), pixels in decoded["glyphs"].items():
        if variant == 1:
            if any(alpha not in (0, 15) for alpha in pixels):
                return fail(f"high-contrast glyph ({icon_id},{size_index}) has partial alpha")
        else:
            partial_normal += sum(1 for alpha in pixels if 0 < alpha < 15)
    if partial_normal == 0:
        return fail("normal glyphs have no antialiased pixels")

    # 6. 24 px glyphs keep a clear 1 px border inside the icon box.
    for icon_id in range(decoded["icon_count"]):
        pixels = decoded["glyphs"][(icon_id, 1, 0)]
        size = 24
        for index in range(size):
            if (
                pixels[index] != 0
                or pixels[(size - 1) * size + index] != 0
                or pixels[index * size] != 0
                or pixels[index * size + size - 1] != 0
            ):
                return fail(f"icon {icon_id} touches the 24 px icon box edge")

    # 7. Every 16 px icon must be nearest to itself by the documented margin.
    icon_names = [name for name, _desc in icon_asset.ICONS]
    nearest_results, nearest_failures = icon_nearest_match.check_glyphs(decoded["glyphs"], icon_names)
    if nearest_failures:
        return fail(f"16 px nearest-match: {nearest_failures[0]}")
    min_margin_hc = min(result["margin_hc"] for result in nearest_results)
    min_margin_normal = min(result["margin_normal"] for result in nearest_results)

    # 8. The committed sheet must match a fresh render of the blob, pixel for pixel.
    try:
        sheet_w, sheet_h, sheet_pixels = logo_asset.read_png_rgba(args.sheet)
    except (OSError, ValueError) as error:
        return fail(f"cannot read sheet: {error}")
    with tempfile.TemporaryDirectory() as tmp:
        fresh_sheet = os.path.join(tmp, "sheet.png")
        try:
            fresh_size = icon_asset.render_sheet(blob, fresh_sheet, tokens)
            fresh_w, fresh_h, fresh_pixels = logo_asset.read_png_rgba(fresh_sheet)
        except (OSError, ValueError, icon_asset.IconError) as error:
            return fail(f"sheet render failed: {error}")
    if (sheet_w, sheet_h) != fresh_size or (fresh_w, fresh_h) != fresh_size:
        return fail("sheet dimensions do not match the render")
    if sheet_pixels != fresh_pixels:
        return fail("committed sheet pixels differ from a fresh render of the blob")

    # 9. Start options: the current option is the default, and the options sheet matches.
    expected_options = ["option-a.svg", "option-b.svg", "option-c.svg"]
    current_option = icon_asset.CURRENT_START_OPTION + ".svg"
    try:
        option_files = sorted(f for f in os.listdir(args.start_options_src) if f.endswith(".svg"))
    except OSError as error:
        return fail(f"cannot read start options: {error}")
    if option_files != expected_options:
        return fail(f"start options are {option_files}, expected {expected_options}")
    try:
        option_data = {}
        for name in expected_options:
            with open(os.path.join(args.start_options_src, name), "rb") as handle:
                option_data[name] = handle.read()
        with open(os.path.join(args.src, "start.svg"), "rb") as handle:
            start_svg = handle.read()
    except OSError as error:
        return fail(f"cannot read start option source: {error}")
    option_names = sorted(option_data)
    for index, left in enumerate(option_names):
        for right in option_names[index + 1 :]:
            if option_data[left] == option_data[right]:
                return fail(f"start-options/{left} is identical to {right}")
    if option_data[current_option] != start_svg:
        return fail(f"start-options/{current_option} differs from src/start.svg (option {current_option[7].upper()} must be the current default)")
    try:
        options_w, options_h, options_pixels = logo_asset.read_png_rgba(args.start_options)
    except (OSError, ValueError) as error:
        return fail(f"cannot read start options sheet: {error}")
    with tempfile.TemporaryDirectory() as tmp:
        fresh_options = os.path.join(tmp, "start_options.png")
        try:
            fresh_options_size = icon_asset.render_start_options(fresh_options, tokens, args.start_options_src)
            fresh_ow, fresh_oh, fresh_options_pixels = logo_asset.read_png_rgba(fresh_options)
        except (OSError, ValueError, icon_asset.IconError) as error:
            return fail(f"start options render failed: {error}")
    if (options_w, options_h) != fresh_options_size or (fresh_ow, fresh_oh) != fresh_options_size:
        return fail("start options sheet dimensions do not match the render")
    if options_pixels != fresh_options_pixels:
        return fail("committed start options sheet pixels differ from a fresh render")

    # 10. The icon table in docs/specs/icons.md must match the compiler metadata.
    try:
        with open(args.docs, "r", encoding="utf-8") as handle:
            docs_text = handle.read()
    except OSError as error:
        return fail(f"cannot read docs: {error}")
    row_re = re.compile(
        r"^\|\s*(\d+)\s*\|\s*`([a-z0-9-]+)`\s*\|\s*`([a-z0-9-]+\.svg)`\s*\|\s*([^|]+?)\s*\|"
    )
    doc_rows = []
    for line in docs_text.splitlines():
        match = row_re.match(line)
        if match:
            doc_rows.append((match.group(1), match.group(2), match.group(3), match.group(4)))
    expected_rows = [
        (str(icon_id), name, name + ".svg", desc) for icon_id, (name, desc) in enumerate(icon_asset.ICONS)
    ]
    if doc_rows != expected_rows:
        return fail("docs/specs/icons.md icon table differs from the compiler metadata")
    option_row_re = re.compile(
        r"^\|\s*([A-C])\s*\|\s*`(option-[a-c]\.svg)`\s*\|\s*([^|]+?)\s*\|\s*([^|]+?)\s*\|$"
    )
    doc_option_rows = []
    for line in docs_text.splitlines():
        match = option_row_re.match(line)
        if match:
            doc_option_rows.append((match.group(1), match.group(2), match.group(4)))
    expected_option_rows = []
    for index, (name, _title, _desc) in enumerate(icon_asset.START_OPTIONS):
        status = "Current default (`src/start.svg`, blob ID 0)" if name == icon_asset.CURRENT_START_OPTION else "Alternative"
        expected_option_rows.append((chr(ord("A") + index), name + ".svg", status))
    if doc_option_rows != expected_option_rows:
        return fail("docs/specs/icons.md Start options table differs from the compiler metadata")

    # 11. Negative controls: the SVG source validator must reject bad sources.
    negative_cases = {
        "bad-viewbox": ("start.svg", lambda text: text.replace('viewBox="0 0 24 24"', 'viewBox="0 0 32 32"')),
        "script-element": ("start.svg", lambda text: text.replace("</svg>", "<script>alert(1)</script></svg>")),
        "desc-script": ("start.svg", lambda text: text.replace("</desc>", "<script>x</script></desc>")),
        "stroke-attribute": ("start.svg", lambda text: text.replace('fill="currentColor"', 'stroke="currentColor"', 1)),
        "out-of-viewbox": ("start.svg", lambda text: text.replace('d="M15.4,10.6 L19.8,15 L15.4,19.4 L11,15 Z"', 'd="M15.4,10.6 L30,15 L15.4,19.4 L11,15 Z"')),
        "bad-path": ("start.svg", lambda text: text.replace('d="M15.4,10.6 L19.8,15 L15.4,19.4 L11,15 Z"', 'd="M15.4,10.6 L19.8,15 Q15 Z"')),
    }
    for case, (filename, mutate) in negative_cases.items():
        with tempfile.TemporaryDirectory() as tmp:
            src_copy = os.path.join(tmp, "src")
            shutil.copytree(args.src, src_copy)
            target = os.path.join(src_copy, filename)
            with open(target, "r", encoding="utf-8") as handle:
                text = handle.read()
            mutated = mutate(text)
            if mutated == text:
                return fail(f"negative control {case} did not change the source")
            with open(target, "w", encoding="utf-8", newline="\n") as handle:
                handle.write(mutated)
            try:
                icon_asset.build_glyphs(src_copy)
            except icon_asset.IconError:
                pass
            else:
                return fail(f"negative control {case} was accepted")
    with tempfile.TemporaryDirectory() as tmp:
        src_copy = os.path.join(tmp, "src")
        shutil.copytree(args.src, src_copy)
        os.remove(os.path.join(src_copy, "folder.svg"))
        try:
            icon_asset.build_glyphs(src_copy)
        except icon_asset.IconError:
            pass
        else:
            return fail("negative control missing-icon was accepted")

    print(
        f"ICONS CHECK: PASS (icons={decoded['icon_count']} glyphs={len(decoded['glyphs'])} "
        f"fixtures={fixture_count} rejected blob={len(blob)} bytes streams={decoded['stream_bytes']} "
        f"sheet={sheet_w}x{sheet_h} start-options={options_w}x{options_h} "
        f"margin-hc={min_margin_hc}/{icon_nearest_match.MIN_MARGIN_HC} "
        f"margin-normal={min_margin_normal}/{icon_nearest_match.MIN_MARGIN_NORMAL} "
        f"contrast={contrasts[0]:.2f}/{contrasts[1]:.2f}/{contrasts[2]:.2f} "
        f"negative-controls={len(negative_cases) + 1})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
