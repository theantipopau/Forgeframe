# M4C taskbar specification

Status: **Specification** for M4C; network tray icon and tooltip updated in
M4L-3. Shared rules, metrics, close reasons and log formats are in
[`shell.md`](shell.md); tokens are in [`tokens.md`](tokens.md). Dimensions are
logical pixels at 100%. `W` and `H` are the screen size.

## Windows 11 reference behaviour

Windows 11 shows a network icon in the tray that changes shape for connected,
disconnected (slash) and connected-without-address states, and hovering the
Quick Settings area shows the network name and address in a tooltip.
Forgeframe follows those state shapes in its own geometric icon style, for
Ethernet only, and uses the tooltip above the tray Quick Settings button.

## Surface and layout

- One frameless shell surface at `(0, H - 48)`, size `W x 48`. Square corners
  (radius 0). Fill `color_surface`; the top row (1 px) is `color_border`.
- The taskbar is always visible on the desktop profile, including while
  Win+D shows the desktop and while a flyout is open.
- No labels are drawn on taskbar buttons. Icons are original Forgeframe
  geometric glyphs built from rectangles and clipped to their icon box. Do
  not copy or trace any Microsoft icon.

The 40 px content band is centred vertically (`y = H - 44` to `H - 4`).

- **Centre group**, centred on `W`: Start button, 8 px gap, Search button,
  8 px gap, pinned app buttons, 8 px gap, running app buttons. Buttons in an
  app group have 4 px gaps. The group is recomputed and redrawn when a
  running app appears or exits.
- **Pinned taskbar apps**, in order: Files, Terminal, Settings (M4K). They are
  taskbar slots 0..2 mapped to Start pinned apps 0, 1 and 5.
- **Running app buttons** follow the pinned buttons, one per running app
  process, in launch order. They show a generic 24x24 original window glyph.
  Apps already shown as a pinned button do not get a second button.
- **Tray**, right-aligned with an 8 px right margin, left to right: Quick
  Settings button (64x40), 4 px gap, notifications button (40x40), 4 px gap,
  clock button (64x40).
- With 3 pinned apps and up to 4 running apps the centre group is at most
  460 px wide. It is centred, but clamped so it keeps an 8 px gap before the
  tray: at 800x600 with four running apps the group starts at x=148 and ends
  at x=608, the tray starts at x=616; at 1280x800 the group is centred and the
  gap is larger.

All taskbar buttons share the interaction rules in [`shell.md`](shell.md):
hover `color_hover` with `radius_md`, pressed `color_pressed`, activation on
button up inside, focus ring `color_focus` inside the bounds, and a 12x2
`color_accent` open-state bar 4 px above the bottom inside the button. Icons
and text stay `color_text` on hover and press (at least 5.3:1 contrast in
every theme).

## Controls

### Start button (40x40, centre group start)

- 16x16 original Forgeframe Start glyph (bold frame corner with ember diamond;
  see [`icons.md`](icons.md)) centred at `(x + 12, y + 12)`. The glyph is drawn
  in `color_accent` in dark and light themes (the Start mark accent tint) and
  in `color_text` in high contrast, which ignores the accent choice.
- Opens or closes Start. While Start is open: `color_hover` fill plus the
  12x2 accent bar.

### Search button (96x32, `y = H - 40`)

- Fill `color_surface_alt`, 1 px `color_border`, `radius_lg` (12).
- 16x16 original magnifier glyph at `(x + 8, y + 8)` and `Search` label at
  `(x + 32, y + 8)`, both `color_text_muted`. Hover: fill `color_hover`, icon
  and label `color_text`. Pressed: fill `color_pressed`, icon and label
  `color_text`.
- Opens Start with the search field focused, or closes Start if it is open.

### Pinned app button (40x40)

- 24x24 original app glyph centred at `(x + 8, y + 8)` in `color_text`.
- Not running: closes any open flyout (Start uses reason `launch`, panels use
  `taskbar`) and runs the same launch path as the Start pinned grid for
  `/disk/bin/<name>`. A failure adds a notification and logs `app-launch`.
- Running and not focused: request activation of its most recent window.
  Running and focused: request minimize (hide) of that app's windows.
- Running indicator: 6x2 `color_accent` bar centred at `(x + 17, y + 34)`;
  when the app has the focused window a 16x2 bar at `(x + 12, y + 34)`
  replaces it.

### Running app button (40x40, not pinned)

- 24x24 generic window glyph centred at `(x + 8, y + 8)` in `color_text`.
- Same activate/minimize click behaviour and indicators as a pinned button.
  Removed when the app has no windows left.
- One button represents one app process with two or more windows: activation
  focuses its most recent window; minimize hides all of its windows.

### Quick Settings button (64x40, tray left)

- Three 16x16 original glyphs at `(x + 4, y + 12)`, `(x + 24, y + 12)` and
  `(x + 44, y + 12)`: network, sound and power/battery, all `color_text`.
  Glyph shapes differ by availability so state is not colour-only.
- Network glyph (M4L-3) uses the state: `network` when connected,
  `network-off` (slash) when there is no link, `network-no-ip` (warning mark)
  when the link is up without an IPv4 address. The network glyph never draws
  the generic disabled slash; sound and power still do.
- Hovering the tray Quick Settings button for any pointer move shows a hidden
  frameless tooltip surface above the tray (160x44 at 100%, bottom-right at
  `(W - 8, H - 56)`), with `Ethernet` on the first line and the IPv4 address,
  `No link` or `No IP` on the second. It hides on pointer leave, button press,
  flyout open or Escape. It is a shell surface, outside Alt+Tab and focus.
- Opens or closes Quick Settings. While Quick Settings is open:
  `color_hover` fill plus the 12x2 accent bar.

### Notifications button (40x40, tray middle)

- 16x16 original bell glyph centred at `(x + 12, y + 12)` in `color_text`.
- Opens or closes the notification flyout from the tray (in addition to the
  clock button and Win+N). While the notification flyout is open:
  `color_hover` fill plus the 12x2 accent bar.

### Clock button (64x40, tray right, right edge at `W - 8`)

- Shows UTC time as `HH:MM` in `color_text`, body scale, at `(x + 12, y + 12)`.
  No date on the taskbar. The clock shows local time from the CMOS RTC plus the
fixed boot-configured time-zone offset; if the RTC is rejected the kernel falls
back to the fixed start time 2026-12-17 00:00:00 UTC and logs the fallback.
- Opens or closes the notification flyout. While the notification flyout is
  open: `color_hover` fill plus the 12x2 accent bar.
- The clock redraws at most once per minute, and only its own 64x40 area.

## Pointer and keyboard

- Pointer events use taskbar-local coordinates from the frameless surface.
  Hover damages only the old and new button rectangles.
- Pressing a taskbar button never changes app focus or window z-order.
- Keyboard reachability comes from Win tap (Start), Win+A (Quick Settings),
  Win+N (Notifications) and the controls inside the open flyouts. Taskbar
  focus rings are drawn if focus moves to a taskbar button.

## Logs

The shell emits the shared lines in [`shell.md`](shell.md): `taskbar shown`,
`taskbar-run`, `start-open`/`start-close`, `panel-open`/`panel-close` and
`app-launch` for taskbar launch attempts.
