#!/usr/bin/env python3
"""Build the Forgeframe FFICON2 full-colour icon blobs with Pillow.

Each display scale gets one blob holding every icon at the physical sizes it
uses, for dark, light and high-contrast themes. Dark and light are full-colour
8-bit anti-aliased RGBA pixels rendered from the SVG sources with Pillow
(8x supersampling, area-filtered reduction). High contrast keeps the current
opaque solid masks from FFICON1 (white, alpha 0 or 255).

Blob layout (little-endian):
  Header (32 bytes):
    0   magic[8] = "FFICON2\\0"
    8   version u8 = 2
    9   icon_count u8
    10  size_count u8
    11  theme_count u8 = 3 (dark, light, high-contrast)
    12  glyph_count u16
    14  reserved u16 = 0
    16  total_bytes u32
    20  sizes_offset u32 (=32)
    24  table_offset u32 (= sizes_offset + size_count * 2)
    28  body_offset u32 (= table_offset + glyph_count * 12)
  Size table: size_count * u16 physical pixel sizes (ascending).
  Glyph table (12 bytes): icon_id u8, size_index u8, theme u8, reserved u8,
    stream_offset u32, stream_bytes u32. Order is icon-major, then size, then
    theme.
  Body: RLE streams of straight 0xRRGGBBAA u32 pixels, row-major. A run is
    (count 1..254, u32 value) or (255, u16 count >= 255, u32 value). Alpha 0
    pixels must be 0x00000000; high-contrast themes allow only alpha 0 or 255.
"""

from __future__ import annotations

import argparse
import os
import struct
import sys

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SCRIPT_DIR)
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

try:
    from PIL import Image, ImageDraw
except ImportError as error:  # pragma: no cover
    raise SystemExit(f"error: FFICON2 build needs Pillow ({error})")

import icon_asset  # noqa: E402

MAGIC = b"FFICON2\x00"
VERSION = 2
HEADER_BYTES = 32
GLYPH_BYTES = 12
THEME_COUNT = 3
THEME_NAMES = ("dark", "light", "high-contrast")
SCALES = (100, 125, 150, 200)
SCALE_SIZES = {
    100: (16, 24, 32),
    125: (20, 30, 40),
    150: (24, 36, 48),
    200: (32, 48, 64),
}
CURRENT_COLORS = {0: "#e8ebf1", 1: "#1b2430", 2: "#ffffff"}
SUPERSAMPLE = 8
ICONS = icon_asset.ICONS


class Icon2Error(Exception):
    pass


def parse_hex(text: str) -> tuple[int, int, int]:
    text = text.strip().lstrip("#")
    if len(text) == 3:
        text = "".join(ch * 2 for ch in text)
    return (int(text[0:2], 16), int(text[2:4], 16), int(text[4:6], 16))


def shape_colour(fill: str, theme: int) -> tuple[int, int, int]:
    if theme == 2:
        return (255, 255, 255)
    if fill == "currentColor":
        return parse_hex(CURRENT_COLORS[theme])
    return parse_hex(fill)


def render_mask(shape: icon_asset.Shape, size: int) -> Image.Image:
    big = size * SUPERSAMPLE
    mask = Image.new("L", (big, big), 0)
    draw = ImageDraw.Draw(mask)
    scale = big / icon_asset.VIEWBOX
    for index, subpath in enumerate(shape.subpaths):
        points = [(x * scale, y * scale) for x, y in subpath]
        draw.polygon(points, fill=255 if index == 0 else 0)
    return mask.resize((size, size), Image.Resampling.LANCZOS)


def render_rgba(shapes: list[icon_asset.Shape], size: int, theme: int) -> list[int]:
    if theme == 2:
        _normal, hc = icon_asset.rasterise(shapes, size)
        return [0xFFFFFFFF if value == 15 else 0 for value in hc]
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    for shape in shapes:
        alpha = render_mask(shape, size)
        rgb = shape_colour(shape.fill, theme)
        layer = Image.new("RGBA", (size, size), rgb + (0,))
        layer.putalpha(alpha)
        canvas = Image.alpha_composite(canvas, layer)
    pixels: list[int] = []
    raw = canvas.tobytes()
    for pos in range(0, len(raw), 4):
        r, g, b, a = raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]
        if a == 0:
            pixels.append(0)
        else:
            pixels.append((r << 24) | (g << 16) | (b << 8) | a)
    return pixels


def encode_runs(pixels: list[int]) -> bytes:
    stream = bytearray()
    position = 0
    total = len(pixels)
    while position < total:
        value = pixels[position]
        end = position + 1
        while end < total and pixels[end] == value and end - position < 0xFFFF:
            end += 1
        count = end - position
        if count <= 254:
            stream.append(count)
        else:
            stream.append(255)
            stream.extend(struct.pack("<H", count))
        stream.extend(struct.pack("<I", value))
        position = end
    return bytes(stream)


def build_scale(scale: int, src_dir: str) -> tuple[bytes, list[dict]]:
    sizes = list(SCALE_SIZES[scale])
    icon_count = len(icon_asset.ICONS)
    glyph_count = icon_count * len(sizes) * THEME_COUNT
    sizes_offset = HEADER_BYTES
    table_offset = sizes_offset + len(sizes) * 2
    body_offset = table_offset + glyph_count * GLYPH_BYTES
    table = bytearray()
    body = bytearray()
    glyphs: list[dict] = []
    for icon_id, (name, _desc) in enumerate(icon_asset.ICONS):
        svg_path = os.path.join(src_dir, name + ".svg")
        shapes = icon_asset.parse_svg(svg_path, name + ".svg")
        for size_index, size in enumerate(sizes):
            for theme in range(THEME_COUNT):
                pixels = render_rgba(shapes, size, theme)
                if not any(pixels):
                    raise Icon2Error(f"{name}.svg: renders empty at {size} px theme {theme}")
                if theme == 2 and any(((p & 0xFF) not in (0, 255)) for p in pixels):
                    raise Icon2Error(f"{name}.svg: high contrast has partial alpha")
                stream = encode_runs(pixels)
                if len(stream) < 5:
                    raise Icon2Error(f"{name}.svg: empty stream")
                table.extend(
                    struct.pack(
                        "<BBBBII",
                        icon_id,
                        size_index,
                        theme,
                        0,
                        body_offset + len(body),
                        len(stream),
                    )
                )
                body.extend(stream)
                glyphs.append(
                    {
                        "icon_id": icon_id,
                        "size_index": size_index,
                        "size": size,
                        "theme": theme,
                        "pixels": pixels,
                        "stream": stream,
                    }
                )
    total = body_offset + len(body)
    header = struct.pack(
        "<8sBBBBHHIIII",
        MAGIC,
        VERSION,
        icon_count,
        len(sizes),
        THEME_COUNT,
        glyph_count,
        0,
        total,
        sizes_offset,
        table_offset,
        body_offset,
    )
    size_table = b"".join(struct.pack("<H", size) for size in sizes)
    blob = header + size_table + bytes(table) + bytes(body)
    assert len(blob) == total
    return blob, glyphs


def rebuild(blob: bytes, glyph_index: int, new_stream: bytes, **patches) -> bytes:
    """Rebuild a blob with one glyph stream replaced and header bytes patched."""
    icon_count = struct.unpack_from("<B", blob, 9)[0]
    size_count = struct.unpack_from("<B", blob, 10)[0]
    theme_count = struct.unpack_from("<B", blob, 11)[0]
    glyph_count = struct.unpack_from("<H", blob, 12)[0]
    sizes_offset, table_offset, _body_offset = struct.unpack_from("<III", blob, 20)
    sizes = [struct.unpack_from("<H", blob, sizes_offset + i * 2)[0] for i in range(size_count)]
    entries = []
    for index in range(glyph_count):
        base = table_offset + index * GLYPH_BYTES
        entries.append(list(struct.unpack_from("<BBBBII", blob, base)))
    body_offset = HEADER_BYTES + size_count * 2 + glyph_count * GLYPH_BYTES
    table = bytearray()
    body = bytearray()
    for index, entry in enumerate(entries):
        off, length = entry[4], entry[5]
        stream = blob[off : off + length]
        if index == glyph_index:
            stream = new_stream
        table.extend(struct.pack("<BBBBII", entry[0], entry[1], entry[2], entry[3], body_offset + len(body), len(stream)))
        body.extend(stream)
    total = body_offset + len(body)
    header = bytearray(
        struct.pack(
            "<8sBBBBHHIIII",
            MAGIC,
            VERSION,
            icon_count,
            size_count,
            theme_count,
            glyph_count,
            0,
            total,
            HEADER_BYTES,
            HEADER_BYTES + size_count * 2,
            body_offset,
        )
    )
    for offset, payload in patches.items():
        pos = int(offset[1:])
        header[pos : pos + len(payload)] = payload
    return bytes(header) + b"".join(struct.pack("<H", s) for s in sizes) + bytes(table) + bytes(body)


def write_fixtures(blob: bytes, out_dir: str) -> list[tuple[str, str, str]]:
    os.makedirs(out_dir, exist_ok=True)
    for name in os.listdir(out_dir):
        if name.endswith(".bin") or name == "manifest.txt":
            os.remove(os.path.join(out_dir, name))
    size_count = struct.unpack_from("<B", blob, 10)[0]
    table_offset = struct.unpack_from("<I", blob, 24)[0]
    glyph_count = struct.unpack_from("<H", blob, 12)[0]
    first = list(struct.unpack_from("<BBBBII", blob, table_offset))
    first_stream = blob[first[4] : first[4] + first[5]]
    hc_entry = None
    for index in range(glyph_count):
        entry = list(struct.unpack_from("<BBBBII", blob, table_offset + index * GLYPH_BYTES))
        if entry[2] == 2:
            hc_entry = entry
            break
    assert hc_entry is not None
    hc_stream = blob[hc_entry[4] : hc_entry[4] + hc_entry[5]]
    fixtures: list[tuple[str, str, str, bytes]] = []
    fixtures.append(("short-header.bin", "short-header", "blob shorter than header", blob[:12]))
    data = bytearray(blob); data[0] ^= 0xFF
    fixtures.append(("bad-magic.bin", "bad-magic", "magic changed", bytes(data)))
    fixtures.append(("bad-version.bin", "bad-version", "version bumped", rebuild(blob, -1, b"", h8=b"\x03")))
    fixtures.append(("bad-icon-count.bin", "bad-icon-count", "icon count 0", rebuild(blob, -1, b"", h9=b"\x00")))
    fixtures.append(("bad-size-count.bin", "bad-size-count", "size count 0", rebuild(blob, -1, b"", h10=b"\x00")))
    fixtures.append(("bad-theme-count.bin", "bad-theme-count", "theme count 2", rebuild(blob, -1, b"", h11=b"\x02")))
    fixtures.append(("bad-reserved.bin", "bad-reserved", "reserved set", rebuild(blob, -1, b"", h14=b"\x01")))
    fixtures.append(("bad-glyph-count.bin", "bad-glyph-count", "glyph count 0", rebuild(blob, -1, b"", h12=b"\x00\x00")))
    fixtures.append(("bad-total-bytes.bin", "bad-total-bytes", "total bytes +1", rebuild(blob, -1, b"", h16=struct.pack("<I", len(blob) + 1))))
    fixtures.append(("bad-sizes-offset.bin", "bad-sizes-offset", "sizes offset +1", rebuild(blob, -1, b"", h20=struct.pack("<I", 33))))
    fixtures.append(("bad-table-offset.bin", "bad-table-offset", "table offset +1", rebuild(blob, -1, b"", h24=struct.pack("<I", struct.unpack_from("<I", blob, 24)[0] + 1))))
    fixtures.append(("bad-body-offset.bin", "bad-body-offset", "body offset +1", rebuild(blob, -1, b"", h28=struct.pack("<I", struct.unpack_from("<I", blob, 28)[0] + 1))))
    # Size table mutations.
    sizes_offset = HEADER_BYTES
    bad = bytearray(blob); struct.pack_into("<H", bad, sizes_offset, 0)
    fixtures.append(("bad-size-value.bin", "bad-size-value", "size 0", bytes(bad)))
    bad = bytearray(blob); struct.pack_into("<H", bad, sizes_offset, struct.unpack_from("<H", blob, sizes_offset + 2)[0])
    fixtures.append(("bad-size-order.bin", "bad-size-order", "sizes not ascending", bytes(bad)))
    # Glyph table mutations on the first entry.
    def glyph_patch(offset: int, payload: bytes) -> bytes:
        data = bytearray(blob)
        data[table_offset + offset : table_offset + offset + len(payload)] = payload
        return bytes(data)
    fixtures.append(("bad-glyph-id.bin", "bad-glyph-id", "icon id past count", glyph_patch(0, b"\x7f")))
    fixtures.append(("bad-glyph-size.bin", "bad-glyph-size", "size index past count", glyph_patch(1, b"\x7f")))
    fixtures.append(("bad-glyph-theme.bin", "bad-glyph-theme", "theme past count", glyph_patch(2, b"\x07")))
    fixtures.append(("bad-glyph-reserved.bin", "bad-glyph-reserved", "entry reserved set", glyph_patch(3, b"\x01")))
    fixtures.append(("bad-glyph-order.bin", "bad-glyph-order", "first entry claims icon 1", glyph_patch(0, b"\x01")))
    fixtures.append(("bad-stream-offset.bin", "bad-stream-offset", "first stream offset +1", glyph_patch(4, struct.pack("<I", first[4] + 1))))
    fixtures.append(("bad-stream-length.bin", "bad-stream-length", "first stream length 1", glyph_patch(8, struct.pack("<I", 1))))
    fixtures.append(("bad-stream-overrun.bin", "bad-stream-length", "stream runs past blob", glyph_patch(8, struct.pack("<I", len(blob)))))
    # Stream mutations.
    fixtures.append(("bad-run-count.bin", "bad-run-count", "first run count 0", rebuild(blob, 0, b"\x00" + first_stream[1:])))
    short_stream = bytearray(first_stream); short_stream[0] = 0xFF; short_stream[1:3] = struct.pack("<H", 1)
    # A 0xff run with count 1 is bad-run-count.
    fixtures.append(("bad-long-run-count.bin", "bad-run-count", "long run count < 255", rebuild(blob, 0, bytes(short_stream[:7]) + first_stream[5:])))
    fixtures.append(("truncated-run.bin", "truncated-run", "long run cut short", rebuild(blob, 0, b"\xff\x00\x00\x00\x00")))
    fixtures.append(("run-past-end.bin", "run-past-end", "run longer than glyph", rebuild(blob, 0, first_stream[:5] + b"\xff" + struct.pack("<H", 600) + struct.pack("<I", 0xFFFFFFFF))))
    fixtures.append(("short-stream.bin", "short-stream", "stream ends before pixel count", rebuild(blob, 0, bytes([first_stream[0]]) + first_stream[1:5])))
    empty = b"".join(bytes([1]) + b"\x00\x00\x00\x00" for _ in range(16 * 16))
    fixtures.append(("empty-glyph.bin", "empty-glyph", "all transparent", rebuild(blob, 0, empty)))
    # High contrast partial alpha.
    bad_hc = b"".join(bytes([1]) + struct.pack("<I", 0xFFFFFFFF if i % 2 == 0 else 0xFFFFFF80) for i in range(16 * 16))
    fixtures.append(("bad-alpha.bin", "bad-alpha", "high contrast partial alpha", rebuild(blob, int(2), bad_hc)))
    fixtures.append(("bad-zero-value.bin", "bad-zero-value", "alpha 0 with RGB", rebuild(blob, 0, bytes([1]) + struct.pack("<I", 0x12345600) + first_stream[5:])))
    manifest = []
    for name, reason, note, payload in fixtures:
        with open(os.path.join(out_dir, name), "wb") as handle:
            handle.write(payload)
        manifest.append((name, reason, note))
    with open(os.path.join(out_dir, "manifest.txt"), "w", encoding="utf-8", newline="\n") as handle:
        handle.write("# file | expected reason | note\n")
        for name, reason, note in manifest:
            handle.write(f"{name} | {reason} | {note}\n")
    return manifest


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--src", default=os.path.join(ROOT, "assets/icons/src"))
    parser.add_argument("--out-dir", default=os.path.join(ROOT, "build/generated/icons"))
    parser.add_argument("--fixtures-dir", default=os.path.join(ROOT, "assets/icons/fficon2-fixtures"))
    parser.add_argument("--no-fixtures", action="store_true")
    args = parser.parse_args()
    os.makedirs(args.out_dir, exist_ok=True)
    primary = None
    for scale in SCALES:
        blob, _glyphs = build_scale(scale, args.src)
        path = os.path.join(args.out_dir, f"forgeframe-icons-{scale}.fficon")
        with open(path, "wb") as handle:
            handle.write(blob)
        if scale == 100:
            primary = blob
        print(f"wrote {path} ({len(blob)} bytes)")
    if not args.no_fixtures and primary is not None:
        manifest = write_fixtures(primary, args.fixtures_dir)
        print(f"wrote {len(manifest)} fixtures in {args.fixtures_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
