# Forgeframe icon set and FFICON1 format

Status: **Specification and design assets** for M4D. It follows
[`design-language.md`](../design-language.md) and
[`tokens.md`](tokens.md). It adds no GUI code. The M4C shell specs describe
simple rectangle placeholder glyphs; this set is the original icon asset that
replaces those placeholders. The icon boxes and sizes match the M4C shell
metrics (`16x16` Start, search and tray glyphs, `24x24` taskbar and tile
glyphs, `32x32` Start-grid glyphs).

## Style rules

- **Grid:** every source is a `24x24` viewBox with a 2-unit keyline. Shapes
  stay inside the box; every 24 px glyph keeps a clear 1 px border.
- **One ink:** icons are monochrome masks. The theme or the caller supplies
  the ink colour from the tokens. Shape carries the meaning; colour never
  carries meaning alone.
- **Solid geometry:** every mark is a filled shape. There are no strokes,
  gradients, filters, shadows, text, transforms, scripts or external
  references. Negative-space details are at least 2 units wide, except the
  compact taskbar squares in `shell.svg` (0.9-unit gaps), the tab-to-sheet gap
  in `files.svg` (about 1.4 units) and the folded-corner flaps in `editor.svg`
  and `document.svg` (about 1.8 units); rails and arcs are 2.0 to 2.8 units
  thick; container corners use 1.2 to 3.2 unit radii.
- **Family look:** rounded-square tiles for app glyphs (Terminal, Task
  Manager, Photos, Shell, App), folded-corner pages (Editor, Document),
  rounded folder pockets (Files, Folder), bold rounded bars and arcs for tray
  glyphs, and the Forgeframe mark's slanted four-pane window for Start and the
  Shell taskbar.
- **Original work:** every icon is drawn from scratch for Forgeframe. No
  Microsoft icon is used, copied, traced or adapted. The metaphors (folder,
  page, globe, picture, sliders, bell, speaker, battery, signal arcs,
  crescent) are generic roles drawn in the Forgeframe style.

## Icon list and IDs

Icon IDs are fixed in the blob and in this table. Never renumber an ID; add
new icons after the last ID. The source file is
`assets/icons/src/<name>.svg`.

| ID | Name | Source | Meaning | Shell use |
| --- | --- | --- | --- | --- |
| 0 | `start` | `start.svg` | Forgeframe mark: skewed four-pane window with diagonal slash | Start button 16x16 |
| 1 | `files` | `files.svg` | Folder with a sheet peeking out | Files app 24/32; pinned taskbar and Start grid |
| 2 | `terminal` | `terminal.svg` | Rounded window tile with prompt chevron and underscore | Terminal app 24/32 |
| 3 | `editor` | `editor.svg` | Page with folded corner and text lines | Editor app 24/32 |
| 4 | `browser` | `browser.svg` | Globe ring with meridian ellipse and equator bar | Browser app 24/32 |
| 5 | `photos` | `photos.svg` | Rounded picture tile with sun and mountains | Photos app 24/32 |
| 6 | `settings` | `settings.svg` | Three slider rails with square knobs | Settings app 24/32 |
| 7 | `task-manager` | `task-manager.svg` | Rounded tile with activity bars | Task Manager app 24/32 |
| 8 | `shell` | `shell.svg` | Window with taskbar and four-pane Start mark | Shell and desktop 24/32 |
| 9 | `app` | `app.svg` | Generic app window with title bar | Running app buttons 24; recommended and result rows 24; unknown app fallback |
| 10 | `document` | `document.svg` | Page outline with folded corner | Generic document 24/32 |
| 11 | `folder` | `folder.svg` | Folder with tab | Generic folder 24/32 |
| 12 | `search` | `search.svg` | Magnifier ring and handle | Search button 16x16 |
| 13 | `network` | `network.svg` | Signal arcs and dot | Tray and Quick Settings 16/24 |
| 14 | `volume` | `volume.svg` | Speaker with sound waves | Tray and Quick Settings 16/24 |
| 15 | `battery` | `battery.svg` | Battery outline with charge bar and terminal | Tray and Quick Settings 16/24 |
| 16 | `notifications` | `notifications.svg` | Bell with clapper | Tray notifications button 16x16 |
| 17 | `do-not-disturb` | `do-not-disturb.svg` | Crescent moon | Quick Settings Do Not Disturb tile 24x24 |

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
version.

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
manifest, writes the malformed fixtures and renders the review sheet from the
compiled blob (not from raw vectors). `scripts/icon_check.py` is the
independent host check.

```bash
python scripts/icon_asset.py     # compile sources, fixtures, manifest, sheet
python scripts/icon_check.py     # strict decode, fixtures, sources, sheet, contrast
```

Outputs:

- `assets/icons/src/*.svg`: 18 original sources.
- `assets/icons/forgeframe-icons.bin`: 33,410-byte embedded blob (144 glyphs).
- `assets/icons/icons.txt`: build manifest (key=value).
- `assets/icons/fixtures/*.bin` and `fixtures/manifest.txt`: 33 malformed
  fixtures and their expected reasons.
- `assets/icons/sheet.png`: 1920x1364 review sheet, every icon at every size
  and theme, drawn from the compiled blob with Forgeframe Console labels.

`scripts/test.sh` compiles the sources to `build/logs/icons-check/`, compares
the blob and manifest byte-for-byte with the committed files, and runs
`scripts/icon_check.py`, which also compares the committed sheet with a fresh
render pixel for pixel. The compile is deterministic.

## FFICON1 embedded format

All integers are little-endian. The blob is a header, three tables and
contiguous glyph streams. Version 1 has 18 icons, 4 sizes, 3 themes and 2
variants.

### Header (20 bytes)

| Offset | Size | Field | Value / rule |
| --- | --- | --- | --- |
| 0 | 8 | magic | `FFICON1\0` (`46 46 49 43 4f 4e 31 00`) |
| 8 | 1 | version | `1` |
| 9 | 1 | icon_count | `1..64`; this build `18` |
| 10 | 1 | size_count | must be `4` |
| 11 | 1 | theme_count | must be `3` |
| 12 | 1 | variant_count | must be `2` |
| 13 | 1 | reserved | must be `0` |
| 14 | 2 | glyph_count | must equal `icon_count * size_count * variant_count` (`144`) |
| 16 | 4 | total_bytes | must equal the blob length (`33,410`) |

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

### Glyph table (144 x 12 bytes, offset 60)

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

Streams start immediately after the table (offset `60 + 144 * 12 = 1788`),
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
high-contrast opacity rule, checks the 24 px clear border, checks theme inks
and contrast against `tokens.md`, compares the committed sheet with a fresh
render pixel for pixel, checks the icon table in this document against the
compiler metadata, and runs seven negative controls against the SVG source
validator.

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
  include from there). The blob is 33,410 bytes.
- Suggested API in `ui::icons`: `IconSet::parse(&'static [u8])` (validates all
  rules above and stores the slice plus `valid`), `is_valid()`,
  `glyph(icon_id, size_index, variant) -> Option<Glyph>`, and
  `draw(canvas, x, y, icon_id, size_index, theme, tint)`. `Glyph` exposes
  width, height and an RLE iterator or a decoded alpha slice.
- Map the shell's boxes to size indices: 16 px -> 0, 24 px -> 1, 32 px -> 2,
  48 px -> 3. Map themes: dark -> 0, light -> 1, high contrast -> 2. Use the
  theme's variant for the mask and the caller's token colour as the tint.
- Suggested startup log line: `FORGEFRAME: icons result=ok icons=18
  glyphs=144 bytes=33410` or `FORGEFRAME: icons result=invalid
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
| Tray network | kind 9 | 13 | `network` |
| Tray sound | kind 10 | 14 | `volume` |
| Tray power | kind 11 | 15 | `battery` |
| Tray notifications (16 px) | kind 12 | 16 | `notifications` |
| Quick Settings Do Not Disturb | kind 13 | 17 | `do-not-disturb` |
| Unknown or fallback | default branch | 9 | `app` |

- The shell's `disabled` slash overlay for network, sound and power (kinds 9,
  10 and 11) is a state cue, not part of the icon. Keep drawing the slash (or
  another non-colour cue) over the new glyph when the device is unavailable.
- The shell's kind 0 folder is the Files app icon (blob ID 1). Use blob ID 11
  (`folder`) for a generic folder in lists and dialogs.
- The shell's kind 13 circle-with-minus is replaced by the crescent moon
  (`do-not-disturb`, blob ID 17); the Quick Settings tile label still carries
  the state.

## Review sheet

[`assets/icons/sheet.png`](../../assets/icons/sheet.png) shows every icon at
16, 24, 32 and 48 px in the dark, light and high-contrast themes, drawn from
the compiled blob on the theme `color_surface` with the theme `color_text`
ink. Panel, border and muted label colours also come from `tokens.md`.
Regenerate it with `python scripts/icon_asset.py`.
