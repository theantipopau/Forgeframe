#!/usr/bin/env python3
"""Compile the Forgeframe SVG icon sources into a compact embedded blob.

Sources:
  * assets/icons/src/<name>.svg: one original icon per file, 24x24 viewBox.
    A documented strict SVG subset is accepted (svg, title, desc, path, rect,
    circle, polygon; filled shapes only, no strokes, transforms or scripts).
    Every filled shape is ink; the artwork is monochrome and its colour comes
    from the theme or caller token at draw time.

The script is host-only and uses the Python standard library only.

Outputs:
  * assets/icons/forgeframe-icons.bin: untrusted-input blob. Header (20
    bytes): "FFICON1\\0", u8 version=1, u8 icon_count, u8 size_count=4,
    u8 theme_count=3, u8 variant_count=2, u8 reserved=0, u16 glyph_count,
    u32 total_bytes. Then theme records (u32 ink 0x00RRGGBB, u8 variant,
    u8 reserved, u16 reserved), size records (u16 size_px, u16 reserved),
    a glyph table sorted by (icon_id, size_index, variant) of 12-byte entries
    (u8 icon_id, u8 size_index, u8 variant, u8 reserved, u32 stream_offset,
    u32 stream_bytes) and contiguous row-major RLE streams of 4-bit alpha
    pixels. Runs are (count 1..254, alpha 0..15) or (255, u16 count >= 255,
    alpha 0..15).
  * assets/icons/icons.txt: manifest (key=value).
  * assets/icons/sheet.png: review sheet, every icon at every size and theme.
  * assets/icons/start_options.png: three Start mark options side by side.
  * assets/icons/fixtures/*.bin and fixtures/manifest.txt: malformed blobs.

The high-contrast variant is opaque (alpha only 0 or 15): coverage at or
above HC_THRESHOLD (0.40 at 24 px and larger, 0.50 at 16 px so counters stay
open) becomes ink. Normal variants keep 4-bit antialiased coverage.
Rasterising uses 16x16 supersampling per pixel.

Exit status: 0 ok, 1 validation error (source, SVG or path), 2 usage/I-O error.
"""

from __future__ import annotations

import argparse
import math
import os
import re
import struct
import sys
import xml.etree.ElementTree as ET

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(SCRIPT_DIR)
if SCRIPT_DIR not in sys.path:
    sys.path.insert(0, SCRIPT_DIR)
import font_asset  # noqa: E402  (stdlib-only sibling helper for sheet text)

MAGIC = b"FFICON1\x00"
VERSION = 1
SIZES = (16, 24, 32, 48)
SIZE_COUNT = len(SIZES)
VARIANTS = ("normal", "high-contrast")
VARIANT_COUNT = len(VARIANTS)
SUPERSAMPLE = 16
HC_THRESHOLD = 0.40  # coverage fraction that becomes opaque ink in high contrast
HC_THRESHOLD_16 = 0.50  # 16 px keeps counters open in high contrast
VIEWBOX = 24.0
HEADER_BYTES = 20
THEME_BYTES = 8
SIZE_BYTES = 4
GLYPH_BYTES = 12

# Theme order, names and mask variant per theme. Inks come from color_text in
# docs/specs/tokens.md so the token table stays the single source of truth.
THEME_NAMES = ("dark", "light", "high-contrast")
THEME_VARIANTS = (0, 0, 1)
TOKEN_ROW_RE = re.compile(
    r"^\|\s*`(color_[a-z_]+)`\s*\|\s*`#([0-9a-fA-F]{6})`\s*\|\s*`#([0-9a-fA-F]{6})`\s*\|\s*`#([0-9a-fA-F]{6})`\s*\|"
)


def parse_tokens(path: str) -> dict[str, tuple[int, int, int]]:
    """Read colour token rows from docs/specs/tokens.md: name -> (dark, light, hc)."""
    try:
        with open(path, "r", encoding="utf-8") as handle:
            lines = handle.readlines()
    except OSError as error:
        raise IconError(f"cannot read tokens: {error}") from None
    tokens: dict[str, tuple[int, int, int]] = {}
    for line in lines:
        match = TOKEN_ROW_RE.match(line)
        if match:
            tokens[match.group(1)] = tuple(int(match.group(i), 16) for i in (2, 3, 4))
    for required in ("color_text", "color_surface", "color_surface_alt", "color_border", "color_text_muted"):
        if required not in tokens:
            raise IconError(f"tokens.md is missing {required}")
    return tokens

# Icon IDs are fixed and documented in docs/specs/icons.md. Never renumber.
ICONS = (
    ("start", "Bold frame corner with a solid ember diamond"),
    ("files", "Rounded app tile with a negative-space folder and tab"),
    ("terminal", "Rounded window tile with prompt chevron and underscore"),
    ("editor", "Solid page with a cut corner and two text lines"),
    ("browser", "Solid globe disc with negative meridian and equator"),
    ("photos", "Rounded picture tile with sun and mountains"),
    ("settings", "Two slider rails with square knobs"),
    ("task-manager", "Rounded tile with activity bars"),
    ("shell", "Window frame with a solid taskbar strip and Start diamond"),
    ("app", "Solid window with a negative title bar slot"),
    ("document", "Solid page with a cut corner and no text lines"),
    ("folder", "Folder with tab"),
    ("search", "Bold magnifier ring and handle"),
    ("network", "Signal arcs and dot"),
    ("volume", "Speaker with sound waves"),
    ("battery", "Solid battery with a negative charge bar and terminal"),
    ("notifications", "Bell with clapper"),
    ("do-not-disturb", "Crescent moon"),
    ("cut", "Scissors for the Files command bar"),
    ("copy", "Two overlapping pages for the Files command bar"),
    ("paste", "Clipboard for the Files command bar"),
    ("rename", "Pencil for the Files command bar"),
    ("delete", "Trash bin for the Files command bar"),
    ("sort", "Up and down arrows for the Files command bar"),
    ("view", "List rows for the Files command bar"),
    ("properties", "Details page for Properties"),
    ("recycle", "Circular arrows for the Recycle Bin"),
    ("network-off", "Signal arcs with diagonal slash"),
    ("network-no-ip", "Outer signal arc and exclamation mark"),
)

# Start options: option C is the approved default in src/start.svg.
START_OPTIONS = (
    ("option-a", "OPTION A - FRAME AND EMBER", "BOLD ROUNDED FRAME WITH A SOLID EMBER DIAMOND."),
    ("option-b", "OPTION B - F FROM A FRAME CORNER", "BOLD LETTER F BUILT FROM A ROUNDED FRAME CORNER."),
    ("option-c", "OPTION C - FRAME CORNER AND EMBER", "FRAME CORNER WITH SOLID EMBER DIAMOND AT LOWER RIGHT."),
)
CURRENT_START_OPTION = "option-c"
START_OPTIONS_DIR = os.path.join(ROOT, "assets/icons/start-options")

SHEET_BG = (0x0C, 0x0F, 0x14)
SHEET_TEXT = (0xE8, 0xEB, 0xF1)
SHEET_ACCENT = (0x4C, 0x9A, 0xFF)


class IconError(Exception):
    """Bad source, SVG, path or XML; exit status 1."""


# ---------------------------------------------------------------------------
# Strict SVG subset parser.
# ---------------------------------------------------------------------------

_NUMBER_RE = re.compile(r"[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?")
_ALLOWED_ROOT = {"viewBox", "width", "height", "color"}
_ALLOWED_COMMON = {"fill", "fill-rule"}
_SHAPE_ATTRS = {
    "path": _ALLOWED_COMMON | {"d"},
    "rect": _ALLOWED_COMMON | {"x", "y", "width", "height", "rx", "ry"},
    "circle": _ALLOWED_COMMON | {"cx", "cy", "r"},
    "polygon": _ALLOWED_COMMON | {"points"},
}
_HEX_RE = re.compile(r"^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6})$")


def _local(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def _parse_number(text: str, what: str) -> float:
    text = text.strip()
    if not _NUMBER_RE.fullmatch(text):
        raise IconError(f"{what}: bad number {text!r}")
    value = float(text)
    if not math.isfinite(value):
        raise IconError(f"{what}: non-finite number")
    return value


def _parse_numbers(text: str, what: str) -> list[float]:
    tokens: list[str] = []
    position = 0
    while position < len(text):
        ch = text[position]
        if ch in " \t\r\n,":
            position += 1
            continue
        match = _NUMBER_RE.match(text, position)
        if not match:
            raise IconError(f"{what}: unexpected character {ch!r}")
        tokens.append(match.group(0))
        position = match.end()
    return [float(token) for token in tokens]


def _flatten_cubic(p0, p1, p2, p3) -> list[tuple[float, float]]:
    steps = 16
    out = []
    for step in range(1, steps + 1):
        t = step / steps
        mt = 1.0 - t
        x = mt**3 * p0[0] + 3 * mt * mt * t * p1[0] + 3 * mt * t * t * p2[0] + t**3 * p3[0]
        y = mt**3 * p0[1] + 3 * mt * mt * t * p1[1] + 3 * mt * t * t * p2[1] + t**3 * p3[1]
        out.append((x, y))
    return out


def _flatten_quad(p0, p1, p2) -> list[tuple[float, float]]:
    steps = 12
    out = []
    for step in range(1, steps + 1):
        t = step / steps
        mt = 1.0 - t
        x = mt * mt * p0[0] + 2 * mt * t * p1[0] + t * t * p2[0]
        y = mt * mt * p0[1] + 2 * mt * t * p1[1] + t * t * p2[1]
        out.append((x, y))
    return out


def _flatten_arc(
    p0: tuple[float, float],
    rx: float,
    ry: float,
    rotation: float,
    large_arc: int,
    sweep: int,
    p1: tuple[float, float],
) -> list[tuple[float, float]]:
    """SVG endpoint arc (implementation notes F.6.5) to line segments."""
    if rx == 0 or ry == 0 or p0 == p1:
        return [p1]
    rx, ry = abs(rx), abs(ry)
    phi = math.radians(rotation % 360.0)
    cos_phi, sin_phi = math.cos(phi), math.sin(phi)
    dx = (p0[0] - p1[0]) / 2.0
    dy = (p0[1] - p1[1]) / 2.0
    x1p = cos_phi * dx + sin_phi * dy
    y1p = -sin_phi * dx + cos_phi * dy
    lam = (x1p * x1p) / (rx * rx) + (y1p * y1p) / (ry * ry)
    if lam > 1.0:
        scale = math.sqrt(lam)
        rx *= scale
        ry *= scale
    num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p
    den = rx * rx * y1p * y1p + ry * ry * x1p * x1p
    factor = math.sqrt(max(0.0, num / den)) if den else 0.0
    if large_arc == sweep:
        factor = -factor
    cxp = factor * rx * y1p / ry
    cyp = -factor * ry * x1p / rx
    cx = cos_phi * cxp - sin_phi * cyp + (p0[0] + p1[0]) / 2.0
    cy = sin_phi * cxp + cos_phi * cyp + (p0[1] + p1[1]) / 2.0

    def angle(ux: float, uy: float, vx: float, vy: float) -> float:
        dot = ux * vx + uy * vy
        length = math.hypot(ux, uy) * math.hypot(vx, vy)
        if length == 0:
            return 0.0
        value = max(-1.0, min(1.0, dot / length))
        angle_value = math.acos(value)
        if ux * vy - uy * vx < 0:
            angle_value = -angle_value
        return angle_value

    ux, uy = (x1p - cxp) / rx, (y1p - cyp) / ry
    vx, vy = (-x1p - cxp) / rx, (-y1p - cyp) / ry
    theta1 = angle(1.0, 0.0, ux, uy)
    delta = angle(ux, uy, vx, vy)
    if sweep == 0 and delta > 0:
        delta -= 2 * math.pi
    elif sweep == 1 and delta < 0:
        delta += 2 * math.pi
    steps = max(4, min(128, int(math.ceil(abs(delta) / (math.pi / 32.0)))))
    out = []
    for step in range(1, steps + 1):
        theta = theta1 + delta * step / steps
        x = cx + cos_phi * rx * math.cos(theta) - sin_phi * ry * math.sin(theta)
        y = cy + sin_phi * rx * math.cos(theta) + cos_phi * ry * math.sin(theta)
        out.append((x, y))
    return out


_PATH_RE = re.compile(r"[MmZzLlHhVvCcSsQqTtAa]|[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?")
_SUPPORTED_COMMANDS = set("MmLlHhVvCcQqAaZz")


def parse_path(d: str, where: str) -> list[list[tuple[float, float]]]:
    """Parse a path d attribute into closed subpaths (flattened polygons)."""
    tokens: list[str] = []
    position = 0
    while position < len(d):
        ch = d[position]
        if ch in " \t\r\n,":
            position += 1
            continue
        match = _PATH_RE.match(d, position)
        if not match:
            raise IconError(f"{where}: bad path data at {d[position:position + 12]!r}")
        tokens.append(match.group(0))
        position = match.end()
    if not tokens:
        raise IconError(f"{where}: empty path data")

    subpaths: list[list[tuple[float, float]]] = []
    current: list[tuple[float, float]] = []
    cur = (0.0, 0.0)
    start = (0.0, 0.0)
    index = 0
    command = ""

    def finish() -> None:
        nonlocal current
        if len(current) >= 3:
            cleaned = [current[0]]
            for point in current[1:]:
                if abs(point[0] - cleaned[-1][0]) > 1e-6 or abs(point[1] - cleaned[-1][1]) > 1e-6:
                    cleaned.append(point)
            if len(cleaned) >= 3 and (
                abs(cleaned[0][0] - cleaned[-1][0]) <= 1e-6
                and abs(cleaned[0][1] - cleaned[-1][1]) <= 1e-6
            ):
                cleaned.pop()
            if len(cleaned) >= 3:
                subpaths.append(cleaned)
        current = []

    def take(count: int) -> list[float]:
        nonlocal index
        if index + count > len(tokens):
            raise IconError(f"{where}: path command {command!r} expects {count} numbers")
        values = []
        for token in tokens[index : index + count]:
            if token.isalpha():
                raise IconError(f"{where}: path command {command!r} expects {count} numbers")
            values.append(float(token))
        index += count
        return values

    while index < len(tokens):
        token = tokens[index]
        if token.isalpha():
            command = token
            index += 1
            if command not in _SUPPORTED_COMMANDS:
                raise IconError(f"{where}: unsupported path command {command!r}")
            if command in "Zz":
                if current:
                    cur = start
                    finish()
                continue
        elif not command:
            raise IconError(f"{where}: path data must start with a command")
        elif command in "Zz":
            raise IconError(f"{where}: numbers after Z")

        relative = command.islower()
        upper = command.upper()
        ox, oy = cur if relative else (0.0, 0.0)
        if upper == "M":
            values = take(2)
            finish()
            cur = (ox + values[0], oy + values[1])
            start = cur
            current = [cur]
            command = "l" if relative else "L"
        elif upper == "L":
            values = take(2)
            cur = (ox + values[0], oy + values[1])
            current.append(cur)
            if not current:
                current = [cur]
        elif upper == "H":
            values = take(1)
            cur = ((cur[0] if relative else 0.0) + values[0], cur[1])
            current.append(cur)
        elif upper == "V":
            values = take(1)
            cur = (cur[0], (cur[1] if relative else 0.0) + values[0])
            current.append(cur)
        elif upper == "C":
            values = take(6)
            p1 = (ox + values[0], oy + values[1])
            p2 = (ox + values[2], oy + values[3])
            p3 = (ox + values[4], oy + values[5])
            current.extend(_flatten_cubic(cur, p1, p2, p3))
            cur = p3
        elif upper == "Q":
            values = take(4)
            p1 = (ox + values[0], oy + values[1])
            p2 = (ox + values[2], oy + values[3])
            current.extend(_flatten_quad(cur, p1, p2))
            cur = p2
        elif upper == "A":
            values = take(7)
            rx, ry, rotation, large_arc_f, sweep_f, x, y = values
            if large_arc_f not in (0.0, 1.0) or sweep_f not in (0.0, 1.0):
                raise IconError(f"{where}: arc flags must be 0 or 1")
            end = (ox + x, oy + y)
            current.extend(_flatten_arc(cur, rx, ry, rotation, int(large_arc_f), int(sweep_f), end))
            cur = end
        else:  # pragma: no cover - guarded above
            raise IconError(f"{where}: unsupported command {command!r}")
    finish()
    return subpaths


def _rounded_rect_subpath(
    x: float, y: float, width: float, height: float, rx: float, ry: float
) -> list[tuple[float, float]]:
    rx = min(rx, width / 2.0)
    ry = min(ry, height / 2.0)
    if rx <= 0.0 or ry <= 0.0:
        return [(x, y), (x + width, y), (x + width, y + height), (x, y + height)]
    kappa = 0.5522847498307936
    points: list[tuple[float, float]] = [(x + rx, y), (x + width - rx, y)]
    segments = [
        ((x + width - rx + kappa * rx, y), (x + width, y + ry - kappa * ry), (x + width, y + ry)),
        ((x + width, y + height - ry), (x + width - rx + kappa * rx, y + height), (x + width - rx, y + height)),
        ((x + rx, y + height), (x + kappa * rx, y + height), (x, y + height - ry)),
        ((x, y + ry), (x, y + ry - kappa * ry), (x + rx, y)),
    ]
    starts = [(x + width - rx, y), (x + width, y + height - ry), (x + rx, y + height), (x, y + ry)]
    for p0, (p1, p2, p3) in zip(starts, segments):
        points.extend(_flatten_cubic(p0, p1, p2, p3))
    return points


class Shape:
    __slots__ = ("subpaths", "rule", "fill")

    def __init__(self, subpaths: list[list[tuple[float, float]]], rule: str, fill: str = "currentColor") -> None:
        self.subpaths = subpaths
        self.rule = rule
        self.fill = fill


def parse_svg(path: str, where: str) -> list[Shape]:
    """Parse one SVG icon file with the strict Forgeframe icon subset."""
    try:
        with open(path, "rb") as handle:
            raw = handle.read()
    except OSError as error:
        raise IconError(f"{where}: cannot read: {error}") from None
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise IconError(f"{where}: invalid UTF-8 at byte {error.start}") from None
    try:
        root = ET.fromstring(text)
    except ET.ParseError as error:
        raise IconError(f"{where}: XML error: {error}") from None
    if _local(root.tag) != "svg":
        raise IconError(f"{where}: root element must be svg")
    for key in root.attrib:
        if key not in _ALLOWED_ROOT:
            raise IconError(f"{where}: unsupported svg attribute {key!r}")
    if root.attrib.get("viewBox", "").strip() != "0 0 24 24":
        raise IconError(f"{where}: viewBox must be '0 0 24 24'")
    for key in ("width", "height"):
        if key in root.attrib and root.attrib[key].strip() != "24":
            raise IconError(f"{where}: {key} must be 24")
    if "color" in root.attrib and not _HEX_RE.match(root.attrib["color"].strip()):
        raise IconError(f"{where}: color must be a hex colour")

    shapes: list[Shape] = []
    titles = 0
    for child in root:
        tag = _local(child.tag)
        if tag == "title":
            if child.attrib:
                raise IconError(f"{where}: title takes no attributes")
            if list(child):
                raise IconError(f"{where}: title must not have child elements")
            if not (child.text or "").strip():
                raise IconError(f"{where}: empty title")
            titles += 1
            continue
        if tag == "desc":
            if child.attrib:
                raise IconError(f"{where}: desc takes no attributes")
            if list(child):
                raise IconError(f"{where}: desc must not have child elements")
            continue
        if tag not in _SHAPE_ATTRS:
            raise IconError(f"{where}: unsupported element <{tag}>")
        if list(child):
            raise IconError(f"{where}: <{tag}> must not have child elements")
        for key in child.attrib:
            if key not in _SHAPE_ATTRS[tag]:
                raise IconError(f"{where}: unsupported <{tag}> attribute {key!r}")
        fill = child.attrib.get("fill", "currentColor").strip()
        if fill != "currentColor" and fill != "none" and not _HEX_RE.match(fill):
            raise IconError(f"{where}: fill must be currentColor, none or a hex colour")
        rule = child.attrib.get("fill-rule", "nonzero").strip()
        if rule not in ("nonzero", "evenodd"):
            raise IconError(f"{where}: fill-rule must be nonzero or evenodd")
        if fill == "none":
            continue
        subpaths: list[list[tuple[float, float]]] = []
        if tag == "path":
            d = child.attrib.get("d")
            if d is None:
                raise IconError(f"{where}: path requires d")
            subpaths = parse_path(d, where)
        elif tag == "rect":
            for key in ("width", "height"):
                if key not in child.attrib:
                    raise IconError(f"{where}: rect requires {key}")
            x = _parse_number(child.attrib.get("x", "0"), where)
            y = _parse_number(child.attrib.get("y", "0"), where)
            width = _parse_number(child.attrib["width"], where)
            height = _parse_number(child.attrib["height"], where)
            if width <= 0 or height <= 0:
                raise IconError(f"{where}: rect width and height must be positive")
            rx_raw = child.attrib.get("rx")
            ry_raw = child.attrib.get("ry")
            rx = _parse_number(rx_raw, where) if rx_raw is not None else None
            ry = _parse_number(ry_raw, where) if ry_raw is not None else None
            if rx is None and ry is None:
                rx = ry = 0.0
            elif rx is None:
                rx = ry
            elif ry is None:
                ry = rx
            if rx < 0 or ry < 0:
                raise IconError(f"{where}: rect rx and ry must not be negative")
            subpaths = [_rounded_rect_subpath(x, y, width, height, rx, ry)]
        elif tag == "circle":
            cx = _parse_number(child.attrib.get("cx", "0"), where)
            cy = _parse_number(child.attrib.get("cy", "0"), where)
            if "r" not in child.attrib:
                raise IconError(f"{where}: circle requires r")
            r = _parse_number(child.attrib["r"], where)
            if r <= 0:
                raise IconError(f"{where}: circle r must be positive")
            steps = 64
            subpaths = [
                [
                    (cx + r * math.cos(2 * math.pi * step / steps), cy + r * math.sin(2 * math.pi * step / steps))
                    for step in range(steps)
                ]
            ]
        else:  # polygon
            if "points" not in child.attrib:
                raise IconError(f"{where}: polygon requires points")
            values = _parse_numbers(child.attrib["points"], where)
            if len(values) < 6 or len(values) % 2:
                raise IconError(f"{where}: polygon needs at least three x,y pairs")
            subpaths = [[(values[i], values[i + 1]) for i in range(0, len(values), 2)]]
        if not subpaths:
            raise IconError(f"{where}: <{tag}> produced no filled area")
        for subpath in subpaths:
            for px, py in subpath:
                if not (math.isfinite(px) and math.isfinite(py)):
                    raise IconError(f"{where}: non-finite coordinate")
                if px < -1e-6 or py < -1e-6 or px > VIEWBOX + 1e-6 or py > VIEWBOX + 1e-6:
                    raise IconError(f"{where}: shape leaves the 24x24 viewBox at ({px:.2f},{py:.2f})")
        shapes.append(Shape(subpaths, rule, fill))
    if titles != 1:
        raise IconError(f"{where}: exactly one <title> is required")
    if not shapes:
        raise IconError(f"{where}: no filled shapes")
    return shapes


# ---------------------------------------------------------------------------
# Rasteriser: 16x16 supersampled scanline fill, then 4-bit alpha or HC bits.
# ---------------------------------------------------------------------------


def rasterise(shapes: list[Shape], size: int) -> tuple[list[int], list[int]]:
    """Return (normal_alpha, hc_alpha), each size*size values 0..15."""
    ss = SUPERSAMPLE
    width = size * ss
    height = size * ss
    scale = size / VIEWBOX
    grid = bytearray(width * height)
    for shape in shapes:
        edges: list[tuple[float, float, float, float, int]] = []
        for subpath in shape.subpaths:
            count = len(subpath)
            for index in range(count):
                x0, y0 = subpath[index]
                x1, y1 = subpath[(index + 1) % count]
                x0 *= scale
                y0 *= scale
                x1 *= scale
                y1 *= scale
                if y0 == y1:
                    continue
                if y0 < y1:
                    edges.append((y0, y1, x0, (x1 - x0) / (y1 - y0), 1))
                else:
                    edges.append((y1, y0, x1, (x0 - x1) / (y0 - y1), -1))
        if not edges:
            continue
        ymin = min(edge[0] for edge in edges)
        ymax = max(edge[1] for edge in edges)
        first_row = max(0, int(math.floor(ymin * ss - 0.5)) - 1)
        last_row = min(height - 1, int(math.ceil(ymax * ss - 0.5)) + 1)
        for sy in range(first_row, last_row + 1):
            y = (sy + 0.5) / ss
            if y < ymin or y >= ymax:
                continue
            crossings = [
                (edge[2] + (y - edge[0]) * edge[3], edge[4])
                for edge in edges
                if edge[0] <= y < edge[1]
            ]
            if not crossings:
                continue
            crossings.sort()
            spans: list[tuple[float, float]] = []
            if shape.rule == "evenodd":
                for index in range(0, len(crossings) - 1, 2):
                    spans.append((crossings[index][0], crossings[index + 1][0]))
            else:
                winding = 0
                start_x = 0.0
                index = 0
                while index < len(crossings):
                    x = crossings[index][0]
                    delta = 0
                    while index < len(crossings) and abs(crossings[index][0] - x) < 1e-9:
                        delta += crossings[index][1]
                        index += 1
                    before = winding
                    winding += delta
                    if before == 0 and winding != 0:
                        start_x = x
                    elif before != 0 and winding == 0:
                        spans.append((start_x, x))
            row_base = sy * width
            for x0, x1 in spans:
                if x1 <= 0.0 or x0 >= size:
                    continue
                s0 = max(0, int(math.ceil(x0 * ss - 0.5 - 1e-9)))
                s1 = min(width, int(math.ceil(x1 * ss - 0.5 - 1e-9)))
                if s1 > s0:
                    grid[row_base + s0 : row_base + s1] = b"\x01" * (s1 - s0)

    alpha = [0] * (size * size)
    hc = [0] * (size * size)
    threshold = HC_THRESHOLD_16 if size <= 16 else HC_THRESHOLD
    hc_min = int(round(threshold * ss * ss - 1e-9))
    for py in range(size):
        row_base = py * ss * width
        for px in range(size):
            total = 0
            start = row_base + px * ss
            for dy in range(ss):
                total += grid.count(1, start + dy * width, start + dy * width + ss)
            index = py * size + px
            alpha[index] = min(15, max(0, (total * 15 + 128) // 256))
            hc[index] = 15 if total >= hc_min else 0
    return alpha, hc


# ---------------------------------------------------------------------------
# RLE and blob encoding.
# ---------------------------------------------------------------------------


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
            stream.append(value)
        else:
            stream.append(255)
            stream.extend(struct.pack("<H", count))
            stream.append(value)
        position = end
    return bytes(stream)


def decode_runs(stream: bytes, pixel_count: int) -> list[int]:
    """Decode one glyph stream; raises IconError with the parser reason code."""
    pixels: list[int] = []
    position = 0
    end = len(stream)
    while position < end:
        count = stream[position]
        if count == 0:
            raise IconError("bad-run-count")
        if count == 255:
            if position + 4 > end:
                raise IconError("truncated-run")
            count = struct.unpack_from("<H", stream, position + 1)[0]
            if count < 255:
                raise IconError("bad-run-count")
            alpha = stream[position + 3]
            position += 4
        else:
            if position + 2 > end:
                raise IconError("truncated-run")
            alpha = stream[position + 1]
            position += 2
        if alpha > 15:
            raise IconError("bad-alpha")
        if len(pixels) + count > pixel_count:
            raise IconError("run-past-end")
        pixels.extend([alpha] * count)
    if len(pixels) != pixel_count:
        raise IconError("short-stream")
    if pixels.count(0) == pixel_count:
        raise IconError("empty-glyph")
    return pixels


def build_glyphs(src_dir: str) -> list[dict]:
    """Parse all SVG sources and rasterise every glyph."""
    if not os.path.isdir(src_dir):
        raise IconError(f"icon source directory not found: {src_dir}")
    svg_files = sorted(f for f in os.listdir(src_dir) if f.endswith(".svg"))
    expected = [name + ".svg" for name, _desc in ICONS]
    missing = [name for name in expected if name not in svg_files]
    extra = [name for name in svg_files if name not in expected]
    if missing:
        raise IconError(f"missing icon source(s): {', '.join(missing)}")
    if extra:
        raise IconError(f"unexpected icon source(s): {', '.join(extra)}")
    glyphs: list[dict] = []
    for icon_id, (name, _desc) in enumerate(ICONS):
        path = os.path.join(src_dir, name + ".svg")
        shapes = parse_svg(path, name + ".svg")
        for size_index, size in enumerate(SIZES):
            normal, hc = rasterise(shapes, size)
            if normal.count(0) == len(normal):
                raise IconError(f"{name}.svg: renders empty at {size} px")
            if hc.count(0) == len(hc):
                raise IconError(f"{name}.svg: renders empty in high contrast at {size} px")
            for variant, pixels in ((0, normal), (1, hc)):
                stream = encode_runs(pixels)
                glyphs.append(
                    {
                        "icon_id": icon_id,
                        "name": name,
                        "size_index": size_index,
                        "size": size,
                        "variant": variant,
                        "pixels": pixels,
                        "stream": stream,
                    }
                )
    return glyphs


def build_blob(glyphs: list[dict], inks: tuple[int, ...]) -> bytes:
    """Encode glyphs (in canonical order) into the FFICON1 blob."""
    icon_count = len(ICONS)
    glyph_count = len(glyphs)
    themes = [(inks[index], THEME_VARIANTS[index]) for index in range(len(THEME_NAMES))]
    sizes = list(SIZES)
    body_offset = HEADER_BYTES + THEME_BYTES * len(themes) + SIZE_BYTES * SIZE_COUNT + GLYPH_BYTES * glyph_count
    table = bytearray()
    streams = bytearray()
    offset = body_offset
    for glyph in glyphs:
        stream = glyph["stream"]
        table.extend(
            struct.pack(
                "<BBBBII",
                glyph["icon_id"],
                glyph["size_index"],
                glyph["variant"],
                0,
                offset,
                len(stream),
            )
        )
        streams.extend(stream)
        offset += len(stream)
    total = body_offset + len(streams)
    header = MAGIC + struct.pack(
        "<BBBBBBHI",
        VERSION,
        icon_count,
        SIZE_COUNT,
        len(THEME_NAMES),
        VARIANT_COUNT,
        0,
        glyph_count,
        total,
    )
    theme_bytes = b"".join(struct.pack("<IBBH", ink, variant, 0, 0) for ink, variant in themes)
    size_bytes = b"".join(struct.pack("<HH", size, 0) for size in sizes)
    blob = header + theme_bytes + size_bytes + bytes(table) + bytes(streams)
    assert len(blob) == total
    return blob


def mutate_stream(blob: bytes, glyph_index: int, new_stream: bytes) -> bytes:
    """Rebuild a structurally valid blob with one glyph stream replaced."""
    themes = []
    start = HEADER_BYTES
    for _ in range(len(THEME_NAMES)):
        themes.append(struct.unpack_from("<IBBH", blob, start))
        start += THEME_BYTES
    sizes = []
    for _ in range(SIZE_COUNT):
        sizes.append(struct.unpack_from("<HH", blob, start))
        start += SIZE_BYTES
    glyph_count = struct.unpack_from("<H", blob, 14)[0]
    entries = []
    for _ in range(glyph_count):
        entries.append(list(struct.unpack_from("<BBBBII", blob, start)))
        start += GLYPH_BYTES
    body_offset = start
    table = bytearray()
    streams = bytearray()
    offset = body_offset
    for index, entry in enumerate(entries):
        stream = blob[entry[4] : entry[4] + entry[5]]
        if index == glyph_index:
            stream = new_stream
        table.extend(struct.pack("<BBBBII", entry[0], entry[1], entry[2], entry[3], offset, len(stream)))
        streams.extend(stream)
        offset += len(stream)
    total = body_offset + len(streams)
    icon_count = struct.unpack_from("<B", blob, 9)[0]
    header = MAGIC + struct.pack(
        "<BBBBBBHI", VERSION, icon_count, SIZE_COUNT, len(THEME_NAMES), VARIANT_COUNT, 0, glyph_count, total
    )
    theme_bytes = b"".join(struct.pack("<IBBH", ink, variant, r1, r2) for ink, variant, r1, r2 in themes)
    size_bytes = b"".join(struct.pack("<HH", size, r) for size, r in sizes)
    return header + theme_bytes + size_bytes + bytes(table) + bytes(streams)


def write_fixtures(glyphs: list[dict], blob: bytes, out_dir: str) -> list[tuple[str, str, str]]:
    """Write malformed fixtures derived from the valid blob. Returns (file, reason, note)."""
    os.makedirs(out_dir, exist_ok=True)
    for existing in os.listdir(out_dir):
        if existing.endswith(".bin") or existing == "manifest.txt":
            os.remove(os.path.join(out_dir, existing))

    def patch(data: bytearray, offset: int, payload: bytes) -> bytes:
        data[offset : offset + len(payload)] = payload
        return bytes(data)

    theme_offset = HEADER_BYTES
    size_offset = theme_offset + THEME_BYTES * len(THEME_NAMES)
    table_offset = size_offset + SIZE_BYTES * SIZE_COUNT
    fixtures: list[tuple[str, str, str]] = []

    def add(name: str, reason: str, note: str, data: bytes) -> None:
        fixtures.append((name, reason, note))
        with open(os.path.join(out_dir, name), "wb") as handle:
            handle.write(data)

    add("truncated-header.bin", "short-header", "blob shorter than the 20-byte header", blob[:12])
    data = bytearray(blob); data[0] ^= 0xFF
    add("bad-magic.bin", "bad-magic", "magic bytes changed", bytes(data))
    add("bad-version.bin", "bad-version", "version bumped to 2", patch(bytearray(blob), 8, b"\x02"))
    add("bad-icon-count.bin", "bad-icon-count", "icon_count set to 0", patch(bytearray(blob), 9, b"\x00"))
    add("bad-size-count.bin", "bad-size-count", "size_count set to 3", patch(bytearray(blob), 10, b"\x03"))
    add("bad-theme-count.bin", "bad-theme-count", "theme_count set to 2", patch(bytearray(blob), 11, b"\x02"))
    add("bad-variant-count.bin", "bad-variant-count", "variant_count set to 1", patch(bytearray(blob), 12, b"\x01"))
    add("bad-reserved.bin", "bad-reserved", "header reserved byte set to 1", patch(bytearray(blob), 13, b"\x01"))
    glyph_count = struct.unpack_from("<H", blob, 14)[0]
    add("bad-glyph-count.bin", "bad-glyph-count", "glyph_count reduced by one", patch(bytearray(blob), 14, struct.pack("<H", glyph_count - 1)))
    add("bad-total-bytes.bin", "bad-total-bytes", "total_bytes larger than the blob", patch(bytearray(blob), 16, struct.pack("<I", len(blob) + 4)))
    add("bad-theme-ink.bin", "bad-theme-ink", "theme ink has a nonzero top byte", patch(bytearray(blob), theme_offset, struct.pack("<I", 0x01E8EBF1)))
    add("bad-theme-variant.bin", "bad-theme-variant", "high-contrast theme points to variant 2", patch(bytearray(blob), theme_offset + 2 * THEME_BYTES + 4, b"\x02"))
    add("bad-theme-reserved.bin", "bad-theme-reserved", "theme record reserved byte set", patch(bytearray(blob), theme_offset + 5, b"\x01"))
    add("bad-size-value.bin", "bad-size-value", "first size changed to 15", patch(bytearray(blob), size_offset, struct.pack("<H", 15)))
    data = bytearray(blob)
    s0 = struct.unpack_from("<HH", blob, size_offset)
    s1 = struct.unpack_from("<HH", blob, size_offset + SIZE_BYTES)
    struct.pack_into("<HH", data, size_offset, s1[0], s1[1])
    struct.pack_into("<HH", data, size_offset + SIZE_BYTES, s0[0], s0[1])
    add("bad-size-order.bin", "bad-size-order", "first two size records swapped", bytes(data))
    add("bad-size-reserved.bin", "bad-size-reserved", "size record reserved field set", patch(bytearray(blob), size_offset + 2, b"\x01"))
    first = struct.unpack_from("<BBBBII", blob, table_offset)
    second = struct.unpack_from("<BBBBII", blob, table_offset + GLYPH_BYTES)
    data = bytearray(blob)
    struct.pack_into("<BBBBII", data, table_offset, second[0], second[1], second[2], second[3], first[4], first[5])
    struct.pack_into("<BBBBII", data, table_offset + GLYPH_BYTES, first[0], first[1], first[2], first[3], second[4], second[5])
    add("bad-glyph-order.bin", "bad-glyph-order", "first two glyph table entries swapped", bytes(data))
    add("bad-glyph-id.bin", "bad-glyph-id", "glyph icon_id set to icon_count", patch(bytearray(blob), table_offset, bytes([len(ICONS)])))
    add("bad-glyph-size.bin", "bad-glyph-size", "glyph size_index set to size_count", patch(bytearray(blob), table_offset + 1, bytes([SIZE_COUNT])))
    add("bad-glyph-variant.bin", "bad-glyph-variant", "glyph variant set to 2", patch(bytearray(blob), table_offset + 2, b"\x02"))
    add("bad-glyph-reserved.bin", "bad-glyph-reserved", "glyph reserved byte set", patch(bytearray(blob), table_offset + 3, b"\x01"))
    add("bad-stream-offset.bin", "bad-stream-offset", "first glyph stream offset moved by 1", patch(bytearray(blob), table_offset + 4, struct.pack("<I", first[4] + 1)))
    add("bad-stream-length.bin", "bad-stream-length", "first glyph stream length set to 0", patch(bytearray(blob), table_offset + 8, struct.pack("<I", 0)))
    last_offset = table_offset + (len(glyphs) - 1) * GLYPH_BYTES
    last = struct.unpack_from("<BBBBII", blob, last_offset)
    add("stream-past-end.bin", "bad-stream-length", "last glyph stream length extended past the blob", patch(bytearray(blob), last_offset + 8, struct.pack("<I", last[5] + 1)))
    trailing = bytearray(blob) + b"\x00"
    struct.pack_into("<I", trailing, 16, len(trailing))
    add("trailing-data.bin", "trailing-data", "extra byte appended after the last stream", bytes(trailing))
    add("bad-run-count.bin", "bad-run-count", "first run count is 0", mutate_stream(blob, 0, b"\x00\x00"))
    add("bad-run-long.bin", "bad-run-count", "255-form run count below 255", mutate_stream(blob, 0, b"\xff\x03\x00\x00\x0f"))
    add("bad-alpha.bin", "bad-alpha", "first run alpha is 16", mutate_stream(blob, 0, b"\x01\x10" + encode_runs([0] * (16 * 16))))
    add("truncated-run.bin", "truncated-run", "stream ends inside a long run", mutate_stream(blob, 0, b"\xff\x01"))
    add("run-past-end.bin", "run-past-end", "first run covers more pixels than the 16x16 glyph", mutate_stream(blob, 0, b"\xff\xff\xff\x0f"))
    add("short-stream.bin", "short-stream", "stream ends before size*size pixels", mutate_stream(blob, 0, b"\x01\x0f"))
    add("empty-glyph.bin", "empty-glyph", "all-zero glyph stream", mutate_stream(blob, 0, encode_runs([0] * (16 * 16))))
    truncated = bytearray(blob[: table_offset + 20])
    struct.pack_into("<I", truncated, 16, len(truncated))
    add("truncated-table.bin", "truncated", "blob ends inside the glyph table", bytes(truncated))

    lines = ["# Forgeframe icon malformed blob fixtures", "# file | expected reason | mutation"]
    for name, reason, note in fixtures:
        lines.append(f"{name} | {reason} | {note}")
    with open(os.path.join(out_dir, "manifest.txt"), "w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(lines) + "\n")
    return fixtures


# ---------------------------------------------------------------------------
# PNG sheet renderer (uses Forgeframe Console for labels).
# ---------------------------------------------------------------------------


def _blend(background: tuple[int, int, int], ink: tuple[int, int, int], alpha: int) -> tuple[int, int, int]:
    if alpha <= 0:
        return background
    if alpha >= 15:
        return ink
    return tuple((ink[i] * alpha + background[i] * (15 - alpha) + 7) // 15 for i in range(3))


def draw_mask(
    img: font_asset.Image,
    pixels: list[int],
    size: int,
    x: int,
    y: int,
    ink: tuple[int, int, int],
) -> None:
    for py in range(size):
        for px in range(size):
            alpha = pixels[py * size + px]
            if alpha == 0:
                continue
            start = ((y + py) * img.width + x + px) * 3
            background = (img.pixels[start], img.pixels[start + 1], img.pixels[start + 2])
            img.pixels[start : start + 3] = bytes(_blend(background, ink, alpha))


def draw_mask_scaled(
    img: font_asset.Image,
    pixels: list[int],
    size: int,
    scale: int,
    x: int,
    y: int,
    ink: tuple[int, int, int],
) -> None:
    for py in range(size):
        for px in range(size):
            alpha = pixels[py * size + px]
            if alpha == 0:
                continue
            for sy in range(scale):
                for sx in range(scale):
                    dx = x + px * scale + sx
                    dy = y + py * scale + sy
                    if 0 <= dx < img.width and 0 <= dy < img.height:
                        start = (dy * img.width + dx) * 3
                        background = (img.pixels[start], img.pixels[start + 1], img.pixels[start + 2])
                        img.pixels[start : start + 3] = bytes(_blend(background, ink, alpha))


def fill_round_rect(
    img: font_asset.Image,
    x: int,
    y: int,
    w: int,
    h: int,
    radius: int,
    colour: tuple[int, int, int],
) -> None:
    for row in range(h):
        dy = row if row < radius else (h - 1 - row if row >= h - radius else radius)
        if dy < radius:
            d = radius - dy - 0.5
            inset = int(round(radius - math.sqrt(max(0.0, radius * radius - d * d))))
        else:
            inset = 0
        img.rect(x + inset, y + row, w - 2 * inset, 1, colour)


def decode_blob_glyphs(blob: bytes) -> dict[tuple[int, int, int], list[int]]:
    """Minimal decoder for the sheet: (icon_id, size_index, variant) -> pixels."""
    icon_count = blob[9]
    glyph_count = struct.unpack_from("<H", blob, 14)[0]
    table_offset = HEADER_BYTES + THEME_BYTES * blob[11] + SIZE_BYTES * blob[10]
    glyphs: dict[tuple[int, int, int], list[int]] = {}
    for index in range(glyph_count):
        icon_id, size_index, variant, _reserved, offset, length = struct.unpack_from(
            "<BBBBII", blob, table_offset + index * GLYPH_BYTES
        )
        size = SIZES[size_index]
        pixels = decode_runs(blob[offset : offset + length], size * size)
        glyphs[(icon_id, size_index, variant)] = pixels
    assert len(glyphs) == icon_count * SIZE_COUNT * VARIANT_COUNT
    return glyphs


def rgb(value: int) -> tuple[int, int, int]:
    """Convert a 0xRRGGBB token colour to an (r, g, b) tuple."""
    return ((value >> 16) & 0xFF, (value >> 8) & 0xFF, value & 0xFF)


class SheetCanvas:
    """A review sheet image with the Forgeframe Console text helpers."""

    def __init__(self, width: int, height: int) -> None:
        self.low = font_asset.parse_source(os.path.join(ROOT, "fonts/console/forgeframe-console.txt"))
        self.high = font_asset.parse_high_source(os.path.join(ROOT, "fonts/console/forgeframe-console-16x32.txt"))
        self.img = font_asset.Image(width, height, SHEET_BG)

    def text(self, x: int, y: int, value: str, colour: tuple[int, int, int]) -> int:
        return font_asset.draw_text(self.img, self.low, value, x, y, 1, colour)

    def text_high(self, x: int, y: int, value: str, colour: tuple[int, int, int], scale: int = 1) -> int:
        return font_asset.draw_text_high(self.img, self.high, self.low, value, x, y, scale, colour)


def render_sheet(blob: bytes, path: str, tokens: dict[str, tuple[int, int, int]]) -> tuple[int, int]:
    glyphs = decode_blob_glyphs(blob)
    themes = []
    for index in range(len(THEME_NAMES)):
        ink, variant, _r1, _r2 = struct.unpack_from("<IBBH", blob, HEADER_BYTES + index * THEME_BYTES)
        themes.append((ink, variant))

    width = 1920
    margin = 32
    header_h = 176
    panel_top = header_h + 8
    panel_w = 608
    panel_gap = 16
    row_h = 54
    panel_h = 150 + len(ICONS) * row_h + 14
    height = panel_top + panel_h + 44
    sheet = SheetCanvas(width, height)
    img = sheet.img
    text = sheet.text
    text_high = sheet.text_high

    text_high(margin, 28, "FORGEFRAME ICONS", SHEET_ACCENT, 2)
    text(margin, 108, "ORIGINAL GEOMETRIC ICON SET - 18 ICONS X 4 SIZES X 3 THEMES", SHEET_TEXT)
    header_muted = rgb(tokens["color_text_muted"][0])
    text(margin, 128, "SOLID FILLED SHAPES - ONE INK PER THEME (COLOR_TEXT) - HIGH CONTRAST IS OPAQUE AND BOLDER FROM 24 PX - DRAWN FROM THE COMPILED FFICON1 BLOB", header_muted)
    size_line = "SIZES 16 24 32 48 PX"
    text(width - margin - len(size_line) * 8, 128, size_line, header_muted)

    for theme_index, theme_name in enumerate(THEME_NAMES):
        px0 = margin + theme_index * (panel_w + panel_gap)
        py0 = panel_top
        surface = rgb(tokens["color_surface"][theme_index])
        border = rgb(tokens["color_border"][theme_index])
        muted = rgb(tokens["color_text_muted"][theme_index])
        ink, variant = themes[theme_index]
        ink_rgb = rgb(ink)
        grid = muted if theme_index == 1 else (0x33, 0x33, 0x33) if theme_index == 2 else border
        img.rect(px0, py0, panel_w, panel_h, surface)
        img.frame(px0, py0, panel_w, panel_h, border)
        label = theme_name.upper()
        text_high(px0 + 16, py0 + 16, label, ink_rgb, 1)
        palette = f"INK #{ink:06X}  SURFACE #{int.from_bytes(bytes(surface), 'big'):06X}  {'OPAQUE' if variant == 1 else 'ALPHA'}"
        text(px0 + 16, py0 + 56, palette, muted)
        name_x = px0 + 16
        col_start = px0 + 250
        col_w = 86
        header_y = py0 + 86
        text(name_x, header_y, "ICON", muted)
        for size_index, size in enumerate(SIZES):
            cx = col_start + size_index * col_w
            text(cx + (col_w - len(str(size)) * 8) // 2, header_y, str(size), muted)
        rows_y = py0 + 114
        img.rect(px0 + 16, header_y + 20, panel_w - 32, 1, grid)
        for icon_id, (name, _desc) in enumerate(ICONS):
            top = rows_y + icon_id * row_h
            if icon_id:
                img.rect(px0 + 16, top, panel_w - 32, 1, grid)
            display = f"{icon_id:02d} {name.upper().replace('-', ' ')}"
            text(name_x, top + (row_h - 16) // 2, display, ink_rgb)
            for size_index, size in enumerate(SIZES):
                pixels = glyphs[(icon_id, size_index, variant)]
                cx = col_start + size_index * col_w + col_w // 2
                gx = cx - size // 2
                gy = top + (row_h - size) // 2
                draw_mask(img, pixels, size, gx, gy, ink_rgb)
        img.rect(px0 + 16, rows_y + len(ICONS) * row_h, panel_w - 32, 1, grid)

    footer = "FORGEFRAME - ICON SHEET - GENERATED BY SCRIPTS/ICON_ASSET.PY FROM ASSETS/ICONS/SRC - REVIEW COPY"
    text(margin, height - 30, footer, header_muted)
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    img.save_png(path)
    return width, height


def render_start_options(
    path: str, tokens: dict[str, tuple[int, int, int]], options_dir: str | None = None
) -> tuple[int, int]:
    """Render the three Start options side by side for review."""
    if options_dir is None:
        options_dir = START_OPTIONS_DIR
    option_glyphs = []
    for name, _title, _desc in START_OPTIONS:
        svg_path = os.path.join(options_dir, name + ".svg")
        shapes = parse_svg(svg_path, name + ".svg")
        option_glyphs.append({size: rasterise(shapes, size) for size in SIZES})

    width = 1920
    margin = 32
    header_h = 176
    panel_top = header_h + 8
    panel_w = 608
    panel_gap = 16
    panel_h = 494
    height = panel_top + panel_h + 44
    sheet = SheetCanvas(width, height)
    img = sheet.img
    text = sheet.text
    text_high = sheet.text_high

    text_high(margin, 28, "FORGEFRAME START OPTIONS", SHEET_ACCENT, 2)
    text(margin, 108, "THREE ORIGINAL START MARKS - NO FOUR-PANE GRID - NO PERSPECTIVE TILT - CHOOSE ONE", SHEET_TEXT)
    header_muted = rgb(tokens["color_text_muted"][0])
    current_letter = CURRENT_START_OPTION.rsplit("-", 1)[-1].upper()
    text(
        margin,
        128,
        f"OPTION {current_letter} IS THE CURRENT DEFAULT IN THE BLOB - ALL OPTIONS ARE SOLID FILLED SHAPES - SHOWN AT 16, 24, 32 AND 48 PX",
        header_muted,
    )

    panel_surface = rgb(tokens["color_surface"][0])
    panel_border = rgb(tokens["color_border"][0])
    panel_ink = rgb(tokens["color_text"][0])
    panel_muted = rgb(tokens["color_text_muted"][0])

    for option_index, (name, title, desc) in enumerate(START_OPTIONS):
        px0 = margin + option_index * (panel_w + panel_gap)
        py0 = panel_top
        img.rect(px0, py0, panel_w, panel_h, panel_surface)
        img.frame(px0, py0, panel_w, panel_h, panel_border)
        display_desc = ("CURRENT DEFAULT. " + desc) if name == CURRENT_START_OPTION else desc
        text_high(px0 + 16, py0 + 16, title, panel_ink, 1)
        text(px0 + 16, py0 + 56, display_desc, panel_muted)
        strip_y = py0 + 88
        for theme_index, theme_name in enumerate(THEME_NAMES):
            surface = rgb(tokens["color_surface"][theme_index])
            border = rgb(tokens["color_border"][theme_index])
            muted = rgb(tokens["color_text_muted"][theme_index])
            ink = rgb(tokens["color_text"][theme_index])
            variant = THEME_VARIANTS[theme_index]
            sy = strip_y + theme_index * 130
            text(px0 + 16, sy, theme_name.upper(), muted)
            sx = px0 + 16
            sy_surface = sy + 22
            img.rect(sx, sy_surface, panel_w - 32, 96, surface)
            img.frame(sx, sy_surface, panel_w - 32, 96, border)
            # Taskbar preview: a 40x40 button with the 16 px icon centred.
            button_x = sx + 16
            button_y = sy_surface + 20
            button_fill = rgb(tokens["color_surface_alt"][theme_index])
            fill_round_rect(img, button_x, button_y, 40, 40, 8, border)
            fill_round_rect(img, button_x + 1, button_y + 1, 38, 38, 7, button_fill)
            draw_mask(img, option_glyphs[option_index][16][variant], 16, button_x + 12, button_y + 12, ink)
            text(button_x, sy_surface + 74, "TASKBAR", muted)
            # Stored sizes 16, 24, 32 and 48 px.
            for size, ix in zip(SIZES, (sx + 84, sx + 124, sx + 172, sx + 228)):
                iy = sy_surface + (96 - 16 - size) // 2
                draw_mask(img, option_glyphs[option_index][size][variant], size, ix, iy, ink)
                label = str(size)
                text(ix + (size - len(label) * 8) // 2, sy_surface + 74, label, muted)
            # 4x nearest-neighbour zoom of the 16 px mask.
            zoom_x = sx + 308
            draw_mask_scaled(img, option_glyphs[option_index][16][variant], 16, 4, zoom_x, sy_surface + 8, ink)
            text(zoom_x + 8, sy_surface + 74, "16 X4", muted)

    footer = "FORGEFRAME - START OPTIONS - GENERATED BY SCRIPTS/ICON_ASSET.PY FROM ASSETS/ICONS/START-OPTIONS - REVIEW COPY"
    text(margin, height - 30, footer, header_muted)
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    img.save_png(path)
    return width, height


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------


def compile_all(
    src_dir: str, fixtures_dir: str | None, tokens_path: str
) -> tuple[bytes, str, list[tuple[str, str, str]], dict[str, tuple[int, int, int]]]:
    tokens = parse_tokens(tokens_path)
    glyphs = build_glyphs(src_dir)
    inks = tuple(tokens["color_text"])
    blob = build_blob(glyphs, inks)
    # Round-trip decode of the valid blob before writing anything.
    decode_blob_glyphs(blob)
    fixtures: list[tuple[str, str, str]] = []
    if fixtures_dir is not None:
        fixtures = write_fixtures(glyphs, blob, fixtures_dir)
    body_offset = HEADER_BYTES + THEME_BYTES * len(THEME_NAMES) + SIZE_BYTES * SIZE_COUNT + GLYPH_BYTES * len(glyphs)
    table_bytes = GLYPH_BYTES * len(glyphs)
    lines = [
        "# Forgeframe icon build manifest",
        f"icons={len(ICONS)}",
        f"sizes={','.join(str(size) for size in SIZES)}",
        f"themes={','.join(THEME_NAMES)}",
        f"theme-inks={','.join(f'#{ink:06X}' for ink in inks)}",
        f"theme-variants={','.join(str(variant) for variant in THEME_VARIANTS)}",
        f"variants={','.join(VARIANTS)}",
        f"glyphs={len(glyphs)}",
        f"header-bytes={HEADER_BYTES}",
        f"theme-bytes={THEME_BYTES * len(THEME_NAMES)}",
        f"size-bytes={SIZE_BYTES * SIZE_COUNT}",
        f"table-bytes={table_bytes}",
        f"body-offset={body_offset}",
        f"stream-bytes={len(blob) - body_offset}",
        f"blob-bytes={len(blob)}",
        f"magic=FFICON1",
        f"version={VERSION}",
        f"supersample={SUPERSAMPLE}x{SUPERSAMPLE}",
        f"hc-threshold={HC_THRESHOLD}",
        f"hc-threshold-16={HC_THRESHOLD_16}",
    ]
    for icon_id, (name, _desc) in enumerate(ICONS):
        lines.append(f"icon-{icon_id:02d}={name}")
    manifest = "\n".join(lines) + "\n"
    return blob, manifest, fixtures, tokens


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--src", default=os.path.join(ROOT, "assets/icons/src"))
    parser.add_argument("--out", default=os.path.join(ROOT, "assets/icons/forgeframe-icons.bin"))
    parser.add_argument("--manifest", default=os.path.join(ROOT, "assets/icons/icons.txt"))
    parser.add_argument("--sheet", default=os.path.join(ROOT, "assets/icons/sheet.png"))
    parser.add_argument("--start-options", default=os.path.join(ROOT, "assets/icons/start_options.png"))
    parser.add_argument("--fixtures", default=os.path.join(ROOT, "assets/icons/fixtures"))
    parser.add_argument("--tokens", default=os.path.join(ROOT, "docs/specs/tokens.md"))
    parser.add_argument("--no-fixtures", action="store_true", help="skip malformed fixture output")
    parser.add_argument("--no-sheet", action="store_true", help="skip the review sheet")
    parser.add_argument("--no-start-options", action="store_true", help="skip the Start options sheet")
    args = parser.parse_args()
    try:
        fixtures_dir = None if args.no_fixtures else args.fixtures
        blob, manifest, fixtures, tokens = compile_all(args.src, fixtures_dir, args.tokens)
    except IconError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except OSError as error:
        print(f"error: fixtures: {error}", file=sys.stderr)
        return 2
    try:
        for path in (args.out, args.manifest):
            os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
        with open(args.out, "wb") as handle:
            handle.write(blob)
        with open(args.manifest, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(manifest)
        sheet_size = None
        if not args.no_sheet:
            sheet_size = render_sheet(blob, args.sheet, tokens)
        options_size = None
        if not args.no_start_options:
            options_size = render_start_options(args.start_options, tokens)
    except IconError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except OSError as error:
        print(f"error: output: {error}", file=sys.stderr)
        return 2
    print(
        f"icons: icons={len(ICONS)} sizes={','.join(str(s) for s in SIZES)} glyphs={len(ICONS) * SIZE_COUNT * VARIANT_COUNT} "
        f"blob={len(blob)} bytes fixtures={len(fixtures)} sheet={sheet_size[0] if sheet_size else '-'}x{sheet_size[1] if sheet_size else '-'} "
        f"start-options={options_size[0] if options_size else '-'}x{options_size[1] if options_size else '-'}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
