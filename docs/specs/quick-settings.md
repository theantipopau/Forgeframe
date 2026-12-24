# M4C Quick Settings specification

Status: **Specification** for M4C; network tile updated in M4L-3. Shared rules,
metrics, open and close reasons and log formats are in [`shell.md`](shell.md);
tokens are in [`tokens.md`](tokens.md). Dimensions are logical pixels at 100%
display scale. `W` and `H` are the screen size.

## Windows 11 reference behaviour

Windows 11 Quick Settings has a network tile that names the current Ethernet
or Wi-Fi connection and shows its address, with a state icon when there is no
link or no address. On a wired PC it is display-only (no Wi-Fi list).
Forgeframe follows that with an Ethernet-only status tile and no toggling,
matching its display-only network scope.

## Surface and layout

- Flyout surface 384x196, fill `color_surface`, 1 px `color_border`, clipped
  to `radius_lg` (12) by the compositor.
- Position `x = W - 8 - 384`, `y = H - 56 - 196`: (888, 548) on 1280x800 and
  (408, 348) on 800x600.
- Inner padding 16. Title `Quick Settings` in `color_text`, body scale, at
  `(x + 16, y + 16)`, height 16.
- Settings link button (M4K): `(x + 280, y + 8)`, 88x24, `radius_md`, fill
  `color_button` (hover `color_hover`, pressed `color_pressed`), 1 px
  `color_border`, centred label `Settings` in `color_button_text`, focus ring
  in `color_focus`. Activating it by click, Enter or Space closes Quick
  Settings with reason `link` and launches `/disk/bin/settings` through the
  Settings taskbar pin path (`app-launch name=Settings`).
- Tile grid starts at `(x + 16, y + 44)`: two columns and two rows, tile size
  172x64, column and row gap 8. Column 0 is at `x + 16`, column 1 at
  `x + 196`; row 0 is at `y + 44`, row 1 at `y + 116`. The grid ends at
  `y + 180`; bottom padding is 16.
- Opens from the tray Quick Settings button or Win+A; closes for the reasons
  in [`shell.md`](shell.md).

## Tiles

| Position | Label | Kind | Behaviour |
| --- | --- | --- | --- |
| Row 0, col 0 | `Ethernet` | Status | Display-only (M4L-3): state icon, connection name `Ethernet` and IPv4 address; `No link` or `No IP` text when unavailable |
| Row 0, col 1 | `Sound` | Toggle | On/Muted when an audio capability exists; disabled `Unavailable` otherwise |
| Row 1, col 0 | `Power` | Status | Shows `AC power` or `Battery <n>%` when power information exists; `Unavailable` otherwise |
| Row 1, col 1 | `Do Not Disturb` | Toggle | Functional Off/On toggle, initial Off |

- Each tile draws a 24x24 original geometric glyph at `(tile_x + 12,
  tile_y + 12)`, a label at `(tile_x + 44, tile_y + 12)` and a status line at
  `(tile_x + 44, tile_y + 32)`, both body scale. Label and status text are at
  most 14 ASCII characters (`Do Not Disturb` is 14 and fits).
- Toggle states:
  - **Off:** fill `color_button`; glyph, label and status (`Off`) in
    `color_button_text`.
  - **On:** fill `color_accent`; glyph, label and status (`On`) in
    `color_accent_text`.
  - **Disabled / unavailable:** fill `color_disabled`; glyph, label and
    status (`Unavailable`) in `color_text_muted`. The tile ignores hover,
    press and activation and is skipped by keyboard focus.
- Status tiles (`Ethernet` and `Power`): fill `color_list_bg`, 1 px
  `color_border`. With information, label and status are
  `color_button_text`; without information the status is `Unavailable` in
  `color_text_muted` (network uses `No link` or `No IP`). Status tiles are not
  focusable and do nothing on click. The network glyph reflects the state:
  `network` connected, `network-off` no link, `network-no-ip` no IP address.
- Enabled toggle feedback: hover draws a 2 px inset border in `color_text`
  (fill unchanged); pressed fills `color_pressed` and draws glyph, label and
  status in `color_button_text`; focus draws the 2 px `color_focus` ring
  inside the tile on top of any hover or pressed fill.
- Toggling changes state immediately, damages only the tile rectangle and
  logs `quick-toggle name=<dnd|network|sound> on=<0|1>`. There is no
  animation.
- Network is a read-only status tile in M4L-3: it reads sysinfo fields 30..39
  and `net_info` (syscall 38) when the shell starts and on Quick Settings open,
  and refreshes while the link is up without an address (bounded retry, 25
  ticks apart). No Wi-Fi or network toggle exists. Sound and Power render
  `Unavailable` and cannot be toggled because no audio device or battery driver
  exists. Do Not Disturb is always enabled and is the control the gate toggles.

## Input and focus

- On open, keyboard focus goes to the first enabled, interactive tile in
  visual order. With the M4C capability set that is `Do Not Disturb`. When all
  four tiles are interactive the order is Network, Sound, Do Not Disturb
  (Power is skipped).
- Tab and Shift+Tab move between interactive tiles and wrap. Arrow Left/Up
  moves to the previous interactive tile and Right/Down to the next, clamped
  at the ends of the visual order. Enter and Space toggle the focused tile.
  With M4K, Tab, Shift+Tab and the arrow keys switch focus between `Do Not
  Disturb` and the header `Settings` link; Enter and Space activate whichever
  has focus (toggle DND or close with `link` and launch Settings).
- Pointer hover and click use tile-local hit testing. Releasing outside the
  pressed tile cancels the press. Clicking the title, padding or the Power
  tile does nothing and does not close the panel.
- Only changed tiles are damaged on hover, press, focus or toggle.

## Logs

Quick Settings uses the shared lines in [`shell.md`](shell.md): `panel-open name=quick-settings`,
`panel-close name=quick-settings` and `quick-toggle`. Opening Quick Settings
also logs `network-tile name=Ethernet state=<connected|no-link|no-ip>
address=<ip|none>`. State changes log `network state=<state> link=<0|1>
config=<name> ip=<ip|none> netmask=<ip> gateway=<ip> dns=<ip> name=Ethernet
sysinfo=<bytes> net-info=<ret>`; the tooltip logs `network-tooltip show
state=<state> name=Ethernet address=<ip|none>` and `network-tooltip hide
reason=<button|leave|panel|escape>`.
