# Forgeframe typography

Status: console bitmap font implemented; vector font plans are planned for
M4D and later. This document adds no GUI code.

## Family

Forgeframe uses one type family across the system:

- **Forgeframe Console** for the kernel text console, terminal emulator and
  CLI text: the 8x16 bitmap face plus its hand-drawn 16x32 ASCII companion,
  implemented now. "Forgeframe Console" is the name of the bitmap face.
- **Forgeframe Mono** only for the planned vector CLI and terminal font, a
  custom Iosevka build planned for M4D. Do not use this name for the bitmap
  face.
- **Forgeframe Sans** for the GUI shell, apps and UI controls. It is a
  derivative of an OFL-licensed base, planned for M4D or later.

All Forgeframe fonts are licensed **SIL Open Font License 1.1 (OFL-1.1)** with
Reserved Font Name **"Forgeframe"** (`fonts/OFL.txt`). The font licence is separate from
the **MIT OR Apache-2.0** licence of the code. No Microsoft font (Segoe UI,
Cascadia, and so on) is shipped or embedded. No glyph outline is traced from
another font. Cascadia is excluded unless its own licence is checked and
recorded before use; it is not used in this slice.

## Forgeframe Console (bitmap, implemented)

### Sources and coverage

The 8x16 base source is
[`fonts/console/forgeframe-console.txt`](../fonts/console/forgeframe-console.txt).
Each glyph block starts with `glyph U+XXXX` and has 16 rows of 8 characters:
`#` is ink and `.` is empty. Comments start with `;`.

The hand-drawn 16x32 face lives in
[`fonts/console/forgeframe-console-16x32.txt`](../fonts/console/forgeframe-console-16x32.txt).
It has 32 rows of 16 characters per glyph and covers printable ASCII only.

Coverage:

- 8x16 source (352 glyphs):
  - printable ASCII `U+0020..U+007E` (95 glyphs)
  - Latin-1 Supplement `U+00A0..U+00FF` (96 glyphs; NBSP and soft hyphen are
    blank)
  - box drawing `U+2500..U+257F` (128 glyphs: light, heavy, double, mixed,
    dashed, arcs, diagonals and half-lines)
  - block elements `U+2580..U+259F` (32 glyphs: eighth blocks, shades and
    quadrants)
  - replacement glyph `U+FFFD`, used for any missing code point
- 16x32 source: 95 hand-drawn glyphs, printable ASCII `U+0020..U+007E`.
  Non-ASCII ranges (Latin-1 Supplement, box drawing, block elements and the
  replacement glyph: 257 glyphs) stay generated for now by 2x2
  nearest-neighbour doubling of the 8x16 bitmaps.

The design is original to this repository. The 8x16 letter glyphs use a
6-column box in columns 1..6: caps occupy rows 3..12, the baseline is row 12,
x-height starts at row 6 and descenders reach row 15. Strokes are monoline.
The V2 refinements fix the weak spots: balanced `m` and `w`, a clear gap
between `r`+`n` and the two shoulders of `m`, distinct `0`/`O` and `1`/`l`/`I`,
a plain single-storey `g` with an open hook, and even side bearings.

- `0` is slashed and `O` is an open oval.
- `1` has a top flag and a full base; `l` has a tall stem and a right foot;
  `I` has top and bottom bars.
- `m` has two balanced arches with a clear counter; `r` plus `n` keeps a clear
  gap and distinct shoulders.
- lower-case `g` is a plain single-storey bowl with an open left hook below the
  baseline, distinct from `a`, `q` and `y`.

The V2 hand-drawn 16x32 ASCII face uses 2-pixel stems, smooth curves on
`a e s g c o 0 3 5 6 8 9` (superellipse rings and rounded bowls), and clean
straight diagonals on `k v w x y z 7 / \`. Its 16x32 cell has cap top at row 6,
x-height top at row 12, ascender top at row 4, baseline at rows 24..25 and
underscores below the baseline; descenders reach row 31. Caps are 12 pixels
wide (columns 2..13), round lower-case letters 10 wide (columns 3..12), `w`
12 wide and `m` 10 wide. No ASCII glyph uses pixel doubling. Lower-case `a` is a
double-storey `a` with a right-hand stem from x-height to baseline and a closed
lower bowl, matching the 8x16 `a`; lower-case `f` has a curved hook turning
right at the top (rows 8..11), a crossbar at x-height and no full-width top bar,
so its top is shorter than `F`.

Box-drawing lines share fixed centres (light at column 4 / row 8, heavy at
columns 3..4 / rows 7..8, double at columns 2 and 6 / rows 6 and 10) so cells
join without gaps. V2 fixes edge contact for the dashed vertical and
horizontal glyphs (`U+2506..U+250B`), the 25% light shade `U+2591` (diagonal
dot lattice touching all four edges) and quadrant `U+259F` (upper right plus
lower half) so no glyph stops short of a cell edge.

### Compiler and embedded format

`scripts/font_asset.py` (Python standard library only, run by
`scripts/build.sh` before Cargo) validates both sources and compiles them:

- grid sizes (exactly 16 rows of 8 characters in the 8x16 source and 32 rows
  of 16 characters in the 16x32 source, in `#`/`.`),
- bad headers, duplicate glyphs and invalid code points,
- missing required coverage and the replacement glyph in the 8x16 source, and
  all 95 printable ASCII glyphs in the 16x32 source.

It writes `build/generated/console_font.bin`, a compact blob embedded with
`include_bytes!`:

```
header (26 bytes: 8-byte magic + 18-byte fields): "FFFONT1\0", u8 version=1, u8 width=8, u8 height=16,
                   u8 high_scale=2, u16 glyph_count, u16 fallback_index,
                   u16 reserved=0, u32 low_bytes, u32 high_bytes
table:             glyph_count sorted little-endian u32 code points
low bitmaps:       glyph_count x 16 bytes (one byte per row, bit 7 = left)
high bitmaps:      glyph_count x 64 bytes (32 rows x 2 bytes, bit 7 = left)
```

The **16x32 high-resolution bitmaps** come from two sources. Printable ASCII
(95 glyphs) uses the hand-drawn rows from `forgeframe-console-16x32.txt`
directly. The remaining 257 glyphs (Latin-1 Supplement, box drawing, block
elements and U+FFFD) stay generated for now by documented **2x2
nearest-neighbour pixel doubling** of the 8x16 bitmap: each low row byte is
expanded to two bytes (16 pixels) and duplicated to two high-resolution rows.
The `FFFONT1` v1 blob layout is unchanged, so the blob stays **29,594 bytes**
(26-byte header, 1,408-byte table, 5,632 low bitmap bytes, 22,528 high bitmap
bytes) - the same size as before V2 (0-byte change).
`build/generated/console_font.txt` records both sources, coverage and
`high-res-method=hand-drawn-ascii+2x2-nearest-neighbour-other-ranges`. The
kernel uses the 16x32 bitmaps when the terminal renders at 2x scale and the
8x16 bitmaps at 1x.

The kernel treats the blob as untrusted input (fonts are data like any other
embedded asset). `kernel/src/font.rs` checks the magic, version, cell sizes,
scale, glyph count, fallback index, reserved field, table byte ranges, sorted
scalar code points, fallback code and every bitmap offset before use; lookups
use bounds-checked slice access and pixel writes go through the bounds-checked
framebuffer canvas. Any bad byte makes the font invalid: `ConsoleFont` draws a
built-in safe replacement glyph (the same boxed question mark as U+FFFD) for
every code point, with no fault. The M3B gate runs 13 malformed-font fixtures
(truncated, short header, bad magic, bad version, bad cell, bad count, bad
fallback index, bad reserved field, bad bitmap length, bad table order, bad
table code, bad fallback code, trailing data) and checks that each falls back
to bounded replacement runs. A valid-font fixture checks 352 glyphs, the
U+FFFD fallback, sample coverage, bounded runs at 1x and 2x, that every
non-ASCII 16x32 row is the 2x2 doubling of its 8x16 row, and that at least 90
ASCII glyphs differ from doubling so the hand-drawn 16x32 ASCII face is proven
to be embedded (93 differ in V2).

The old hard-coded 5x7 glyph table was removed. The boot status block uses
8x16 cells at scale 2 (or 1 when narrow) and the framebuffer text console uses
8x16 cells at 1x and the 16x32 bitmaps at 2x. The terminal decodes UTF-8 into
code points, so Latin-1, box drawing and block elements display in the
framebuffer console as well as ASCII.

Measured kernel size (`scripts/resources.py`, `build/logs/resources.txt`): the
stripped release kernel grew from **476,568 bytes** before the kernel font
commit (M3E commit `dcbf40f`) to **539,104 bytes** after. The embedded console
font blob is 29,594 bytes before and after V2 (0-byte change: V2 changes glyph
content, not the blob layout).

### Box drawing and block gap check

`scripts/font_gap_check.py` (Python standard library only, run by
`scripts/test.sh`) is the host check for edge-to-edge joins. It reads the 8x16
source (the non-ASCII 16x32 bitmaps are its 2x2 doubling) and checks:

- every box-drawing glyph `U+2500..U+257F`: boundary ink must equal the
  canonical arm mask for its Unicode name and style, with no stray edge ink;
  line arms must be continuous from the cell edge to the centre region;
  dashed glyphs must carry interior dashes (at least two runs and four ink
  pixels per line); arcs must be one connected stroke touching both required
  edges; the three diagonals must touch the cell corners with a continuous
  8-connected ink path;
- same-style joins: 2,513 horizontal and 2,513 vertical arm pairs must have
  identical seam masks (light, heavy or double);
- every block element `U+2580..U+259F`: solid fills must match the shape named
  by Unicode, and shades `U+2591..U+2593` must hit their ink density (32, 64
  and 96 of 128 pixels) and ink all four edges;
- it renders all 128 box-drawing glyphs in a 16x8 gallery with cells touching
  edge to edge at 2x (`build/generated/box_grid.png`, 256x256 pixels) and
  verifies joined seams in the rendered pixel buffer before saving it. Any
  gap exits 1.

The check passes on the V2 source (44 horizontal and 35 vertical gallery joins
verified; 134 double/single/diagonal style transitions skipped) and fails on
the pre-V2 `origin/main` source, which had edge-contact gaps and a wrong
`U+259F` fill.

### Confusable-glyph check

`scripts/font_confusables.py` (Python standard library only, run by
`scripts/test.sh`) checks 20 look-alike pairs in both faces: `a/o`, `a/e`,
`c/e`, `f/F`, `f/t`, `i/l`, `l/1`, `1/I`, `l/I`, `0/O`, `o/O`, `rn/m`, `cl/d`,
`vv/w`, `5/S`, `8/B`, `2/Z`, `g/q`, `u/v` and `n/h`. It renders each operand
from the font source on its native cell grid (`#` ink, `.` blank); two-letter
operands (`rn`, `cl`, `vv`) are placed side by side in two cells. It aligns
both renders at the top-left, pads the narrower one with blank cells, and
counts the pixels that are ink in one render and blank in the other (symmetric
difference). Each face and pair has a documented minimum (the `PAIRS` table
in the script is authoritative; the table below mirrors it):

| Pair | 8x16 minimum | 16x32 minimum |
| --- | ---: | ---: |
| `a/o` | 5 | 12 |
| `a/e` | 4 | 10 |
| `c/e` | 4 | 16 |
| `f/F` | 12 | 112 |
| `f/t` | 16 | 72 |
| `i/l` | 5 | 16 |
| `l/1` | 5 | 16 |
| `1/I` | 5 | 10 |
| `l/I` | 5 | 18 |
| `0/O` | 4 | 60 |
| `o/O` | 16 | 60 |
| `rn/m` | 20 | 80 |
| `cl/d` | 16 | 60 |
| `vv/w` | 16 | 90 |
| `5/S` | 8 | 48 |
| `8/B` | 10 | 44 |
| `2/Z` | 10 | 44 |
| `g/q` | 10 | 32 |
| `u/v` | 8 | 48 |
| `n/h` | 4 | 16 |

The check fails on the pre-review 16x32 face in two places: `a`/`o` differs
by 4 pixels (minimum 12) because `a` was an `o` with a notch, and `f`/`F`
differs by 110 pixels (minimum 112) because `f` had a capital-style top bar.
After the redraw `a`/`o` differs by 16, `a`/`e` by 13, `f`/`F` by 116 and
`f`/`t` by 84. The check passes on the 8x16 face and on the fixed 16x32 face.
Every other hand-drawn lower-case glyph was compared with its upper-case and
look-alike partners at native size; none read wrongly.

### Specimen and comparison sheet

[`fonts/console/specimen.png`](../fonts/console/specimen.png) is rendered by
`scripts/font_asset.py` with the heading **"Forgeframe Console"**. It shows a
sample shell session drawn with the hand-drawn 16x32 face, an ASCII
`0x20-0x7E` sheet using the native 16x32 bitmaps, and every glyph at 1x
(ASCII, Latin-1, box drawing, block elements and the replacement glyph).
"Forgeframe Mono" appears only in the planned vector font section below.

[`fonts/console/compare.png`](../fonts/console/compare.png) is the V2 review
sheet: old (`origin/main`: 8x16 + 2x2 doubled 16x32) against new (refined 8x16
+ hand-drawn 16x32 ASCII) at 1x and 2x on dark and light backgrounds, with the
sample shell session, the test string `0O 1lI rn m g Il1|` and a box-drawn
frame. Regenerate it from the baseline source:

```bash
git show origin/main:fonts/console/forgeframe-console.txt > build/logs/baseline-console.txt
python scripts/font_asset.py --baseline-source build/logs/baseline-console.txt \
    --compare-out fonts/console/compare.png
```

### Base font evaluation (option check)

Spleen (Frederic Cambus, BSD-2-Clause) and Terminus (Dimitar Zhekov, OFL-1.1
from v4.32, Reserved Font Name "Terminus Font") were evaluated only as
references for proportions and coverage; no glyph files were downloaded into
the repository and no glyphs were copied or derived. Both have sound
licences, but no base font is proposed: the V2 hand-drawn faces are original
and meet the requested specifics (2-pixel 16x32 stems, smooth curves, clean
diagonals, distinct `rn`/`m`, slashed zero, plain `g`). Any future derivation
from either font would need explicit maintainer approval, the upstream
notice/licence and a new name (Forgeframe's OFL-1.1 RFN "Forgeframe" also
forbids reusing that name on modified versions).

## Forgeframe Mono vector plan (M4D)

Base: **Iosevka** by Renzhi Li (Belleve Invis), <https://github.com/be5invis/Iosevka>.
Licence: **OFL-1.1**. Its `LICENSE.md` (checked 2026-12-16) records
`Copyright (c) 2015-2026, Renzhi Li (aka. Belleve Invis, belleve@typeof.net)`
and declares **no Reserved Font Name**. The build still renames the output
family to Forgeframe Mono so the system presents one family. Pin the Iosevka
release tag and archive hash in [`dependencies.md`](dependencies.md) at M4D.

Chosen variants (custom `private-build-plans.toml`):

```toml
[buildPlans.ForgeframeMono]
family = "Forgeframe Mono"
desc = "Forgeframe custom Iosevka build"
spacing = "fixed"
serifs = "sans"
exportGlyphNames = true

[buildPlans.ForgeframeMono.variants.design]
zero = "slashed"
one = "base"
a = "double-storey-serifless"
g = "single-storey-serifless"
i = "serifed"
l = "serifed"
capital-i = "serifed"
r = "hookless-serifless"
f = "flat-hook-serifless"
t = "flat-hook"
```

These choices echo the console bitmap: slashed zero, base on one, distinct
`i`/`l`/`I`, single-storey plain `g`, and compact `r`/`m`.

Build steps at M4D:

1. Pin a release tag; record tag, commit and tarball SHA-256 in
   `docs/dependencies.md`.
2. Install Node.js (Iosevka requires 18 or newer) and `ttfautohint`.
3. Clone the pinned tag and install dependencies with `npm ci` (or
   `npm install` as the pinned release documents).
4. Add the plan above to `private-build-plans.toml` in the Iosevka checkout.
5. Build with `npm run build -- ttf::ForgeframeMono` (or
   `contents::ForgeframeMono` for TTF plus web fonts). Outputs land in `dist/`.
6. Verify the name table reports **Forgeframe Mono**, ship the upstream
   copyright notice and OFL text with `fonts/OFL.txt`, and record hashes.
7. Keep Iosevka itself out of the repository; only the built Forgeframe Mono
   files and licence records are added when the slice ships.

## Forgeframe Sans vector plan (M4D or later)

### Base evaluation

| Base | Licence | Reserved Font Name | Evaluation |
| --- | --- | --- | --- |
| **Inter** (Rasmus Andersson / The Inter Project Authors) | OFL-1.1 | **None declared** in `LICENSE.txt` (checked 2026-12-16) | **Chosen base.** Neutral UI face, large x-height, wide weight and symbol coverage, good at small sizes. |
| IBM Plex Sans | OFL-1.1 | `"Plex"` | Rejected: reserved name adds a naming restriction; more corporate character. |
| Source Sans 3 | OFL-1.1 | `"Source"` | Rejected: reserved name; humanist character less neutral for a Windows-familiar UI. |
| Public Sans (USWDS) | OFL-1.1 | None recorded in the project OFL file | Rejected: upstream marks the font unmaintained; narrower scope than Inter. |
| Atkinson Hyperlegible (Braille Institute) | OFL-1.1 | None recorded in the Google Fonts OFL file checked | Rejected as the base: its distinct low-vision letterforms would need more work to become the neutral system UI face. Consider as an accessibility alternate later. |

### Chosen base and licence findings

**Base: Inter**, <https://github.com/rsms/inter>, copyright
`Copyright (c) 2016 The Inter Project Authors (https://github.com/rsms/inter)`.
Its current `LICENSE.txt` is OFL-1.1 with **no Reserved Font Name** in the
copyright header (checked 2026-12-16). The derivative is named **Forgeframe
Sans**, so it never uses the name Inter. If a later pinned Inter release adds a
Reserved Font Name, that name must not be used by the derivative. At M4D pin
the release, ship the full upstream `LICENSE.txt` and this repository's
`fonts/OFL.txt` (RFN "Forgeframe"), and record the version and hashes in
`docs/dependencies.md`.

### Redesign list for a distinct look

Inter is the starting outline, not the finished identity. Redesign these
glyphs for Forgeframe Sans and record before/after specimens:

- lower-case **a** (double-storey with cut terminals and a more open lower
  bowl),
- lower-case **g** (plain single-storey bowl and open tail, echoing Forgeframe
  Console),
- lower-case **y** (straight diagonal tail with an angled cut),
- upper-case **R** (straight leg with a clear junction and cut terminal),
- **digits 0-9** (Forgeframe-specific proportions; slashed or dotted zero,
  open 4, flat-top 7, tabular figures for UI alignment),
- **punctuation** (period, comma, colon, semicolon, exclamation, question,
  quotes, brackets, hyphen, en dash, em dash, ellipsis) with consistent cut
  angles and spacing.

Also standardise terminals, counters and ink traps across the family so the
redesigned glyphs do not look isolated. Keep the result under `fonts/OFL.txt`
(OFL-1.1, RFN "Forgeframe") and never use, copy or trace a Microsoft outline.

## Licensing

- Code in this repository: **MIT OR Apache-2.0** (`LICENSE-MIT`,
  `LICENSE-APACHE`).
- Fonts and font sources in `fonts/`: **OFL-1.1 with Reserved Font Name
  "Forgeframe"** (`fonts/OFL.txt`). Do not use the reserved name for modified
  versions unless written permission is granted.
- Upstream base copyright notices stay with the derivative files when the
  vector fonts are added (Iosevka for Forgeframe Mono; Inter for Forgeframe
  Sans). `docs/dependencies.md` records them.
