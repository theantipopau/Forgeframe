#!/usr/bin/env python3
"""Strict FFICON1 decoder shared by the host icon checks.

This module follows the parser rules in docs/specs/icons.md. It is the
independent reference decoder used by scripts/icon_check.py and
scripts/icon_nearest_match.py. Python standard library only.
"""

from __future__ import annotations

import struct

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
