#!/usr/bin/env python3
"""Host gate for the FFFONT2 UI font blob, parser and malformed fixtures.

Checks the generated blob independently, compiles and runs the exact user
parser source (`scripts/ui_font_parser_harness.rs` includes
`user/src/ui/ui_font.rs`) against the blob and every fixture, and verifies the
specimen sheet and manifest. Exit 0 on success, 1 on failure.
"""

from __future__ import annotations

import hashlib
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
BLOB = os.path.join(ROOT, "build/generated/ui_font.fffont")
MANIFEST = os.path.join(ROOT, "build/generated/ui_font.txt")
SCALES_MANIFEST = os.path.join(ROOT, "build/generated/ui_font-scales.txt")
FIXTURES = os.path.join(ROOT, "fonts/ui/fixtures")
SPECIMEN = os.path.join(ROOT, "fonts/ui/specimen.png")
HARNESS = os.path.join(HERE, "ui_font_parser_harness.rs")
REQUIRED = list(range(0x20, 0x7F)) + list(range(0xA0, 0x100)) + [0xFFFD]


class Fail(Exception):
    pass


def need(condition: bool, message: str) -> None:
    if not condition:
        raise Fail(message)


def decode_blob(data: bytes, expected_sizes: list[int] | None = None) -> dict:
    need(len(data) >= 64, "blob shorter than header")
    need(data[:8] == b"FFFONT2\x00", "bad magic")
    need(data[8] == 2, "bad version")
    need(data[9] == 0, "bad flags")
    (
        header_bytes,
        atlas_count,
        glyph_count,
        fallback_index,
        style_count,
        size_count,
        reserved16,
    ) = struct.unpack_from("<HHHHHHH", data, 10)
    need(header_bytes == 64 and reserved16 == 0, "bad header fields")
    (
        total_bytes,
        code_offset,
        code_bytes,
        style_offset,
        style_bytes,
        size_offset,
        size_bytes,
        atlas_table_offset,
        atlas_table_bytes,
        reserved32,
    ) = struct.unpack_from("<IIIIIIIIII", data, 24)
    need(reserved32 == 0, "header reserved non-zero")
    need(total_bytes == len(data), "total_bytes mismatch")
    need(atlas_count == size_count * style_count, "atlas_count mismatch")
    need(glyph_count == len(REQUIRED), f"glyph_count {glyph_count} != {len(REQUIRED)}")
    need(code_bytes == glyph_count * 4, "code table size")
    need(style_bytes == style_count * 8, "style table size")
    need(size_bytes == size_count * 4, "size table size")
    need(atlas_table_bytes == atlas_count * 12, "atlas table size")
    need(code_offset == 64, "code offset not canonical")
    need(style_offset == code_offset + code_bytes, "style offset not canonical")
    need(size_offset == style_offset + style_bytes, "size offset not canonical")
    need(atlas_table_offset == size_offset + size_bytes, "atlas table offset")
    need(atlas_table_offset + atlas_table_bytes <= len(data), "atlas table outside file")
    codes = list(struct.unpack_from(f"<{glyph_count}I", data, code_offset))
    need(codes == sorted(codes) and len(set(codes)) == len(codes), "codes not sorted unique")
    need(codes == REQUIRED, "code coverage is not ASCII + Latin-1 + U+FFFD")
    need(codes[fallback_index] == 0xFFFD, "fallback_index does not point to U+FFFD")
    styles = [
        struct.unpack_from("<HHI", data, style_offset + i * 8)
        for i in range(style_count)
    ]
    need([s[0] for s in styles] == [400, 600], f"styles {styles}")
    need(all(s[1] == 0 and s[2] == 0 for s in styles), "style flags/reserved")
    sizes = [
        struct.unpack_from("<HH", data, size_offset + i * 4)[0]
        for i in range(size_count)
    ]
    need(sizes == sorted(set(sizes)), "sizes not strictly increasing")
    expected = expected_sizes if expected_sizes is not None else [12, 14, 15, 18, 20, 21, 24, 25, 28, 30, 35, 40, 42, 56]
    need(sizes == expected, f"sizes {sizes}")
    ranges: list[tuple[int, int]] = []
    atlas_info = []
    total_kerning = 0
    for i in range(atlas_count):
        off, length, reserved = struct.unpack_from("<III", data, atlas_table_offset + i * 12)
        need(reserved == 0, f"atlas {i} reserved")
        need(off >= atlas_table_offset + atlas_table_bytes, f"atlas {i} overlaps tables")
        need(off + length <= len(data) and length >= 40, f"atlas {i} bounds")
        need(data[off : off + 4] == b"ATL2", f"atlas {i} magic")
        for o, l in ranges:
            need(off + length <= o or o + l <= off, f"atlas {i} overlaps atlas")
        ranges.append((off, length))
        ascent, descent, line_h, px = struct.unpack_from("<hhhH", data, off + 4)
        g_off, g_bytes, p_off, p_bytes, k_off, k_bytes, weight, ares = struct.unpack_from(
            "<IIIIIIHH", data, off + 12
        )
        need(q := (px == sizes[i // style_count] and weight == styles[i % style_count][0]), f"atlas {i} size/style")
        need(ares == 0 and line_h == ascent + descent, f"atlas {i} metrics")
        need(g_off == 40 and g_bytes == glyph_count * 16, f"atlas {i} glyph table")
        need(p_off == 40 + g_bytes, f"atlas {i} pixel offset")
        need(k_off == p_off + p_bytes and k_bytes % 6 == 0, f"atlas {i} kerning layout")
        need(k_off + k_bytes == length, f"atlas {i} end")
        kerning_count = k_bytes // 6
        total_kerning += kerning_count
        previous = -1
        for k in range(kerning_count):
            left, right, delta = struct.unpack_from("<HHh", data, off + k_off + k * 6)
            need(left < glyph_count and right < glyph_count and delta != 0, f"atlas {i} kerning entry")
            key = left * glyph_count + right
            need(key > previous, f"atlas {i} kerning order")
            previous = key
        ink_bytes = 0
        for g in range(glyph_count):
            doff, adv, xo, yo, w, h = struct.unpack_from("<IHhhBB", data, off + g_off + g * 16)
            res = struct.unpack_from("<I", data, off + g_off + g * 16 + 12)[0]
            need(res == 0, f"atlas {i} glyph {g} reserved")
            need(w <= 127 and h <= 127 and (w == 0) == (h == 0), f"atlas {i} glyph {g} dims")
            need(adv <= 4096, f"atlas {i} glyph {g} advance")
            if w:
                need(p_off <= doff and doff + w * h <= p_off + p_bytes, f"atlas {i} glyph {g} data")
                ink_bytes += w * h
        need(ink_bytes <= p_bytes, f"atlas {i} ink over pixel data")
        atlas_info.append({"px": px, "weight": weight, "ascent": ascent, "descent": descent, "kerning": kerning_count, "ink": ink_bytes})
    need(total_kerning > 1000, "too few kerning pairs")
    return {
        "bytes": len(data),
        "atlas_count": atlas_count,
        "glyph_count": glyph_count,
        "size_count": size_count,
        "style_count": style_count,
        "kerning_pairs": total_kerning,
        "atlases": atlas_info,
        "sizes": sizes,
    }


def main() -> int:
    try:
        need(os.path.isfile(BLOB), f"missing blob {BLOB}")
        blob = open(BLOB, "rb").read()
        info = decode_blob(blob)
        manifest: dict[str, str] = {}
        for line in open(MANIFEST, encoding="utf-8"):
            if "=" in line:
                key, value = line.strip().split("=", 1)
                manifest[key] = value
        need(manifest.get("format") == "FFFONT2", "manifest format")
        need(int(manifest.get("bytes", -1)) == len(blob), "manifest bytes")
        need(manifest.get("sha256") == hashlib.sha256(blob).hexdigest(), "manifest sha256")
        need(int(manifest.get("atlas_count", -1)) == info["atlas_count"], "manifest atlas_count")
        need(int(manifest.get("glyph_count", -1)) == info["glyph_count"], "manifest glyph_count")
        need(int(manifest.get("kerning_pairs", -1)) == info["kerning_pairs"], "manifest kerning_pairs")
        need(int(manifest.get("fixtures", 0)) >= 20, "manifest fixture count")
        need(os.path.isfile(SCALES_MANIFEST), "missing ui_font-scales.txt")
        scale_data: dict[str, str] = {}
        for line in open(SCALES_MANIFEST, encoding="utf-8"):
            if "=" in line:
                key, value = line.strip().split("=", 1)
                scale_data[key] = value
        scale_sizes = {
            100: [12, 14, 20, 28],
            125: [15, 18, 25, 35],
            150: [18, 21, 30, 42],
            200: [24, 28, 40, 56],
        }
        scale_summary = []
        for percent, expected_sizes in scale_sizes.items():
            scale_blob_path = os.path.join(ROOT, "build/generated", f"ui_font-{percent}.fffont")
            need(os.path.isfile(scale_blob_path), f"missing ui_font-{percent}.fffont")
            scale_blob = open(scale_blob_path, "rb").read()
            scale_info = decode_blob(scale_blob, expected_sizes)
            prefix = f"scale.{percent}."
            need(int(scale_data.get(prefix + "bytes", -1)) == len(scale_blob), f"{percent}% manifest bytes")
            need(int(scale_data.get(prefix + "pages", -1)) == (len(scale_blob) + 4095) // 4096, f"{percent}% manifest pages")
            need(int(scale_data.get(prefix + "atlases", -1)) == scale_info["atlas_count"], f"{percent}% manifest atlases")
            need(int(scale_data.get(prefix + "glyphs", -1)) == scale_info["glyph_count"], f"{percent}% manifest glyphs")
            need(scale_data.get(prefix + "sizes") == ",".join(str(x) for x in expected_sizes), f"{percent}% manifest sizes")
            need(scale_data.get(prefix + "sha256") == hashlib.sha256(scale_blob).hexdigest(), f"{percent}% manifest sha256")
            need(scale_info["atlas_count"] == 8 and scale_info["size_count"] == 4, f"{percent}% atlas layout")
            scale_summary.append(f"{percent}%={len(scale_blob)}B/{(len(scale_blob) + 4095) // 4096}p")
        need(os.path.isfile(SPECIMEN), "missing specimen.png")
        sys.path.insert(0, HERE)
        from PIL import Image

        image = Image.open(SPECIMEN)
        need(image.width >= 1600 and image.height >= 1800, f"specimen size {image.size}")
        half = image.width // 2
        need(len(set(image.crop((0, 0, 360, 160)).tobytes())) > 2, "specimen light panel blank")
        need(len(set(image.crop((half, 0, half + 360, 160)).tobytes())) > 2, "specimen dark panel blank")
        fixture_manifest = os.path.join(FIXTURES, "manifest.txt")
        need(os.path.isfile(fixture_manifest), "missing fixture manifest")
        fixture_count = 0
        for line in open(fixture_manifest, encoding="utf-8"):
            line = line.strip()
            if line and not line.startswith("#"):
                fixture_count += 1
        need(fixture_count >= 20, "too few fixtures")
        # Compile the exact parser source with rustc (host) and run it.
        out_dir = os.path.join(ROOT, "build/logs")
        os.makedirs(out_dir, exist_ok=True)
        exe = os.path.join(out_dir, "ui_font_parser_check.exe" if os.name == "nt" else "ui_font_parser_check")
        compile_cmd = ["rustc", "--edition", "2021", "-O", HARNESS, "-o", exe]
        result = subprocess.run(compile_cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        need(result.returncode == 0, f"rustc harness failed:\n{result.stdout}")
        result = subprocess.run([exe, BLOB, FIXTURES], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        print(result.stdout.rstrip())
        need(result.returncode == 0, "Rust FFFONT2 parser harness failed")
        need("fixtures=" + str(fixture_count) + " pass=yes" in result.stdout, "fixture count mismatch")
        print(
            f"UI FONT HOST CHECK: PASS blob={len(blob)} bytes atlases={info['atlas_count']} "
            f"glyphs={info['glyph_count']} kerning={info['kerning_pairs']} fixtures={fixture_count} "
            f"specimen={image.width}x{image.height} scales={','.join(scale_summary)}"
        )
        return 0
    except Fail as error:
        print(f"UI FONT HOST CHECK: FAIL ({error})")
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
