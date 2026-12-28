# Forgeframe visual system v2

Status: **Specification** for M4V-1. It supersedes the visual layout guidance
in [`tokens.md`](tokens.md) where that file still describes the M4C flat
theme. Token names and values stay in `ui::theme`; this document defines the
layered surface, stroke, elevation, radius, spacing, type and motion system.
The canonical colour values remain in [`tokens.md`](tokens.md).

All lengths below are logical pixels at 100 percent display scale. At 125,
150 and 200 percent they scale with `ui::scale::px` (round half up, minimum
1 px for a non-zero stroke or gap). Forgeframe owns every colour, font,
icon and asset; no Microsoft asset, font, icon or name is used.

## 1. Layered surfaces

Windows 11 reference behaviour (3 to 5 lines):

- Windows 11 uses layered solid surfaces: desktop base, window layer, content
  cards and floating flyouts. Each layer is one step lighter in dark mode and
  cleanly separated in light mode.
- Floating surfaces (Start, Quick Settings, menus, dialogs) sit visually above
  app cards and use a subtle tinted neutral, not a bright colour wash.
- Accent colour is reserved for interaction state: primary actions, selection,
  focus and active indicators. Large surfaces never use the accent as a fill.
- Windows 11 light surfaces use cool grey neutrals; dark surfaces use deep
  blue-grey neutrals. Forgeframe keeps that familiarity but uses its own ink
  and slate palette.

Forgeframe defines four opaque surface roles. The RGB values are blue-tinted
neutrals derived from the Forgeframe ink palette (`#1b2430` family), plus the
ember accent `#ff8a3d` (`color_ember`) used only for small active or brand
marks.

| Token | Dark | Light | High contrast | Use |
| --- | --- | --- | --- | --- |
| `surface_base` | `#141c27` | `#e9edf3` | `#000000` | Desktop base and recessed content behind windows |
| `surface_layer` | `#1b2430` | `#f3f5f8` | `#000000` | App window body, taskbar, toolbar and status areas |
| `surface_card` | `#24303f` | `#ffffff` | `#000000` | Cards, panes, list panels, fields and tiles |
| `surface_flyout` | `#2b3a4d` | `#fbfcfe` | `#000000` | Start, Quick Settings, notifications, context menus and dialogs |

- `ui::theme::Theme` exposes these as `surface_base`, `surface_layer`,
  `surface_card` and `surface_flyout`. The legacy names stay aliases:
  `color_bg = surface_layer`, `color_surface = surface_card`,
  `color_surface_alt = surface_flyout` in dark; light keeps its existing
  alternate fill as the legacy alias where apps still use it.
- `color_ember` is fixed at `#ff8a3d` in dark and light and ignored in high
  contrast (which keeps `color_accent` and `color_focus` fixed). Ember is
  allowed only on a small mark, running indicator or active product accent,
  never on a panel, title bar or card fill.
- The user-selectable `color_accent` remains the single interactive accent.
  It is used sparingly: focused outline, selection fill, primary button,
  toggled control and running indicator. Everything else is a tinted neutral.
- High contrast makes every surface opaque `#000000`, removes tint and uses
  solid `#ffffff` 1 px outlines instead of low-alpha strokes.

## 2. Strokes and elevation

Windows 11 reference behaviour (3 to 5 lines):

- Windows 11 outlines cards and controls with thin 1 px hairline strokes that
  are much lower contrast than the text, usually a translucent white in dark
  mode and translucent dark ink in light mode.
- Windows use soft, wide shadows with a small vertical offset; shadows are
  stronger for menus and dialogs and nearly absent for flat cards.
- High contrast removes shadows and uses solid 1 px white outlines so contrast
  never depends on a shadow.
- Shadows do not glow or use colour; they are neutral black with low alpha.

Strokes are 1 logical px (`stroke_width = 1`). Each stroke token is an RGB
neutral plus an 8-bit alpha; the premultiplied renderer blends it in Part C
(`ui::draw::blend_over`, `fill_rounded_rect_aa`, `stroke_rounded_rect_alpha`
and `fill_gradient_v`). `color_border` remains the opaque compatibility token
for legacy widget paths.

Part C Stage 1 implements the renderer and layer compositing in a
font-independent way. `ui::surface` precomputes the four elevation levels as
9-slice corner tiles and samples/draws them with bounds-checked writes; high
contrast builds zero-alpha tiles. The compositor caches a blurred wallpaper
per pattern theme (RGB565 cells, 20 px blocks, bilinear sampling; 10,368 bytes
used per 1920x1080 theme, 24,576 bytes reserved for both themes). Window title
bars use mica (blurred wallpaper plus layer tint); Start, Quick Settings,
notifications, the network tooltip and context menus use acrylic (cached blur,
flyout tint and deterministic fine noise). No live blur of other windows is
performed, idle still copies 0 pixels, and high contrast uses no blur, tint or
shadow. Focused windows get the accent 1 px stroke and elevation 3 shadow;
inactive windows get elevation 1, the subtle stroke and a slight dim. The
precomputed shadow cache uses 2,450 bytes at 125% (25,600 bytes reserved).
Part C Stage 2 will switch shell, Editor and Settings to the approved UI font;
Stage 1 keeps the current font paths unchanged.

| Token | Dark | Light | High contrast | Use |
| --- | --- | --- | --- | --- |
| `stroke_subtle` | `#b8c7d9` at alpha `32/255` | `#1b2430` at alpha `28/255` | `#ffffff` at alpha `255/255` | Card and divider hairlines, unfocused window outline |
| `stroke_strong` | `#b8c7d9` at alpha `56/255` | `#1b2430` at alpha `48/255` | `#ffffff` at alpha `255/255` | Focused window outline, flyout edge, field boundary |
| `stroke_accent` | `color_accent` at alpha `255/255` | `color_accent` at alpha `255/255` | `#ffffff` at alpha `255/255` | Focused window accent outline only |

Four elevation levels use neutral black soft shadows. `dx` is always 0.
Blur radius is the shadow falloff radius; offset is downward.

| Level | Token | Offset Y | Blur | Alpha | Use |
| --- | --- | --- | --- | --- | --- |
| 0 | `elevation_flat` | 0 | 0 | 0/255 | Base, layer, inline cards, taskbar |
| 1 | `elevation_raised` | 1 | 4 | 28/255 | Cards, tiles and focused app content |
| 2 | `elevation_flyout` | 4 | 12 | 44/255 | Start, Quick Settings, notifications, context menus |
| 3 | `elevation_dialog` | 8 | 24 | 64/255 | Modal dialogs and focused window shadow |

High contrast sets all four shadow tokens to zero and relies on the solid
outline. `ui::theme::Theme` stores the four shadows in `elevations: [Shadow; 4]`;
`Theme::scaled` scales offset and blur with the display percentage and keeps
alpha unchanged. Part C draws them as precomputed 9-slice images.

## 3. Radii

Windows 11 reference behaviour (3 to 5 lines):

- Windows 11 rounds windows and flyouts with a moderate corner (about 8 px at
  100 percent), while buttons, fields and list items use a tight 4 px corner.
- Nested controls never have a larger radius than their container; a control
  inside an 8 px panel uses 4 px so the corners stay parallel.
- The taskbar and full-width bars are square; small pills such as running
  indicators or badges may use half their height but no larger than 8 px.
- High contrast keeps the same geometry, only substituting opaque outlines.

| Token | Value | Use |
| --- | --- | --- |
| `radius_control` (`radius_sm`) | 4 px | Buttons, fields, checkboxes, list rows, context-menu items |
| `radius_card` (`radius_md`) | 8 px | Cards, panels, tiles, notification cards |
| `radius_window` | 8 px | App windows and title bars |
| `radius_flyout` (`radius_lg`) | 8 px | Start, Quick Settings, notifications, menus, dialogs |

`radius_lg` changes from 12 px to 8 px to match windows and flyouts. The
taskbar remains square (radius 0). All radii scale through `Theme::scaled`.

## 4. Spacing

Windows 11 reference behaviour (3 to 5 lines):

- Windows 11 lays out content on a 4 px rhythm, with 8 px as the common gap
  between related controls and 12 to 24 px between sections.
- Touch and pointer hit targets stay at least 32 px high, with 4 px or 8 px
  inner padding so the compact 14 px text does not touch a border.
- Alignment is edge based: icons, labels and control edges snap to the same
  4 px grid rather than to arbitrary text widths.
- High contrast keeps the same spacing; larger focus rings are drawn inside
  the control so layout does not shift.

All spacing tokens are multiples of 4 px: `space_xs = 4`, `space_sm = 8`,
`space_md = 12`, `space_lg = 16`, `space_xl = 24`, `space_2xl = 32`. Do not
add an off-grid spacing token. `Theme::scaled` rounds every spacing token to
the nearest physical pixel at the active display scale.

## 5. Type ramp

Windows 11 reference behaviour (3 to 5 lines):

- Windows 11 interface text is a clean neutral sans-serif, with small caption
  text at about 12 px, body text at about 14 px, section subtitles around
  20 px and page titles around 28 px.
- It uses a regular weight for body copy and a semibold weight for headings,
  labels that need emphasis and primary controls; it avoids many sizes.
- Text is proportionally spaced, with tight but readable line height and
  kerning enabled; monospace is reserved for terminals and code.
- High contrast keeps the same sizes and weights and only changes colour.

The Forgeframe UI face is Inter (SIL OFL-1.1, no Reserved Font Name), with
Regular and SemiBold faces and Latin-1 coverage. The type ramp in logical px
is defined in `ui::theme` as `Theme::type_ramp` (`TypeRamp`):

| Token | Size | Weight | Line height | Use |
| --- | --- | --- | --- | --- |
| `caption` | 12 px | Regular | 15 px | Column headers, metadata, badges, secondary status |
| `body` | 14 px | Regular | 18 px | Menus, lists, fields, buttons, sidebar, shell labels |
| `body_strong` | 14 px | SemiBold | 18 px | Emphasis in body text, active labels, selected row heading |
| `subtitle` | 20 px | SemiBold | 25 px | Dialog titles, section headings, Settings headings |
| `title` | 28 px | SemiBold | 35 px | Empty-state and page titles, clock in notification flyout |

- The physical pixel size is `px(size)` at the active display percentage; the
  line height is the FFFONT2 atlas ascent plus descent (at 100 percent: 15, 18,
  25 and 35 px for the four sizes).
  Glyph atlases are pre-rasterised at 12, 15, 18, 24, 14, 18, 21, 28, 20, 25,
  30, 40, 28, 35, 42 and 56 px for 100/125/150/200 percent.
- The UI font is Forgeframe's FFFONT2 atlas set for the active display scale,
  loaded once by the compositor from
  `/disk/system/fonts/forgeframe-sans-<scale>.fffont` into one shared-memory
  object. Shell, Files, Editor and Settings map that object read-only and
  parse it with the untrusted parser. When the handle is missing or invalid,
  the toolkit falls back to Forgeframe Console for Terminal and UI text and
  logs the reason.
- The console face (`font_scale_body = 1`, `font_scale_heading = 2`) remains
  the Terminal font and the fallback face. It is not replaced by Inter in
  Terminal.
- Text is never stretched or drawn at a fractional scale. The FFFONT2 atlas
  is chosen by active display percentage and type token.
- Kerning pairs come from the font's GPOS table and are stored per atlas in
  the FFFONT2 blob. Coverage is 8-bit grayscale and is blended with the
  gamma-corrected coverage table in `ui::ui_font`; there is no RGB subpixel
  rendering.

## 6. Motion and reduced motion

Windows 11 reference behaviour (3 to 5 lines):

- Windows 11 uses short, purposeful motion: touch feedback is nearly instant,
  flyouts and menus open in about a sixth of a second and larger transitions
  stay under a quarter second.
- Elements enter with a decelerating curve (fast start, gentle settle) and
  leave with an accelerating curve (gentle start, quick exit).
- Motion conveys where a surface came from; it does not loop, bounce or draw
  attention to itself, and no decoration animates while idle.
- When reduced motion is enabled, transitions become instant state changes;
  nothing slides, scales or fades.

| Token | Value | Curve | Use |
| --- | --- | --- | --- |
| `motion_fast_ms` | 83 ms | exit curve for closing, enter for appearing | Hover, press, toggle, check mark |
| `motion_normal_ms` | 167 ms | enter `decelerate`, exit `accelerate` | Flyouts, menus, Start, Quick Settings |
| `motion_slow_ms` | 250 ms | enter `decelerate`, exit `accelerate` | Upper bound for any transition (window open/close) |

- Entering (opening, appearing, restoring) uses the decelerate cubic-Bezier
  curve `cubic-bezier(0.1, 0.9, 0.2, 1.0)`: `MOTION_ENTER` stores the control
  points as fixed 0..1000 integers `(100, 900, 200, 1000)`.
- Leaving (closing, hiding, minimising) uses the accelerate curve
  `cubic-bezier(0.7, 0.0, 1.0, 0.5)`: `MOTION_LEAVE` stores `(700, 0, 1000,
  500)`.
- No transition exceeds `motion_slow_ms`; new input cancels or reverses a
  running transition at once.
- **Reduced motion.** `Theme::reduced_motion` defaults to `false`. When true,
  `Theme::with_reduced_motion(true)` sets the mode and `Theme::motion_ms`
  returns 0 for every token, so every state change is immediate and no
  animation runs. The layout, colours and focus feedback are unchanged.
- No idle animation exists: no blinking caret, no decorative motion, no
  per-tick redraw. Idle compositor copies 0 pixels. Part B does not add
  animation code; the tokens are consumed by the Part C and M4V-2 motion
  work.

### M4V-2 motion implementation

- `ui::motion` evaluates the cubic-Bezier tokens on `clock_ns` with no
  allocation. Frame pacing uses `FRAME_NS = 16,666,667` (60 Hz) and
  `wait_event_ns`; the compositor and shell only wait on frame deadlines while
  an animation is active.
- Window open/close (scale plus fade, 250 ms cap via `motion_normal_ms`),
  minimise/restore to the taskbar, Start/Quick Settings slide-in (14 px +
  fade) and menu fade use the motion tokens. `reduced-motion=on` in
  `/disk/etc/settings.cfg` sets `Theme::reduced_motion`, which makes every
  duration zero and disables all animation frames.
- New input snaps or cancels a running animation before it is handled. The
  compositor wakes in 2 ms `wait_event_ns` slices during animation so queued
  input is polled promptly; `motion-snap reason=input` logs the snap.
- Animation frame figures are logged as
  `m4v2 compositor motion-present frame=N dt-us=...`. In QEMU TCG these
  intervals include software rendering time and are not hardware results.
- The blur cache stays bilinear (`upsample=bilinear`) and RGB565 expansion
  uses a 4x4 Bayer ordered dither (`dither=bayer4x4`). Cache size is unchanged:
  at 1920x1080 the 96x54 cache is 10,368 bytes per theme (24,576 bytes
  reserved); above 1920x1080 the 92x52 cache is 9,568 bytes per theme.
- FFICON2 stores per-scale, per-theme full-colour RGBA RLE glyphs for dark and
  light themes; high contrast keeps the solid FFICON1 masks. Blobs are loaded
  once by the compositor into a shared object, sealed read-only with
  `shm_seal_ro`, and mapped read-only by apps with embedded FFICON1 fallback
  on missing or malformed input.
- The cursor is a 12x18 anti-aliased arrow with a soft shadow baked into a
  20x26 RGBA cache (hotspot at 4,4); high contrast keeps a hard shadowless
  cursor. Damage tracking uses the 20x26 padded rectangle.
- Native wallpaper assets are selected for the fitted screen: 1920x1080 and
  2560x1440 have separate native SVGs and generated data tables.
