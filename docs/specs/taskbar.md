# M4C taskbar specification

Status: **Specification** for M4C. Shared rules are in
[`shell.md`](shell.md); tokens are in [`tokens.md`](tokens.md). Dimensions
are logical pixels at 100%. `W` and `H` are the screen size.

## Surface

- One frameless shell surface at `(0, H - 48)`, size `W x 48`. Square corners
  (radius 0). Fill `color_surface`; the top row (1 px) is `color_border`.
- The taskbar is always visible on the desktop profile, including while
  Win+D shows the desktop and while a flyout is open.
- No labels are drawn on taskbar buttons; icons are original Forgeframe
  geometric glyphs built from rectangles and clipped to the icon box. Do not
  copy or trace any Microsoft icon.

## Horizontal layout

The 40 px high content band is centred vertically (`y = H - 44` to `H - 4`).

- **Centre group**, centred on `W`: Start button, 8 px gap, Search button,
  8 px gap, pinned app buttons, then running app buttons. Items in the app
  button groups have 4 px gaps between buttons. The group is recomputed and
  redrawn when a running app appears or exits.
- **Pinned taskbar apps**, in order: Files, Terminal, Settings. They are the
  first three of the six pinned Start apps.
- **Running app buttons** follow the pinned buttons, one per running app
  process, in launch order. They show a generic 24x24 original window glyph.
  Apps already shown as a pinned button do not get a second button.
- **Tray**, right-aligned with an 8 px right margin: 72x40 Quick Settings
  button, 4 px gap, 64x40 clock button. Tray order from left to right is Quick
  Settings then clock.
- With 3 pinned apps and up to 4 running apps the centre group is at most
  476 px wide, so the layout fits at 800x600 and 1280x800 without touching
  the tray.

## Controls

All taskbar buttons share the same interaction rules: hover fill
`color_hover` with `radius_md`; pressed fill `color_pressed`; activation on
button up inside the button; keyboard focus ring `color_focus` inside the
bounds when a button holds focus. Icons and text stay `color_text` on hover
and press (contrast is at least 5.3:1 in every theme). Open-state indicators
are 12x2 `color_accent` bars inside the button, 4 px above its bottom edge.

### Start button (40x40, centre group start)

- 16x16 original Forgeframe mark glyph centred at `(x + 12, y + 12)`.
- Opens or closes Start (see [`start-menu.md`](start-menu.md)).
- While Start is open: `color_hover` fill plus the 12x2 accent bar.

### Search button (112x32)

- Position: `y = (H - 48) + 8 = H - 40`, height 32. Fill
  `color_surface_alt`, 1 px `color_border`, `radius_lg` (12).
- 16x16 original magnifier glyph at `(x + 8, y + 8)` and the label `Search`
  (48 px wide) at `(x + 28, y + 8)`, both `color_text_muted`.
- Hover: fill `color_hover`, icon and label `color_text`. Pressed: fill
  `color_pressed`, icon and label `color_text`.
- Opens Start with the search field focused, or closes Start if it is open.

### Pinned app button (40x40)

- 24x24 original app glyph centred at `(x + 8, y + 8)`, `color_text`.
- Click behaviour:
  - Not running: same launch path as the Start pinned grid. The click closes
    any open flyout, then attempts to start `/disk/bin/<name>`. A failure
    adds a notification; it logs `app-launch name=<name> result=<code>`.
  - Running and not focused: request activation of its most recent window.
  - Running and focused: request minimize (hide) of that app's windows.
- Running indicator: 6x2 `color_accent` bar centred at `(x + 17, y + 34)`.
  When the app has the focused window, a 16x2 bar at `(x + 12, y + 34)`
  replaces it.

### Running app button (40x40, not pinned)

- 24x24 generic window glyph centred at `(x + 8, y + 8)`, `color_text`.
- Same activate/minimize click behaviour and running/focused indicator as a
  pinned button. Removed when the app has no windows left.
- If two or more windows belong to one app process, one button represents
  the process; activation focuses its most recent window, and minimize hides
  all of its windows.

### Quick Settings button (72x40, tray left)

- Three 16x16 original glyphs at `(x + 8, y + 12)`, `(x + 28, y + 12)` and
  `(x + 48, y + 12)`: network, sound and power/battery, all `color_text`.
  Glyph shapes differ by availability so state is not colour-only.
- Opens or closes Quick Settings (see
  [`quick-settings.md`](quick-settings.md)).
- While Quick Settings is open: `color_hover` fill plus the 12x2 accent bar.

### Clock button (64x40, tray right, right edge at `W - 8`)

- Shows UTC time as `HH:MM` in `color_text`, body scale, centred:
  text at `(x + 12, y + 12)`. No date on the taskbar.
- With no wall-clock source the text is `--:--`.
- Opens or closes the notification flyout (see
  [`notifications.md`](notifications.md)).
- While the notification flyout is open: `color_hover` fill plus the 12x2
  accent bar.
- The clock redraws at most once per minute, and only its own 64x40 area.

## Pointer and keyboard

- Pointer events use taskbar-local coordinates from the frameless surface.
- Hover changes damage only the old and new button rectangles.
- Pressing a taskbar button never changes app focus or window z-order.
- Keyboard reachability comes from Win tap (Start), Win+A (Quick Settings),
  Win+N (Notifications) and the controls inside the open flyouts. Taskbar
  focus rings are drawn if focus is moved to a taskbar button.

## Logs

- `FORGEFRAME: m4c shell taskbar shown w=<W> h=48` after the first full draw.
- `FORGEFRAME: m4c shell app-launch name=<name> result=<ok|code>` for launch
  attempts from taskbar buttons.
- `FORGEFRAME: m4c shell taskbar-run state=<running|focused|none> name=<name>`
  when a running/focused button state changes.
