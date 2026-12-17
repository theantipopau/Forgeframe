#!/usr/bin/env python3
"""Pure-Python lossless WebP (VP8L) encoder for the Forgeframe brand assets.

Python standard library only. The encoder writes a single VP8L stream with
one prefix-code group, the subtract-green colour transform and an optional
10-bit colour cache. It uses a hash-chain LZ77 search with backward
references, prefix-coded lengths and distances, and package-merge
length-limited Huffman codes. The output is lossless: every RGBA pixel
round-trips exactly.

The bitstream follows the WebP lossless bitstream specification:
https://developers.google.com/speed/webp/docs/webp_lossless_bitstream_specification
"""

from __future__ import annotations

import struct

MAX_CODE_LENGTH = 15
MAX_CODE_LENGTH_CODE = 7
CODE_LENGTH_ORDER = (17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15)
GREEN_ALPHABET = 256 + 24
LITERAL_ALPHABET = 256
DISTANCE_ALPHABET = 40
CACHE_BITS = 10
CACHE_SIZE = 1 << CACHE_BITS


class BitWriter:
    """LSB-first bit writer (the bit order of the VP8L bitstream)."""

    def __init__(self) -> None:
        self.bits = 0
        self.count = 0
        self.out = bytearray()

    def write(self, value: int, n_bits: int) -> None:
        if n_bits <= 0:
            return
        self.bits |= (value & ((1 << n_bits) - 1)) << self.count
        self.count += n_bits
        while self.count >= 8:
            self.out.append(self.bits & 0xFF)
            self.bits >>= 8
            self.count -= 8

    def write_code(self, code: int, length: int) -> None:
        """Write a canonical Huffman code, most significant bit first."""
        for shift in range(length - 1, -1, -1):
            self.write((code >> shift) & 1, 1)

    def finish(self) -> bytes:
        if self.count > 0:
            self.out.append(self.bits & 0xFF)
            self.bits = 0
            self.count = 0
        return bytes(self.out)


def package_merge(frequencies: list[int], max_bits: int) -> list[int]:
    """Length-limited Huffman code lengths (package-merge), deterministic."""
    n = len(frequencies)
    lengths = [0] * n
    used = [index for index, frequency in enumerate(frequencies) if frequency > 0]
    if not used:
        return lengths
    if len(used) == 1:
        lengths[used[0]] = 1
        return lengths
    # Each node is (weight, left, right, symbol); leaves have left = right = -1.
    nodes: list[tuple[int, int, int, int]] = []
    leaves = sorted(used, key=lambda index: (frequencies[index], index))
    leaf_nodes = []
    for symbol in leaves:
        leaf_nodes.append(len(nodes))
        nodes.append((frequencies[symbol], -1, -1, symbol))
    previous = leaf_nodes
    for _ in range(1, max_bits):
        packages = []
        for index in range(0, len(previous) - 1, 2):
            left_node = previous[index]
            right_node = previous[index + 1]
            weight = nodes[left_node][0] + nodes[right_node][0]
            packages.append(len(nodes))
            nodes.append((weight, left_node, right_node, -1))
        merged = []
        left = right = 0
        while left < len(leaf_nodes) and right < len(packages):
            if nodes[leaf_nodes[left]][0] <= nodes[packages[right]][0]:
                merged.append(leaf_nodes[left])
                left += 1
            else:
                merged.append(packages[right])
                right += 1
        merged.extend(leaf_nodes[left:])
        merged.extend(packages[right:])
        previous = merged
    take = 2 * len(used) - 2
    selected = previous[:take]
    stack = list(selected)
    while stack:
        node_index = stack.pop()
        _weight, left_node, right_node, symbol = nodes[node_index]
        if left_node < 0:
            lengths[symbol] += 1
        else:
            stack.append(left_node)
            stack.append(right_node)
    return lengths


def canonical_codes(lengths: list[int]) -> list[int]:
    """Canonical Huffman codes for the given code lengths."""
    max_length = max(lengths) if lengths else 0
    counts = [0] * (max_length + 1)
    for length in lengths:
        if length:
            counts[length] += 1
    next_code = [0] * (max_length + 1)
    code = 0
    for length in range(1, max_length + 1):
        code = (code + counts[length - 1]) << 1
        next_code[length] = code
    codes = [0] * len(lengths)
    for symbol, length in enumerate(lengths):
        if length:
            codes[symbol] = next_code[length]
            next_code[length] += 1
    return codes


def rle_code_lengths(lengths: list[int]) -> list[tuple[int, int, int]]:
    """Run-length encode code lengths as (symbol, extra, extra_bits) tokens."""
    tokens: list[tuple[int, int, int]] = []
    index = 0
    total = len(lengths)
    while index < total:
        value = lengths[index]
        end = index + 1
        while end < total and lengths[end] == value:
            end += 1
        run = end - index
        if value == 0:
            while run >= 11:
                count = min(run, 138)
                tokens.append((18, count - 11, 7))
                run -= count
            if run >= 3:
                tokens.append((17, run - 3, 3))
                run = 0
            while run > 0:
                tokens.append((0, 0, 0))
                run -= 1
        else:
            tokens.append((value, 0, 0))
            run -= 1
            while run >= 3:
                count = min(run, 6)
                tokens.append((16, count - 3, 2))
                run -= count
            while run > 0:
                tokens.append((value, 0, 0))
                run -= 1
        index = end
    return tokens


def write_prefix_code(writer: BitWriter, lengths: list[int]) -> None:
    """Write one normal code-length prefix code for an alphabet."""
    tokens = rle_code_lengths(lengths)
    frequencies = [0] * 19
    for symbol, _extra, _extra_bits in tokens:
        frequencies[symbol] += 1
    code_lengths = package_merge(frequencies, MAX_CODE_LENGTH_CODE)
    if max(code_lengths) == 0:
        code_lengths[0] = 1
    codes = canonical_codes(code_lengths)
    writer.write(0, 1)  # normal code length code (1 would be simple)
    last = 0
    for index, symbol in enumerate(CODE_LENGTH_ORDER):
        if code_lengths[symbol]:
            last = index
    num_code_lengths = max(4, last + 1)
    writer.write(num_code_lengths - 4, 4)
    for index in range(num_code_lengths):
        writer.write(code_lengths[CODE_LENGTH_ORDER[index]], 3)
    writer.write(0, 1)  # max_symbol = full alphabet size
    single = sum(1 for length in code_lengths if length) == 1
    for symbol, extra, extra_bits in tokens:
        if not single:
            writer.write_code(codes[symbol], code_lengths[symbol])
        if extra_bits:
            writer.write(extra, extra_bits)


def prefix_encode(value: int, max_code: int) -> tuple[int, int, int]:
    """Encode a length or distance value as (prefix_code, extra, extra_bits)."""
    if value < 5:
        return value - 1, 0, 0
    for code in range(4, max_code + 1):
        extra_bits = (code - 2) >> 1
        offset = (2 + (code & 1)) << extra_bits
        if value - 1 < offset + (1 << extra_bits):
            return code, value - 1 - offset, extra_bits
    raise ValueError(f"value {value} is too large for prefix code {max_code}")


# The 120 short distance codes: (dx, dy) offsets around the current pixel.
SHORT_DISTANCE_MAP = (
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2),
    (-1, 2), (2, 1), (-2, 1), (2, 2), (-2, 2), (0, 3), (3, 0),
    (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3), (3, 2),
    (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1),
    (3, 3), (-3, 3), (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5),
    (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0), (1, 5), (-1, 5),
    (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4),
    (-4, 4), (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0),
    (1, 6), (-1, 6), (6, 1), (-6, 1), (2, 6), (-2, 6), (6, 2),
    (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5),
    (-5, 5), (7, 1), (-7, 1), (4, 6), (-4, 6), (6, 4), (-6, 4),
    (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7), (7, 3),
    (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7),
    (-4, 7), (7, 4), (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6),
    (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5), (8, 4), (6, 7),
    (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6),
    (8, 7),
)


def short_distance_codes(width: int) -> dict[int, int]:
    """Map small scan-line distances to their shortest distance code (1..120)."""
    codes: dict[int, int] = {}
    for index, (dx, dy) in enumerate(SHORT_DISTANCE_MAP):
        distance = dx + dy * width
        if distance < 1:
            distance = 1
        if distance <= 120 and distance not in codes:
            codes[distance] = index + 1
    return codes


def distance_value(distance: int, width: int, short_codes: dict[int, int]) -> int | None:
    """Distance value for a pixel distance, or None when no code exists."""
    if distance == 1:
        return 2
    if distance == width:
        return 1
    if distance <= 120:
        return short_codes.get(distance)
    if distance <= 1048576 - 120:
        return distance + 120
    return None


def tokenize(pixels: list[int], width: int, height: int) -> list[tuple]:
    """Greedy LZ77 tokenisation with a hash chain over recent pixel positions."""
    total = len(pixels)
    short_codes = short_distance_codes(width)
    hash_bits = 16
    hash_mask = (1 << hash_bits) - 1
    chain_limit = 8
    buckets: list[list[int]] = [[] for _ in range(1 << hash_bits)]

    def pixel_hash(index: int) -> int | None:
        if index + 2 >= total:
            return None
        value = (
            (pixels[index] * 0x9E3779B1)
            ^ (pixels[index + 1] * 0x85EBCA77)
            ^ (pixels[index + 2] * 0xC2B2AE3D)
        )
        return (value >> 7) & hash_mask

    inserted = 0

    def insert_until(end: int) -> None:
        nonlocal inserted
        while inserted < end:
            key = pixel_hash(inserted)
            if key is not None:
                bucket = buckets[key]
                bucket.append(inserted)
                if len(bucket) > chain_limit:
                    del bucket[0]
            inserted += 1

    tokens: list[tuple] = []
    index = 0
    while index < total:
        insert_until(index)
        best_length = 0
        best_distance = 0
        if index >= 1 and pixels[index] == pixels[index - 1]:
            end = index
            limit = min(total, index + 4096)
            while end < limit and pixels[end] == pixels[index - 1]:
                end += 1
            run = end - index
            if run > best_length:
                best_length = run
                best_distance = 1
        if width > 1 and index >= width and pixels[index] == pixels[index - width]:
            end = index
            limit = min(total, index + 4096)
            while end < limit and pixels[end] == pixels[end - width]:
                end += 1
            run = end - index
            if run > best_length:
                best_length = run
                best_distance = width
        key = pixel_hash(index)
        if key is not None:
            bucket = buckets[key]
            max_length = min(4096, total - index)
            for candidate in reversed(bucket):
                distance = index - candidate
                if distance <= 0 or pixels[candidate] != pixels[index]:
                    continue
                if distance != 1 and distance != width and distance <= 120 and distance not in short_codes:
                    continue
                if distance > 1048576 - 120:
                    continue
                length = 1
                while length < max_length and pixels[index + length] == pixels[candidate + length]:
                    length += 1
                if length > best_length:
                    best_length = length
                    best_distance = distance
        if best_length >= 2:
            length_code, length_extra, length_extra_bits = prefix_encode(best_length, 23)
            value = distance_value(best_distance, width, short_codes)
            if value is None:
                value = 2 if best_distance == 1 else 1
            distance_code, distance_extra, distance_extra_bits = prefix_encode(value, 39)
            tokens.append(
                (
                    "copy",
                    length_code,
                    length_extra,
                    length_extra_bits,
                    distance_code,
                    distance_extra,
                    distance_extra_bits,
                )
            )
            insert_until(index + best_length)
            index += best_length
        else:
            pixel = pixels[index]
            tokens.append(
                (
                    "lit",
                    (pixel >> 8) & 0xFF,
                    (pixel >> 16) & 0xFF,
                    pixel & 0xFF,
                    (pixel >> 24) & 0xFF,
                )
            )
            insert_until(index + 1)
            index += 1
    return tokens


def cache_index(pixel: int, bits: int) -> int:
    return ((0x1E35A7BD * pixel) & 0xFFFFFFFF) >> (32 - bits)


def encode_webp_lossless(
    width: int,
    height: int,
    pixels: list[tuple[int, int, int, int]],
    subtract_green: bool = True,
    cache_bits: int = CACHE_BITS,
) -> bytes:
    """Encode RGBA pixels as a lossless WebP file (RIFF/WEBP/VP8L)."""
    if width <= 0 or height <= 0 or width > 16384 or height > 16384:
        raise ValueError(f"bad WebP dimensions {width}x{height}")
    if len(pixels) != width * height:
        raise ValueError("pixel count does not match dimensions")
    alpha_used = 1 if any(a != 255 for _r, _g, _b, a in pixels) else 0
    if subtract_green:
        # Bijective colour transform: red and blue become deltas against green.
        # The decoder adds green back to both channels.
        pixels = [((r - g) & 0xFF, g, (b - g) & 0xFF, a) for r, g, b, a in pixels]
    argb = [(a << 24) | (r << 16) | (g << 8) | b for r, g, b, a in pixels]

    raw_tokens = tokenize(argb, width, height)
    cache_size = 1 << cache_bits if cache_bits else 0
    cache = [0] * cache_size
    tokens: list[tuple] = []
    position = 0
    for token in raw_tokens:
        if token[0] == "lit":
            pixel = argb[position]
            index = cache_index(pixel, cache_bits) if cache_size else 0
            if cache_size and cache[index] == pixel:
                tokens.append(("cache", index))
            else:
                _kind, g, r, b, a = token
                tokens.append(("lit", g, r, b, a))
            if cache_size:
                cache[index] = pixel
            position += 1
        else:
            _kind, length_code, length_extra, length_extra_bits, distance_code, distance_extra, distance_extra_bits = token
            tokens.append(token)
            if length_code < 4:
                length = length_code + 1
            else:
                extra_bits = (length_code - 2) >> 1
                length = ((2 + (length_code & 1)) << extra_bits) + length_extra + 1
            for offset in range(length):
                pixel = argb[position + offset]
                if cache_size:
                    cache[cache_index(pixel, cache_bits)] = pixel
            position += length
    green_freq = [0] * (GREEN_ALPHABET + cache_size)
    red_freq = [0] * LITERAL_ALPHABET
    blue_freq = [0] * LITERAL_ALPHABET
    alpha_freq = [0] * LITERAL_ALPHABET
    distance_freq = [0] * DISTANCE_ALPHABET
    for token in tokens:
        if token[0] == "lit":
            _kind, g, r, b, a = token
            green_freq[g] += 1
            red_freq[r] += 1
            blue_freq[b] += 1
            alpha_freq[a] += 1
        elif token[0] == "cache":
            green_freq[GREEN_ALPHABET + token[1]] += 1
        else:
            _kind, length_code, _le, _leb, distance_code, _de, _deb = token
            green_freq[256 + length_code] += 1
            distance_freq[distance_code] += 1
    for frequencies in (green_freq, red_freq, blue_freq, alpha_freq, distance_freq):
        if not any(frequencies):
            frequencies[0] = 1

    alphabets = (green_freq, red_freq, blue_freq, alpha_freq, distance_freq)
    lengths = [package_merge(frequencies, MAX_CODE_LENGTH) for frequencies in alphabets]
    codes = [canonical_codes(item) for item in lengths]
    single = [sum(1 for length in item if length) == 1 for item in lengths]

    writer = BitWriter()
    writer.write(0x2F, 8)  # VP8L signature
    writer.write(width - 1, 14)
    writer.write(height - 1, 14)
    writer.write(alpha_used, 1)
    writer.write(0, 3)  # version
    if subtract_green:
        writer.write(1, 1)  # transform present
        writer.write(2, 2)  # subtract green
        writer.write(0, 1)  # no further transforms
    else:
        writer.write(0, 1)  # no transforms
    if cache_size:
        writer.write(1, 1)  # color cache present
        writer.write(cache_bits, 4)
    else:
        writer.write(0, 1)  # no color cache
    writer.write(0, 1)  # single prefix-code group
    for item in lengths:
        write_prefix_code(writer, item)

    def write_symbol(alphabet_index: int, symbol: int) -> None:
        if not single[alphabet_index]:
            writer.write_code(codes[alphabet_index][symbol], lengths[alphabet_index][symbol])

    for token in tokens:
        if token[0] == "lit":
            _kind, g, r, b, a = token
            write_symbol(0, g)
            write_symbol(1, r)
            write_symbol(2, b)
            write_symbol(3, a)
        elif token[0] == "cache":
            write_symbol(0, GREEN_ALPHABET + token[1])
        else:
            _kind, length_code, length_extra, length_extra_bits, distance_code, distance_extra, distance_extra_bits = token
            write_symbol(0, 256 + length_code)
            writer.write(length_extra, length_extra_bits)
            write_symbol(4, distance_code)
            writer.write(distance_extra, distance_extra_bits)

    payload = writer.finish()
    chunk = b"VP8L" + struct.pack("<I", len(payload)) + payload
    if len(payload) % 2:
        chunk += b"\x00"
    riff = b"RIFF" + struct.pack("<I", 4 + len(chunk)) + b"WEBP" + chunk
    return riff
