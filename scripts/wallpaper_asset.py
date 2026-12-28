#!/usr/bin/env python3
"""Generate the cached wallpaper data and native-resolution wallpaper sources.

The compositor has no SVG parser. This host script validates the wallpaper
sources in `assets/wallpaper/` (a vertical linear gradient plus rounded
rectangles) and emits `user/src/wallpaper_data.rs`. Native-resolution sources
for 1920x1080 and 2560x1440 are generated from the 1600x1000 master SVG and
kept as committed assets. The compositor rasterises the active native shape
set once for the active screen size into its static cache, then draws the
desktop from that cache. No pixel is copied while the desktop is idle.

Usage:
    python scripts/wallpaper_asset.py
    python scripts/wallpaper_asset.py --check
    python scripts/wallpaper_asset.py --write-native
"""

from __future__ import annotations

import argparse
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
SRC_DIR = os.path.join(ROOT, "assets", "wallpaper")
OUT_PATH = os.path.join(ROOT, "user", "src", "wallpaper_data.rs")
VIEW_W, VIEW_H = 1600, 1000
NATIVE_SIZES = ((1920, 1080), (2560, 1440))


def parse_color(text: str) -> int:
    match = re.fullmatch(r"#([0-9a-fA-F]{6})", text.strip())
    if not match:
        raise ValueError(f"unsupported colour {text!r}")
    return int(match.group(1), 16)


def parse_attrs(text: str) -> dict[str, str]:
    attrs: dict[str, str] = {}
    for match in re.finditer(r'([a-zA-Z-]+)="([^"]*)"', text):
        attrs[match.group(1)] = match.group(2)
    return attrs


def parse_number(attrs: dict[str, str], name: str, default: float | None = None) -> float:
    if name not in attrs:
        if default is None:
            raise ValueError(f"missing attribute {name}")
        return default
    return float(attrs[name])


def parse_svg(path: str) -> dict:
    with open(path, "r", encoding="utf-8") as handle:
        text = handle.read()
    if re.search(r"<(path|circle|ellipse|polygon|polyline|line|transform)\b", text):
        raise ValueError(f"{path}: only rounded rectangles are supported")
    view = re.search(r'viewBox="0 0 (\d+) (\d+)"', text)
    if not view:
        raise ValueError(f"{path}: missing viewBox")
    view_w, view_h = int(view.group(1)), int(view.group(2))
    gradient = re.search(r"<linearGradient\b[^>]*>(.*?)</linearGradient>", text, re.S)
    if not gradient:
        raise ValueError(f"{path}: missing linearGradient")
    stops = re.findall(r"<stop\b([^>]*)/>", gradient.group(1))
    colors: dict[str, int] = {}
    for stop in stops:
        attrs = parse_attrs(stop)
        offset = attrs["offset"].rstrip("%")
        value = float(offset) / (100.0 if attrs["offset"].endswith("%") else 1.0)
        colors[str(int(round(value * 255)))] = parse_color(attrs["stop-color"])
    if "0" not in colors or "255" not in colors:
        raise ValueError(f"{path}: gradient needs 0 and 1 stops")
    shapes = []
    for match in re.finditer(r"<rect\b([^>]*)/>", text):
        attrs = parse_attrs(match.group(1))
        fill = attrs.get("fill", "none")
        stroke = attrs.get("stroke", "none")
        if fill.startswith("url("):
            continue  # background gradient rect
        if fill != "none" and stroke != "none":
            raise ValueError(f"{path}: rect cannot have both fill and stroke")
        if fill == "none" and stroke == "none":
            continue
        x = parse_number(attrs, "x")
        y = parse_number(attrs, "y")
        w = parse_number(attrs, "width")
        h = parse_number(attrs, "height")
        rx = parse_number(attrs, "rx", 0.0)
        if w <= 0 or h <= 0:
            raise ValueError(f"{path}: empty rect")
        color_text = fill if fill != "none" else stroke
        opacity = parse_number(attrs, "opacity", 1.0)
        if fill != "none":
            opacity *= parse_number(attrs, "fill-opacity", 1.0)
            stroke_width = 0.0
        else:
            opacity *= parse_number(attrs, "stroke-opacity", 1.0)
            stroke_width = parse_number(attrs, "stroke-width", 1.0)
        alpha = max(0, min(255, int(round(opacity * 255))))
        sx = view_w / VIEW_W
        sy = view_h / VIEW_H
        x = round(x * sx, 2)
        y = round(y * sy, 2)
        w = round(w * sx, 2)
        h = round(h * sy, 2)
        rx = round(rx * min(sx, sy), 2)
        stroke_width = round(stroke_width * min(sx, sy), 2)
        shapes.append(
            {
                "x": int(round(x)),
                "y": int(round(y)),
                "w": int(round(w)),
                "h": int(round(h)),
                "rx": int(round(rx)),
                "color": parse_color(color_text),
                "alpha": alpha,
                "stroke": int(round(stroke_width)),
            }
        )
    if not shapes:
        raise ValueError(f"{path}: no shapes")
    return {
        "view_w": view_w,
        "view_h": view_h,
        "top": colors["0"],
        "bottom": colors["255"],
        "shapes": shapes,
    }


def native_path(theme: str, width: int, height: int) -> str:
    return os.path.join(SRC_DIR, f"forgeframe-{theme}-{width}x{height}.svg")


def native_svg_text(theme: str, width: int, height: int) -> str:
    master = os.path.join(SRC_DIR, f"forgeframe-{theme}.svg")
    with open(master, "r", encoding="utf-8") as handle:
        text = handle.read()
    text = text.replace('viewBox="0 0 1600 1000"', f'viewBox="0 0 {width} {height}"')
    text = re.sub(
        r"<title>[^<]*</title>",
        f"<title>Forgeframe wallpaper ({theme}) - {width}x{height} native</title>",
        text,
        count=1,
    )
    sx, sy = width / VIEW_W, height / VIEW_H
    sm = min(sx, sy)

    def scale_rect(match: re.Match[str]) -> str:
        attrs = match.group(1)

        def repl(attr_match: re.Match[str]) -> str:
            key, raw = attr_match.group(1), attr_match.group(2)
            if key in ("x", "width"):
                value = float(raw) * sx
            elif key in ("y", "height"):
                value = float(raw) * sy
            elif key in ("rx", "ry"):
                value = float(raw) * sm
            elif key == "stroke-width":
                value = float(raw) * sm
            else:
                return attr_match.group(0)
            rendered = f"{value:.2f}".rstrip("0").rstrip(".")
            return f'{key}="{rendered}"'

        return re.sub(r'([a-zA-Z-]+)="([^"]*)"', repl, f"<rect{attrs}/>")

    return re.sub(r"<rect\b([^>]*)/>", scale_rect, text)


def write_native() -> None:
    for theme in ("dark", "light"):
        for width, height in NATIVE_SIZES:
            path = native_path(theme, width, height)
            with open(path, "w", encoding="utf-8", newline="\n") as handle:
                handle.write(native_svg_text(theme, width, height))
            print(f"wrote {path}")


def render_rust() -> str:
    sets = []
    for theme in ("dark", "light"):
        for width, height in NATIVE_SIZES:
            path = native_path(theme, width, height)
            if not os.path.isfile(path):
                raise ValueError(f"missing native wallpaper source: {path}")
            sets.append((theme, width, height, parse_svg(path)))
    lines = [
        "// Generated by scripts/wallpaper_asset.py from assets/wallpaper/*.svg.",
        "// Do not edit by hand; run the script to regenerate.",
        "#![allow(dead_code)]",
        "",
        "#[derive(Clone, Copy)]",
        "pub struct Shape {",
        "    pub x: i64,",
        "    pub y: i64,",
        "    pub w: i64,",
        "    pub h: i64,",
        "    pub rx: i64,",
        "    pub color: u32,",
        "    pub alpha: u8,",
        "    pub stroke: i64,",
        "}",
        "",
        "pub struct Wallpaper {",
        "    pub view_w: i64,",
        "    pub view_h: i64,",
        "    pub bg_top: u32,",
        "    pub bg_bottom: u32,",
        "    pub shapes: &'static [Shape],",
        "}",
        "",
    ]
    for theme, width, height, data in sets:
        name = f"{theme.upper()}_{width}"
        lines.append(f"static {name}_SHAPES: [Shape; {len(data['shapes'])}] = [")
        for shape in data["shapes"]:
            lines.append(
                "    Shape { x: %d, y: %d, w: %d, h: %d, rx: %d, color: 0x%06x, alpha: %d, stroke: %d },"
                % (
                    shape["x"],
                    shape["y"],
                    shape["w"],
                    shape["h"],
                    shape["rx"],
                    shape["color"],
                    shape["alpha"],
                    shape["stroke"],
                )
            )
        lines.append("];")
        lines.append("")
        lines.append(
            f"pub static {name}: Wallpaper = Wallpaper {{ view_w: {data['view_w']}, "
            f"view_h: {data['view_h']}, bg_top: 0x{data['top']:06x}, "
            f"bg_bottom: 0x{data['bottom']:06x}, shapes: &{name}_SHAPES }};"
        )
        lines.append("")
    lines.extend(
        [
            "/// Select the native-resolution shape set for the active screen.",
            "/// 2560x1440 uses its own source; all other screens use the",
            "/// native 1920x1080 source scaled to the screen.",
            "pub fn select(theme_index: u64, width: i64, height: i64) -> &'static Wallpaper {",
            "    if theme_index == 1 {",
            "        if width == 2560 && height == 1440 {",
            "            &LIGHT_2560",
            "        } else {",
            "            &LIGHT_1920",
            "        }",
            "    } else if width == 2560 && height == 1440 {",
            "        &DARK_2560",
            "    } else {",
            "        &DARK_1920",
            "    }",
            "}",
            "",
        ]
    )
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="compare generated output with the committed file")
    parser.add_argument("--write-native", action="store_true", help="regenerate the native SVG sources")
    args = parser.parse_args()
    if args.write_native:
        write_native()
    generated = render_rust()
    if args.check:
        with open(OUT_PATH, "r", encoding="utf-8") as handle:
            current = handle.read()
        if current != generated:
            print(f"wallpaper asset check FAIL: {OUT_PATH} is stale")
            return 1
        print(f"wallpaper asset check PASS: {OUT_PATH}")
        return 0
    with open(OUT_PATH, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(generated)
    print(f"wrote {OUT_PATH}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
