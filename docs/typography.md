# Forgeframe typography

Status: console bitmap font implemented; Forgeframe Sans UI atlases
(FFFONT2, M4V-1) implemented from Inter 4.1; vector outline redesign plans
remain for M4D and later.

## Family

Forgeframe uses one type family across the system:

- **Forgeframe Console** for the kernel text console, terminal emulator and
  CLI text: the 8x16 bitmap face plus its hand-drawn 16x32 ASCII companion,
  implemented now. "Forgeframe Console" is the name of the bitmap face.
- **Forgeframe Mono** only for the planned vector CLI and terminal font, a
  custom Iosevka build planned for M4D. Do not use this name for the bitmap
  face.
- **Forgeframe Sans** for the GUI shell, apps and UI controls: a proportional
  UI face built from the OFL-licensed Inter 4.1 base (no Reserved Font Name),
  rasterised at build time into FFFONT2 coverage atlases (M4V-1). The
  console face stays the Terminal font and the UI fallback.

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

### Nearest-match check

`scripts/font_nearest_match.py` (Python standard library only, run by
`scripts/test.sh`) replaces the earlier 20-pair confusable check. For every
hand-drawn 16x32 glyph (`U+0020..U+007E`, 95 glyphs) it:

1. downsamples the 16x32 bitmap to 8x16: each 2x2 block is ink when 2 or
   more of its 4 pixels are ink, otherwise blank;
2. compares the 8x16 bitmap by Hamming distance (all 128 cell pixels) with
   all 95 printable-ASCII 8x16 glyphs in `fonts/console/forgeframe-console.txt`;
3. requires the nearest match to be the same character and its distance to
   be at least `MIN_MARGIN = 1` below the second nearest character.

The margin minimum is **1** because some 8x16 pairs differ by only one pixel
(for example `!` vs `|`, `,` vs `.`, `:` vs `;`).
A tie has margin 0 and fails. For a tie, the check lists the other character
first, then the checked character, so the failure names the nearest
look-alike. Any failure prints the three nearest 8x16 glyphs with their
Hamming distances and exits 1. The `MIN_MARGIN` value and tie rule in the
script are authoritative.

The check fails on both rejected `a` glyphs (verified by running it against
the saved round-2 and round-1 16x32 sources with `--glyph a`):

- round-2 `a` (boxed, read as `e`): downsampled distance 14 to `a` and 14 to
  `e` (tie, margin 0; `o` third at 16). The check prints `nearest three
  U+0065 'e'=14, U+0061 'a'=14, U+006F 'o'=16; margin 0 < required 1`.
- round-1 `a` (`o` with a notch, read as `o`): downsampled distance 12 to
  `a` and 12 to `o` (tie, margin 0; `q` third at 13). The check prints
  `nearest three U+006F 'o'=12, U+0061 'a'=12, U+0071 'q'=13; margin 0 <
  required 1`.
- fixed 16x32 `a` (2x scale of the 8x16 `a` with rounded outer bowl/top-arch
  corners, 2-pixel stem, open gap between top arch and bowl, no crossbar):
  downsample equals the 8x16 `a` (distance 0), next nearest `e` at 4,
  margin 4.

The previous 16x32 face also failed the stricter check on 35 other glyphs
(punctuation, symbols and several capitals/lower-case letters) because their
2-pixel stems or curves were not aligned to the 8x16 2x2 grid. Those glyphs
were redrawn from the exact 2x scale of the 8x16 glyph with only outer-corner
rounding and inner-corner smoothing: every 2x2 ink block keeps at least 2 ink
pixels and every blank block gets at most 1 ink pixel, so each downsampled
glyph equals its 8x16 source exactly. The approved round-2 16x32 `f` is
unchanged. To make the 8x16 `f` describe that approved lowercase shape (and
let its downsample match), the 8x16 `f` was redrawn with the same indented
stem, short top hook and lower crossbar; it still reads as a lowercase `f`
at 1x. The `a` exception uses the requested corner rounding (downsample
matches the 8x16 `a` exactly as well).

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

[`build/generated/word_check.png`](../build/generated/word_check.png) is the
word-check text `forgeframe args readfile readme.txt` rendered with the
hand-drawn 16x32 ASCII face at 2x (native 16x32 cells, 35 cells = 560x32
pixels plus 16-pixel margin). `scripts/test.sh` regenerates it with
`python scripts/font_asset.py --word-out build/generated/word_check.png`.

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

## Forgeframe Sans UI font (FFFONT2, implemented M4V-1)

The M4V-1 UI font uses the approved base **Inter 4.1** (Regular 400 and
SemiBold 600). Inter is copyright (c) 2016 The Inter Project Authors
(<https://github.com/rsms/inter>) under **OFL-1.1 with no Reserved Font
Name**. The unmodified upstream TTF sources and full licence are pinned in
`fonts/ui/Inter-Regular.ttf`, `fonts/ui/Inter-SemiBold.ttf` and
`fonts/ui/Inter-LICENSE.txt`; hashes are recorded in
[`dependencies.md`](dependencies.md). No Microsoft font is used, and the
console bitmap face remains the Terminal font (Terminal does not load the UI
font). The later Forgeframe Sans outline redesign list below remains a
future task; the M4V-1 system name for the compiled UI atlases is Forgeframe
Sans and credits the Inter source.

### Format FFFONT2

`scripts/ui_font_asset.py` uses host-only Pillow 12.3.0 and fonttools 4.66.0
(approved build tools, nothing runs in Forgeframe) to rasterise Inter into one
compact blob, `build/generated/ui_font.fffont` (2,091,999 bytes, sha256
`a009ef89ec5ad3848cfb93a10045448ed88ae88908d99dee3812327c5df8708a`), staged
at `/disk/system/fonts/forgeframe-sans.fffont`. All integers are
little-endian:

- 64-byte file header: magic `"FFFONT2 "`, version 2, flags 0, header bytes
  64, atlas count (28), glyph count (192), fallback index, style count (2),
  size count (14), total bytes, code/style/size/atlas table offsets and
  lengths.
- Code table: 192 sorted u32 code points � printable ASCII `0x20..0x7E`,
  Latin-1 `0xA0..0xFF` and `U+FFFD`. Inter 4.1 lacks `U+00AD` and `U+FFFD`;
  the generator emits `U+00AD` as a blank glyph with zero advance and aliases
  `U+FFFD` to `?`.
- Style table: weight u16 (400, 600), flags u16, reserved u32. Size table:
  u16 physical pixel size. Atlas table: atlas offset, byte length, reserved.
  Atlases are size-major (`size_index * style_count + style`).
- 28 atlases for 14 physical sizes (`12, 14, 15, 18, 20, 21, 24, 25, 28, 30,
  35, 40, 42, 56` px, covering the type ramp at 100/125/150/200 percent) and
  two styles. Each atlas starts with a 40-byte `ATL2` header (ascent, descent,
  line height, pixel size, table offsets/lengths, weight class), then 192
  16-byte glyph descriptors (`<IHhhBBI`: data offset relative to the atlas,
  advance in quarter-pixels, x/y offset from baseline, width, height, reserved)
  and tight 8-bit coverage pixels (row-major, one byte per pixel), followed by
  sorted 6-byte kerning entries (`<HHh`: left index, right index, delta in
  quarter-pixels; 51,192 pairs from the Inter GPOS table, after keeping only pairs where both glyphs are in the shipped 192-glyph set and |delta| is at least 4 quarter-pixels (1 physical pixel) at that size).

### Untrusted parsing and fallback

`user/src/ui/ui_font.rs` parses the blob as untrusted input in user space:
every offset, count, sorted order, descriptor bound, pixel rectangle,
kerning index and atlas overlap is checked before use. Stable failure reasons
are `font2-truncated`, `font2-bad-magic`, `font2-bad-version`,
`font2-bad-header`, `font2-bad-total`, `font2-bad-count`, `font2-bad-table`,
`font2-bad-codes`, `font2-bad-styles`, `font2-bad-sizes`, `font2-bad-atlas`,
`font2-bad-glyph`, `font2-bad-kerning` and `font2-overlap`. The 25 malformed
fixtures in `fonts/ui/fixtures/` (manifest `manifest.txt`) cover each check;
`scripts/ui_font_check.py` independently decodes the blob in Python, compiles
and runs `scripts/ui_font_parser_harness.rs` against the valid blob and every
fixture, and checks `fonts/ui/specimen.png`.

`user/src/ui/ui_font_loader.rs` loads the font at app startup (File Manager is
the first app to call `ui_font_loader::init()`): it stats the file, rejects
empty or over-3 MiB files, reads it into anonymous pages from `sys::map_anon` in 4 KiB chunks
(the kernel VFS read limit; a static 2.5 MiB buffer would exceed the 512 KiB
user image limit), parses, and unmaps on failure. If `map_anon` is unavailable it falls back to the
console font with reason `ui-font-map-failed`. It
logs `FORGEFRAME: m4e files ui-font path=... status=ok reason=ok
source=map-anon bytes=2091999 atlases=28 glyphs=192 pages=511 load-us=...`; on a missing or invalid
file it records `status=fallback reason=<reason> source=console-font pages=0 load-us=...` and all
text draws through `ui::text` use Forgeframe Console. Other apps still draw
with the console font through `ui::text` fallback paths and will adopt the UI
font when they load it in Part C. Terminal deliberately never loads it.

### Rendering and specimen

`ui::text` selects the atlas for the active display percentage and type role
(Caption 12, Body 14, Body Strong 14 SemiBold, Subtitle 20, Title 28 logical
px), using physical sizes `px(size)`. Glyph coverage is blended through a
gamma-corrected table (`gamma = 2.0`, 256-entry encode/decode lookup) with no
subpixel RGB colour. Advance and kerning units are quarter-pixels and widths
are integer. Line height is the atlas ascent plus descent (15/18/25/35 px at
100 percent). `fonts/ui/specimen.png` renders every physical size, both
weights, in light and dark panels; `fonts/ui/files-before-after.png` compares
Files with the console font and with the FFFONT2 UI font. The user stack is
4 KiB, so the `ui::text` wrappers are inlined on the console fast path and
the parser keeps large tables in the mapped blob, re-reads earlier atlas
directory entries instead of using stack arrays, and the loader and parser are
kept out of app main stack frames (`#[inline(never)]`). The loader reads the
file in 4 KiB chunks, matching the kernel VFS read limit.

### Shared read-only font memory (M4V-1)

The compositor owns one shared-memory object with the active display scale's
FFFONT2 atlases and passes its handle to every app at window creation. Apps
map it read-only with `shm_map_flags(handle, SHM_MAP_FLAG_READ_ONLY)`, parse
the bytes with the existing untrusted parser and draw UI text from the same
physical frames. No app makes a private copy.

- **Per-scale assets.** `scripts/ui_font_asset.py` emits four scale-specific
  FFFONT2 files beside the full blob, each with `size_count=4`,
  `atlas_count=8`, 960 bytes of common header/tables and 192 glyphs:

  | Display scale | Physical sizes (px) | FFFONT2 bytes | Pages | Staged path |
  | --- | --- | ---: | ---: | --- |
  | 100% | 12, 14, 20, 28 | 307,975 | 76 | `/disk/system/fonts/forgeframe-sans-100.fffont` |
  | 125% | 15, 18, 25, 35 | 432,608 | 106 | `/disk/system/fonts/forgeframe-sans-125.fffont` |
  | 150% | 18, 21, 30, 42 | 591,259 | 145 | `/disk/system/fonts/forgeframe-sans-150.fffont` |
  | 200% | 24, 28, 40, 56 | 976,408 | 239 | `/disk/system/fonts/forgeframe-sans-200.fffont` |

  `build/generated/ui_font-scales.txt` records each file's size, pages,
  atlases, glyphs, sizes and sha256. The full 2,091,999-byte (511-page) blob is
  still generated for fixtures, the manifest and the specimen.
- **Compositor load.** At startup, and after a settings change whose scale
  needs other atlases, the compositor selects
  `forgeframe-sans-<scale>.fffont`, checks its size, creates one shared
  object, fills it through the writable `shm_map`, validates it with the
  untrusted parser and unmaps the writable mapping. The compositor then
  seals the object with `shm_seal_ro(handle)` (syscall 47) before the first
  handle pass, so a writable `shm_map` of the font handle is refused with
  `-3` while read-only maps still work. The handle stays in the
  compositor's handle table and the log records
  `status=ok source=shm ... shm-handle=<n> seal=ok writable-map=unmapped
  load-us=<us>`. If the seal fails, the compositor closes the handle and
  falls back with `reason=ui-font-seal-failed`.
- **Handle pass.** After the window-create ACK, the compositor sends
  `MSG_FONT` (message kind `0x8011`) to the window owner with
  `MSG_FLAG_PASS_HANDLE` and the font handle; the kernel translates the
  handle into the app's handle table. `arg0` is the display scale percent,
  `arg1` the font generation, `arg2` the fallback reason code (0 = ok),
  `arg3` the bytes and `arg4` the pages. With no valid font the message has no
  pass flag and no handle, so the app logs the fallback immediately. Each
  window create gets a message; an app that already mapped the same
  generation keeps its first mapping and closes the extra handle.
- **Current scale only.** At 100/125/150/200 percent an app uses only the
  four physical sizes of the active scale, so the 100% set is not needed at
  higher scales. Fallback uses the embedded console font, not the 100%
  atlases.
- **App side.** `ui_font_loader::on_message` maps the handle read-only,
  checks the size, parses it with `UiFont::parse` and installs the font for
  `ui::text`. Files, Editor, Settings and the shell log
  `ui-font path=... scale=<n> status=ok reason=ok source=shm-ro bytes=<n>
  atlases=8 glyphs=192 pages=<n> load-us=<us>`. A second font generation
  replaces the mapping: parse the new object, install it, unmap and close the
  old mapping and handle. Terminal keeps Forgeframe Console and ignores the
  font message.
- **Scale and theme changes.** A theme or accent change does not change the
  atlas set; the compositor logs `ui-font reuse ... reason=atlases-unchanged`
  and keeps the object. If a scale change needs other atlases, the compositor
  builds a new object, broadcasts `MSG_FONT` to every live window owner, then
  closes its old handle. Apps release their old handle and mapping after they
  install the new one; the old object's frames are freed when its last
  reference is gone.
- **Fallback.** If the scale file is missing, too large, unreadable or
  invalid, the compositor logs `status=fallback reason=<ui-font-missing |
  ui-font-bad-size | ui-font-open-failed | ui-font-create-failed |
  ui-font-map-failed | ui-font-read-failed | font2-... | ui-font-unmap-failed |
  ui-font-seal-failed>
  ... source=console-font ... seal=none`. Apps receive a no-handle message and
  log `status=fallback reason=<the same reason or ui-font-invalid>
  source=console-font`; a failed map or parse also falls back with
  `ui-font-map-failed` / the parser reason. All text then uses the console
  font.
- **Memory.** With the shell, Files, Editor, Settings and Terminal open at
  100%, the font data is one shared object of 76 pages (311,296 bytes
  allocated; 307,975 bytes of file content). Shell, Files, Editor and Settings
  each map that same object read-only, adding address space but no physical
  font frames; Terminal uses the console font and adds none. The old
  per-process loader mapped a private 511-page copy (2,093,056 bytes) per app
  (8,372,224 bytes for those four apps). The kernel logs `m4a shm map ...
  pages=76 object=<same> perm=ro` for each mapper and `m4v anon map` is no
  longer used for fonts.
- **Probe gate.** The M4V1 gate runs `m4v1-probe` from Terminal (Terminal
  resolves it under `/disk/bin`). The probe creates a window, receives
  `MSG_FONT`, maps the shared object read-only and draws `bin docs system`
  with `ui::text`, the same text the Files window draws from that object.
  The gate checks that both windows show anti-aliased text from the same
  shared object. After a click and key in its window, the probe writes one
  byte into its mapping. The kernel faults it with `reason=user-write-denied`
  and kills only the probe; the compositor removes its window (`peer-gone`)
  and Terminal still runs the next command. The gate also checks that shell,
  Files, Editor and Settings map the same shared object read-only, and that
  missing and corrupted scale files fall back to the console font.

A read-only file mapping was considered instead of shared memory: sharing the
font file pages directly needs a file-backed page cache for `/disk` FAT32
files, keyed by file identity with invalidation on writes or deletes. The
shared-memory route uses the existing shared objects, handle pass, read-only
mapping and process cleanup, and every UI app already has a compositor
channel.

For reference, one physical size with both styles plus the full blob's
1,240-byte common tables measures 36,941 bytes at 12 px, 47,877 at 14 px,
50,223 at 15 px, 68,096 at 18 px, 79,122 at 20 px, 87,219 at 21 px, 106,484 at
24 px, 115,326 at 25 px, 148,035 at 28 px, 163,204 at 30 px, 202,963 at 35 px,
255,930 at 40 px, 276,740 at 42 px and 469,959 at 56 px.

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
- Upstream base copyright notices stay with the derivative files (Iosevka
  for the planned Forgeframe Mono; Inter 4.1 for the implemented Forgeframe
  Sans UI atlases; see `fonts/ui/Inter-LICENSE.txt`). `docs/dependencies.md`
  records versions, hashes and licences.
