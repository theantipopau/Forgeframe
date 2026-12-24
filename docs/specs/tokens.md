# Forgeframe design tokens

Status: **Specification** for the M4C shell, the M4D shared toolkit, the M4F
display scale and M4V-1 visual system v2. It follows
[`design-language.md`](../design-language.md). Layered surfaces, strokes,
elevation, the type ramp and motion curves are defined in
[`visual-system.md`](visual-system.md); the tables below are the canonical
token names and values held by `ui::theme`. The shell and toolkit
use these names and values; no component defines its own colours, spacing,
radii, type scales, focus width or motion timings.

## Contract and toolkit alignment

- The M4D toolkit module `ui::theme` holds `DARK`, `LIGHT` and one shared
  `ACCENT` colour. Its provisional colour, spacing, radius and typography
  names are adopted unchanged as the canonical names below; the `Theme`
  field names match the token names one-to-one. **No colour, spacing, radius
  or typography token is renamed.**
- A colour is a `u32` in `0x00RRGGBB` form (matching `ui::draw::Color`). Values
  are written `#rrggbb` in this document. Layout values are logical pixels at
  100% display scale.
- The M4D toolkit's provisional values are its own; where they differ from
  this specification, the delta table below is the exact change list.

## Toolkit delta table

| Item | Toolkit now | Required by this specification |
| --- | --- | --- |
| `color_accent_text` | `#ffffff` in both themes | `#0c1420` in both themes (6.49:1 on `#4c9aff`; white is only 2.85:1) |
| `color_selection_text` | absent; the list widget draws selected text in `color_accent_text` | add dark `#ffffff`, light `#0c1420`, high-contrast `#000000`; draw selected list text in it (light selection is 12.56:1, white was 1.47:1) |
| `focus_width` | absent; widgets draw a 1 px focused border | add `focus_width` 2 px (3 px high contrast) and draw the focus ring with it |
| `motion_fast_ms`, `motion_normal_ms`, `motion_slow_ms` | absent | add 90, 160 and 220 ms (M4V-1 supersedes these with 83, 167 and 250 ms; see Visual system v2 tokens) |
| High-contrast theme | absent; only `DARK` and `LIGHT` | add the high-contrast column as a theme with the same token names |
| All existing names and other values | `ACCENT`, 20 colour tokens, 5 spacing tokens, 3 radius tokens, 2 typography tokens | unchanged; canonical names and values are the tables in this document |

M4K supersedes the two provisional contrast rows for selectable accents: the
current default `color_accent_text` and `color_selection_text` are `#000000`
in dark and light, `color_selection` uses the accent (`#4c9aff` default), and
high contrast keeps its own fixed tokens and ignores the accent. See the M4K
accent palette and colour table below.

- One accent colour drives highlight, selection, focus borders, primary
  buttons and the Start mark tint. M4K makes the accent selectable from a
  fixed palette of eight tokens (below); `color_accent_text` and
  `color_selection_text` come from the chosen token so they meet at least
  4.5:1 against it. The default accent is `blue #4c9aff`.

### M4K accent palette

`ui::theme::ACCENT_PALETTE` holds the eight tokens in this order (Settings
shows them left to right in the same order). `text` is used for
`color_accent_text` and `color_selection_text`; contrast is the WCAG ratio of
text on the accent.

| Index | Name | Hex | Text | Contrast |
| --- | --- | --- | --- | --- |
| 0 | `blue` (default) | `#4c9aff` | `#000000` | 7.37:1 |
| 1 | `teal` | `#2ec4b6` | `#000000` | 9.69:1 |
| 2 | `green` | `#4cc46a` | `#000000` | 9.41:1 |
| 3 | `amber` | `#e0a130` | `#000000` | 9.31:1 |
| 4 | `orange` | `#ff8a3d` | `#000000` | 8.95:1 |
| 5 | `rose` | `#f06292` | `#000000` | 6.87:1 |
| 6 | `violet` | `#a78bfa` | `#000000` | 7.72:1 |
| 7 | `plum` | `#7c3aed` | `#ffffff` | 5.70:1 |

Solid wallpaper palette (`ui::theme::SOLID_PALETTE`, Settings shows it left
to right): `#24506e`, `#7a3b52`, `#4d5d2e`, `#3c3a78`. High contrast ignores
both the accent and the wallpaper palette: it keeps its fixed tokens and a
solid `#000000` background.

## Colour tokens

| Token | Dark | Light | High contrast | Role |
| --- | --- | --- | --- | --- |
| `color_bg` | `#1b2430` | `#f3f5f8` | `#000000` | Desktop, root and app content background |
| `color_surface` | `#24303f` | `#ffffff` | `#000000` | Window, taskbar and flyout surface |
| `color_surface_alt` | `#2b3a4d` | `#e6ebf2` | `#161616` | Alternate surface, title bar, search button |
| `color_text` | `#e8ebf1` | `#1b2430` | `#ffffff` | Primary text and icons |
| `color_text_muted` | `#9aa7b8` | `#5a6678` | `#d8d8d8` | Secondary text, placeholders, disabled labels |
| `color_border` | `#3a4a5e` | `#c5cdeb` | `#ffffff` | Decorative separators and unfocused outlines |
| `color_accent` | User accent, default `#4c9aff` | User accent, default `#4c9aff` | `#4c9aff` (fixed; ignores accent) | Accent fills, primary buttons, focused window border, active indicators, running bars |
| `color_accent_text` | Accent token text, default `#000000` | Accent token text, default `#000000` | `#000000` | Text and icons on `color_accent` |
| `color_focus` | `#ffffff` | `#1b2430` | `#ffff00` | Focus ring |
| `color_hover` | `#34465c` | `#eaf1ff` | `#262626` | Hover fill |
| `color_pressed` | `#1f5fa8` | `#bfd6ff` | `#4a4a4a` | Pressed fill |
| `color_disabled` | `#4a5565` | `#d5dae2` | `#333333` | Disabled fill |
| `color_selection` | User accent, default `#4c9aff` | User accent, default `#4c9aff` | `#ffff00` | Selected item fill, focused menu item fill |
| `color_selection_text` | Accent token text, default `#000000` | Accent token text, default `#000000` | `#000000` | Text and icons on `color_selection` |
| `color_field_bg` | `#18212c` | `#ffffff` | `#000000` | Text field background |
| `color_list_bg` | `#1e2937` | `#f7f9fc` | `#000000` | List background |
| `color_button` | `#2e4055` | `#e6ebf2` | `#1c1c1c` | Button and tile fill |
| `color_button_text` | `#e8ebf1` | `#1b2430` | `#ffffff` | Button and tile text |
| `color_title_bg` | `#2b3a4d` | `#e6ebf2` | `#161616` | Window title bar background |
| `color_title_text` | `#e8ebf1` | `#1b2430` | `#ffffff` | Window title bar text |
| `color_cursor` | `#e8ebf1` | `#1b2430` | `#ffffff` | Text caret |

High-contrast rules:

- Every surface is opaque. Do not use wallpaper tint, transparency, blur or
  shadows.
- Borders are 1 px `color_border`; the focus ring is 3 px `color_focus`
  instead of 2 px.
- State is never carried by colour alone. Toggled tiles show `On` or `Off`
  text, the focused control has a full focus ring, and the running indicator
  is a shape at a fixed position.
- High contrast ignores the accent and wallpaper choices. Its
  `color_accent` stays `#4c9aff`, `color_accent_text` `#000000`, selection
  stays yellow (`#ffff00`) with black text, the wallpaper stays solid black,
  and the taskbar Start mark uses `color_text` (`#ffffff`) instead of the
  accent tint.

M4G window chrome (see [`window-chrome.md`](window-chrome.md)) uses the
tokens above: the focused window border is `color_accent`, unfocused windows
use `color_border`, the title bar uses `color_title_bg` with `color_title_text`
(focused) or `color_text_muted` (unfocused), and control buttons use
`color_hover` and `color_pressed`. The desktop wallpaper is an original
Forgeframe asset (`assets/wallpaper/forgeframe-dark.svg` and
`forgeframe-light.svg`); its dark background starts at `color_bg` (`#1b2430`)
and ends at `#101822`. M4C shell surfaces use the tokens above. The brand
identifies `#ff8a3d` as the brand orange (ember) and `#1b2430` as the brand
ink (colour-mark frame); the dark boot background is `#0c0f14`.

## Contrast targets

Normal text meets at least 4.5:1 against its background. Large text
(`font_scale_heading`), focus rings and state outlines meet at least 3:1.
Disabled labels meet at least 3:1. Checked pairs:

| Pair | Dark | Light | High contrast |
| --- | --- | --- | --- |
| `color_text` on `color_bg` | 13.11:1 | 14.33:1 | 21.00:1 |
| `color_text` on `color_surface` | 11.20:1 | 15.65:1 | 21.00:1 |
| `color_text_muted` on `color_surface` | 5.48:1 | 5.82:1 | 14.73:1 |
| `color_text_muted` on `color_field_bg` | 6.65:1 | 5.82:1 | 14.73:1 |
| `color_text_muted` on `color_disabled` (disabled) | 3.09:1 | 4.15:1 | 8.86:1 |
| `color_accent_text` on `color_accent` | 7.37:1 (default accent) | 7.37:1 (default accent) | 7.37:1 (fixed default accent) |
| `color_selection_text` on `color_selection` | 7.37:1 (default accent) | 7.37:1 (default accent) | 19.56:1 |
| `color_button_text` on `color_button` | 8.88:1 | 13.07:1 | 17.04:1 |
| `color_button_text` on `color_hover` | 8.08:1 | 13.81:1 | 15.13:1 |
| `color_button_text` on `color_pressed` | 5.39:1 | 10.64:1 | 8.86:1 |
| `color_focus` on `color_surface` | 13.38:1 | 15.65:1 | 19.56:1 |
| `color_border` on `color_surface` (decorative) | 1.48:1 | 1.58:1 | 21.00:1 |

`color_border` is a decorative separator and unfocused outline. It is never
the only cue for focus, selection, hover or running state; those use
`color_focus`, `color_selection`, `color_hover` or an accent bar plus text.

## Visual system v2 tokens (M4V-1)

These tokens are held in `ui::theme::Theme`; values and rationale are in
[`visual-system.md`](visual-system.md).

| Token | Dark | Light | High contrast | Use |
| --- | --- | --- | --- | --- |
| `surface_base` | `#141c27` | `#e9edf3` | `#000000` | Desktop base and recessed content |
| `surface_layer` | `#1b2430` | `#f3f5f8` | `#000000` | Window body, taskbar, toolbar |
| `surface_card` | `#24303f` | `#ffffff` | `#000000` | Cards, panes, list panels, fields |
| `surface_flyout` | `#2b3a4d` | `#fbfcfe` | `#000000` | Start, Quick Settings, notifications, menus, dialogs |
| `color_ember` | `#ff8a3d` | `#ff8a3d` | ignored | Small brand or active ember mark only |
| `stroke_subtle` | `#b8c7d9` / alpha 32 | `#1b2430` / alpha 28 | `#ffffff` / alpha 255 | 1 px card and divider hairline |
| `stroke_strong` | `#b8c7d9` / alpha 56 | `#1b2430` / alpha 48 | `#ffffff` / alpha 255 | 1 px focused outline and flyout edge |

`stroke_width` is 1 px. `elevations` holds four soft shadow entries:
`ELEVATION_FLAT` (0, 0, 0, alpha 0), `ELEVATION_RAISED` (dy 1, blur 4, alpha
28), `ELEVATION_FLYOUT` (dy 4, blur 12, alpha 44) and `ELEVATION_DIALOG`
(dy 8, blur 24, alpha 64). High contrast uses zero shadows.

Legacy aliases stay for existing components: `color_bg` is
`surface_layer`, `color_surface` is `surface_card`; `color_surface_alt` is
the legacy alternate fill (it equals `surface_flyout` in dark and high
contrast, and stays `#e6ebf2` in light until components move to
`surface_flyout`).

### UI type ramp

`ui::theme::TYPE_RAMP` (also `Theme::type_ramp`) defines the five-step
logical-pixel ramp. Physical sizes are rounded with `ui::scale::px` and
loaded from the FFFONT2 atlas for that size and weight. Line height is the
atlas ascent plus descent at 100 percent (`12+3`, `14+4`, `20+5`, `28+7`).

| Token | Logical size | Weight | Line height | Use |
| --- | --- | --- | --- | --- |
| `caption` | 12 px | Regular 400 | 15 px | Column headers, metadata, badges |
| `body` | 14 px | Regular 400 | 18 px | Lists, buttons, fields, sidebar, shell labels |
| `body_strong` | 14 px | SemiBold 600 | 18 px | Emphasised body text and active labels |
| `subtitle` | 20 px | SemiBold 600 | 25 px | Dialog and section headings |
| `title` | 28 px | SemiBold 600 | 35 px | Page and empty-state titles |

The console face below stays for Terminal and as the UI fallback when the
FFFONT2 atlas is missing or invalid.

## Spacing tokens

| Token | Value | Typical use |
| --- | --- | --- |
| `space_xs` | 4 | Icon-to-button edge, gap between taskbar buttons |
| `space_sm` | 8 | Inner padding, gap between taskbar groups |
| `space_md` | 12 | Flyout tile padding, gap between tiles |
| `space_lg` | 16 | Flyout outer padding, gap between sections |
| `space_xl` | 24 | Large section gap |
| `space_2xl` | 32 | Page and dialog section gap |

Use tokens for every padding, margin and gap. Do not use ad-hoc pixel values
when a token fits.

## Radius tokens

| Token | Value | Typical use |
| --- | --- | --- |
| `radius_control` (`radius_sm`) | 4 | Controls: buttons, text fields, list rows, menu items |
| `radius_card` (`radius_md`) | 8 | Cards, panels, tiles, app grid cells |
| `radius_window` | 8 | App windows and title bars |
| `radius_flyout` (`radius_lg`) | 8 | Start, Quick Settings, notifications, menus and dialogs |

The taskbar spans the full screen width and has square corners (radius 0).

## Typography tokens

| Token | Value | Cell | Face |
| --- | --- | --- | --- |
| `font_scale_body` | 1 | 8x16 px | Forgeframe Console 8x16 |
| `font_scale_heading` | 2 | 16x32 px | Forgeframe Console hand-drawn 16x32 ASCII (non-ASCII 2x2 generated) |

- Advance is 8 px per character at scale 1 and 16 px at scale 2. Line height
  is 16 px at scale 1 and 32 px at scale 2.
- Use `font_scale_body` for every shell label, button, tile, list row, search
  field, taskbar clock and calendar. Use `font_scale_heading` only for the
  clock time in the notification flyout.
- The face has no bold or italic. Use scale, colour tokens and spacing for
  hierarchy.
- Labels are printable ASCII. The face has no `U+2026` ellipsis glyph; use
  three dots `...` or clip the text at the control edge. Never draw wrapped
  lines; truncate or clip instead.
- Glyph scales are integers only. Never draw a fractional glyph scale. Glyph
  scale 2 selects the hand-drawn 16x32 ASCII bitmap.

## Focus and motion

Focus is drawn with `color_focus`, a contrast outline (white in dark, dark in
light, yellow in high contrast). It is deliberately not an accent hue: the
accent cannot meet the 3:1 focus-ring contrast target on both light and dark
surfaces. The single accent still drives highlights, selection fills,
toggled/key controls and active or running indicators, so one user accent
still controls the accent treatment across themes.

| Token | Value | Use |
| --- | --- | --- |
| `focus_width` | 2 px (3 px high contrast) | Focus ring drawn inside the focused control |
| `motion_fast_ms` | 83 | Hover, press and toggle feedback |
| `motion_normal_ms` | 167 | Flyout and menu open or close |
| `motion_slow_ms` | 250 | Upper bound for any transition |

- Entering uses `MOTION_ENTER`, the decelerate curve
  `cubic-bezier(0.1, 0.9, 0.2, 1.0)`; leaving uses `MOTION_LEAVE`, the
  accelerate curve `cubic-bezier(0.7, 0.0, 1.0, 0.5)`. Curves are stored as
  fixed 0..1000 control points in `ui::theme`. No transition exceeds
  `motion_slow_ms`; new input cancels or reverses a running transition at
  once.
- `Theme::reduced_motion` (default false) is the reduced-motion mode.
  `Theme::with_reduced_motion(true)` sets it, and `Theme::motion_ms` returns
  0 ms for every token so transitions become instant; layout and focus
  feedback do not change.
- Hover and pressed states in M4C are immediate. M4C flyouts open and close
  without a transition so one frame settles deterministically; any transition
  added later uses these tokens.
- No idle animation: no blinking caret, no decorative motion, no per-tick
  redraw. A text caret is a solid 2 px bar in `color_cursor`.

## Display scale

- At 100%, one logical pixel is one physical pixel. M4C gates run at 100% on
  1280x800 and 800x600.
- At 125%, 150% and 200%, layout tokens (`space_*`, `radius_*`, `focus_width`,
  hit targets, borders and component metrics) multiply by the scale factor and
  round to the nearest physical pixel (half up: `(value * percent + 50) / 100`),
  with a minimum of 1 px for any non-zero line or gap. Negative lengths round
  away from zero. This applies in `ui::scale::px`, `Theme::scaled`, the shell
  metrics and flyout geometry, the Files window, the toolkit demo, the
  compositor's shell surface caps and the icon box sizes.
- Console glyph scale stays an integer. Body text uses 8x16 px and heading text
  16x32 px at 100, 125 and 150 percent. At 200 percent the console body face
  doubles to 16x32 px and the heading doubles to two 16x32 cells; glyphs are
  never stretched by a fractional factor. UI text picks the FFFONT2 atlas for
  its physical size at the active display percentage instead. Icons pick the
  nearest stored asset as specified in [`icons.md`](icons.md).
- **Resolution rule.** The kernel picks the default scale from the framebuffer
  width (`resolution = WxH`): `W < 1600 -> 100`, `1600 <= W < 2240 -> 125`,
  `2240 <= W < 2880 -> 150`, `W >= 2880 -> 200`. A zero-sized framebuffer
  falls back to 100. The decision is logged once at boot as
  `FORGEFRAME: m4f display scale=<N> percent source=rule|cmdline|rule-invalid-cmdline-ignored resolution=WxH rule=... console-font=8x16|16x32`.
- **Boot override.** The Limine command line option
  `forgeframe.scale=100|125|150|200` overrides the resolution rule
  (`source=cmdline`). Any other value is ignored, the resolution rule stays in
  force, and the log says `source=rule-invalid-cmdline-ignored`.
- **Console font.** The kernel framebuffer console keeps the 8x16 cell at 100,
  125 and 150 percent and switches to the hand-drawn 16x32 cell at 200 percent
  (`FORGEFRAME` console-font field above).
- The selected percentage is published in `SYSINFO.display_scale_percent` for
  user programs and in the compositor-authorized `FbInfo.reserved` field so the
  compositor, shell and apps agree without reading the command line.

## Theme selection

Tokens exist for light, dark and high contrast from the start. M4C starts in
the dark theme on the desktop profile, matching the compositor desktop and
boot screen. M4K's Settings app changes the theme (dark, light, high
contrast), accent token and wallpaper (default or a solid palette colour)
live through the compositor; all components switch by selecting the token
table (`ui::theme::resolved(index, accent_index)`), not by component-local
colours. High contrast returns `HIGH_CONTRAST` unchanged and ignores the
accent. Changes persist in `/disk/etc/settings.cfg`.
