#!/usr/bin/env python3
"""Check the Forgeframe icon set: blob, fixtures, sources, sheet and contrast.

This is the host-side reference check for the FFICON1 format. It contains an
independent strict decoder that follows the parser rules in
docs/specs/icons.md, rejects every malformed fixture with its expected reason,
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
import struct
import sys
import tempfile

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SCRIPT_DIR)
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)
import icon_asset  # noqa: E402
import icon_nearest_match  # noqa: E402
import logo_asset  # noqa: E402

MAGIC = b"FFICON1\x00"
VERSION = 1
SIZES = (16, 24, 32, 48)
SIZE_COUNT = 4
THEME_COUNT = 3
VARIANT_COUNT = 2
HEADER_BYTES = 20
THEME_BYTES = 8
SIZE_BYTES = 4
GLYPH_BYTES = 12
MAX_ICONS = 64


class BlobError(Exception):
    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


def decode_icon_blob(data: bytes) -> dict:
    """Strict FFICON1 decoder. Raises BlobError(reason) on the first bad byte."""
    if len(data) < HEADER_BYTES:
        raise BlobError("short-header")
    if data[:8] != MAGIC:
        raise BlobError("bad-magic")
    version, icon_count, size_count, theme_count, variant_count, reserved, glyph_count, total_bytes = (
        struct.unpack_from("<BBBBBBHI", data, 8)
    )
    if version != VERSION:
        raise BlobError("bad-version")
    if icon_count == 0 or icon_count > MAX_ICONS:
        raise BlobError("bad-icon-count")
    if size_count != SIZE_COUNT:
        raise BlobError("bad-size-count")
    if theme_count != THEME_COUNT:
        raise BlobError("bad-theme-count")
    if variant_count != VARIANT_COUNT:
        raise BlobError("bad-variant-count")
    if reserved != 0:
        raise BlobError("bad-reserved")
    if glyph_count != icon_count * size_count * variant_count:
        raise BlobError("bad-glyph-count")
    if total_bytes != len(data):
        raise BlobError("bad-total-bytes")
    themes_offset = HEADER_BYTES
    sizes_offset = themes_offset + theme_count * THEME_BYTES
    table_offset = sizes_offset + size_count * SIZE_BYTES
    body_offset = table_offset + glyph_count * GLYPH_BYTES
    if body_offset > len(data):
        raise BlobError("truncated")

    themes = []
    for index in range(theme_count):
        ink, variant, r1, r2 = struct.unpack_from("<IBBH", data, themes_offset + index * THEME_BYTES)
        if ink & 0xFF000000:
            raise BlobError("bad-theme-ink")
        if variant >= variant_count:
            raise BlobError("bad-theme-variant")
        if r1 != 0 or r2 != 0:
            raise BlobError("bad-theme-reserved")
        themes.append((ink, variant))

    sizes = []
    for index in range(size_count):
        size, size_reserved = struct.unpack_from("<HH", data, sizes_offset + index * SIZE_BYTES)
        if size not in SIZES:
            raise BlobError("bad-size-value")
        if size_reserved != 0:
            raise BlobError("bad-size-reserved")
        sizes.append(size)
    if tuple(sizes) != SIZES:
        raise BlobError("bad-size-order")

    entries = []
    expected_offset = body_offset
    for index in range(glyph_count):
        icon_id, size_index, variant, glyph_reserved, offset, length = struct.unpack_from(
            "<BBBBII", data, table_offset + index * GLYPH_BYTES
        )
        if icon_id >= icon_count:
            raise BlobError("bad-glyph-id")
        if size_index >= size_count:
            raise BlobError("bad-glyph-size")
        if variant >= variant_count:
            raise BlobError("bad-glyph-variant")
        if glyph_reserved != 0:
            raise BlobError("bad-glyph-reserved")
        expected_icon = index // (size_count * variant_count)
        expected_size = (index // variant_count) % size_count
        expected_variant = index % variant_count
        if (icon_id, size_index, variant) != (expected_icon, expected_size, expected_variant):
            raise BlobError("bad-glyph-order")
        if length < 2:
            raise BlobError("bad-stream-length")
        if offset != expected_offset:
            raise BlobError("bad-stream-offset")
        if offset + length > len(data):
            raise BlobError("bad-stream-length")
        entries.append((icon_id, size_index, variant, offset, length))
        expected_offset += length
    if expected_offset != len(data):
        raise BlobError("trailing-data")

    glyphs: dict[tuple[int, int, int], list[int]] = {}
    for icon_id, size_index, variant, offset, length in entries:
        size = sizes[size_index]
        pixel_count = size * size
        stream = data[offset : offset + length]
        pixels: list[int] = []
        position = 0
        while position < length:
            count = stream[position]
            if count == 0:
                raise BlobError("bad-run-count")
            if count == 255:
                if position + 4 > length:
                    raise BlobError("truncated-run")
                count = struct.unpack_from("<H", stream, position + 1)[0]
                if count < 255:
                    raise BlobError("bad-run-count")
                alpha = stream[position + 3]
                position += 4
            else:
                if position + 2 > length:
                    raise BlobError("truncated-run")
                alpha = stream[position + 1]
                position += 2
            if alpha > 15:
                raise BlobError("bad-alpha")
            if len(pixels) + count > pixel_count:
                raise BlobError("run-past-end")
            pixels.extend([alpha] * count)
        if len(pixels) != pixel_count:
            raise BlobError("short-stream")
        if pixels.count(0) == pixel_count:
            raise BlobError("empty-glyph")
        glyphs[(icon_id, size_index, variant)] = pixels
    return {
        "icon_count": icon_count,
        "sizes": sizes,
        "themes": themes,
        "glyphs": glyphs,
        "stream_bytes": len(data) - body_offset,
    }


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

    # 9. Start options: option A is the current default, and the options sheet matches.
    expected_options = ["option-a.svg", "option-b.svg", "option-c.svg"]
    try:
        option_files = sorted(f for f in os.listdir(args.start_options_src) if f.endswith(".svg"))
    except OSError as error:
        return fail(f"cannot read start options: {error}")
    if option_files != expected_options:
        return fail(f"start options are {option_files}, expected {expected_options}")
    try:
        with open(os.path.join(args.start_options_src, "option-a.svg"), "rb") as handle:
            option_a = handle.read()
        with open(os.path.join(args.src, "start.svg"), "rb") as handle:
            start_svg = handle.read()
        other_options = {}
        for other in ("option-b.svg", "option-c.svg"):
            with open(os.path.join(args.start_options_src, other), "rb") as handle:
                other_options[other] = handle.read()
    except OSError as error:
        return fail(f"cannot read start option source: {error}")
    if option_a != start_svg:
        return fail("start-options/option-a.svg differs from src/start.svg (option A must be the current default)")
    for other, data in other_options.items():
        if data == option_a:
            return fail(f"start-options/{other} is identical to option-a.svg")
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

    # 11. Negative controls: the SVG source validator must reject bad sources.
    negative_cases = {
        "bad-viewbox": ("start.svg", lambda text: text.replace('viewBox="0 0 24 24"', 'viewBox="0 0 32 32"')),
        "script-element": ("start.svg", lambda text: text.replace("</svg>", "<script>alert(1)</script></svg>")),
        "desc-script": ("start.svg", lambda text: text.replace("</desc>", "<script>x</script></desc>")),
        "stroke-attribute": ("start.svg", lambda text: text.replace('fill="currentColor"', 'stroke="currentColor"', 1)),
        "out-of-viewbox": ("start.svg", lambda text: text.replace('d="M12,7.8 L16.2,12 L12,16.2 L7.8,12 Z"', 'd="M12,7.8 L30,12 L12,16.2 L7.8,12 Z"')),
        "bad-path": ("start.svg", lambda text: text.replace('d="M12,7.8 L16.2,12 L12,16.2 L7.8,12 Z"', 'd="M12,7.8 L16.2,12 Q12 Z"')),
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
