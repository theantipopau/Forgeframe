#!/usr/bin/env python3
"""Validate and compile the Forgeframe Console bitmap font source.

Source: fonts/console/forgeframe-console.txt. Every glyph is 16 rows of 8
characters ('#' ink, '.' empty) under a `glyph U+XXXX` header. The script is
host-only and uses the Python standard library only.

Outputs:
  * build/generated/console_font.bin  compact embedded blob, treated as
    untrusted input by the kernel:
      header 26 bytes (8-byte magic + 18-byte fields): "FFFONT1\\0", u8 version=1, u8 width=8, u8 height=16,
      u8 high_scale=2, u16 glyph_count, u16 fallback_index, u16 reserved,
      u32 low_bytes, u32 high_bytes
      followed by glyph_count sorted u32 code points, then low bitmaps
      (16 bytes each, bit 7 = leftmost pixel), then high bitmaps (64 bytes
      each, 32 rows of 2 bytes, bit 7 = leftmost pixel).
  * build/generated/console_font.txt  manifest (key=value)
  * fonts/console/specimen.png        specimen sheet with every glyph and a
    sample shell session.

Exit status: 0 ok, 1 validation error (including non-UTF-8 or unreadable
source), 2 usage/output I-O error.
"""

from __future__ import annotations

import argparse
import os
import re
import struct
import sys
import zlib

CELL_W = 8
CELL_H = 16
HI_SCALE = 2
REPLACEMENT = 0xFFFD
MAGIC = b"FFFONT1\x00"

# Coverage required by docs/typography.md.
REQUIRED = set(range(0x20, 0x7F))
REQUIRED |= set(range(0xA0, 0x100))
REQUIRED |= set(range(0x2500, 0x2580))
REQUIRED |= set(range(0x2580, 0x25A0))
REQUIRED.add(REPLACEMENT)

HEADER_RE = re.compile(r"^glyph\s+U\+([0-9A-Fa-f]{4,6})\s*$")


class FontError(Exception):
    pass


def parse_source(path: str) -> dict[int, list[str]]:
    try:
        with open(path, "rb") as handle:
            raw = handle.read()
    except OSError as error:
        raise FontError(f"cannot read source: {error}") from None
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise FontError(
            f"invalid UTF-8 at byte offset {error.start}: {error.reason}"
        ) from None
    lines = text.splitlines()
    glyphs: dict[int, list[str]] = {}
    current: int | None = None
    rows: list[str] = []
    first_seen: dict[int, int] = {}

    def finish(line_no: int) -> None:
        nonlocal current, rows
        if current is None:
            return
        if len(rows) != CELL_H:
            raise FontError(
                f"line {line_no}: glyph U+{current:04X} has {len(rows)} rows, expected {CELL_H}"
            )
        if current in glyphs:
            raise FontError(
                f"line {line_no}: duplicate glyph U+{current:04X} (first at line {first_seen[current]})"
            )
        glyphs[current] = rows
        current = None
        rows = []

    for line_no, raw in enumerate(lines, 1):
        line = raw.strip()
        if not line or line.startswith(";"):
            continue
        if line.startswith("glyph") or line.startswith("GLYPH"):
            finish(line_no)
            match = HEADER_RE.match(line)
            if not match:
                raise FontError(f"line {line_no}: bad glyph header {raw!r}")
            code = int(match.group(1), 16)
            if code > 0x10FFFF or 0xD800 <= code <= 0xDFFF:
                raise FontError(f"line {line_no}: invalid code point U+{code:04X}")
            current = code
            first_seen[code] = line_no
            rows = []
            continue
        if current is None:
            raise FontError(f"line {line_no}: row outside a glyph block")
        if len(line) != CELL_W or any(ch not in "#." for ch in line):
            raise FontError(
                f"line {line_no}: glyph U+{current:04X} row must be {CELL_W} chars of '#' or '.'"
            )
        rows.append(line)
    finish(len(lines) + 1)

    missing = sorted(REQUIRED - set(glyphs))
    if missing:
        sample = ", ".join(f"U+{cp:04X}" for cp in missing[:12])
        raise FontError(
            f"missing coverage: {len(missing)} required glyphs absent ({sample}{'...' if len(missing) > 12 else ''})"
        )
    if REPLACEMENT not in glyphs:
        raise FontError("missing replacement glyph U+FFFD")
    return glyphs


def row_to_byte(row: str) -> int:
    value = 0
    for index, ch in enumerate(row):
        if ch == "#":
            value |= 1 << (7 - index)
    return value


def expand_byte(byte: int) -> tuple[int, int]:
    left = 0
    right = 0
    for bit in range(8):
        if byte & (0x80 >> bit):
            pair = 0xC0 >> (bit * 2)
            if bit < 4:
                left |= pair
            else:
                right |= 0xC0 >> ((bit - 4) * 2)
    return left, right


def compile_blob(glyphs: dict[int, list[str]]) -> tuple[bytes, list[int]]:
    codes = sorted(glyphs)
    fallback_index = codes.index(REPLACEMENT)
    table = bytearray()
    low = bytearray()
    high = bytearray()
    for code in codes:
        rows = glyphs[code]
        table += struct.pack("<I", code)
        bytes_low = [row_to_byte(row) for row in rows]
        low += bytes(bytes_low)
        for byte in bytes_low:
            left, right = expand_byte(byte)
            pair = bytes((left, right))
            high += pair
            high += pair
    header = MAGIC + struct.pack(
        "<BBBBHHHII",
        1,
        CELL_W,
        CELL_H,
        HI_SCALE,
        len(codes),
        fallback_index,
        0,
        len(low),
        len(high),
    )
    return bytes(header + table + low + high), codes


# ---------------------------------------------------------------------------
# Specimen rendering (stdlib PNG writer).
# ---------------------------------------------------------------------------

BG = (0x0C, 0x0F, 0x14)
PANEL = (0x11, 0x16, 0x1E)
GRID = (0x1A, 0x22, 0x2E)
TEXT = (0xE8, 0xEB, 0xF1)
MUTED = (0x93, 0x9D, 0xAD)
ACCENT = (0xFF, 0x8A, 0x3D)


class Image:
    def __init__(self, width: int, height: int, color: tuple[int, int, int]) -> None:
        self.width = width
        self.height = height
        self.pixels = bytearray(bytes(color) * (width * height))

    def set(self, x: int, y: int, color: tuple[int, int, int]) -> None:
        if 0 <= x < self.width and 0 <= y < self.height:
            offset = (y * self.width + x) * 3
            self.pixels[offset : offset + 3] = bytes(color)

    def rect(self, x: int, y: int, w: int, h: int, color: tuple[int, int, int]) -> None:
        for py in range(max(0, y), min(self.height, y + h)):
            start = py * self.width * 3 + max(0, x) * 3
            end = py * self.width * 3 + min(self.width, x + w) * 3
            if end > start:
                self.pixels[start:end] = bytes(color) * ((end - start) // 3)

    def save_png(self, path: str) -> None:
        def chunk(kind: bytes, payload: bytes) -> bytes:
            body = kind + payload
            return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

        raw = bytearray()
        stride = self.width * 3
        for y in range(self.height):
            raw.append(0)
            raw += self.pixels[y * stride : (y + 1) * stride]
        data = b"\x89PNG\r\n\x1a\n"
        data += chunk(b"IHDR", struct.pack(">IIBBBBB", self.width, self.height, 8, 2, 0, 0, 0))
        data += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        data += chunk(b"IEND", b"")
        with open(path, "wb") as handle:
            handle.write(data)


def draw_glyph(
    img: Image,
    glyphs: dict[int, list[str]],
    code: int,
    x: int,
    y: int,
    scale: int,
    color: tuple[int, int, int],
) -> None:
    rows = glyphs.get(code) or glyphs[REPLACEMENT]
    for ry, row in enumerate(rows):
        for rx, ch in enumerate(row):
            if ch == "#":
                img.rect(x + rx * scale, y + ry * scale, scale, scale, color)


def draw_text(
    img: Image,
    glyphs: dict[int, list[str]],
    text: str,
    x: int,
    y: int,
    scale: int = 1,
    color: tuple[int, int, int] = TEXT,
) -> int:
    cursor = x
    for ch in text:
        code = ord(ch)
        if code not in glyphs:
            code = REPLACEMENT
        draw_glyph(img, glyphs, code, cursor, y, scale, color)
        cursor += CELL_W * scale
    return cursor


def render_specimen(glyphs: dict[int, list[str]], path: str) -> None:
    margin = 24
    width = 720
    scale = 2
    cols = 48
    cell_w = 12
    sections: list[tuple[str, list[int]]] = [
        ("ASCII 0x20-0x7E", list(range(0x20, 0x7F))),
        ("LATIN-1 SUPPLEMENT 0xA0-0xFF", list(range(0xA0, 0x100))),
        ("BOX DRAWING 0x2500-0x257F", list(range(0x2500, 0x2580))),
        ("BLOCK ELEMENTS 0x2580-0x259F", list(range(0x2580, 0x25A0))),
        ("REPLACEMENT U+FFFD", [REPLACEMENT]),
    ]
    session_lines = [
        "forgeframe> help",
        "help ver uname echo dir ls type cat",
        "cls clear mem uptime exit copy del md",
        "forgeframe> dir /ram",
        "hello.txt notes.txt data.bin empty.txt",
        "forgeframe> echo 0O 1lI rn/m g",
        "0O 1lI rn/m g",
        "forgeframe>",
    ]
    header_h = 32 + 6 + 16 + 8
    panel_h = len(session_lines) * CELL_H * scale + 16
    sections_h = 0
    for _, codes in sections:
        rows = (len(codes) + cols - 1) // cols
        sections_h += 16 + 4 + rows * CELL_H + 14
    height = margin * 2 + header_h + panel_h + 12 + sections_h
    img = Image(width, height, BG)

    y = margin
    draw_text(img, glyphs, "FORGEFRAME MONO", margin, y, 2, ACCENT)
    y += 32 + 6
    draw_text(img, glyphs, "CONSOLE BITMAP FONT 8X16 + 16X32", margin, y, 1, MUTED)
    y += 16 + 8

    # Sample shell session rendered at 2x (the 16x32 high-resolution form).
    img.rect(margin - 8, y - 8, width - margin * 2 + 16, panel_h, PANEL)
    img.rect(margin - 8, y - 8, width - margin * 2 + 16, 2, ACCENT)
    sy = y
    for line in session_lines:
        color = ACCENT if line.startswith("forgeframe>") else TEXT
        draw_text(img, glyphs, line, margin + 8, sy, scale, color)
        sy += CELL_H * scale
    y += panel_h + 12

    # Every glyph, row by row, including the replacement glyph.
    for title, codes in sections:
        draw_text(img, glyphs, title, margin, y, 1, ACCENT)
        y += 16 + 4
        rows = (len(codes) + cols - 1) // cols
        for index, code in enumerate(codes):
            col = index % cols
            row = index // cols
            gx = margin + col * cell_w
            gy = y + row * CELL_H
            img.rect(gx - 1, gy - 1, 10, 18, GRID)
            color = MUTED if code in (0x20, 0xA0, 0xAD) else TEXT
            draw_glyph(img, glyphs, code, gx, gy, 1, color)
        y += rows * CELL_H + 14
    img.save_png(path)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--source", default="fonts/console/forgeframe-console.txt")
    parser.add_argument("--out", default="build/generated/console_font.bin")
    parser.add_argument("--manifest", default="build/generated/console_font.txt")
    parser.add_argument("--specimen", default="fonts/console/specimen.png")
    args = parser.parse_args()

    try:
        glyphs = parse_source(args.source)
    except FontError as error:
        print(f"error: {args.source}: {error}", file=sys.stderr)
        return 1

    blob, codes = compile_blob(glyphs)
    try:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "wb") as handle:
            handle.write(blob)
        os.makedirs(os.path.dirname(os.path.abspath(args.manifest)), exist_ok=True)
        table_bytes = len(codes) * 4
        low_bytes = len(codes) * CELL_H
        high_bytes = len(codes) * CELL_H * HI_SCALE * HI_SCALE
        manifest = [
            "# Forgeframe Console font build manifest",
            f"source={args.source}",
            f"glyphs={len(codes)}",
            f"low-bitmap-bytes={low_bytes}",
            f"high-bitmap-bytes={high_bytes}",
            f"table-bytes={table_bytes}",
            f"blob-bytes={len(blob)}",
            f"coverage-ascii=95",
            f"coverage-latin1=96",
            f"coverage-box-drawing=128",
            f"coverage-block-elements=32",
            f"replacement=U+{REPLACEMENT:04X}",
            f"high-res-method=2x2-nearest-neighbour",
        ]
        with open(args.manifest, "w", encoding="utf-8", newline="\n") as handle:
            handle.write("\n".join(manifest) + "\n")
        specimen_dir = os.path.dirname(os.path.abspath(args.specimen))
        os.makedirs(specimen_dir, exist_ok=True)
        render_specimen(glyphs, args.specimen)
    except OSError as error:
        print(f"error: output: {error}", file=sys.stderr)
        return 2

    print(
        f"console font: glyphs={len(codes)} blob={len(blob)} bytes "
        f"low={low_bytes} high={high_bytes} specimen={args.specimen}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
