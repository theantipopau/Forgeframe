#!/usr/bin/env python3
"""Build the Forgeframe UI font (FFFONT2) from Inter Regular and SemiBold.

Host-only tools: Pillow and fontTools (approved for asset builds; see
docs/dependencies.md). Nothing from this script runs inside Forgeframe.

Sources:
  fonts/ui/Inter-Regular.ttf   Inter 4.1 Regular (OFL-1.1)
  fonts/ui/Inter-SemiBold.ttf  Inter 4.1 SemiBold (OFL-1.1)
  fonts/ui/Inter-LICENSE.txt   upstream licence text

Outputs:
  build/generated/ui_font.fffont  compact FFFONT2 blob
  build/generated/ui_font.txt     manifest
  fonts/ui/fixtures/*.fffont      malformed fixtures + manifest.txt
  fonts/ui/specimen.png           type specimen (every size, both weights,
                                  light and dark)

FFFONT2 layout (all integers little-endian; offsets are bytes):
  File header (64 bytes):
    0  magic[8] = "FFFONT2\\0"; 8 version u8 = 2; 9 flags u8 = 0
    10 header_bytes u16 = 64; 12 atlas_count u16; 14 glyph_count u16
    16 fallback_index u16; 18 style_count u16; 20 size_count u16
    22 reserved u16 = 0; 24 total_bytes u32
    28 code_table_offset u32; 32 code_table_bytes u32
    36 style_table_offset u32; 40 style_table_bytes u32
    44 size_table_offset u32; 48 size_table_bytes u32
    52 atlas_table_offset u32; 56 atlas_table_bytes u32
    60 reserved u32 = 0
  Code table: glyph_count sorted u32 code points (ASCII + Latin-1 + U+FFFD).
  Style table: style_count * 8 bytes: weight u16, flags u16, reserved u32.
  Size table: size_count * 4 bytes: pixel_size u16, reserved u16.
  Atlas table: atlas_count * 12 bytes: atlas_offset u32, atlas_bytes u32,
    reserved u32. Atlas order is size-major: size_index * style_count + style.
  Atlas block (40-byte header then tables):
    0  magic[4] = "ATL2"; 4 ascent i16; 6 descent i16; 8 line_height i16
    10 pixel_size u16; 12 glyph_table_offset u32 (=40)
    16 glyph_table_bytes u32 (= glyph_count * 16)
    20 pixel_data_offset u32; 24 pixel_data_bytes u32
    28 kerning_offset u32; 32 kerning_bytes u32
    36 weight_class u16; 38 reserved u16 = 0
  Glyph descriptor (16 bytes): data_offset u32 (relative to atlas start),
    advance_q u16 (1/4 px), x_offset i16, y_offset i16 (from baseline),
    width u8, height u8, reserved u32 = 0. A blank glyph has width=height=0
    and data_offset=0.
  Pixel data: 8-bit coverage, tight glyph boxes, row-major.
  Kerning entries (6 bytes each): left_index u16, right_index u16,
    delta_q i16 (1/4 px), sorted by left_index*glyph_count+right_index. Only
    pairs with both glyphs in the shipped 192-glyph set and |delta_q| >= 4
    (at least 1 physical pixel at that size) are stored.
"""

from __future__ import annotations

import argparse
import hashlib
import math
import os
import struct
import sys
from dataclasses import dataclass

try:
    from PIL import Image, ImageDraw, ImageFont
    from fontTools.ttLib import TTFont
except ImportError as error:  # pragma: no cover
    raise SystemExit(f"error: host font build needs Pillow and fontTools ({error})")

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MAGIC = b"FFFONT2\x00"
VERSION = 2
HEADER_LEN = 64
ATLAS_HEADER_LEN = 40
GLYPH_DESC_LEN = 16
ATLAS_MAGIC = b"ATL2"
REPLACEMENT = 0xFFFD
SOFT_HYPHEN = 0x00AD
STYLES = ((400, b"Regular"), (600, b"SemiBold"))
# Unique logical sizes in the type ramp: Caption 12, Body/Body Strong 14,
# Subtitle 20, Title 28. Every logical size is stored in both weights.
RAMPS = (12, 14, 20, 28)
DISPLAY_SCALES = (100, 125, 150, 200)
REQUIRED_CODEPOINTS = (
    list(range(0x20, 0x7F)) + list(range(0xA0, 0x100)) + [REPLACEMENT]
)

GAMMA_LINEAR = [round((i / 255.0) ** 2.0 * 255.0) for i in range(256)]
GAMMA_ENCODE = [round(math.sqrt(i / 255.0) * 255.0) for i in range(256)]


class FontBuildError(Exception):
    pass


def scale_px(value: int, percent: int) -> int:
    if value == 0:
        return 0
    scaled = (value * percent + 50) // 100
    return max(1, scaled)


@dataclass
class Glyph:
    code: int
    advance_q: int
    x_offset: int
    y_offset: int
    width: int
    height: int
    coverage: bytes


@dataclass
class Atlas:
    pixel_size: int
    weight: int
    ascent: int
    descent: int
    line_height: int
    glyphs: list[Glyph]
    kerning: list[tuple[int, int, int]]
    data: bytes = b""


def extract_kern_glyphs(font: TTFont) -> list[tuple[set[int], object]]:
    """Return the lookups that belong to GPOS 'kern' features."""
    if "GPOS" not in font:
        return []
    gpos = font["GPOS"].table
    if gpos.FeatureList is None or gpos.LookupList is None:
        return []
    indices: list[int] = []
    for record in gpos.FeatureList.FeatureRecord:
        if record.FeatureTag == "kern":
            for index in record.Feature.LookupListIndex:
                if index not in indices:
                    indices.append(index)
    out: list[tuple[set[int], object]] = []
    for index in indices:
        lookup = gpos.LookupList.Lookup[index]
        for subtable in lookup.SubTable:
            if lookup.LookupType == 9 and hasattr(subtable, "ExtSubTable"):
                subtable = subtable.ExtSubTable
            if getattr(subtable, "Format", None) in (1, 2) and hasattr(
                subtable, "Coverage"
            ):
                out.append((set(subtable.Coverage.glyphs), subtable))
    return out


def lookup_kern(
    kern_tables: list[tuple[set[int], object]], left: str, right: str
) -> int:
    total = 0
    for covered, table in kern_tables:
        if left not in covered:
            continue
        if table.Format == 1:
            try:
                index = table.Coverage.glyphs.index(left)
            except ValueError:
                continue
            if index >= len(table.PairSet):
                continue
            value = 0
            for record in table.PairSet[index].PairValueRecord:
                if record.SecondGlyph == right:
                    value = getattr(record.Value1, "XAdvance", 0) if record.Value1 else 0
                    break
        else:
            c1 = table.ClassDef1.classDefs.get(left, 0)
            c2 = table.ClassDef2.classDefs.get(right, 0)
            if c1 >= len(table.Class1Record):
                continue
            row = table.Class1Record[c1]
            if c2 >= len(row.Class2Record):
                continue
            record = row.Class2Record[c2]
            value = getattr(record.Value1, "XAdvance", 0) if record.Value1 else 0
        total += value
    return total


def render_glyph(
    font: ImageFont.FreeTypeFont,
    code: int,
    ascent: int,
    descent: int,
    px: int,
) -> tuple[int, int, int, int, int, bytes]:
    """Return advance_q, x_offset, y_offset, w, h, coverage for one code."""
    ch = chr(code)
    if code == SOFT_HYPHEN:
        return 0, 0, 0, 0, 0, b""
    if code == REPLACEMENT:
        # Inter 4.1 has no U+FFFD; use the question mark as a visible,
        # safe fallback (the parser still validates fallback_index).
        ch = "?"
    length = font.getlength(ch)
    advance = max(0, int(round(length)))
    pad = max(4, px // 4 + 2)
    width = max(int(math.ceil(length)) + pad * 2, px * 2 + pad * 2, 8)
    height = ascent + descent + pad * 2
    image = Image.new("L", (width, height), 0)
    draw = ImageDraw.Draw(image)
    draw.text((pad, pad + ascent), ch, font=font, fill=255, anchor="ls")
    bbox = image.getbbox()
    if bbox is None:
        return advance * 4, 0, 0, 0, 0, b""
    crop = image.crop(bbox)
    x_offset = bbox[0] - pad
    y_offset = bbox[1] - (pad + ascent)
    coverage = crop.tobytes()
    if crop.width > 127 or crop.height > 127:
        raise FontBuildError(
            f"glyph U+{code:04X} at {px}px is {crop.width}x{crop.height}, over 127"
        )
    if y_offset < -32768 or y_offset > 32767 or x_offset < -32768 or x_offset > 32767:
        raise FontBuildError(f"glyph U+{code:04X} offset out of i16 range")
    return advance * 4, x_offset, y_offset, crop.width, crop.height, coverage


def build_atlas(ttf_path: str, px: int, weight: int) -> Atlas:
    font = ImageFont.truetype(ttf_path, px)
    tt = TTFont(ttf_path)
    try:
        cmap = tt.getBestCmap()
        kern_tables = extract_kern_glyphs(tt)
        units = tt["head"].unitsPerEm
        ascent, descent = font.getmetrics()
        glyphs: list[Glyph] = []
        names: list[str | None] = []
        for code in REQUIRED_CODEPOINTS:
            adv_q, xo, yo, w, h, cov = render_glyph(font, code, ascent, descent, px)
            glyphs.append(Glyph(code, adv_q, xo, yo, w, h, cov))
            if code in (SOFT_HYPHEN, REPLACEMENT):
                names.append(None)
            else:
                names.append(cmap.get(code))
        index_of = {g.code: i for i, g in enumerate(glyphs)}
        kerning: list[tuple[int, int, int]] = []
        # Keep only pairs where both glyphs are in the shipped 192-glyph set
        # (the loop is restricted to REQUIRED_CODEPOINTS) and where the pair
        # changes the advance by at least 1 physical pixel (4 quarter-px) at
        # this size. Sub-pixel kerning is dropped to keep the table compact.
        for li, left_code in enumerate(REQUIRED_CODEPOINTS):
            left_name = names[li]
            if left_name is None:
                continue
            for ri, right_code in enumerate(REQUIRED_CODEPOINTS):
                right_name = names[ri]
                if right_name is None:
                    continue
                units_value = lookup_kern(kern_tables, left_name, right_name)
                if units_value == 0:
                    continue
                delta_q = int(round(units_value * px / units * 4))
                if abs(delta_q) < 4:
                    continue
                kerning.append((li, ri, delta_q))
        kerning.sort(key=lambda row: row[0] * len(glyphs) + row[1])
        return Atlas(px, weight, ascent, descent, ascent + descent, glyphs, kerning)
    finally:
        tt.close()


def pack_atlas(atlas: Atlas) -> bytes:
    glyph_table_len = len(atlas.glyphs) * GLYPH_DESC_LEN
    pixel_offset = ATLAS_HEADER_LEN + glyph_table_len
    pixel = bytearray()
    descriptors = bytearray()
    for glyph in atlas.glyphs:
        if glyph.width and glyph.height:
            if len(glyph.coverage) != glyph.width * glyph.height:
                raise FontBuildError("glyph coverage size mismatch")
            data_offset = pixel_offset + len(pixel)
            pixel += glyph.coverage
        else:
            data_offset = 0
        descriptors += struct.pack(
            "<IHhhBBI",
            data_offset,
            glyph.advance_q,
            glyph.x_offset,
            glyph.y_offset,
            glyph.width,
            glyph.height,
            0,
        )
    kerning_offset = pixel_offset + len(pixel)
    kerning_bytes = bytearray()
    for left, right, delta_q in atlas.kerning:
        kerning_bytes += struct.pack("<HHh", left, right, delta_q)
    assert len(descriptors) == glyph_table_len
    header = ATLAS_MAGIC + struct.pack(
        "<hhhHIIIIIIHH",
        atlas.ascent,
        atlas.descent,
        atlas.line_height,
        atlas.pixel_size,
        ATLAS_HEADER_LEN,
        glyph_table_len,
        pixel_offset,
        len(pixel),
        kerning_offset,
        len(kerning_bytes),
        atlas.weight,
        0,
    )
    assert len(header) == ATLAS_HEADER_LEN, len(header)
    atlas.data = header + bytes(descriptors) + bytes(pixel) + bytes(kerning_bytes)
    return atlas.data


def pack_fffont(sizes: list[int], atlases: list[Atlas]) -> tuple[bytes, dict[str, int]]:
    if len(atlases) != len(sizes) * len(STYLES):
        raise FontBuildError("atlas count does not match sizes * styles")
    code_table = b"".join(struct.pack("<I", code) for code in REQUIRED_CODEPOINTS)
    style_table = b"".join(
        struct.pack("<HHI", weight, 0, 0) for weight, _ in STYLES
    )
    size_table = b"".join(struct.pack("<HH", px, 0) for px in sizes)
    atlas_table_len = len(atlases) * 12
    fixed_end = HEADER_LEN + len(code_table) + len(style_table) + len(size_table) + atlas_table_len
    atlas_offsets: list[tuple[int, int]] = []
    blocks = bytearray()
    cursor = fixed_end
    for atlas in atlases:
        data = pack_atlas(atlas)
        atlas_offsets.append((cursor, len(data)))
        blocks += data
        cursor += len(data)
    total_bytes = cursor
    atlas_table = b"".join(
        struct.pack("<III", offset, length, 0) for offset, length in atlas_offsets
    )
    code_offset = HEADER_LEN
    style_offset = code_offset + len(code_table)
    size_offset = style_offset + len(style_table)
    atlas_table_offset = size_offset + len(size_table)
    assert atlas_table_offset + len(atlas_table) == fixed_end
    header = MAGIC + struct.pack(
        "<BBHHHHHHHIIIIIIIIII",
        VERSION,
        0,
        HEADER_LEN,
        len(atlases),
        len(REQUIRED_CODEPOINTS),
        len(REQUIRED_CODEPOINTS) - 1,
        len(STYLES),
        len(sizes),
        0,
        total_bytes,
        code_offset,
        len(code_table),
        style_offset,
        len(style_table),
        size_offset,
        len(size_table),
        atlas_table_offset,
        len(atlas_table),
        0,
    )
    assert len(header) == HEADER_LEN, len(header)
    blob = header + code_table + style_table + size_table + atlas_table + bytes(blocks)
    assert len(blob) == total_bytes
    stats = {
        "atlas_count": len(atlases),
        "glyph_count": len(REQUIRED_CODEPOINTS),
        "style_count": len(STYLES),
        "size_count": len(sizes),
        "kerning_pairs": sum(len(a.kerning) for a in atlases),
        "pixel_bytes": sum(sum(g.width * g.height for g in a.glyphs) for a in atlases),
    }
    return blob, stats


def build_blob(
    regular_path: str, semibold_path: str
) -> tuple[bytes, list[int], list[Atlas], dict[str, int]]:
    sizes = sorted(
        {scale_px(logical, percent) for logical in RAMPS for percent in DISPLAY_SCALES}
    )
    paths = {400: regular_path, 600: semibold_path}
    atlases: list[Atlas] = []
    for px in sizes:
        for weight, _ in STYLES:
            atlases.append(build_atlas(paths[weight], px, weight))
    blob, stats = pack_fffont(sizes, atlases)
    return blob, sizes, atlases, stats


def build_scale_blobs(
    atlases: list[Atlas],
) -> list[tuple[int, list[int], bytes, dict[str, int]]]:
    """Pack one FFFONT2 blob per display scale from the built atlases."""
    out: list[tuple[int, list[int], bytes, dict[str, int]]] = []
    for percent in DISPLAY_SCALES:
        sizes = sorted({scale_px(logical, percent) for logical in RAMPS})
        scale_atlases = [a for a in atlases if a.pixel_size in sizes]
        blob, stats = pack_fffont(sizes, scale_atlases)
        out.append((percent, sizes, blob, stats))
    return out


def header_fields(blob: bytes) -> dict[str, int]:
    values = struct.unpack_from("<BBHHHHHHHIIIIIIIIII", blob, 8)
    keys = (
        "version",
        "flags",
        "header_bytes",
        "atlas_count",
        "glyph_count",
        "fallback_index",
        "style_count",
        "size_count",
        "reserved",
        "total_bytes",
        "code_offset",
        "code_bytes",
        "style_offset",
        "style_bytes",
        "size_offset",
        "size_bytes",
        "atlas_table_offset",
        "atlas_table_bytes",
        "reserved2",
    )
    return dict(zip(keys, values))


def make_fixtures(blob: bytes, out_dir: str) -> list[tuple[str, str, str]]:
    fields = header_fields(blob)
    atlas_table = fields["atlas_table_offset"]
    a0_off, a0_len, _ = struct.unpack_from("<III", blob, atlas_table)
    a1_off, a1_len, _ = struct.unpack_from("<III", blob, atlas_table + 12)
    glyph_off = a0_off + ATLAS_HEADER_LEN
    kerning_rel, kerning_bytes = struct.unpack_from("<II", blob, a0_off + 28)
    kerning_off = a0_off + kerning_rel
    kerning_count = kerning_bytes // 6

    def mutated(mutate) -> bytes:
        data = bytearray(blob)
        mutate(data)
        return bytes(data)

    specs: list[tuple[str, bytes, str, str]] = []

    def add(name: str, data: bytes, reason: str, note: str) -> None:
        specs.append((name, data, reason, note))

    add("truncated-header", blob[:32], "font2-truncated", "file shorter than 64-byte header")
    add("bad-magic", mutated(lambda d: d.__setitem__(0, d[0] ^ 0xFF)), "font2-bad-magic", "magic byte flipped")
    add("bad-version", mutated(lambda d: d.__setitem__(8, 1)), "font2-bad-version", "version 1 instead of 2")
    add(
        "bad-header-size",
        mutated(lambda d: struct.pack_into("<H", d, 10, 60)),
        "font2-bad-header",
        "header_bytes is 60",
    )
    add(
        "bad-flags",
        mutated(lambda d: struct.pack_into("<B", d, 9, 1)),
        "font2-bad-header",
        "unknown flags bit set",
    )
    add(
        "bad-total-bytes",
        mutated(lambda d: struct.pack_into("<I", d, 24, len(d) + 4)),
        "font2-bad-total",
        "total_bytes does not match file length",
    )
    add("trailing-data", blob + b"\x00", "font2-bad-total", "one trailing byte")
    add(
        "bad-atlas-count",
        mutated(lambda d: struct.pack_into("<H", d, 12, fields["atlas_count"] - 1)),
        "font2-bad-count",
        "atlas_count is not sizes * styles",
    )
    add(
        "bad-codes-order",
        mutated(lambda d: struct.pack_into("<I", d, fields["code_offset"] + 4, 0x41)),
        "font2-bad-codes",
        "code table no longer strictly increasing",
    )
    add(
        "bad-codes-missing",
        mutated(
            lambda d: struct.pack_into(
                "<I", d, fields["code_offset"] + (fields["glyph_count"] - 1) * 4, 0xFFFC
            )
        ),
        "font2-bad-codes",
        "U+FFFD replacement code is missing",
    )
    add(
        "bad-styles",
        mutated(lambda d: struct.pack_into("<H", d, fields["style_offset"], 0)),
        "font2-bad-styles",
        "style weight 0",
    )
    add(
        "bad-styles-reserved",
        mutated(lambda d: struct.pack_into("<I", d, fields["style_offset"] + 4, 1)),
        "font2-bad-styles",
        "style reserved field non-zero",
    )
    add(
        "bad-sizes-order",
        mutated(lambda d: struct.pack_into("<H", d, fields["size_offset"] + 4, struct.unpack_from("<H", d, fields["size_offset"])[0])),
        "font2-bad-sizes",
        "size table is not strictly increasing",
    )
    add(
        "bad-atlas-table",
        mutated(lambda d: struct.pack_into("<I", d, atlas_table + 8, 1)),
        "font2-bad-table",
        "atlas table reserved field non-zero",
    )
    add(
        "bad-atlas-offset",
        mutated(lambda d: struct.pack_into("<I", d, atlas_table, len(d) + 16)),
        "font2-bad-table",
        "atlas offset outside blob",
    )
    add(
        "bad-atlas-magic",
        mutated(lambda d: d.__setitem__(a0_off, ord("X"))),
        "font2-bad-atlas",
        "atlas magic is not ATL2",
    )
    add(
        "bad-atlas-size",
        mutated(lambda d: struct.pack_into("<H", d, a0_off + 10, 13)),
        "font2-bad-atlas",
        "atlas pixel_size does not match size table",
    )
    add(
        "bad-atlas-weight",
        mutated(lambda d: struct.pack_into("<H", d, a0_off + 36, 500)),
        "font2-bad-atlas",
        "atlas weight does not match style table",
    )
    add(
        "bad-glyph-width",
        mutated(lambda d: struct.pack_into("<B", d, glyph_off + 40 + 10, 200)),
        "font2-bad-glyph",
        "glyph width above 127",
    )
    add(
        "bad-glyph-offset",
        mutated(lambda d: struct.pack_into("<I", d, glyph_off + 40, 0xFFFFFFF0)),
        "font2-bad-glyph",
        "glyph pixel offset outside pixel data",
    )
    # Glyph 0 (space) is blank; pick glyph 33 ('A') for a bad offset.
    add(
        "bad-glyph-offset-a",
        mutated(lambda d: struct.pack_into("<I", d, glyph_off + 33 * GLYPH_DESC_LEN, 0xFFFFFFF0)),
        "font2-bad-glyph",
        "glyph A pixel offset outside pixel data",
    )
    add(
        "bad-kerning-index",
        mutated(lambda d: struct.pack_into("<H", d, kerning_off, 0xFFFF)),
        "font2-bad-kerning",
        "kerning left index out of range",
    )
    if kerning_count >= 2:
        def swap_kerning(d: bytearray) -> None:
            first = bytes(d[kerning_off : kerning_off + 6])
            second = bytes(d[kerning_off + 6 : kerning_off + 12])
            d[kerning_off : kerning_off + 6] = second
            d[kerning_off + 6 : kerning_off + 12] = first
        add("bad-kerning-order", mutated(swap_kerning), "font2-bad-kerning", "kerning pairs out of order")
    else:
        add(
            "bad-kerning-order",
            mutated(lambda d: struct.pack_into("<h", d, kerning_off + 4, 0)),
            "font2-bad-kerning",
            "zero kerning delta",
        )
    add(
        "overlapping-atlas",
        mutated(lambda d: struct.pack_into("<I", d, atlas_table + 12, a0_off)),
        "font2-overlap",
        "second atlas starts at the first atlas offset",
    )
    add(
        "short-atlas",
        mutated(lambda d: struct.pack_into("<I", d, atlas_table + 4, 24)),
        "font2-bad-atlas",
        "atlas_bytes smaller than the atlas header",
    )
    os.makedirs(out_dir, exist_ok=True)
    for old in os.listdir(out_dir):
        if old.endswith(".fffont") or old == "manifest.txt":
            os.remove(os.path.join(out_dir, old))
    manifest_lines = ["# FFFONT2 malformed fixtures", "# file | expected reason | mutation"]
    for name, data, reason, note in specs:
        filename = name + ".fffont"
        with open(os.path.join(out_dir, filename), "wb") as handle:
            handle.write(data)
        manifest_lines.append(f"{filename}|{reason}|{note}")
    with open(os.path.join(out_dir, "manifest.txt"), "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(manifest_lines) + "\n")
    return [(name, reason, note) for name, _, reason, note in specs]


def blend_srgb(dst: tuple[int, int, int], src: tuple[int, int, int], coverage: int) -> tuple[int, int, int]:
    cov = GAMMA_LINEAR[coverage]
    out = []
    for d, s in zip(dst, src):
        dl = GAMMA_LINEAR[d]
        sl = GAMMA_LINEAR[s]
        linear = dl + ((sl - dl) * cov + 127) // 255
        linear = max(0, min(255, linear))
        out.append(GAMMA_ENCODE[linear])
    return (out[0], out[1], out[2])


def render_specimen(blob: bytes, out_path: str) -> tuple[int, int]:
    """Draw every atlas and weight in light and dark panels from the blob."""
    fields = header_fields(blob)
    glyph_count = fields["glyph_count"]
    codes = [
        struct.unpack_from("<I", blob, fields["code_offset"] + i * 4)[0]
        for i in range(glyph_count)
    ]
    code_index = {code: i for i, code in enumerate(codes)}
    styles = []
    for i in range(fields["style_count"]):
        weight, flags, reserved = struct.unpack_from("<HHI", blob, fields["style_offset"] + i * 8)
        styles.append((weight, flags, reserved))
    sizes = [
        struct.unpack_from("<HH", blob, fields["size_offset"] + i * 4)[0]
        for i in range(fields["size_count"])
    ]
    atlas_meta: list[dict] = []
    for i in range(fields["atlas_count"]):
        off, length, reserved = struct.unpack_from("<III", blob, fields["atlas_table_offset"] + i * 12)
        ascent, descent, line_height, pixel_size = struct.unpack_from("<hhhH", blob, off + 4)
        glyph_table_off, glyph_table_bytes = struct.unpack_from("<II", blob, off + 12)
        pixel_off, pixel_bytes = struct.unpack_from("<II", blob, off + 20)
        kerning_off, kerning_bytes, weight = struct.unpack_from("<IIH", blob, off + 28)
        glyphs = []
        for gi in range(glyph_count):
            data_off, adv_q, xo, yo, w, h = struct.unpack_from(
                "<IHhhBB", blob, off + glyph_table_off + gi * GLYPH_DESC_LEN
            )
            cov = b""
            if w and h:
                cov = blob[off + data_off : off + data_off + w * h]
            glyphs.append((adv_q, xo, yo, w, h, cov))
        atlas_meta.append(
            {
                "pixel_size": pixel_size,
                "weight": weight,
                "ascent": ascent,
                "descent": descent,
                "line_height": line_height,
                "glyphs": glyphs,
            }
        )
    by_key = {(a["pixel_size"], a["weight"]): a for a in atlas_meta}

    def text_width(atlas: dict, text: str) -> int:
        cursor = 0
        for ch in text:
            idx = code_index.get(ord(ch), fields["fallback_index"])
            cursor += atlas["glyphs"][idx][0]
        return (cursor + 3) // 4

    def draw_text(image: Image.Image, atlas: dict, x: int, baseline: int, text: str, color: tuple[int, int, int]) -> None:
        px = image.load()
        cursor = 0
        for ch in text:
            idx = code_index.get(ord(ch), fields["fallback_index"])
            adv_q, xo, yo, w, h, cov = atlas["glyphs"][idx]
            pen_x = x + (cursor >> 2)
            pen_y = baseline
            for gy in range(h):
                for gx in range(w):
                    a = cov[gy * w + gx]
                    if not a:
                        continue
                    ix = pen_x + xo + gx
                    iy = pen_y + yo + gy
                    if 0 <= ix < image.width and 0 <= iy < image.height:
                        old = px[ix, iy]
                        px[ix, iy] = blend_srgb((old[0], old[1], old[2]), color, a)
            cursor += adv_q

    light_bg = (243, 245, 248)
    dark_bg = (27, 36, 48)
    light_ink = (27, 36, 48)
    dark_ink = (232, 235, 241)
    light_muted = (90, 102, 120)
    dark_muted = (154, 167, 184)
    light_accent = (76, 154, 255)
    dark_accent = (76, 154, 255)

    # Measure the exact height so the footer never overlaps the last row.
    panel_w = 820
    margin = 28
    total_h = 28 + 78
    for percent in DISPLAY_SCALES:
        total_h += 36
        for logical in RAMPS:
            px = scale_px(logical, percent)
            for weight, _ in STYLES:
                atlas = by_key[(px, weight)]
                total_h += 16 + atlas["line_height"] + 10
        total_h += 4
    total_h += 12 + 16 + 32
    width = panel_w * 2
    image = Image.new("RGB", (width, total_h), light_bg)
    draw = ImageDraw.Draw(image)
    draw.rectangle([panel_w, 0, width - 1, total_h - 1], fill=dark_bg)

    labels = {
        100: "100%",
        125: "125%",
        150: "150%",
        200: "200%",
    }
    names = {12: "Caption", 14: "Body", 20: "Subtitle", 28: "Title"}
    weights_name = {400: "Regular", 600: "SemiBold"}
    sample = "Forgeframe: the quick brown fox jumps over 13 lazy dogs."
    latin = "ÀÉîöü ÇÑ ß æ œ 0123456789"

    def draw_panel(panel_x: int, dark: bool) -> None:
        ink = dark_ink if dark else light_ink
        muted = dark_muted if dark else light_muted
        accent = dark_accent if dark else light_accent
        y = 28
        title_atlas = by_key[(28, 600)]
        label_atlas = by_key[(14, 400)]
        small_atlas = by_key[(12, 400)]
        draw_text(
            image,
            title_atlas,
            panel_x + margin,
            y + title_atlas["ascent"],
            "Forgeframe UI type",
            ink,
        )
        title_w = text_width(title_atlas, "Forgeframe UI type")
        draw_text(
            image,
            small_atlas,
            panel_x + margin,
            y + 42 + small_atlas["ascent"],
            "Inter 4.1 Regular + SemiBold · OFL-1.1 · FFFONT2 · light" if not dark else "Inter 4.1 Regular + SemiBold · OFL-1.1 · FFFONT2 · dark",
            muted,
        )
        y += 78
        for percent in DISPLAY_SCALES:
            heading = f"{labels[percent]} display scale"
            draw_text(
                image,
                label_atlas,
                panel_x + margin,
                y + label_atlas["ascent"],
                heading,
                accent,
            )
            # 4 px accent rule after the heading.
            rule_y = y + label_atlas["line_height"] + 2
            draw.rectangle(
                [panel_x + margin, rule_y, panel_x + margin + 42, rule_y + 2], fill=accent
            )
            y += 36
            for logical in RAMPS:
                px = scale_px(logical, percent)
                for weight, _ in STYLES:
                    atlas = by_key[(px, weight)]
                    role = names[logical]
                    if logical == 14 and weight == 600:
                        role = "Body Strong"
                    label = f"{role} {px} px · {weights_name[weight]}"
                    draw_text(
                        image,
                        small_atlas,
                        panel_x + margin,
                        y + small_atlas["ascent"],
                        label,
                        muted,
                    )
                    y += 16
                    baseline = y + atlas["ascent"]
                    available = panel_w - margin * 2
                    if logical <= 14 or percent <= 125:
                        text = sample
                    elif px <= 30:
                        text = "The quick brown fox jumps 13 dogs."
                    elif px <= 42:
                        text = "Quick brown fox 123!"
                    else:
                        text = "Forgeframe 123"
                    while len(text) > 4 and text_width(atlas, text) > available:
                        text = text[:-1]
                    draw_text(
                        image,
                        atlas,
                        panel_x + margin,
                        baseline,
                        text,
                        ink,
                    )
                    y += atlas["line_height"] + 10
            y += 4
        footer = "Latin-1 coverage: " + latin + " · U+FFFD fallback"
        foot_y = min(total_h - 28, max(y + 6, 28))
        draw_text(
            image,
            small_atlas,
            panel_x + margin,
            foot_y + small_atlas["ascent"],
            footer,
            muted,
        )

    draw_panel(0, False)
    draw_panel(panel_w, True)
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    image.save(out_path)
    return image.size


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--regular", default=os.path.join(ROOT, "fonts/ui/Inter-Regular.ttf"))
    parser.add_argument("--semibold", default=os.path.join(ROOT, "fonts/ui/Inter-SemiBold.ttf"))
    parser.add_argument("--out", default=os.path.join(ROOT, "build/generated/ui_font.fffont"))
    parser.add_argument("--manifest", default=os.path.join(ROOT, "build/generated/ui_font.txt"))
    parser.add_argument("--fixtures-dir", default=os.path.join(ROOT, "fonts/ui/fixtures"))
    parser.add_argument("--specimen", default=os.path.join(ROOT, "fonts/ui/specimen.png"))
    parser.add_argument(
        "--scales-dir",
        default=None,
        help="output directory for per-scale FFFONT2 blobs (default: next to --out)",
    )
    parser.add_argument("--no-fixtures", action="store_true")
    parser.add_argument("--no-specimen", action="store_true")
    args = parser.parse_args()
    for label, path in (("Regular", args.regular), ("SemiBold", args.semibold)):
        if not os.path.isfile(path):
            raise SystemExit(f"error: missing Inter {label} source: {path}")
    try:
        blob, sizes, atlases, stats = build_blob(args.regular, args.semibold)
    except FontBuildError as error:
        raise SystemExit(f"error: {error}")
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    with open(args.out, "wb") as handle:
        handle.write(blob)
    scales_dir = args.scales_dir or os.path.dirname(os.path.abspath(args.out))
    os.makedirs(scales_dir, exist_ok=True)
    scale_blobs = build_scale_blobs(atlases)
    scale_lines = ["format=FFFONT2", "version=2"]
    for percent, scale_sizes, scale_blob, scale_stats in scale_blobs:
        path = os.path.join(scales_dir, f"ui_font-{percent}.fffont")
        with open(path, "wb") as handle:
            handle.write(scale_blob)
        pages = (len(scale_blob) + 4095) // 4096
        scale_lines += [
            f"scale.{percent}.bytes={len(scale_blob)}",
            f"scale.{percent}.pages={pages}",
            f"scale.{percent}.atlases={scale_stats['atlas_count']}",
            f"scale.{percent}.glyphs={scale_stats['glyph_count']}",
            f"scale.{percent}.sizes={','.join(str(s) for s in scale_sizes)}",
            f"scale.{percent}.sha256={hashlib.sha256(scale_blob).hexdigest()}",
        ]
    scales_manifest = os.path.join(scales_dir, "ui_font-scales.txt")
    with open(scales_manifest, "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(scale_lines) + "\n")
    fixtures: list[tuple[str, str, str]] = []
    if not args.no_fixtures:
        fixtures = make_fixtures(blob, args.fixtures_dir)
    specimen_size: tuple[int, int] | None = None
    if not args.no_specimen:
        specimen_size = render_specimen(blob, args.specimen)
    lines = [
        "format=FFFONT2",
        "version=2",
        f"bytes={len(blob)}",
        f"sha256={hashlib.sha256(blob).hexdigest()}",
        f"sizes={','.join(str(s) for s in sizes)}",
        f"atlas_count={stats['atlas_count']}",
        f"glyph_count={stats['glyph_count']}",
        f"style_count={stats['style_count']}",
        f"size_count={stats['size_count']}",
        f"kerning_pairs={stats['kerning_pairs']}",
        f"pixel_bytes={stats['pixel_bytes']}",
        f"fixtures={len(fixtures)}",
        f"regular_source_sha256={sha256_file(args.regular)}",
        f"semibold_source_sha256={sha256_file(args.semibold)}",
        "inter_version=4.1",
        "license=OFL-1.1",
    ]
    if specimen_size is not None:
        lines.append(f"specimen={specimen_size[0]}x{specimen_size[1]}")
    with open(args.manifest, "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(lines) + "\n")
    print(
        f"ui font: FFFONT2 {len(blob)} bytes, {stats['atlas_count']} atlases, "
        f"{stats['glyph_count']} glyphs, {stats['kerning_pairs']} kerning pairs, "
        f"{len(fixtures)} fixtures"
        + (f", specimen {specimen_size[0]}x{specimen_size[1]}" if specimen_size else "")
    )
    print(
        "ui font scales: "
        + ", ".join(
            f"{percent}%={len(scale_blob)}B/{(len(scale_blob) + 4095) // 4096}p"
            for percent, _sizes, scale_blob, _stats in scale_blobs
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
