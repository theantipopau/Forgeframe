# Forgeframe icon set and FFICON1 format

Status: **Specification and design assets** for M4D. It follows
[`design-language.md`](../design-language.md) and
[`tokens.md`](tokens.md). It adds no GUI code. The M4C shell specs describe
simple rectangle placeholder glyphs; this set is the original icon asset that
replaces those placeholders. The icon boxes and sizes match the M4C shell
metrics (`16x16` Start, search and tray glyphs, `24x24` taskbar and tile
glyphs, `32x32` Start-grid glyphs). The Start button uses the Forgeframe
Start mark (option C: a bold top-left frame corner with a solid ember
diamond at lower right), which is also the Forgeframe brand mark since
brand v2; see [Start mark options](#start-mark-options) and
[Brand mark v2](#brand-mark-v2).

## Style rules

- **Grid:** every source is a `24x24` viewBox with a 2-unit keyline. Shapes
  stay inside the box; every 24 px glyph keeps a clear 1 px border.
- **One ink:** icons are monochrome masks. The theme or the caller supplies
  the ink colour from the tokens. Shape carries the meaning; colour never
  carries meaning alone.
- **Solid geometry and weight:** every icon is a solid filled silhouette
  with negative-space details; no icon uses thin outlines. There are no
  strokes, gradients, filters, shadows, text, transforms, scripts or external
  references. Frames and rings (Start, Shell, Search) are bold filled walls
  of at least 2.8 units. Negative-space details are at least 2 units wide,
  except the gap around the Start diamond in `start.svg` (1.8 units) and the
  Start notch in `shell.svg` (1.4 units from the strip edge); rails and arcs
  are 2.0 to 2.8 units thick; container corners use 1.2 to 3.4 unit radii.
- **Family look:** solid rounded-square tiles with negative-space glyphs for
  the app family (Files, Terminal, Task Manager, Photos); solid pages with a
  cut top-right corner for Editor (two text lines) and Document (no lines); a
  solid folder for Folder; a bold top-left frame corner with a solid ember
  diamond for Start; a bold window frame with a solid taskbar strip and Start diamond
  for Shell; a solid window with a negative title bar slot for App; a solid
  globe disc for Browser; two bold sliders for Settings; a bold magnifier for
  Search; and solid bars, arcs and silhouettes for the tray glyphs.
- **Original work:** every icon is drawn from scratch for Forgeframe. No
  Microsoft icon is used, copied, traced or adapted. The Start mark has no
  four-pane grid and no perspective tilt; it is a top-left frame corner with
  an ember diamond.
  The metaphors (folder, page, globe, picture, sliders, bell, speaker,
  battery, signal arcs, crescent) are generic roles drawn in the Forgeframe
  style.

## Icon list and IDs

Icon IDs are fixed in the blob and in this table. Never renumber an ID; add
new icons after the last ID. The source file is
`assets/icons/src/<name>.svg`.

| ID | Name | Source | Meaning | Shell use |
| --- | --- | --- | --- | --- |
| 0 | `start` | `start.svg` | Bold frame corner with a solid ember diamond | Start button 16x16 |
| 1 | `files` | `files.svg` | Rounded app tile with a negative-space folder and tab | Files app 24/32; pinned taskbar and Start grid |
| 2 | `terminal` | `terminal.svg` | Rounded window tile with prompt chevron and underscore | Terminal app 24/32 |
| 3 | `editor` | `editor.svg` | Solid page with a cut corner and two text lines | Editor app 24/32 |
| 4 | `browser` | `browser.svg` | Solid globe disc with negative meridian and equator | Browser app 24/32 |
| 5 | `photos` | `photos.svg` | Rounded picture tile with sun and mountains | Photos app 24/32 |
| 6 | `settings` | `settings.svg` | Two slider rails with square knobs | Settings app 24/32 |
| 7 | `task-manager` | `task-manager.svg` | Rounded tile with activity bars | Task Manager app 24/32 |
| 8 | `shell` | `shell.svg` | Window frame with a solid taskbar strip and Start diamond | Shell and desktop 24/32 |
| 9 | `app` | `app.svg` | Solid window with a negative title bar slot | Running app buttons 24; recommended and result rows 24; unknown app fallback |
| 10 | `document` | `document.svg` | Solid page with a cut corner and no text lines | Generic document 24/32 |
| 11 | `folder` | `folder.svg` | Folder with tab | Generic folder 24/32 |
| 12 | `search` | `search.svg` | Bold magnifier ring and handle | Search button 16x16 |
| 13 | `network` | `network.svg` | Signal arcs and dot | Tray and Quick Settings 16/24 |
| 14 | `volume` | `volume.svg` | Speaker with sound waves | Tray and Quick Settings 16/24 |
| 15 | `battery` | `battery.svg` | Solid battery with a negative charge bar and terminal | Tray and Quick Settings 16/24 |
| 16 | `notifications` | `notifications.svg` | Bell with clapper | Tray notifications button 16x16 |
| 17 | `do-not-disturb` | `do-not-disturb.svg` | Crescent moon | Quick Settings Do Not Disturb tile 24x24 |
| 18 | `cut` | `cut.svg` | Scissors for the Files command bar | Files command bar and item menu Cut |
| 19 | `copy` | `copy.svg` | Two overlapping pages for the Files command bar | Files command bar and item menu Copy |
| 20 | `paste` | `paste.svg` | Clipboard for the Files command bar | Files command bar and empty-area menu Paste |
| 21 | `rename` | `rename.svg` | Pencil for the Files command bar | Files command bar and item menu Rename |
| 22 | `delete` | `delete.svg` | Trash bin for the Files command bar | Files command bar and item menu Delete |
| 23 | `sort` | `sort.svg` | Up and down arrows for the Files command bar | Files command bar Sort and Sort by menus |
| 24 | `view` | `view.svg` | List rows for the Files command bar | Files command bar View and empty-area menu View |
| 25 | `properties` | `properties.svg` | Details page for Properties | Files Properties dialog and item menu |
| 26 | `recycle` | `recycle.svg` | Circular arrows for the Recycle Bin | Files Recycle Bin view and sidebar |
| 27 | `network-off` | `network-off.svg` | Signal arcs with diagonal slash | Tray and Quick Settings network icon, no link (M4L-3) |
| 28 | `network-no-ip` | `network-no-ip.svg` | Outer signal arc and exclamation mark | Tray and Quick Settings network icon, no IP address (M4L-3) |

## Start mark options

The Start mark is original Forgeframe artwork. It has no four-pane grid and
no perspective tilt, and it stays readable at 16 px. Three options are kept
in `assets/icons/start-options/` and shown side by side in
[`assets/icons/start_options.png`](../../assets/icons/start_options.png) at
16, 24, 32 and 48 px in the dark, light and high-contrast themes, with a
40x40 taskbar button preview and a 4x zoom of the 16 px mask.

| Option | Source | Shape | Status |
| --- | --- | --- | --- |
| A | `option-a.svg` | Bold rounded frame with a solid ember diamond | Alternative |
| B | `option-b.svg` | Bold letter F built from a rounded frame corner | Alternative |
| C | `option-c.svg` | Bold top-left frame corner with a solid ember diamond at lower right | Current default (`src/start.svg`, blob ID 0) |

Option C was approved from this sheet and is the default in `src/start.svg`
(blob ID 0). `scripts/icon_check.py` requires `option-c.svg` to be
byte-identical to `src/start.svg`, so the default and the options sheet cannot
drift. To switch to option A or B, copy that option to `src/start.svg`, set
`CURRENT_START_OPTION` in `scripts/icon_asset.py` to that option, update the
status column above, recompile and rerun the checks. Since brand v2 this
Start mark is also the Forgeframe brand mark; see [Brand mark v2](#brand-mark-v2).

## Brand mark v2

The brand mark was replaced in the brand v2 rebrand. It is the approved Start
option C shape: a bold top-left frame corner with a solid ember diamond at
lower right. The ember uses brand orange `#ff8a3d` (the Forgeframe orange
noted in [`tokens.md`](tokens.md)); the frame uses brand ink `#1b2430`
(light `color_text` / dark `color_bg`). The white variant uses a white frame
with the same orange ember for dark surfaces. The wordmark is now an SVG
source too: `assets/brand/src/wordmark.svg` (white "Forgeframe" and blue
"OS") and `wordmark_ink.svg` (brand ink "Forgeframe" and blue "OS") are
hand-drawn geometric letterforms spelling "Forgeframe" (lower-case second f)
followed by "OS", with "OS" in the interface blue `#4c9aff` (`color_accent`
in [`tokens.md`](tokens.md)). No font outlines are converted or used.

SVG sources are in [`assets/brand/src/`](../../assets/brand/src/):

| Source | Shows |
| --- | --- |
| `mark_colour.svg` | Colour mark on a 24x24 grid: brand ink frame, brand orange ember (light backgrounds) |
| `mark_white.svg` | White mark on a 24x24 grid: white frame, brand orange ember (dark backgrounds) |
| `mark_dark.svg` | White mark on a dark rounded tile (`#0c0f14`) |
| `app_icon_512.svg` | App icon: rounded brand ink tile (`#1b2430`, border `#3a4a5e`) with the white mark |
| `wordmark.svg` | "Forgeframe OS" wordmark: white "Forgeframe", interface blue "OS" (dark backgrounds) |
| `wordmark_ink.svg` | "Forgeframe OS" wordmark: brand ink "Forgeframe", interface blue "OS" (light backgrounds) |
| `lockup_horizontal.svg` | White mark plus `wordmark.svg` (712x128, transparent) |
| `hero_banner.svg` | Dark 1672x501 banner: diagonal stripes, white mark, `wordmark.svg` |

`scripts/brand_asset.py` (Python standard library only) parses this strict SVG
subset (solid fills, paths, rects, circles, polygons, translated/scaled
groups and local PNG or SVG `<image>` references; a nested SVG is rendered at
its destination size), rasterises at 4x supersample coverage with
area-filtered image scaling, and writes every brand bitmap
deterministically. No bitmap is hand-edited or AI-generated.
`scripts/webp_lossless.py` (standard library only) encodes the lossless VP8L
WebPs. Run `python scripts/brand_asset.py` to regenerate everything from the
SVG sources, or `python scripts/brand_asset.py --check` to render to a temp
directory and compare with the committed files.

Rendered files (all listed here were replaced in brand v2):

| File | Size | Shows |
| --- | --- | --- |
| `imgs/mark_colour_transparent.png` | 256x256 | Colour mark (ink frame, orange ember), 32 px transparent margin |
| `imgs/mark_white_transparent.png` | 256x256 | White mark (white frame, orange ember), 32 px transparent margin |
| `imgs/mark_large_ondark.png` | 512x512 | White mark on a dark rounded tile (`#0c0f14`) |
| `imgs/app_icon_512.png` | 512x512 | Rounded brand ink app icon with the white mark, transparent corners |
| `imgs/wordmark_large_transparent.png` | 1064x163 | "Forgeframe OS" wordmark rendered from `wordmark.svg`: white "Forgeframe", blue "OS", transparent |
| `imgs/forgeframe.ico` | 16-256 | Windows icon bundle rendered from `app_icon_512.svg` at 16, 24, 32, 48, 64, 128 and 256 px |
| `imgs/lockup_horizontal_transparent.png` | 712x128 | White mark plus SVG wordmark, transparent |
| `imgs/hero_banner_ondark.png` | 1672x501 | Dark banner with diagonal stripes, white mark and SVG wordmark |
| `imgs/img_suite.png` | 1672x941 | Reference sheet: hero banner, app icon, colour mark on light, white mark on dark, lockup |
| `imgs/boot-screen.png` | 1280x800 | Real QEMU boot screenshot with the new mark and SVG wordmark (recaptured) |
| `imgs/boot-screen-800x600.png` | 800x600 | Real QEMU boot screenshot at 800x600 (downscale 2, recaptured) |
| `assets/brand/brand_sheet.png` | 1920x3971 | Review sheet: mark 16-512 px on dark and light, lockup, old vs new wordmark, app icon, dark mark, banner, old vs new boot screen |

Site assets rendered from the same sources:

| File | Size | Shows |
| --- | --- | --- |
| `site/assets/favicon.png` | 64x64 | App icon PNG |
| `site/assets/mark.webp` | 128x128 | Dark-background mark on a dark tile, lossless WebP |
| `site/assets/wordmark.webp` | 1064x163 | "Forgeframe OS" wordmark from `wordmark.svg`, lossless WebP |
| `site/assets/hero-banner.webp` | 1672x501 | Brand banner, lossless WebP |
| `site/assets/boot-screen.webp` | 1280x800 | Lossless WebP of `imgs/boot-screen.png` |

The kernel boot logo (`build/generated/boot_logo.bin`) is built at build time
by `scripts/logo_asset.py` from the rendered white mark
(`imgs/mark_white_transparent.png`) and the rendered wordmark
(`imgs/wordmark_large_transparent.png`): 11,268 bytes (mark 2,468, wordmark
8,788, mark 256x256), within the 150 KiB (153,600-byte) budget.
`docs/boot-screen.md` records the layout at 1280x800 and 800x600.

These files do not change: `imgs/shell-session.png` and
`imgs/shell-session-800x600.png` (terminal captures),
`site/assets/shell-session.webp` and `site/assets/font-specimen.webp`.
The M4 desktop and app screenshots (`imgs/desktop.png`, `desktop-start.png`,
`desktop-quick-settings.png`, `desktop-notification.png`, `files-disk.png`,
`files-copy.png`, `terminal-dir-args.png`, `editor-open.png`,
`editor-unsaved.png`, `desktop-200.png`) are real QEMU screendumps captured
with the host RTC on a clean sample disk by `scripts/m4j_screenshots.py`, so
the taskbar shows real time; their `site/assets/*.webp` copies are lossless
WebP encodings written by the same script, not brand renders. The M4J context
and arrow-key focused menu screenshots
(`imgs/{files,editor,terminal}-context{,-light,-high-contrast,-focus,-focus-light,-focus-high-contrast}.png`)
come from the same clean sample disk and script, showing the Program, TXT
file and File type column.
`assets/brand/reference/old-boot-screen.png` and
`assets/brand/reference/old-wordmark.png` keep the pre-v2 1280x800 QEMU
capture and the old raster wordmark only for the old-versus-new comparisons
on the brand sheet. The shell's M4C placeholder glyphs (including the Start
placeholder in `user/src/shell.rs`) are unchanged until the FFICON1 blob is
wired into the shell in M4D.

## Themes, variants and tinting

The blob has three themes and two mask variants:

| Theme index | Name | Default ink | Variant | Contrast on `color_surface` |
| --- | --- | --- | --- | --- |
| 0 | dark | `#e8ebf1` (`color_text`) | 0 normal | 11.20:1 |
| 1 | light | `#1b2430` (`color_text`) | 0 normal | 15.65:1 |
| 2 | high contrast | `#ffffff` (`color_text`) | 1 high contrast | 21.00:1 |

- **Normal variant (0):** 4-bit antialiased coverage (alpha 0..15) rendered
  with 16x16 supersampling per pixel. Dark and light share this mask and
  differ by ink colour.
- **High-contrast variant (1):** opaque pixels only (alpha 0 or 15). Coverage
  at or above 0.50 becomes ink at 16 px so counters stay open; at 24, 32 and
  48 px the threshold is 0.40, which makes strokes slightly bolder. High
  contrast never uses partial alpha.
- **Tinting:** the theme ink is the default `color_text` colour. The shell
  specs draw icons in state colours (`color_text`, `color_button_text`,
  `color_accent_text`, `color_text_muted`); the loader must accept a caller
  tint colour and apply the mask alpha to it. The blob stores masks, not
  pre-coloured pixels, so one glyph serves every state.
- **Contrast:** every theme ink meets at least 4.5:1 on `color_surface`
  (11.20, 15.65 and 21.00:1). `scripts/icon_check.py` reads the token values
  from [`tokens.md`](tokens.md) and checks these pairs.

## Sizes and display scale

The blob stores four pixel sizes: **16, 24, 32 and 48**. They cover the
shell's 16, 24 and 32 logical boxes at 100, 125 and 150 percent display scale
natively, and the 16 and 24 px boxes at 200 percent. The caller picks the
stored asset whose pixel size is nearest to `logical_size * scale` (a tie
picks the larger asset) and draws it at its native pixel size, centred in the
logical box:

| Logical box | 100% | 125% | 150% | 200% |
| --- | --- | --- | --- | --- |
| 16 px (Start, search, tray) | 16 -> 16 | 20 -> 24 | 24 -> 24 | 32 -> 32 |
| 24 px (taskbar, tiles, rows) | 24 -> 24 | 30 -> 32 | 36 -> 32 | 48 -> 48 |
| 32 px (Start grid) | 32 -> 32 | 40 -> 48 | 48 -> 48 | 64 -> 48 |

The 48 px asset is the largest stored resolution. At 200% the 32 px Start-grid
box (64 px physical) uses the 48 px asset centred, so the icon is drawn at 75
percent of the box; do not upscale bitmaps. If M4D later needs a native 64 px
asset for that box, re-render the same SVG sources and add a new format
version. M4F implements this selection in `user/src/ui/scale.rs`: shell,
Files and toolkit icons pass the active `scale::percent()` to the icon loader
and draw the nearest stored size centred in the scaled logical box. The M4F
gate boots at 100, 125, 150 and 200 percent and checks the resulting layout
and screenshots.

## Windows 11 reference behaviour

Windows 11 shows one tray network glyph for each state: Wi-Fi or Ethernet
arcs with a slash when disconnected, a warning mark when connected without
Internet, and plain arcs with a working address. The quick settings network
tile names the connection and shows its address. Forgeframe keeps those
state shapes in its own geometric icon style and uses Ethernet plus IPv4
only (no Wi-Fi), matching the display-only scope.

## 16 px nearest-match check

Every icon must stay distinct from every other icon at 16 px. The check
compares each icon's 16 px mask with all 28 other icons' 16 px masks:

- **High-contrast mask (binary, alpha 0 or 15):** Hamming distance over all
  256 pixels (the count of pixels where one icon has ink and the other does
  not). The margin must be at least **16 px**.
- **Normal mask (4-bit alpha 0..15):** L1 distance over all 256 pixels (the
  sum of `|a - b|`, range 0..3840). The margin must be at least **200 alpha
  units**.

The margin is the distance to the nearest other icon minus the distance to
itself (0), so each icon must be closer to itself than to any other icon by
at least those margins. A duplicate icon (distance 0) fails; a tie between
two other icons only changes which look-alike is named. The current set has a
minimum high-contrast margin of 18 px between Network (13) and Network-off
(27), and a minimum normal margin of 250 alpha units between Editor (03) and
Document (10). The closest pairs by high-contrast distance are:

| Pair | High-contrast distance | Normal distance |
| --- | --- | --- |
| Network (13) vs Network-off (27) | 18 px | 355 |
| Editor (03) vs Document (10) | 20 px | 250 |
| Files (01) vs Shell (08) | 28 px | 479 |
| Terminal (02) vs Task Manager (07) | 29 px | 354 |
| Files (01) vs Task Manager (07) | 29 px | 388 |
| Document (10) vs Folder (11) | 32 px | 646 |
| Files (01) vs Terminal (02) | 36 px | 478 |
| Task Manager (07) vs Folder (11) | 39 px | 662 |

`scripts/icon_nearest_match.py` runs the check against the committed blob
(exit status 0 pass, 1 fail, 2 usage error). `scripts/icon_check.py` also
runs it, and `scripts/test.sh` runs both.

## SVG source subset

`scripts/icon_asset.py` accepts a strict SVG subset so the sources stay
simple, reviewable and safe to parse:

- Root `<svg>` with `viewBox="0 0 24 24"`, optional `width="24"`,
  `height="24"` and `color="#rrggbb"` (for standalone viewers only). Exactly
  one non-empty `<title>`; optional `<desc>`. Neither may have child
  elements.
- Shapes: `<path>`, `<rect>` (with optional `rx`/`ry`), `<circle>` and
  `<polygon>`. Allowed attributes are `fill` (`currentColor`, `none` or a hex
  colour) and `fill-rule` (`nonzero` or `evenodd`).
- `<path>` commands: `M/m`, `L/l`, `H/h`, `V/v`, `C/c`, `Q/q`, `A/a`, `Z/z`.
  Curves and arcs are flattened for rasterising. Every subpath is closed for
  filling.
- Rejected: any other element or attribute (including `stroke`, `transform`,
  `style`, `class`, `id`), groups, `defs`, `use`, `script`, `text`, `image`,
  external references, child elements inside `<title>` or `<desc>`,
  coordinates outside `0..24`, empty shapes, a missing or extra icon source,
  and a missing or duplicate `<title>`.
- `fill` colour is ignored for the mask: every non-`none` shape is ink. The
  artwork is monochrome by design.

## Host pipeline

`scripts/icon_asset.py` uses only the Python standard library. It reads the
theme inks and sheet colours from [`tokens.md`](tokens.md), parses and
validates every SVG, rasterises each icon at 16, 24, 32 and 48 px with 16x16
supersampling, quantises normal coverage to 4-bit alpha, derives the opaque
high-contrast mask, run-length encodes each glyph, writes the blob and
manifest, writes the malformed fixtures, renders the review sheet from the
compiled blob (not from raw vectors) and renders the Start options sheet from
`assets/icons/start-options/`. `scripts/icon_check.py` is the independent host
check; `scripts/icon_nearest_match.py` is the 16 px nearest-match check. Both
use the shared strict decoder in `scripts/icon_blob.py`.

```bash
python scripts/icon_asset.py         # compile sources, fixtures, manifest, sheets
python scripts/icon_check.py         # strict decode, fixtures, sources, sheets, contrast, margin
python scripts/icon_nearest_match.py # 16 px nearest-match check against the blob
```

Outputs:

- `assets/icons/src/*.svg`: 29 original sources.
- `assets/icons/start-options/option-{a,b,c}.svg`: three Start mark options
  (`option-c.svg` is the current default and equals `src/start.svg`).
- `assets/icons/forgeframe-icons.bin`: 49,224-byte embedded blob (232 glyphs).
- `assets/icons/icons.txt`: build manifest (key=value).
- `assets/icons/fixtures/*.bin` and `fixtures/manifest.txt`: 33 malformed
  fixtures and their expected reasons.
- `assets/icons/sheet.png`: 1920x1958 review sheet, every icon at every size
  and theme, drawn from the compiled blob with Forgeframe Console labels.
- `assets/icons/start_options.png`: 1920x722 Start options sheet, three
  options side by side at every size and theme with a taskbar preview and a
  4x zoom of the 16 px mask.

`scripts/test.sh` compiles the sources to `build/logs/icons-check/`, compares
the blob and manifest byte-for-byte with the committed files, and runs
`scripts/icon_check.py`, which also compares the committed sheet and Start
options sheet with fresh renders pixel for pixel, and
`scripts/icon_nearest_match.py`. The compile is deterministic.

## FFICON1 embedded format

All integers are little-endian. The blob is a header, three tables and
contiguous glyph streams. Version 1 has 29 icons, 4 sizes, 3 themes and 2
variants.

### Header (20 bytes)

| Offset | Size | Field | Value / rule |
| --- | --- | --- | --- |
| 0 | 8 | magic | `FFICON1\0` (`46 46 49 43 4f 4e 31 00`) |
| 8 | 1 | version | `1` |
| 9 | 1 | icon_count | `1..64`; this build `29` |
| 10 | 1 | size_count | must be `4` |
| 11 | 1 | theme_count | must be `3` |
| 12 | 1 | variant_count | must be `2` |
| 13 | 1 | reserved | must be `0` |
| 14 | 2 | glyph_count | must equal `icon_count * size_count * variant_count` (`232`) |
| 16 | 4 | total_bytes | must equal the blob length (`49,224`) |

### Theme records (3 x 8 bytes, offset 20)

| Offset | Size | Field | Rule |
| --- | --- | --- | --- |
| +0 | 4 | ink | `0x00RRGGBB`; top byte must be `0` |
| +4 | 1 | variant | `0..variant_count-1` |
| +5 | 1 | reserved | must be `0` |
| +6 | 2 | reserved | must be `0` |

Theme order is dark, light, high contrast. Theme 0 and 1 use variant 0; theme
2 uses variant 1.

### Size records (4 x 4 bytes, offset 44)

| Offset | Size | Field | Rule |
| --- | --- | --- | --- |
| +0 | 2 | size_px | one of `16, 24, 32, 48` |
| +2 | 2 | reserved | must be `0` |

The four records must be exactly `16, 24, 32, 48` in that order.

### Glyph table (232 x 12 bytes, offset 60)

Entries are sorted by `(icon_id, size_index, variant)` in canonical order:
entry `i` has `icon_id = i / (size_count * variant_count)`,
`size_index = (i / variant_count) % size_count` and
`variant = i % variant_count`.

| Offset | Size | Field | Rule |
| --- | --- | --- | --- |
| +0 | 1 | icon_id | `0..icon_count-1` |
| +1 | 1 | size_index | `0..size_count-1` |
| +2 | 1 | variant | `0..variant_count-1` |
| +3 | 1 | reserved | must be `0` |
| +4 | 4 | stream_offset | byte offset from blob start |
| +8 | 4 | stream_bytes | stream length in bytes, at least `2` |

Streams start immediately after the table (offset `60 + 232 * 12 = 2844`),
are contiguous in table order, and the last stream ends exactly at
`total_bytes`. There is no padding and no trailing data.

### Glyph streams (RLE)

Each stream decodes to `size_px * size_px` alpha values in row-major order
(left to right, top to bottom). Runs may cross rows. A run is:

- `(count, alpha)` where `count` is `1..254` and `alpha` is `0..15`; or
- `(255, count_u16, alpha)` where `count_u16` is `255..65535` and `alpha` is
  `0..15`.

Alpha `0` is transparent, `15` is opaque, and `1..14` are coverage levels.
The 255 form must use a count of at least 255 (canonical encoding). A glyph
must contain at least one non-zero alpha. The high-contrast variant contains
only `0` and `15`.

### Rendering

For a caller tint `fg` (`0x00RRGGBB`) and destination pixel `bg`:

```
out = (fg * alpha + bg * (15 - alpha) + 7) / 15   // per channel
```

Skip `alpha == 0`; write `fg` directly for `alpha == 15`. The high-contrast
variant has only those two cases. Clip every write to the caller's canvas and
clip rectangle.

## Untrusted-input parser rules

The embedded blob is untrusted input, like the font and logo blobs. A loader
must validate the whole blob before drawing and must never panic, allocate
unbounded memory, or read or write outside the slice or canvas. Validation is
all-or-nothing: any bad byte makes the icon set invalid. A loader that cannot
validate the blob draws no icon (or a bounded placeholder) and keeps running.

Check in this order; stop at the first failure. The reason codes are for
diagnostics and tests (`icons result=invalid reason=<code>` is a suggested log
line).

| Step | Check | Reason code |
| --- | --- | --- |
| 1 | blob shorter than 20 bytes | `short-header` |
| 2 | magic is not `FFICON1\0` | `bad-magic` |
| 3 | version is not 1 | `bad-version` |
| 4 | `icon_count` is 0 or above 64 | `bad-icon-count` |
| 5 | `size_count` is not 4 | `bad-size-count` |
| 6 | `theme_count` is not 3 | `bad-theme-count` |
| 7 | `variant_count` is not 2 | `bad-variant-count` |
| 8 | header reserved byte is not 0 | `bad-reserved` |
| 9 | `glyph_count` is not `icon_count * size_count * variant_count` | `bad-glyph-count` |
| 10 | `total_bytes` is not the blob length | `bad-total-bytes` |
| 11 | header plus tables extend past the blob | `truncated` |
| 12 | theme ink top byte is not 0 | `bad-theme-ink` |
| 13 | theme variant is not below `variant_count` | `bad-theme-variant` |
| 14 | theme reserved bytes are not 0 | `bad-theme-reserved` |
| 15 | size value is not one of 16, 24, 32, 48 | `bad-size-value` |
| 16 | size reserved field is not 0 | `bad-size-reserved` |
| 17 | size sequence is not 16, 24, 32, 48 | `bad-size-order` |
| 18 | glyph `icon_id` is not below `icon_count` | `bad-glyph-id` |
| 19 | glyph `size_index` is not below `size_count` | `bad-glyph-size` |
| 20 | glyph `variant` is not below `variant_count` | `bad-glyph-variant` |
| 21 | glyph reserved byte is not 0 | `bad-glyph-reserved` |
| 22 | glyph entry is not at its canonical sorted position | `bad-glyph-order` |
| 23 | glyph `stream_bytes` is below 2 | `bad-stream-length` |
| 24 | glyph `stream_offset` is not the expected running offset | `bad-stream-offset` |
| 25 | glyph stream extends past the blob | `bad-stream-length` |
| 26 | after the last glyph, the running offset is not `total_bytes` | `trailing-data` |
| 27 | run count is 0, or 255-form count is below 255 | `bad-run-count` |
| 28 | stream ends inside a run header | `truncated-run` |
| 29 | run alpha is above 15 | `bad-alpha` |
| 30 | a run would decode past `size_px * size_px` pixels | `run-past-end` |
| 31 | stream ends before `size_px * size_px` pixels | `short-stream` |
| 32 | every decoded alpha is 0 | `empty-glyph` |

Additional loader rules:

- Use checked or widened arithmetic for offsets, lengths and pixel counts.
  Never index a slice with an unvalidated offset or length.
- A glyph is at most `48 * 48 = 2304` pixels. A loader can decode one glyph
  into a fixed 2304-byte stack buffer (or 1152 bytes packed at 4 bits per
  pixel) or draw runs directly; no heap allocation is needed.
- Validate the blob once at startup and keep a `valid` flag. Lookup by
  `(icon_id, size_index, variant)` must reject out-of-range indices and return
  "no glyph" instead of panicking.
- The theme table gives the default ink and mask variant. The caller may pass
  a tint colour token instead; the mask alpha is unchanged.
- If the blob is invalid, draw nothing or a bounded placeholder; never draw
  partial glyphs from a rejected blob.

## Malformed fixtures

`assets/icons/fixtures/` holds 33 malformed blobs derived from the valid blob.
`fixtures/manifest.txt` lists each file, its expected reason code and the
mutation. `scripts/icon_check.py` decodes every fixture with its independent
strict decoder and requires the exact reason code; it also requires the valid
blob to decode, compares decoded glyphs with a fresh SVG render, checks the
high-contrast opacity rule, checks the 24 px clear border, checks the 16 px
nearest-match margin, checks theme inks and contrast against `tokens.md`,
compares the committed sheet and Start options sheet with fresh renders pixel
for pixel, checks the icon table in this document against the compiler
metadata, and runs seven negative controls against the SVG source validator.

| Fixture | Expected reason |
| --- | --- |
| `truncated-header.bin` | `short-header` |
| `bad-magic.bin` | `bad-magic` |
| `bad-version.bin` | `bad-version` |
| `bad-icon-count.bin` | `bad-icon-count` |
| `bad-size-count.bin` | `bad-size-count` |
| `bad-theme-count.bin` | `bad-theme-count` |
| `bad-variant-count.bin` | `bad-variant-count` |
| `bad-reserved.bin` | `bad-reserved` |
| `bad-glyph-count.bin` | `bad-glyph-count` |
| `bad-total-bytes.bin` | `bad-total-bytes` |
| `truncated-table.bin` | `truncated` |
| `bad-theme-ink.bin` | `bad-theme-ink` |
| `bad-theme-variant.bin` | `bad-theme-variant` |
| `bad-theme-reserved.bin` | `bad-theme-reserved` |
| `bad-size-value.bin` | `bad-size-value` |
| `bad-size-order.bin` | `bad-size-order` |
| `bad-size-reserved.bin` | `bad-size-reserved` |
| `bad-glyph-id.bin` | `bad-glyph-id` |
| `bad-glyph-size.bin` | `bad-glyph-size` |
| `bad-glyph-variant.bin` | `bad-glyph-variant` |
| `bad-glyph-reserved.bin` | `bad-glyph-reserved` |
| `bad-glyph-order.bin` | `bad-glyph-order` |
| `bad-stream-offset.bin` | `bad-stream-offset` |
| `bad-stream-length.bin` | `bad-stream-length` |
| `stream-past-end.bin` | `bad-stream-length` |
| `trailing-data.bin` | `trailing-data` |
| `bad-run-count.bin` | `bad-run-count` |
| `bad-run-long.bin` | `bad-run-count` |
| `bad-alpha.bin` | `bad-alpha` |
| `truncated-run.bin` | `truncated-run` |
| `run-past-end.bin` | `run-past-end` |
| `short-stream.bin` | `short-stream` |
| `empty-glyph.bin` | `empty-glyph` |

## Loading guidance for Agent 1

- Embed the committed blob with
  `include_bytes!("../../../assets/icons/forgeframe-icons.bin")` from
  `user/src/ui/icons.rs` (or copy it to `build/generated/` in `build.sh` and
  include from there). The blob is 49,224 bytes.
- Suggested API in `ui::icons`: `IconSet::parse(&'static [u8])` (validates all
  rules above and stores the slice plus `valid`), `is_valid()`,
  `glyph(icon_id, size_index, variant) -> Option<Glyph>`, and
  `draw(canvas, x, y, icon_id, size_index, theme, tint)`. `Glyph` exposes
  width, height and an RLE iterator or a decoded alpha slice.
- Map the shell's boxes to size indices: 16 px -> 0, 24 px -> 1, 32 px -> 2,
  48 px -> 3. Map themes: dark -> 0, light -> 1, high contrast -> 2. Use the
  theme's variant for the mask and the caller's token colour as the tint.
- Suggested startup log line: `FORGEFRAME: icons result=ok icons=29
  glyphs=232 bytes=49224` or `FORGEFRAME: icons result=invalid
  reason=<code>`; on failure draw no icon and keep the shell running.
- The M4C shell specs' placeholder rectangle glyphs are replaced by these
  assets. Use the mapping table below; do not pass the shell's existing
  placeholder numbers straight to the blob loader.

### Mapping from the M4C shell placeholders

`user/src/shell.rs` already numbers its placeholder glyphs. `AppDef.icon`
0..5 and `draw_icon` kinds 0..13 are a different numbering from the blob IDs.
Replace `draw_icon` with a call to `ui::icons` using this table:

| M4C shell use | Shell number | Blob ID | Icon |
| --- | --- | --- | --- |
| Start button (16 px) | `draw_icon` kind 7 | 0 | `start` |
| Pinned Files | `AppDef.icon` 0, kind 0 | 1 | `files` |
| Pinned Terminal | `AppDef.icon` 1, kind 1 | 2 | `terminal` |
| Pinned Editor | `AppDef.icon` 2, kind 2 | 3 | `editor` |
| Pinned Browser | `AppDef.icon` 3, kind 3 | 4 | `browser` |
| Pinned Photos | `AppDef.icon` 4, kind 4 | 5 | `photos` |
| Pinned Settings | `AppDef.icon` 5, kind 5 | 6 | `settings` |
| Running app button | kind 6 | 9 | `app` |
| Search button (16 px) | kind 8 | 12 | `search` |
| Tray network (connected) | kind 9 | 13 | `network` |
| Tray network (no link) | kind 14 | 27 | `network-off` |
| Tray network (no IP) | kind 15 | 28 | `network-no-ip` |
| Tray sound | kind 10 | 14 | `volume` |
| Tray power | kind 11 | 15 | `battery` |
| Tray notifications (16 px) | kind 12 | 16 | `notifications` |
| Quick Settings Do Not Disturb | kind 13 | 17 | `do-not-disturb` |
| Unknown or fallback | default branch | 9 | `app` |

- Network states use distinct glyphs (M4L-3): kind 9 draws `network` with no
  slash when connected, kind 14 draws `network-off` for no link and kind 15
  draws `network-no-ip` when the link is up without an address. Sound and
  power (kinds 10 and 11) still draw the `disabled` slash while unavailable.
- The shell's kind 0 folder is the Files app icon (blob ID 1). Use blob ID 11
  (`folder`) for a generic folder in lists and dialogs.
- The shell's kind 13 circle-with-minus is replaced by the crescent moon
  (`do-not-disturb`, blob ID 17); the Quick Settings tile label still carries
  the state.
- The Start button uses blob ID 0 (`start`), the approved frame-corner and
  ember Start mark, which is also the brand v2 mark (see
  [Brand mark v2](#brand-mark-v2)). The
  Shell icon (blob ID 8) is a window frame with a solid taskbar strip and a
  small Start diamond; it replaces the old four-square taskbar mark.

## Review sheets

[`assets/icons/sheet.png`](../../assets/icons/sheet.png) shows every icon at
16, 24, 32 and 48 px in the dark, light and high-contrast themes, drawn from
the compiled blob on the theme `color_surface` with the theme `color_text`
ink. Panel, border and muted label colours also come from `tokens.md`.

[`assets/icons/start_options.png`](../../assets/icons/start_options.png) shows
the three Start options side by side in the same three themes, with a 40x40
taskbar button preview, the four stored sizes and a 4x zoom of the 16 px mask.

Regenerate both with `python scripts/icon_asset.py`.
