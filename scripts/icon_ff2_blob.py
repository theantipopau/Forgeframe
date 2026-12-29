#!/usr/bin/env python3
"""Strict reference FFICON2 decoder and encoder shared by host checks.

Python standard library only. Raises BlobError(reason) on the first bad byte.
"""

from __future__ import annotations

import struct

MAGIC = b"FFICON2\x00"
VERSION = 2
HEADER_BYTES = 32
GLYPH_BYTES = 12
THEME_COUNT = 3
MAX_ICONS = 64
MAX_SIZES = 8


class BlobError(Exception):
    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


def decode_icon_blob(data: bytes) -> dict:
    if len(data) < HEADER_BYTES:
        raise BlobError("short-header")
    if data[:8] != MAGIC:
        raise BlobError("bad-magic")
    (
        version,
        icon_count,
        size_count,
        theme_count,
        glyph_count,
        reserved,
        total_bytes,
        sizes_offset,
        table_offset,
        body_offset,
    ) = struct.unpack_from("<BBBBHHIIII", data, 8)
    if version != VERSION:
        raise BlobError("bad-version")
    if icon_count == 0 or icon_count > MAX_ICONS:
        raise BlobError("bad-icon-count")
    if size_count == 0 or size_count > MAX_SIZES:
        raise BlobError("bad-size-count")
    if theme_count != THEME_COUNT:
        raise BlobError("bad-theme-count")
    if reserved != 0:
        raise BlobError("bad-reserved")
    if glyph_count != icon_count * size_count * theme_count:
        raise BlobError("bad-glyph-count")
    if total_bytes != len(data):
        raise BlobError("bad-total-bytes")
    if sizes_offset != HEADER_BYTES:
        raise BlobError("bad-sizes-offset")
    expected_table = sizes_offset + size_count * 2
    if table_offset != expected_table:
        raise BlobError("bad-table-offset")
    expected_body = table_offset + glyph_count * GLYPH_BYTES
    if body_offset != expected_body:
        raise BlobError("bad-body-offset")
    if body_offset > len(data):
        raise BlobError("truncated")
    sizes = [struct.unpack_from("<H", data, sizes_offset + i * 2)[0] for i in range(size_count)]
    for index, size in enumerate(sizes):
        if size < 8 or size > 128:
            raise BlobError("bad-size-value")
        if index > 0 and size <= sizes[index - 1]:
            raise BlobError("bad-size-order")
    entries = []
    expected_offset = body_offset
    for index in range(glyph_count):
        icon_id, size_index, theme, entry_reserved, offset, length = struct.unpack_from(
            "<BBBBII", data, table_offset + index * GLYPH_BYTES
        )
        if icon_id >= icon_count:
            raise BlobError("bad-glyph-id")
        if size_index >= size_count:
            raise BlobError("bad-glyph-size")
        if theme >= theme_count:
            raise BlobError("bad-glyph-theme")
        if entry_reserved != 0:
            raise BlobError("bad-glyph-reserved")
        expected_icon = index // (size_count * theme_count)
        expected_size = (index // theme_count) % size_count
        expected_theme = index % theme_count
        if (icon_id, size_index, theme) != (expected_icon, expected_size, expected_theme):
            raise BlobError("bad-glyph-order")
        if offset != expected_offset:
            raise BlobError("bad-stream-offset")
        if length < 5:
            raise BlobError("bad-stream-length")
        if offset + length > len(data):
            raise BlobError("bad-stream-length")
        entries.append((icon_id, size_index, theme, offset, length))
        expected_offset += length
    if expected_offset != len(data):
        raise BlobError("trailing-data")

    glyphs: dict[tuple[int, int, int], list[int]] = {}
    for icon_id, size_index, theme, offset, length in entries:
        size = sizes[size_index]
        pixel_count = size * size
        stream = data[offset : offset + length]
        pixels: list[int] = []
        position = 0
        while position < length:
            first = stream[position]
            if first == 0:
                raise BlobError("bad-run-count")
            if first == 255:
                if position + 7 > length:
                    raise BlobError("truncated-run")
                count = struct.unpack_from("<H", stream, position + 1)[0]
                if count < 255:
                    raise BlobError("bad-run-count")
                value = struct.unpack_from("<I", stream, position + 3)[0]
                position += 7
            else:
                if position + 5 > length:
                    raise BlobError("truncated-run")
                count = first
                value = struct.unpack_from("<I", stream, position + 1)[0]
                position += 5
            if len(pixels) + count > pixel_count:
                raise BlobError("run-past-end")
            alpha = value & 0xFF
            if alpha == 0 and value != 0:
                raise BlobError("bad-zero-value")
            if theme == 2 and alpha not in (0, 255):
                raise BlobError("bad-alpha")
            pixels.extend([value] * count)
        if len(pixels) != pixel_count:
            raise BlobError("short-stream")
        if all(value == 0 for value in pixels):
            raise BlobError("empty-glyph")
        glyphs[(icon_id, size_index, theme)] = pixels
    return {
        "icon_count": icon_count,
        "sizes": sizes,
        "themes": theme_count,
        "glyphs": glyphs,
        "stream_bytes": len(data) - body_offset,
    }
