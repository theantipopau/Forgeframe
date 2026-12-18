#!/usr/bin/env python3
"""Render the Forgeframe brand assets from the SVG sources in assets/brand/src/.

Python standard library only. No bitmap is drawn or edited by hand: every
brand image, icon entry and site image is rendered from the SVG sources, and
the kernel boot logo is built from the rendered white mark and the rendered
wordmark PNG. The two QEMU captures (imgs/boot-screen.png and
imgs/boot-screen-800x600.png) are real screenshots; the site WebP is encoded
from imgs/boot-screen.png and the review sheet compares it with the pre-v2
capture in assets/brand/reference/old-boot-screen.png and the old wordmark
raster in assets/brand/reference/old-wordmark.png.

Sources (assets/brand/src/):
  mark_colour.svg   mark for light backgrounds: brand ink frame, orange ember
  mark_white.svg    mark for dark backgrounds: white frame, orange ember
  mark_dark.svg     mark on a dark rounded tile (#0c0f14)
  app_icon_512.svg  rounded app icon tile (#1b2430) with the white mark
  wordmark.svg      "Forgeframe OS" wordmark: white Forgeframe, blue OS
  wordmark_ink.svg  "Forgeframe OS" wordmark: brand ink Forgeframe, blue OS
                    (same glyph paths as wordmark.svg; only fills differ)
  lockup_horizontal.svg  white mark + wordmark.svg (nested SVG image)
  hero_banner.svg   dark 1672x501 banner with stripes, mark and wordmark.svg

Outputs:
  imgs/mark_colour_transparent.png, imgs/mark_white_transparent.png,
  imgs/mark_large_ondark.png, imgs/app_icon_512.png,
  imgs/wordmark_large_transparent.png,
  imgs/lockup_horizontal_transparent.png, imgs/hero_banner_ondark.png,
  imgs/img_suite.png, imgs/forgeframe.ico (16..256)
  site/assets/mark.webp, site/assets/favicon.png, site/assets/hero-banner.webp,
  site/assets/boot-screen.webp
  build/generated/boot_logo.bin and boot_logo.txt
  assets/brand/brand_sheet.png

Colours: brand orange #ff8a3d (the legacy Forgeframe orange noted in
docs/specs/tokens.md), brand ink #1b2430 (dark color_bg / light color_text),
boot background #0c0f14, tile border #3a4a5e.

The script supports only the SVG subset used by the brand sources: <svg>,
<title>, <desc>, <g transform="translate(...) scale(...)">, <path>, <rect>,
<circle>, <polygon> and <image href="*.png|*.svg">. Shapes use solid fills
(#rrggbb or #rrggbbaa); there is no stroke, gradient, text, filter, CSS or
script. Rasterising is 4x supersampled scanline coverage with area-filtered
image scaling; an SVG <image> is rendered at its destination size.

Usage:
  python scripts/brand_asset.py                 render every asset in place
  python scripts/brand_asset.py --no-brand-sheet  skip the review sheet
  python scripts/brand_asset.py --check         render to a temp directory and
                                                compare with the committed files
Exit status: 0 success, 1 error or (with --check) a mismatch.
"""

from __future__ import annotations

import argparse
import math
import os
import re
import shutil
import struct
import sys
import tempfile
import xml.etree.ElementTree as ET
import zlib

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)

import font_asset
import icon_asset
import logo_asset
import webp_lossless

ROOT = os.path.dirname(SCRIPT_DIR)
SRC_DIR = os.path.join(ROOT, "assets", "brand", "src")

LOGO_BUDGET_BYTES = 150 * 1024

MARK_SIZES = (16, 24, 32, 48, 64, 128, 256, 512)
ICO_SIZES = (16, 24, 32, 48, 64, 128, 256)
SUPERSAMPLE = 4

# Committed files written by this script, relative to the repository root.
COMMITTED_OUTPUTS = (
    "imgs/mark_colour_transparent.png",
    "imgs/mark_white_transparent.png",
    "imgs/mark_large_ondark.png",
    "imgs/app_icon_512.png",
    "imgs/wordmark_large_transparent.png",
    "imgs/lockup_horizontal_transparent.png",
    "imgs/hero_banner_ondark.png",
    "imgs/img_suite.png",
    "imgs/forgeframe.ico",
    "site/assets/mark.webp",
    "site/assets/favicon.png",
    "site/assets/wordmark.webp",
    "site/assets/hero-banner.webp",
    "site/assets/boot-screen.webp",
    "assets/brand/brand_sheet.png",
)


class BrandError(Exception):
    """Raised when a brand SVG source or asset input is invalid."""


# ---------------------------------------------------------------------------
# PNG writer and ICO writer.
# ---------------------------------------------------------------------------


def png_bytes(width: int, height: int, rgba: bytes | bytearray) -> bytes:
    """Encode straight 8-bit RGBA pixels as a PNG file."""
    if width <= 0 or height <= 0:
        raise BrandError(f"bad PNG size {width}x{height}")
    if len(rgba) != width * height * 4:
        raise BrandError("PNG pixel count does not match dimensions")
    stride = width * 4
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        raw += rgba[y * stride : (y + 1) * stride]

    def chunk(kind: bytes, payload: bytes) -> bytes:
        body = kind + payload
        return (
            struct.pack(">I", len(payload))
            + body
            + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)
        )

    data = b"\x89PNG\r\n\x1a\n"
    data += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    data += chunk(b"IEND", b"")
    return data


def png_bytes_rgb(width: int, height: int, rgb: bytes | bytearray) -> bytes:
    """Encode opaque 8-bit RGB pixels as a PNG file."""
    if len(rgb) != width * height * 3:
        raise BrandError("RGB pixel count does not match dimensions")
    stride = width * 3
    raw = bytearray()
    for y in range(height):
        raw.append(0)
        raw += rgb[y * stride : (y + 1) * stride]

    def chunk(kind: bytes, payload: bytes) -> bytes:
        body = kind + payload
        return (
            struct.pack(">I", len(payload))
            + body
            + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)
        )

    data = b"\x89PNG\r\n\x1a\n"
    data += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    data += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    data += chunk(b"IEND", b"")
    return data


def ico_bytes(entries: list[tuple[int, bytes]]) -> bytes:
    """Encode (size, PNG bytes) entries as an ICO with PNG-compressed images."""
    count = len(entries)
    directory = bytearray()
    data = bytearray()
    offset = 6 + 16 * count
    for size, png in entries:
        if not 1 <= size <= 256:
            raise BrandError(f"bad ICO size {size}")
        dimension = 0 if size == 256 else size
        directory += struct.pack("<BBBBHHII", dimension, dimension, 0, 0, 1, 32, len(png), offset)
        data += png
        offset += len(png)
    return struct.pack("<HHH", 0, 1, count) + bytes(directory) + bytes(data)


# ---------------------------------------------------------------------------
# SVG parsing (strict subset) and rasterising.
# ---------------------------------------------------------------------------

_ALLOWED_ATTRS = {
    "svg": {"xmlns", "viewBox", "width", "height"},
    "title": set(),
    "desc": set(),
    "g": {"transform"},
    "path": {"d", "fill", "fill-rule"},
    "rect": {"x", "y", "width", "height", "rx", "ry", "fill"},
    "circle": {"cx", "cy", "r", "fill"},
    "polygon": {"points", "fill"},
    "image": {"href", "x", "y", "width", "height"},
}
_TRANSFORM_RE = re.compile(r"\s*(translate|scale)\s*\(([^)]*)\)\s*,?\s*")
_NUMBER_RE = re.compile(r"[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?")
_HEX_COLOUR_RE = re.compile(r"^#([0-9a-fA-F]{6})([0-9a-fA-F]{2})?$")


def _local(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def _numbers(text: str, where: str) -> list[float]:
    values: list[float] = []
    position = 0
    while position < len(text):
        ch = text[position]
        if ch in " \t\r\n,":
            position += 1
            continue
        match = _NUMBER_RE.match(text, position)
        if not match:
            raise BrandError(f"{where}: bad number at {text[position:position + 12]!r}")
        values.append(float(match.group(0)))
        position = match.end()
    return values


def _parse_colour(text: str | None, where: str) -> tuple[int, int, int, int] | None:
    if text is None:
        raise BrandError(f"{where}: missing fill")
    if text == "none":
        return None
    match = _HEX_COLOUR_RE.match(text)
    if not match:
        raise BrandError(f"{where}: unsupported fill {text!r} (use #rrggbb or #rrggbbaa)")
    rgb = match.group(1)
    alpha = int(match.group(2), 16) if match.group(2) else 255
    return (int(rgb[0:2], 16), int(rgb[2:4], 16), int(rgb[4:6], 16), alpha)


def _parse_transform(text: str, where: str) -> tuple[float, float, float, float]:
    """Return the matrix (a, d, e, f) for x' = a*x + e, y' = d*y + f."""
    a, d, e, f = 1.0, 1.0, 0.0, 0.0
    position = 0
    while position < len(text):
        match = _TRANSFORM_RE.match(text, position)
        if not match:
            raise BrandError(f"{where}: unsupported transform {text[position:position + 24]!r}")
        kind = match.group(1)
        values = _numbers(match.group(2), where)
        if kind == "translate":
            if len(values) == 1:
                tx, ty = values[0], 0.0
            elif len(values) == 2:
                tx, ty = values
            else:
                raise BrandError(f"{where}: translate expects 1 or 2 numbers")
            e += a * tx
            f += d * ty
        else:
            if len(values) == 1:
                sx = sy = values[0]
            elif len(values) == 2:
                sx, sy = values
            else:
                raise BrandError(f"{where}: scale expects 1 or 2 numbers")
            a *= sx
            d *= sy
        position = match.end()
    return (a, d, e, f)


def _compose(parent: tuple[float, float, float, float], child: tuple[float, float, float, float]) -> tuple[float, float, float, float]:
    pa, pd, pe, pf = parent
    ca, cd, ce, cf = child
    return (pa * ca, pd * cd, pa * ce + pe, pd * cf + pf)


def _apply(matrix: tuple[float, float, float, float], points: list[tuple[float, float]]) -> list[tuple[float, float]]:
    a, d, e, f = matrix
    return [(a * x + e, d * y + f) for x, y in points]


def _rounded_rect_points(x: float, y: float, w: float, h: float, rx: float, ry: float) -> list[tuple[float, float]]:
    rx = min(rx, w / 2.0)
    ry = min(ry, h / 2.0)
    if rx <= 0.0 or ry <= 0.0:
        return [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
    points: list[tuple[float, float]] = []
    corners = (
        (x + rx, y + ry, math.pi, 1.5 * math.pi),
        (x + w - rx, y + ry, 1.5 * math.pi, 2.0 * math.pi),
        (x + w - rx, y + h - ry, 0.0, 0.5 * math.pi),
        (x + rx, y + h - ry, 0.5 * math.pi, math.pi),
    )
    for cx, cy, a0, a1 in corners:
        for index in range(17):
            angle = a0 + (a1 - a0) * index / 16.0
            points.append((cx + rx * math.cos(angle), cy + ry * math.sin(angle)))
    return points


def _circle_points(cx: float, cy: float, r: float) -> list[tuple[float, float]]:
    return [
        (cx + r * math.cos(2.0 * math.pi * index / 96.0), cy + r * math.sin(2.0 * math.pi * index / 96.0))
        for index in range(96)
    ]


class Scene:
    __slots__ = ("width", "height", "ops")

    def __init__(self, width: int, height: int) -> None:
        self.width = width
        self.height = height
        self.ops: list[tuple] = []


def _parse_svg(path: str, out_width: int | None, out_height: int | None) -> Scene:
    source_name = os.path.basename(path)
    try:
        tree = ET.parse(path)
    except (OSError, ET.ParseError) as error:
        raise BrandError(f"{source_name}: cannot parse SVG: {error}") from error
    root = tree.getroot()
    if _local(root.tag) != "svg":
        raise BrandError(f"{source_name}: root element must be <svg>")
    _check_attrs(root, "svg", source_name)
    view_box = root.attrib.get("viewBox")
    if view_box is None:
        raise BrandError(f"{source_name}: missing viewBox")
    vb = _numbers(view_box, f"{source_name}: viewBox")
    if len(vb) != 4 or vb[2] <= 0.0 or vb[3] <= 0.0:
        raise BrandError(f"{source_name}: bad viewBox {view_box!r}")
    vb_x, vb_y, vb_w, vb_h = vb
    attr_w = root.attrib.get("width")
    attr_h = root.attrib.get("height")
    natural_w = int(round(_numbers(attr_w, f"{source_name}: width")[0])) if attr_w else int(round(vb_w))
    natural_h = int(round(_numbers(attr_h, f"{source_name}: height")[0])) if attr_h else int(round(vb_h))
    if out_width is None and out_height is None:
        width, height = natural_w, natural_h
    elif out_width is not None and out_height is None:
        width = int(out_width)
        height = max(1, int(round(out_width * vb_h / vb_w)))
    elif out_width is None and out_height is not None:
        height = int(out_height)
        width = max(1, int(round(out_height * vb_w / vb_h)))
    else:
        width, height = int(out_width), int(out_height)
    if width <= 0 or height <= 0 or width > 4096 or height > 4096:
        raise BrandError(f"{source_name}: bad output size {width}x{height}")
    kx = width / vb_w
    ky = height / vb_h
    base = (kx, ky, -vb_x * kx, -vb_y * ky)
    scene = Scene(width, height)
    _walk_children(root, base, scene, source_name, os.path.dirname(os.path.abspath(path)))
    return scene


def _check_attrs(element: ET.Element, tag: str, where: str) -> None:
    allowed = _ALLOWED_ATTRS[tag]
    for key in element.attrib:
        name = _local(key)
        if name not in allowed:
            raise BrandError(f"{where}: unsupported attribute {name!r} on <{tag}>")


def _walk_children(
    parent: ET.Element,
    matrix: tuple[float, float, float, float],
    scene: Scene,
    where: str,
    base_dir: str,
) -> None:
    for child in parent:
        tag = _local(child.tag)
        if tag not in _ALLOWED_ATTRS:
            raise BrandError(f"{where}: unsupported element <{tag}>")
        _check_attrs(child, tag, where)
        if tag in ("title", "desc"):
            continue
        if tag == "g":
            transform = child.attrib.get("transform")
            local = _parse_transform(transform, where) if transform else (1.0, 1.0, 0.0, 0.0)
            _walk_children(child, _compose(matrix, local), scene, where, base_dir)
            continue
        _emit_shape(tag, child, matrix, scene, where, base_dir)


def _emit_shape(
    tag: str,
    element: ET.Element,
    matrix: tuple[float, float, float, float],
    scene: Scene,
    where: str,
    base_dir: str,
) -> None:
    if tag == "image":
        href = element.attrib.get("href")
        if not href:
            raise BrandError(f"{where}: <image> needs href")
        if re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*:", href) or href.startswith("//"):
            raise BrandError(f"{where}: <image> href must be a local relative PNG or SVG, got {href!r}")
        image_path = os.path.normpath(os.path.join(base_dir, href))
        lower = image_path.lower()
        if not (lower.endswith(".png") or lower.endswith(".svg")):
            raise BrandError(f"{where}: <image> href must be a PNG or SVG, got {href!r}")
        if not os.path.isfile(image_path):
            raise BrandError(f"{where}: <image> file not found: {href}")
        x = _numbers(element.attrib.get("x", "0"), where)
        y = _numbers(element.attrib.get("y", "0"), where)
        w = _numbers(element.attrib.get("width", ""), where)
        h = _numbers(element.attrib.get("height", ""), where)
        if len(x) != 1 or len(y) != 1 or len(w) != 1 or len(h) != 1 or w[0] <= 0 or h[0] <= 0:
            raise BrandError(f"{where}: <image> needs x, y, width, height")
        a, d, e, f = matrix
        if a <= 0.0 or d <= 0.0:
            raise BrandError(f"{where}: <image> transform must not rotate or mirror")
        x0 = a * x[0] + e
        y0 = d * y[0] + f
        x1 = a * (x[0] + w[0]) + e
        y1 = d * (y[0] + h[0]) + f
        scene.ops.append(
            (
                "image_svg" if lower.endswith(".svg") else "image",
                image_path,
                int(round(x0)),
                int(round(y0)),
                max(1, int(round(x1 - x0))),
                max(1, int(round(y1 - y0))),
            )
        )
        return
    colour = _parse_colour(element.attrib.get("fill"), where)
    rule = "nonzero"
    if tag == "path":
        rule = element.attrib.get("fill-rule", "nonzero")
        if rule not in ("nonzero", "evenodd"):
            raise BrandError(f"{where}: bad fill-rule {rule!r}")
        d = element.attrib.get("d")
        if not d:
            raise BrandError(f"{where}: <path> needs d")
        try:
            subpaths = icon_asset.parse_path(d, where)
        except icon_asset.IconError as error:
            raise BrandError(str(error)) from error
        polygons = [_apply(matrix, subpath) for subpath in subpaths]
    elif tag == "rect":
        x = _numbers(element.attrib.get("x", "0"), where)
        y = _numbers(element.attrib.get("y", "0"), where)
        w = _numbers(element.attrib.get("width", ""), where)
        h = _numbers(element.attrib.get("height", ""), where)
        if len(x) != 1 or len(y) != 1 or len(w) != 1 or len(h) != 1 or w[0] <= 0.0 or h[0] <= 0.0:
            raise BrandError(f"{where}: <rect> needs x, y, width, height")
        rx_text = element.attrib.get("rx")
        ry_text = element.attrib.get("ry")
        rx = _numbers(rx_text, where) if rx_text is not None else None
        ry = _numbers(ry_text, where) if ry_text is not None else None
        if rx is not None and len(rx) != 1:
            raise BrandError(f"{where}: bad rect rx")
        if ry is not None and len(ry) != 1:
            raise BrandError(f"{where}: bad rect ry")
        rx_value = rx[0] if rx is not None else (ry[0] if ry is not None else 0.0)
        ry_value = ry[0] if ry is not None else rx_value
        if rx_value < 0.0 or ry_value < 0.0:
            raise BrandError(f"{where}: negative rect radius")
        polygons = [_apply(matrix, _rounded_rect_points(x[0], y[0], w[0], h[0], rx_value, ry_value))]
    elif tag == "circle":
        cx = _numbers(element.attrib.get("cx", "0"), where)
        cy = _numbers(element.attrib.get("cy", "0"), where)
        r = _numbers(element.attrib.get("r", ""), where)
        if len(cx) != 1 or len(cy) != 1 or len(r) != 1 or r[0] <= 0.0:
            raise BrandError(f"{where}: <circle> needs cx, cy, r")
        polygons = [_apply(matrix, _circle_points(cx[0], cy[0], r[0]))]
    elif tag == "polygon":
        raw = element.attrib.get("points")
        if not raw:
            raise BrandError(f"{where}: <polygon> needs points")
        values = _numbers(raw, where)
        if len(values) < 6 or len(values) % 2 != 0:
            raise BrandError(f"{where}: <polygon> needs at least 3 points")
        points = [(values[index], values[index + 1]) for index in range(0, len(values), 2)]
        polygons = [_apply(matrix, points)]
    else:  # pragma: no cover - guarded above
        raise BrandError(f"{where}: unsupported element <{tag}>")
    if colour is not None:
        scene.ops.append(("polygons", polygons, colour, rule == "evenodd"))


class Raster:
    """Premultiplied 8-bit RGBA canvas."""

    __slots__ = ("width", "height", "data")

    def __init__(self, width: int, height: int) -> None:
        self.width = width
        self.height = height
        self.data = bytearray(width * height * 4)

    def fill_polygons(
        self,
        polygons: list[list[tuple[float, float]]],
        colour: tuple[int, int, int, int],
        evenodd: bool,
    ) -> None:
        edges: list[tuple[float, float, float, float, int]] = []
        for polygon in polygons:
            count = len(polygon)
            for index in range(count):
                x0, y0 = polygon[index]
                x1, y1 = polygon[(index + 1) % count]
                if y0 == y1:
                    continue
                if y0 < y1:
                    edges.append((y0, y1, x0, (x1 - x0) / (y1 - y0), 1))
                else:
                    edges.append((y1, y0, x1, (x0 - x1) / (y0 - y1), -1))
        if not edges:
            return
        width, height = self.width, self.height
        red, green, blue, fill_alpha = colour
        if fill_alpha == 0:
            return
        red_p = red * fill_alpha // 255
        green_p = green * fill_alpha // 255
        blue_p = blue * fill_alpha // 255
        min_y = max(0, int(math.floor(min(edge[0] for edge in edges))))
        max_y = min(height, int(math.ceil(max(edge[1] for edge in edges))))
        data = self.data
        ss = SUPERSAMPLE
        for py in range(min_y, max_y):
            coverage = [0.0] * width
            touched = False
            for sample in range(ss):
                y = py + (sample + 0.5) / ss
                crossings: list[tuple[float, int]] = []
                for y0, y1, x_at, slope, direction in edges:
                    if y0 <= y < y1:
                        crossings.append((x_at + (y - y0) * slope, direction))
                if not crossings:
                    continue
                crossings.sort()
                spans: list[tuple[float, float]] = []
                if evenodd:
                    for index in range(0, len(crossings) - 1, 2):
                        spans.append((crossings[index][0], crossings[index + 1][0]))
                else:
                    winding = 0
                    start_x = 0.0
                    for x, direction in crossings:
                        previous = winding
                        winding += direction
                        if previous == 0 and winding != 0:
                            start_x = x
                        elif previous != 0 and winding == 0:
                            spans.append((start_x, x))
                for x0, x1 in spans:
                    if x1 <= 0.0 or x0 >= width or x1 <= x0:
                        continue
                    x0c = max(0.0, x0)
                    x1c = min(float(width), x1)
                    first = int(x0c)
                    last = int(math.ceil(x1c)) - 1
                    for px in range(first, last + 1):
                        overlap = min(px + 1.0, x1c) - max(float(px), x0c)
                        if overlap > 0.0:
                            coverage[px] += overlap / ss
                            touched = True
            if not touched:
                continue
            row = py * width * 4
            for px in range(width):
                value = coverage[px]
                if value <= 0.0:
                    continue
                if value > 1.0:
                    value = 1.0
                cov = int(value * 255.0 + 0.5)
                if cov == 0:
                    continue
                effective = (fill_alpha * cov + 127) // 255
                if effective == 0:
                    continue
                sr = (red_p * cov + 127) // 255
                sg = (green_p * cov + 127) // 255
                sb = (blue_p * cov + 127) // 255
                inv = 255 - effective
                base = row + px * 4
                data[base] = min(255, sr + (data[base] * inv + 127) // 255)
                data[base + 1] = min(255, sg + (data[base + 1] * inv + 127) // 255)
                data[base + 2] = min(255, sb + (data[base + 2] * inv + 127) // 255)
                data[base + 3] = min(255, effective + (data[base + 3] * inv + 127) // 255)

    def blend_premul(self, dx: int, dy: int, dw: int, dh: int, premul: list[float]) -> None:
        width, height = self.width, self.height
        x0 = max(0, dx)
        y0 = max(0, dy)
        x1 = min(width, dx + dw)
        y1 = min(height, dy + dh)
        if x1 <= x0 or y1 <= y0:
            return
        data = self.data
        for py in range(y0, y1):
            src_row = (py - dy) * dw * 4
            dst_row = py * width * 4
            for px in range(x0, x1):
                source = src_row + (px - dx) * 4
                sa = premul[source + 3]
                if sa <= 0.0:
                    continue
                base = dst_row + px * 4
                if sa >= 254.5:
                    data[base] = min(255, int(premul[source] + 0.5))
                    data[base + 1] = min(255, int(premul[source + 1] + 0.5))
                    data[base + 2] = min(255, int(premul[source + 2] + 0.5))
                    data[base + 3] = 255
                    continue
                inv = (255.0 - sa) / 255.0
                data[base] = min(255, int(premul[source] + data[base] * inv + 0.5))
                data[base + 1] = min(255, int(premul[source + 1] + data[base + 1] * inv + 0.5))
                data[base + 2] = min(255, int(premul[source + 2] + data[base + 2] * inv + 0.5))
                data[base + 3] = min(255, int(sa + data[base + 3] * inv + 0.5))

    def rgba_bytes(self) -> bytearray:
        width, height = self.width, self.height
        source = self.data
        out = bytearray(width * height * 4)
        for index in range(0, width * height * 4, 4):
            alpha = source[index + 3]
            if alpha == 255:
                out[index] = source[index]
                out[index + 1] = source[index + 1]
                out[index + 2] = source[index + 2]
                out[index + 3] = 255
            elif alpha != 0:
                out[index] = min(255, (source[index] * 255 + alpha // 2) // alpha)
                out[index + 1] = min(255, (source[index + 1] * 255 + alpha // 2) // alpha)
                out[index + 2] = min(255, (source[index + 2] * 255 + alpha // 2) // alpha)
                out[index + 3] = alpha
        return out

    def rgba_list(self) -> list[tuple[int, int, int, int]]:
        raw = self.rgba_bytes()
        return [
            (raw[index], raw[index + 1], raw[index + 2], raw[index + 3])
            for index in range(0, len(raw), 4)
        ]


def _area_spans(src_len: int, dst_len: int) -> list[list[tuple[int, float]]]:
    spans: list[list[tuple[int, float]]] = []
    scale = src_len / dst_len
    for index in range(dst_len):
        s0 = index * scale
        s1 = (index + 1) * scale
        width = s1 - s0
        first = int(math.floor(s0))
        last = min(src_len, int(math.ceil(s1)))
        parts: list[tuple[int, float]] = []
        for source in range(first, last):
            overlap = min(s1, source + 1.0) - max(s0, float(source))
            if overlap > 0.0:
                parts.append((source, overlap / width))
        spans.append(parts)
    return spans


def resample_premul(
    src_w: int,
    src_h: int,
    pixels: list[tuple[int, int, int, int]] | bytearray | bytes,
    dst_w: int,
    dst_h: int,
) -> list[float]:
    """Area-filter an RGBA image to (dst_w, dst_h); return premultiplied floats."""
    if len(pixels) == src_w * src_h * 4 and not isinstance(pixels, list):
        def pixel(index: int) -> tuple[int, int, int, int]:
            base = index * 4
            return (pixels[base], pixels[base + 1], pixels[base + 2], pixels[base + 3])
    else:
        def pixel(index: int) -> tuple[int, int, int, int]:
            return pixels[index]  # type: ignore[index]

    if dst_w == src_w and dst_h == src_h:
        out = [0.0] * (dst_w * dst_h * 4)
        for index in range(src_w * src_h):
            r, g, b, a = pixel(index)
            out[index * 4] = r * a / 255.0
            out[index * 4 + 1] = g * a / 255.0
            out[index * 4 + 2] = b * a / 255.0
            out[index * 4 + 3] = float(a)
        return out
    xspans = _area_spans(src_w, dst_w)
    yspans = _area_spans(src_h, dst_h)
    temp = [0.0] * (src_h * dst_w * 4)
    for y in range(src_h):
        row = y * src_w
        out_row = y * dst_w * 4
        for dx, parts in enumerate(xspans):
            r = g = b = a = 0.0
            for sx, weight in parts:
                pr, pg, pb, pa = pixel(row + sx)
                if pa:
                    factor = weight * pa / 255.0
                    r += pr * factor
                    g += pg * factor
                    b += pb * factor
                    a += pa * weight
            offset = out_row + dx * 4
            temp[offset] = r
            temp[offset + 1] = g
            temp[offset + 2] = b
            temp[offset + 3] = a
    out = [0.0] * (dst_h * dst_w * 4)
    row_stride = dst_w * 4
    for dy, parts in enumerate(yspans):
        out_row = dy * row_stride
        for offset_x in range(0, row_stride, 4):
            r = g = b = a = 0.0
            for sy, weight in parts:
                offset = sy * row_stride + offset_x
                r += temp[offset] * weight
                g += temp[offset + 1] * weight
                b += temp[offset + 2] * weight
                a += temp[offset + 3] * weight
            out[out_row + offset_x] = r
            out[out_row + offset_x + 1] = g
            out[out_row + offset_x + 2] = b
            out[out_row + offset_x + 3] = a
    return out


def render_svg(
    path: str,
    out_width: int | None = None,
    out_height: int | None = None,
    image_cache: dict[str, tuple[int, int, list[tuple[int, int, int, int]]]] | None = None,
    depth: int = 0,
) -> Raster:
    if depth > 4:
        raise BrandError(f"{os.path.basename(path)}: SVG <image> nesting is too deep")
    scene = _parse_svg(path, out_width, out_height)
    raster = Raster(scene.width, scene.height)
    cache = image_cache if image_cache is not None else {}
    for op in scene.ops:
        if op[0] == "polygons":
            _, polygons, colour, evenodd = op
            raster.fill_polygons(polygons, colour, evenodd)
        elif op[0] == "image":
            _, image_path, dx, dy, dw, dh = op
            if image_path not in cache:
                try:
                    cache[image_path] = logo_asset.read_png_rgba(image_path)
                except (OSError, ValueError) as error:
                    raise BrandError(f"{os.path.basename(path)}: cannot read image {image_path}: {error}") from error
            src_w, src_h, pixels = cache[image_path]
            premul = resample_premul(src_w, src_h, pixels, dw, dh)
            raster.blend_premul(dx, dy, dw, dh, premul)
        else:
            _, image_path, dx, dy, dw, dh = op
            nested = render_svg(image_path, dw, dh, cache, depth + 1)
            raster.blend_premul(dx, dy, dw, dh, [float(value) for value in nested.data])
    return raster


# ---------------------------------------------------------------------------
# Composed sheets (RGB) and Forgeframe Console labels.
# ---------------------------------------------------------------------------

SHEET_BG = (12, 15, 20)
SHEET_TEXT = (232, 235, 241)
SHEET_MUTED = (154, 167, 184)
SHEET_DIM = (78, 92, 110)
SHEET_BLUE = (76, 154, 255)
SHEET_INK = (27, 36, 48)
SHEET_PANEL_BORDER = (58, 74, 94)
SHEET_LIGHT_BG = (243, 245, 248)
SHEET_LIGHT_BORDER = (197, 205, 235)
SHEET_LIGHT_TEXT = (27, 36, 48)
SHEET_LIGHT_MUTED = (90, 102, 120)


class Sheet:
    """Opaque RGB canvas with the same rect/frame interface as font_asset.Image."""

    __slots__ = ("width", "height", "pixels")

    def __init__(self, width: int, height: int, background: tuple[int, int, int]) -> None:
        self.width = width
        self.height = height
        self.pixels = bytearray(bytes(background) * (width * height))

    def rect(self, x: int, y: int, w: int, h: int, color: tuple[int, int, int]) -> None:
        x0 = max(0, x)
        y0 = max(0, y)
        x1 = min(self.width, x + w)
        y1 = min(self.height, y + h)
        if x1 <= x0 or y1 <= y0:
            return
        row = bytes(color) * (x1 - x0)
        for py in range(y0, y1):
            start = (py * self.width + x0) * 3
            self.pixels[start : start + len(row)] = row

    def frame(self, x: int, y: int, w: int, h: int, color: tuple[int, int, int]) -> None:
        self.rect(x, y, w, 1, color)
        self.rect(x, y + h - 1, w, 1, color)
        self.rect(x, y, 1, h, color)
        self.rect(x + w - 1, y, 1, h, color)

    def blend_premul(self, dx: int, dy: int, dw: int, dh: int, premul: list[float]) -> None:
        x0 = max(0, dx)
        y0 = max(0, dy)
        x1 = min(self.width, dx + dw)
        y1 = min(self.height, dy + dh)
        if x1 <= x0 or y1 <= y0:
            return
        pixels = self.pixels
        for py in range(y0, y1):
            src_row = (py - dy) * dw * 4
            dst_row = py * self.width * 3
            for px in range(x0, x1):
                source = src_row + (px - dx) * 4
                sa = premul[source + 3]
                if sa <= 0.0:
                    continue
                base = dst_row + px * 3
                if sa >= 254.5:
                    pixels[base] = min(255, int(premul[source] + 0.5))
                    pixels[base + 1] = min(255, int(premul[source + 1] + 0.5))
                    pixels[base + 2] = min(255, int(premul[source + 2] + 0.5))
                    continue
                inv = (255.0 - sa) / 255.0
                pixels[base] = min(255, int(premul[source] + pixels[base] * inv + 0.5))
                pixels[base + 1] = min(255, int(premul[source + 1] + pixels[base + 1] * inv + 0.5))
                pixels[base + 2] = min(255, int(premul[source + 2] + pixels[base + 2] * inv + 0.5))

    def blend_rgba(
        self,
        dx: int,
        dy: int,
        dw: int,
        dh: int,
        src_w: int,
        src_h: int,
        pixels: list[tuple[int, int, int, int]] | bytearray | bytes,
    ) -> None:
        premul = resample_premul(src_w, src_h, pixels, dw, dh)
        self.blend_premul(dx, dy, dw, dh, premul)

    def blend_raster(self, dx: int, dy: int, raster: Raster) -> None:
        width, height = self.width, self.height
        x0 = max(0, dx)
        y0 = max(0, dy)
        x1 = min(width, dx + raster.width)
        y1 = min(height, dy + raster.height)
        if x1 <= x0 or y1 <= y0:
            return
        source = raster.data
        pixels = self.pixels
        for py in range(y0, y1):
            src_row = (py - dy) * raster.width * 4
            dst_row = py * width * 3
            for px in range(x0, x1):
                source_offset = src_row + (px - dx) * 4
                sa = source[source_offset + 3]
                if sa == 0:
                    continue
                base = dst_row + px * 3
                if sa == 255:
                    pixels[base] = source[source_offset]
                    pixels[base + 1] = source[source_offset + 1]
                    pixels[base + 2] = source[source_offset + 2]
                    continue
                inv = (255 - sa) / 255.0
                pixels[base] = min(255, int(source[source_offset] + pixels[base] * inv + 0.5))
                pixels[base + 1] = min(255, int(source[source_offset + 1] + pixels[base + 1] * inv + 0.5))
                pixels[base + 2] = min(255, int(source[source_offset + 2] + pixels[base + 2] * inv + 0.5))

    def save_png(self, path: str) -> None:
        os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        with open(path, "wb") as handle:
            handle.write(png_bytes_rgb(self.width, self.height, self.pixels))


def _text_width(text: str, scale: int = 1, high: bool = False) -> int:
    return len(text) * (16 if high else 8) * scale


def _draw_centre(
    sheet: Sheet,
    glyphs: tuple[dict[int, list[str]], dict[int, list[str]]],
    text: str,
    cx: int,
    y: int,
    colour: tuple[int, int, int],
    scale: int = 1,
    high: bool = False,
) -> None:
    low, high_glyphs = glyphs
    x = cx - _text_width(text, scale, high) // 2
    if high:
        font_asset.draw_text_high(sheet, high_glyphs, low, text, x, y, scale, colour)
    else:
        font_asset.draw_text(sheet, low, text, x, y, scale, colour)


# ---------------------------------------------------------------------------
# Asset builders.
# ---------------------------------------------------------------------------


def _source_path(name: str) -> str:
    return os.path.join(SRC_DIR, name)


def _write_bytes(root: str, relative: str, data: bytes) -> None:
    path = os.path.join(root, relative)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)


def _render_suite(
    out_root: str,
    glyphs: tuple[dict[int, list[str]], dict[int, list[str]]],
) -> None:
    """Compose imgs/img_suite.png (1672x941): hero banner plus asset row."""
    sheet = Sheet(1672, 941, SHEET_BG)
    hero = render_svg(_source_path("hero_banner.svg"), 1672, 501)
    sheet.blend_raster(0, 0, hero)
    sheet.rect(0, 501, 1672, 1, SHEET_PANEL_BORDER)
    sheet.rect(0, 502, 1672, 439, SHEET_BG)

    app_icon = render_svg(_source_path("app_icon_512.svg"), 200, 200)
    sheet.blend_raster(56, 590, app_icon)
    _draw_centre(sheet, glyphs, "APP ICON", 156, 806, SHEET_TEXT)
    _draw_centre(sheet, glyphs, "512 PNG + ICO", 156, 826, SHEET_MUTED)

    # Colour mark on a light panel.
    sheet.rect(304, 570, 240, 240, SHEET_LIGHT_BORDER)
    sheet.rect(305, 571, 238, 238, SHEET_LIGHT_BG)
    colour_mark = render_svg(_source_path("mark_colour.svg"), 168, 168)
    sheet.blend_raster(304 + 36, 570 + 36, colour_mark)
    _draw_centre(sheet, glyphs, "COLOUR MARK", 424, 826, SHEET_TEXT)
    _draw_centre(sheet, glyphs, "ON LIGHT", 424, 846, SHEET_MUTED)

    # White mark on a dark panel.
    sheet.rect(568, 570, 240, 240, SHEET_PANEL_BORDER)
    sheet.rect(569, 571, 238, 238, SHEET_INK)
    white_mark = render_svg(_source_path("mark_white.svg"), 168, 168)
    sheet.blend_raster(568 + 36, 570 + 36, white_mark)
    _draw_centre(sheet, glyphs, "WHITE MARK", 688, 826, SHEET_TEXT)
    _draw_centre(sheet, glyphs, "ON DARK", 688, 846, SHEET_MUTED)

    lockup = render_svg(_source_path("lockup_horizontal.svg"), 712, 128)
    sheet.blend_raster(856, 626, lockup)
    font_asset.draw_text(sheet, glyphs[0], "HORIZONTAL LOCKUP", 856, 826, 1, SHEET_TEXT)
    font_asset.draw_text(sheet, glyphs[0], "712 X 128 TRANSPARENT PNG", 856, 846, 1, SHEET_MUTED)

    sheet.save_png(os.path.join(out_root, "imgs/img_suite.png"))


def _mark_panel(
    sheet: Sheet,
    glyphs: tuple[dict[int, list[str]], dict[int, list[str]]],
    source: str,
    top: int,
    background: tuple[int, int, int],
    border: tuple[int, int, int],
    label_colour: tuple[int, int, int],
) -> int:
    """Draw a panel with the mark at every size from 16 to 512 px, bottom aligned."""
    margin = 32
    inner = sheet.width - 2 * margin
    gap = 24
    total = sum(MARK_SIZES) + gap * (len(MARK_SIZES) - 1)
    start_x = margin + (inner - total) // 2
    baseline = top + 32 + max(MARK_SIZES)
    height = 32 + max(MARK_SIZES) + 24 + 16 + 24
    sheet.rect(margin, top, inner, height, border)
    sheet.rect(margin + 1, top + 1, inner - 2, height - 2, background)
    x = start_x
    for size in MARK_SIZES:
        raster = render_svg(_source_path(source), size, size)
        sheet.blend_raster(x, baseline - size, raster)
        label_y = baseline + 16
        _draw_centre(sheet, glyphs, f"{size}", x + size // 2, label_y, label_colour)
        x += size + gap
    return height


def _render_brand_sheet(
    repo_root: str,
    out_root: str,
    glyphs: tuple[dict[int, list[str]], dict[int, list[str]]],
) -> None:
    """Compose assets/brand/brand_sheet.png for review."""
    width = 1920
    margin = 32
    inner = width - 2 * margin
    low, high = glyphs

    old_path = os.path.join(repo_root, "assets/brand/reference/old-boot-screen.png")
    new_path = os.path.join(repo_root, "imgs/boot-screen.png")
    old_wordmark_path = os.path.join(repo_root, "assets/brand/reference/old-wordmark.png")
    for label, path in (
        ("old boot screen reference", old_path),
        ("new boot screen", new_path),
        ("old wordmark reference", old_wordmark_path),
    ):
        if not os.path.isfile(path):
            raise BrandError(f"brand sheet needs {label}: {path}")

    # Measure the layout first so the canvas height is exact.
    header_h = 160
    heading_h = 48
    panel_h = 32 + max(MARK_SIZES) + 24 + 16 + 24
    lockup_panel_h = 32 + 128 + 24 + 16 + 24
    wordmark_panel_h = 24 + 140 + 20 + 16 + 24
    wordmark_ink_panel_h = 24 + 140 + 20 + 16 + 24
    icon_panel_h = 24 + 256 + 20 + 16 + 24
    hero_h = 501
    boot_h = 570
    footer_h = 40
    gap = 16
    total_h = (
        header_h
        + heading_h + panel_h + gap
        + heading_h + panel_h + gap
        + heading_h + lockup_panel_h + gap
        + heading_h + wordmark_panel_h + gap
        + wordmark_ink_panel_h + gap
        + icon_panel_h + gap
        + heading_h + hero_h + gap
        + heading_h + boot_h + 16 + 24 + gap
        + footer_h + 16
    )
    sheet = Sheet(width, total_h, SHEET_BG)

    # Header.
    font_asset.draw_text_high(sheet, high, low, "FORGEFRAME BRAND V2", margin, 28, 2, SHEET_TEXT)
    font_asset.draw_text(
        sheet, low, "MARK FROM START OPTION C: FRAME CORNER AND EMBER DIAMOND", margin, 104, 1, SHEET_MUTED
    )
    font_asset.draw_text(
        sheet,
        low,
        "BRAND ORANGE #FF8A3D - BRAND INK #1B2430 - WORDMARK SVG SOURCE - SOURCES: ASSETS/BRAND/SRC",
        margin,
        124,
        1,
        SHEET_MUTED,
    )
    header_mark = render_svg(_source_path("mark_white.svg"), 96, 96)
    sheet.blend_raster(width - margin - 96 - 8, 24, header_mark)
    y = header_h

    # Mark at 16..512 px on dark and light.
    font_asset.draw_text_high(sheet, high, low, "MARK ON DARK - WHITE MARK (16 TO 512 PX)", margin, y, 1, SHEET_BLUE)
    y += heading_h
    y += _mark_panel(sheet, glyphs, "mark_white.svg", y, SHEET_BG, SHEET_PANEL_BORDER, SHEET_TEXT) + gap

    font_asset.draw_text_high(sheet, high, low, "MARK ON LIGHT - COLOUR MARK (16 TO 512 PX)", margin, y, 1, SHEET_BLUE)
    y += heading_h
    y += _mark_panel(sheet, glyphs, "mark_colour.svg", y, SHEET_LIGHT_BG, SHEET_LIGHT_BORDER, SHEET_LIGHT_TEXT) + gap

    # Lockup.
    font_asset.draw_text_high(sheet, high, low, "HORIZONTAL LOCKUP - WHITE MARK + SVG WORDMARK", margin, y, 1, SHEET_BLUE)
    y += heading_h
    sheet.rect(margin, y, inner, lockup_panel_h, SHEET_PANEL_BORDER)
    sheet.rect(margin + 1, y + 1, inner - 2, lockup_panel_h - 2, SHEET_BG)
    lockup = render_svg(_source_path("lockup_horizontal.svg"), 712, 128)
    lockup_x = margin + (inner - 712) // 2
    sheet.blend_raster(lockup_x, y + 32, lockup)
    _draw_centre(sheet, glyphs, "712 X 128 - TRANSPARENT PNG FOR DARK BACKGROUNDS", width // 2, y + 32 + 128 + 24, SHEET_MUTED)
    y += lockup_panel_h + gap

    # Wordmark: old raster vs new SVG source, then the brand ink variant on light.
    font_asset.draw_text_high(sheet, high, low, "WORDMARK - OLD RASTER VS NEW SVG SOURCE", margin, y, 1, SHEET_BLUE)
    y += heading_h
    half = (inner - 16) // 2
    wordmark_w, wordmark_h = 912, 140
    for panel_x, is_old in ((margin, True), (margin + half + 16, False)):
        sheet.rect(panel_x, y, half, wordmark_panel_h, SHEET_PANEL_BORDER)
        sheet.rect(panel_x + 1, y + 1, half - 2, wordmark_panel_h - 2, SHEET_BG)
        wx = panel_x + (half - wordmark_w) // 2
        if is_old:
            try:
                src_w, src_h, pixels = logo_asset.read_png_rgba(old_wordmark_path)
            except (OSError, ValueError) as error:
                raise BrandError(f"brand sheet: cannot read {old_wordmark_path}: {error}") from error
            sheet.blend_rgba(wx, y + 24, wordmark_w, wordmark_h, src_w, src_h, pixels)
            _draw_centre(sheet, glyphs, "OLD: RASTER PNG - HISTORICAL WORDMARK", panel_x + half // 2, y + 24 + wordmark_h + 20, SHEET_MUTED)
        else:
            new_wordmark = render_svg(_source_path("wordmark.svg"), wordmark_w, wordmark_h)
            sheet.blend_raster(wx, y + 24, new_wordmark)
            _draw_centre(sheet, glyphs, "NEW: SVG SOURCE - Forgeframe OS", panel_x + half // 2, y + 24 + wordmark_h + 20, SHEET_TEXT)
    y += wordmark_panel_h + gap

    sheet.rect(margin, y, inner, wordmark_ink_panel_h, SHEET_LIGHT_BORDER)
    sheet.rect(margin + 1, y + 1, inner - 2, wordmark_ink_panel_h - 2, SHEET_LIGHT_BG)
    ink_wordmark = render_svg(_source_path("wordmark_ink.svg"), wordmark_w, wordmark_h)
    sheet.blend_raster(margin + (inner - wordmark_w) // 2, y + 24, ink_wordmark)
    _draw_centre(sheet, glyphs, "NEW: BRAND INK WORDMARK ON LIGHT - wordmark_ink.svg", width // 2, y + 24 + wordmark_h + 20, SHEET_LIGHT_TEXT)
    y += wordmark_ink_panel_h + gap

    # App icon and dark-background mark on light panels.
    sheet.rect(margin, y, half, icon_panel_h, SHEET_LIGHT_BORDER)
    sheet.rect(margin + 1, y + 1, half - 2, icon_panel_h - 2, SHEET_LIGHT_BG)
    app_icon = render_svg(_source_path("app_icon_512.svg"), 256, 256)
    sheet.blend_raster(margin + (half - 256) // 2, y + 24, app_icon)
    _draw_centre(sheet, glyphs, "APP ICON 512 - ICO 16 TO 256 - FAVICON 64", margin + half // 2, y + 24 + 256 + 20, SHEET_LIGHT_TEXT)

    right_x = margin + half + 16
    sheet.rect(right_x, y, half, icon_panel_h, SHEET_LIGHT_BORDER)
    sheet.rect(right_x + 1, y + 1, half - 2, icon_panel_h - 2, SHEET_LIGHT_BG)
    dark_mark = render_svg(_source_path("mark_dark.svg"), 256, 256)
    sheet.blend_raster(right_x + (half - 256) // 2, y + 24, dark_mark)
    _draw_centre(sheet, glyphs, "DARK-BACKGROUND MARK - SITE MARK.WEBP 64", right_x + half // 2, y + 24 + 256 + 20, SHEET_LIGHT_TEXT)
    y += icon_panel_h + gap

    # Hero banner.
    font_asset.draw_text_high(sheet, high, low, "HERO BANNER 1672X501 - README AND SITE", margin, y, 1, SHEET_BLUE)
    y += heading_h
    hero = render_svg(_source_path("hero_banner.svg"), 1672, 501)
    hero_x = margin + (inner - 1672) // 2
    sheet.rect(hero_x - 1, y - 1, 1674, 503, SHEET_PANEL_BORDER)
    sheet.blend_raster(hero_x, y, hero)
    y += hero_h + gap

    # Old and new boot screens side by side.
    font_asset.draw_text_high(sheet, high, low, "BOOT SCREEN - OLD MARK AND WORDMARK VS NEW BRAND V2", margin, y, 1, SHEET_BLUE)
    y += heading_h
    boot_w, boot_h_px = 912, boot_h
    left_x = margin + (inner - (boot_w * 2 + 24)) // 2
    right_boot_x = left_x + boot_w + 24
    for path, dx in ((old_path, left_x), (new_path, right_boot_x)):
        try:
            src_w, src_h, pixels = logo_asset.read_png_rgba(path)
        except (OSError, ValueError) as error:
            raise BrandError(f"brand sheet: cannot read {path}: {error}") from error
        sheet.frame(dx - 1, y - 1, boot_w + 2, boot_h_px + 2, SHEET_PANEL_BORDER)
        sheet.blend_rgba(dx, y, boot_w, boot_h_px, src_w, src_h, pixels)
    _draw_centre(sheet, glyphs, "OLD: FOUR-PANE MARK AND RASTER WORDMARK", left_x + boot_w // 2, y + boot_h_px + 16, SHEET_MUTED)
    _draw_centre(sheet, glyphs, "NEW: BRAND V2 MARK AND SVG WORDMARK - 1280X800", right_boot_x + boot_w // 2, y + boot_h_px + 16, SHEET_TEXT)
    y += boot_h_px + 16 + 24 + gap

    font_asset.draw_text(
        sheet,
        low,
        "FORGEFRAME - BRAND SHEET V2 - REVIEW COPY - GENERATED FROM SVG SOURCES BY SCRIPTS/BRAND_ASSET.PY",
        margin,
        y,
        1,
        SHEET_DIM,
    )
    sheet.save_png(os.path.join(out_root, "assets/brand/brand_sheet.png"))


def _check_wordmark_variants() -> None:
    """The white and brand ink wordmarks must share identical glyph geometry."""
    geometry = []
    for name in ("wordmark.svg", "wordmark_ink.svg"):
        try:
            root = ET.parse(_source_path(name)).getroot()
        except (ET.ParseError, OSError) as error:
            raise BrandError(f"{name}: cannot parse: {error}") from error
        geometry.append([element.attrib.get("d") for element in root.iter() if element.tag.endswith("path")])
    if geometry[0] != geometry[1]:
        raise BrandError("wordmark.svg and wordmark_ink.svg must share the same glyph paths; only fills differ")


def build(out_root: str, repo_root: str, include_sheet: bool = True, quiet: bool = False) -> list[str]:
    """Render every brand asset; return the relative paths written."""
    _check_wordmark_variants()
    glyphs = (
        font_asset.parse_source(os.path.join(repo_root, "fonts/console/forgeframe-console.txt")),
        font_asset.parse_high_source(os.path.join(repo_root, "fonts/console/forgeframe-console-16x32.txt")),
    )
    written: list[str] = []
    image_cache: dict[str, tuple[int, int, list[tuple[int, int, int, int]]]] = {}

    def emit(relative: str, data: bytes) -> None:
        _write_bytes(out_root, relative, data)
        written.append(relative)

    def emit_raster(relative: str, raster: Raster) -> None:
        emit(relative, png_bytes(raster.width, raster.height, raster.rgba_bytes()))

    # Marks.
    mark_colour = render_svg(_source_path("mark_colour.svg"), 256, 256, image_cache)
    emit_raster("imgs/mark_colour_transparent.png", mark_colour)
    mark_white = render_svg(_source_path("mark_white.svg"), 256, 256, image_cache)
    emit_raster("imgs/mark_white_transparent.png", mark_white)
    mark_dark = render_svg(_source_path("mark_dark.svg"), 512, 512, image_cache)
    emit_raster("imgs/mark_large_ondark.png", mark_dark)

    # App icon, favicon and ICO.
    app_icon = render_svg(_source_path("app_icon_512.svg"), 512, 512, image_cache)
    emit_raster("imgs/app_icon_512.png", app_icon)
    favicon = render_svg(_source_path("app_icon_512.svg"), 64, 64, image_cache)
    emit_raster("site/assets/favicon.png", favicon)
    ico_entries: list[tuple[int, bytes]] = []
    for size in ICO_SIZES:
        raster = render_svg(_source_path("app_icon_512.svg"), size, size, image_cache)
        ico_entries.append((size, png_bytes(size, size, raster.rgba_bytes())))
    emit("imgs/forgeframe.ico", ico_bytes(ico_entries))

    # Wordmark (white and blue) rendered from SVG; the lockup, hero banner and
    # boot logo all use this source.
    wordmark = render_svg(_source_path("wordmark.svg"), 1064, 163, image_cache)
    emit_raster("imgs/wordmark_large_transparent.png", wordmark)

    # Lockup and hero banner.
    lockup = render_svg(_source_path("lockup_horizontal.svg"), 712, 128, image_cache)
    emit_raster("imgs/lockup_horizontal_transparent.png", lockup)
    hero = render_svg(_source_path("hero_banner.svg"), 1672, 501, image_cache)
    emit_raster("imgs/hero_banner_ondark.png", hero)

    # Site assets: mark (dark tile, 128 px), wordmark, hero banner, boot screen.
    site_mark = render_svg(_source_path("mark_dark.svg"), 128, 128, image_cache)
    emit("site/assets/mark.webp", webp_lossless.encode_webp_lossless(128, 128, site_mark.rgba_list()))
    emit(
        "site/assets/wordmark.webp",
        webp_lossless.encode_webp_lossless(1064, 163, wordmark.rgba_list()),
    )
    emit(
        "site/assets/hero-banner.webp",
        webp_lossless.encode_webp_lossless(1672, 501, hero.rgba_list()),
    )
    boot_path = os.path.join(repo_root, "imgs/boot-screen.png")
    try:
        boot_w, boot_h, boot_pixels = logo_asset.read_png_rgba(boot_path)
    except (OSError, ValueError) as error:
        raise BrandError(f"cannot read boot screen {boot_path}: {error}") from error
    emit(
        "site/assets/boot-screen.webp",
        webp_lossless.encode_webp_lossless(boot_w, boot_h, boot_pixels),
    )

    # Kernel boot logo: rendered white mark + rendered wordmark PNG.
    mark_white_path = os.path.join(out_root, "imgs/mark_white_transparent.png")
    wordmark_path = os.path.join(out_root, "imgs/wordmark_large_transparent.png")
    try:
        blob, manifest = logo_asset.build_asset(mark_white_path, wordmark_path)
    except (OSError, ValueError) as error:
        raise BrandError(f"cannot build boot logo: {error}") from error
    if len(blob) > LOGO_BUDGET_BYTES:
        raise BrandError(
            f"boot logo blob {len(blob)} bytes exceeds the {LOGO_BUDGET_BYTES} byte budget"
        )
    emit("build/generated/boot_logo.bin", blob)
    manifest_text = "".join(f"{key}={value}\n" for key, value in manifest.items()).encode("utf-8")
    emit("build/generated/boot_logo.txt", manifest_text)

    # Reference suite and review sheet.
    _render_suite(out_root, glyphs)
    written.append("imgs/img_suite.png")
    if include_sheet:
        _render_brand_sheet(repo_root, out_root, glyphs)
        written.append("assets/brand/brand_sheet.png")
    if not quiet:
        print(f"wrote {len(written)} brand files to {out_root}")
        print(
            f"boot logo: {len(blob)} bytes / {LOGO_BUDGET_BYTES} budget "
            f"(mark {manifest['logo-mark-encoded-bytes']}, "
            f"wordmark {manifest['logo-wordmark-encoded-bytes']}, "
            f"mark {manifest['logo-mark-width']}x{manifest['logo-mark-height']})"
        )
    return written


def check(repo_root: str) -> int:
    """Render to a temp directory and compare every committed output byte for byte."""
    temp_root = tempfile.mkdtemp(prefix="forgeframe-brand-")
    try:
        written = build(temp_root, repo_root, include_sheet=True, quiet=True)
        mismatches = 0
        checked = 0
        for relative in COMMITTED_OUTPUTS:
            fresh_path = os.path.join(temp_root, relative)
            committed_path = os.path.join(repo_root, relative)
            if not os.path.isfile(fresh_path):
                print(f"MISSING render: {relative}")
                mismatches += 1
                continue
            if not os.path.isfile(committed_path):
                print(f"MISSING committed: {relative}")
                mismatches += 1
                continue
            with open(fresh_path, "rb") as handle:
                fresh = handle.read()
            with open(committed_path, "rb") as handle:
                committed = handle.read()
            checked += 1
            if fresh != committed:
                print(f"MISMATCH: {relative} (rendered {len(fresh)} bytes, committed {len(committed)} bytes)")
                mismatches += 1
        extra = [path for path in written if path not in COMMITTED_OUTPUTS and not path.startswith("build/")]
        for relative in extra:
            print(f"UNLISTED output: {relative}")
            mismatches += 1
        if mismatches:
            print(f"brand check FAIL: {mismatches} problem(s) across {checked} files")
            return 1
        print(f"brand check PASS: {checked} files match a fresh render from assets/brand/src")
        return 0
    finally:
        shutil.rmtree(temp_root, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--check", action="store_true", help="render to a temp dir and compare with committed files")
    parser.add_argument("--no-brand-sheet", action="store_true", help="skip assets/brand/brand_sheet.png")
    args = parser.parse_args()
    try:
        if args.check:
            return check(ROOT)
        build(ROOT, ROOT, include_sheet=not args.no_brand_sheet)
        return 0
    except BrandError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
