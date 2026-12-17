#!/usr/bin/env python3
"""Convert the Forgeframe mark and wordmark PNGs into the embedded boot logo.

Only Python's standard library is used. Both PNGs are rendered from the
brand SVG sources by scripts/brand_asset.py (the mark from mark_white.svg and
the wordmark from wordmark.svg). This script decodes them as untrusted input, quantises
visible pixels to a <=256-entry RGBA palette (a transparent entry is always
index 0), and run-length encodes palette indices.

Output format (all integers little-endian unless stated):

    offset  size  field
    0       8     magic "FFLOGO1\\0"
    8       1     version (1)
    9       1     image count (2: mark, then wordmark)
    10      2     reserved (0)
    then for each image:
    +0      2     width  (1..4095)
    +2      2     height (1..4095)
    +4      2     palette_count (1..256)
    +6      1     flags (0)
    +7      1     reserved (0)
    +8      4     stream length in bytes
    +12     ...   palette entries, 4 bytes each: R, G, B, A
    ...     ...   RLE stream: (count, index) for count 1..254; or
                  (255, length_u16, index) for count >= 255.
                  Index must be below palette_count. Runs fill width*height
                  pixels exactly; a run that would exceed it is rejected.
"""

from __future__ import annotations

import argparse
import os
import struct
import sys
import zlib

MAGIC = b"FFLOGO1\x00"
VERSION = 1
MAX_PALETTE = 256
QUANT_BITS = 5


def read_png_rgba(path: str) -> tuple[int, int, list[tuple[int, int, int, int]]]:
    with open(path, "rb") as handle:
        data = handle.read()
    if not data.startswith(b"\x89PNG\r\n\x1a\n"):
        raise ValueError(f"{path}: not a PNG")
    position = 8
    width = height = 0
    bit_depth = color_type = interlace = -1
    compressed = bytearray()
    saw_ihdr = False
    saw_iend = False
    while position + 12 <= len(data):
        length = struct.unpack_from(">I", data, position)[0]
        kind = data[position + 4 : position + 8]
        start = position + 8
        end = start + length
        if end + 4 > len(data):
            raise ValueError(f"{path}: truncated chunk {kind!r}")
        payload = data[start:end]
        expected_crc = struct.unpack_from(">I", data, end)[0]
        actual_crc = zlib.crc32(kind + payload) & 0xFFFFFFFF
        if expected_crc != actual_crc:
            raise ValueError(f"{path}: bad CRC in chunk {kind!r}")
        position = end + 4
        if kind == b"IHDR":
            if length != 13:
                raise ValueError(f"{path}: bad IHDR length")
            width, height, bit_depth, color_type, compression, filtering, interlace = struct.unpack(
                ">IIBBBBB", payload
            )
            if compression != 0 or filtering != 0:
                raise ValueError(f"{path}: unsupported PNG compression/filter")
            if interlace != 0:
                raise ValueError(f"{path}: interlaced PNG is not supported")
            if bit_depth != 8 or color_type not in (2, 6):
                raise ValueError(f"{path}: only 8-bit RGB/RGBA PNGs are supported")
            if width == 0 or height == 0 or width > 8192 or height > 8192:
                raise ValueError(f"{path}: bad PNG dimensions {width}x{height}")
            saw_ihdr = True
        elif kind == b"IDAT":
            compressed.extend(payload)
        elif kind == b"IEND":
            saw_iend = True
            break
        elif kind in (b"IHDR", b"PLTE", b"IEND", b"tRNS"):
            pass
        elif kind and kind[0:1].isupper():
            # Unknown critical chunk: refuse rather than guess.
            raise ValueError(f"{path}: unsupported critical chunk {kind!r}")
    if not saw_ihdr or not saw_iend:
        raise ValueError(f"{path}: missing IHDR or IEND")
    try:
        raw = zlib.decompress(bytes(compressed))
    except zlib.error as error:
        raise ValueError(f"{path}: bad IDAT zlib stream: {error}") from error
    bpp = 4 if color_type == 6 else 3
    stride = width * bpp
    expected = (stride + 1) * height
    if len(raw) != expected:
        raise ValueError(f"{path}: decoded size {len(raw)} != expected {expected}")

    pixels: list[tuple[int, int, int, int]] = []
    previous = bytearray(stride)
    offset = 0
    for _ in range(height):
        filter_type = raw[offset]
        offset += 1
        row = bytearray(raw[offset : offset + stride])
        offset += stride
        if filter_type == 0:
            pass
        elif filter_type == 1:
            for x in range(bpp, stride):
                row[x] = (row[x] + row[x - bpp]) & 0xFF
        elif filter_type == 2:
            for x in range(stride):
                row[x] = (row[x] + previous[x]) & 0xFF
        elif filter_type == 3:
            for x in range(stride):
                left = row[x - bpp] if x >= bpp else 0
                row[x] = (row[x] + ((left + previous[x]) >> 1)) & 0xFF
        elif filter_type == 4:
            for x in range(stride):
                left = row[x - bpp] if x >= bpp else 0
                up = previous[x]
                up_left = previous[x - bpp] if x >= bpp else 0
                p = left + up - up_left
                pa = abs(p - left)
                pb = abs(p - up)
                pc = abs(p - up_left)
                if pa <= pb and pa <= pc:
                    predictor = left
                elif pb <= pc:
                    predictor = up
                else:
                    predictor = up_left
                row[x] = (row[x] + predictor) & 0xFF
        else:
            raise ValueError(f"{path}: bad PNG filter type {filter_type}")
        previous = row
        if color_type == 6:
            for x in range(width):
                base = x * 4
                pixels.append((row[base], row[base + 1], row[base + 2], row[base + 3]))
        else:
            for x in range(width):
                base = x * 3
                pixels.append((row[base], row[base + 1], row[base + 2], 255))
    return width, height, pixels


def quantize_palette(
    pixels: list[tuple[int, int, int, int]], max_colors: int = 255
) -> tuple[list[tuple[int, int, int, int]], dict[tuple[int, int, int, int], int]]:
    """Median-cut quantisation over 5-bit RGBA bins, keeping exact averages."""
    shift = 8 - QUANT_BITS
    hist: dict[tuple[int, int, int, int], list[int]] = {}
    for r, g, b, a in pixels:
        if a == 0:
            continue
        key = (r >> shift, g >> shift, b >> shift, a >> shift)
        entry = hist.get(key)
        if entry is None:
            hist[key] = [1, r, g, b, a]
        else:
            entry[0] += 1
            entry[1] += r
            entry[2] += g
            entry[3] += b
            entry[4] += a

    bins = sorted(hist.keys())
    boxes: list[list[tuple[int, int, int, int]]] = [bins] if bins else []

    def box_stats(box: list[tuple[int, int, int, int]]) -> tuple[int, int, int, int]:
        ranges = []
        for axis in range(4):
            values = [key[axis] for key in box]
            ranges.append(max(values) - min(values))
        best_axis = max(range(4), key=lambda axis: (ranges[axis], -axis))
        count = sum(hist[key][0] for key in box)
        return count, best_axis, ranges[best_axis], max(ranges)

    while len(boxes) < max_colors:
        best_index = -1
        best_score = -1
        for index, box in enumerate(boxes):
            if len(box) < 2:
                continue
            count, _axis, spread, widest = box_stats(box)
            if spread == 0:
                continue
            score = widest * count + spread
            if score > best_score:
                best_score = score
                best_index = index
        if best_index < 0:
            break
        box = boxes.pop(best_index)
        _count, axis, _spread, _widest = box_stats(box)
        box.sort(key=lambda key: (key[axis], key))
        total = sum(hist[key][0] for key in box)
        running = 0
        split = len(box) // 2
        for index, key in enumerate(box):
            running += hist[key][0]
            if running * 2 >= total:
                split = index + 1
                break
        split = max(1, min(len(box) - 1, split))
        boxes.append(box[:split])
        boxes.append(box[split:])

    palette: list[tuple[int, int, int, int]] = [(0, 0, 0, 0)]
    mapping: dict[tuple[int, int, int, int], int] = {}
    for box in boxes:
        count = sum(hist[key][0] for key in box)
        sums = [0, 0, 0, 0]
        for key in box:
            entry = hist[key]
            for channel in range(4):
                sums[channel] += entry[channel + 1]
        rgba = tuple((value + count // 2) // count for value in sums)
        index = len(palette)
        palette.append((rgba[0], rgba[1], rgba[2], rgba[3]))
        for key in box:
            mapping[key] = index
    if len(palette) > MAX_PALETTE:
        raise ValueError("quantised palette exceeds 256 entries")
    return palette, mapping


def encode_image(
    width: int, height: int, pixels: list[tuple[int, int, int, int]]
) -> bytes:
    if len(pixels) != width * height:
        raise ValueError("pixel count does not match dimensions")
    palette, mapping = quantize_palette(pixels)
    shift = 8 - QUANT_BITS
    indices: list[int] = []
    for r, g, b, a in pixels:
        if a == 0:
            indices.append(0)
        else:
            key = (r >> shift, g >> shift, b >> shift, a >> shift)
            indices.append(mapping[key])

    stream = bytearray()
    position = 0
    total = len(indices)
    while position < total:
        index = indices[position]
        end = position + 1
        while end < total and indices[end] == index and end - position < 0xFFFF:
            end += 1
        count = end - position
        if count <= 254:
            stream.append(count)
            stream.append(index)
        else:
            stream.append(255)
            stream.extend(struct.pack("<H", count))
            stream.append(index)
        position = end

    header = struct.pack(
        "<HHHBB", width, height, len(palette), 0, 0
    ) + struct.pack("<I", len(stream))
    palette_bytes = bytearray()
    for r, g, b, a in palette:
        palette_bytes.extend((r, g, b, a))
    return header + bytes(palette_bytes) + bytes(stream)


def build_asset(mark_path: str, wordmark_path: str) -> tuple[bytes, dict[str, int]]:
    mark_w, mark_h, mark_px = read_png_rgba(mark_path)
    word_w, word_h, word_px = read_png_rgba(wordmark_path)
    mark = encode_image(mark_w, mark_h, mark_px)
    wordmark = encode_image(word_w, word_h, word_px)
    blob = MAGIC + struct.pack("<BBH", VERSION, 2, 0) + mark + wordmark
    manifest = {
        "logo-data-bytes": len(blob),
        "logo-mark-width": mark_w,
        "logo-mark-height": mark_h,
        "logo-wordmark-width": word_w,
        "logo-wordmark-height": word_h,
        "logo-mark-encoded-bytes": len(mark),
        "logo-wordmark-encoded-bytes": len(wordmark),
    }
    return blob, manifest


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--mark", default="imgs/mark_white_transparent.png")
    parser.add_argument("--wordmark", default="imgs/wordmark_large_transparent.png")
    parser.add_argument("--out", default="build/generated/boot_logo.bin")
    parser.add_argument("--manifest", default="build/generated/boot_logo.txt")
    args = parser.parse_args()
    try:
        blob, manifest = build_asset(args.mark, args.wordmark)
    except (OSError, ValueError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    os.makedirs(os.path.dirname(os.path.abspath(args.manifest)), exist_ok=True)
    with open(args.out, "wb") as handle:
        handle.write(blob)
    lines = [f"{key}={value}" for key, value in manifest.items()]
    with open(args.manifest, "w", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")
    print(
        f"wrote {args.out}: {len(blob)} bytes "
        f"(mark {manifest['logo-mark-encoded-bytes']} bytes, "
        f"wordmark {manifest['logo-wordmark-encoded-bytes']} bytes)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
