# M4C notification flyout specification

Status: **Specification** for M4C. Shared rules are in
[`shell.md`](shell.md); tokens are in [`tokens.md`](tokens.md). Dimensions
are logical pixels at 100%. `W` and `H` are the screen size.

## Surface and layout

- Flyout surface 384x480 (height capped at `H - 72`), fill `color_surface`,
  1 px `color_border`, clipped to `radius_lg` (12) by the compositor.
- Position: `x = W - 8 - 384`, bottom edge 8 px above the taskbar:
  `y = H - 56 - 480`. On 1280x800 that is (888, 264); on 800x600 it is
  (408, 64).
- Inner padding 16 on all sides. Sections from top to bottom: clock and date,
  calendar, notifications.

## Clock and date

- Time `HH:MM` in UTC, `font_scale_heading` (16x32 cell, 80 px wide) at
  `(x + 16, y + 16)`, `color_text`.
- Date below at `(x + 16, y + 56)`, body scale, `color_text_muted`, formatted
  `Thu 17 Dec 2026` (three-letter weekday, day, three-letter month, four-digit
  year).
- With no wall-clock source: time `--:--` and date `Date unavailable`.
- 1 px `color_border` divider from `(x + 16, y + 80)` to `(x + 368, y + 80)`.

## Calendar

- Shown only when the date is available. Month header `December 2026` at
  `(x + 16, y + 92)`, body scale, `color_text`.
- Calendar area starts at `(x + 24, y + 112)` and is 7 columns wide, 48 px
  per column (336 px total, ending at `x + 360`). Week starts on Monday.
- Weekday header row at `y + 112`: `Mo Tu We Th Fr Sa Su`, body scale,
  `color_text_muted`, each two-letter label centred in its 48 px column.
- Up to six week rows starting at `y + 132`, each 18 px high. Day numbers are
  body scale, centred in their column, 2 px below the row top. Days inside
  the month use `color_text`; blank cells outside the month draw nothing.
- Today is marked with a `color_selection` 20x16 fill behind the number,
  centred in its column, with the number in `color_selection_text`. No other
  day is highlighted.
- With no wall-clock source: skip the header, weekday row and grid, and show
  `Calendar unavailable` at `(x + 16, y + 92)` in `color_text_muted`.
- 1 px `color_border` divider from `(x + 16, y + 252)` to
  `(x + 368, y + 252)`.

## Notifications

- Header: `Notifications` at `(x + 16, y + 264)`, body scale, `color_text`.
- `Clear all` button, shown only when at least one notification exists:
  88x24 at `(x + 280, y + 260)`, fill `color_button`, `radius_sm`, 1 px
  `color_border`, text `Clear all` (72 px wide) at `(x + 288, y + 264)` in
  `color_button_text`. Hover fill `color_hover`; pressed fill
  `color_pressed`; focus ring 2 px `color_focus` inside the button.
- List rows start at `y + 292`: 352x40 at `x + 16`, 4 px gap, four visible
  rows (area 172 px high, ending at `y + 464`; bottom padding 16).
- Row: fill `color_list_bg`, 1 px `color_border`, `radius_sm`. Title at
  `(row_x + 8, row_y + 4)` in `color_text`; body at `(row_x + 8, row_y + 20)`
  in `color_text_muted`; body scale, clipped to the row. Hover fill
  `color_hover`; pressed fill `color_pressed`; keyboard focus ring 2 px
  `color_focus` inside the row. Hover, pressed and focus keep title and body
  colours.
- Empty state when there are no notifications: `No notifications` in
  `color_text_muted` at `(x + 24, y + 296)`. No rows and no `Clear all`.
- Store rules:
  - At most 8 notifications; newest first. Adding a ninth drops the oldest.
  - Title is 1..32 printable ASCII bytes; body is 1..80 printable ASCII
    bytes. Rows display the title and body clipped to the row width (42
    characters fit on one line).
  - M4C notification sources are shell events only: a failed app launch adds
    title `<App label>` and body `Not installed yet` for spawn error `-5` or
    `Could not start (code <code>)` otherwise. There is no toast banner and no
    app-to-shell notification protocol in M4C.
- Interactions:
  - Clicking a row, or Enter/Space on the focused row, removes that
    notification. Later notifications move up; `count` decreases; log
    `FORGEFRAME: m4c shell notification-dismiss count=<n>`.
  - `Clear all` removes all notifications; log
    `FORGEFRAME: m4c shell notifications-clear count=0`.
  - If more than four notifications exist, the pointer wheel scrolls the list
    by one row (clamped to `0..count - 4`), and moving keyboard focus past
    the visible edge scrolls by one row to keep the focused row visible. The
    focused row is always visible.
  - Dismissing or clearing damages only the list area and header button.
  - Closing the flyout keeps stored notifications. Reopening shows them with
    scroll at the top.

## Input and focus

- Opens from the taskbar clock button or Win+N; a second trigger or Win+N
  closes it. Opening Start or Quick Settings closes it with reason `switch`.
  Escape, an outside press and Win+D close it.
- On open, focus goes to the first notification row when any exist, otherwise
  no control has focus and Escape, clock or outside press close the flyout.
  Tab and Shift+Tab move through notification rows and `Clear all` and wrap.
  Up and Down move between rows; Up from the first row goes to no focus change
  (clamped).
- Pointer events use flyout-local coordinates; clicking the clock/date,
  calendar or empty space does nothing and does not close the panel.
- The calendar is read-only in M4C. There is no month navigation, no
  notification badge, no sound and no toast.

## Logs

- `FORGEFRAME: m4c shell panel-open name=notifications trigger=<clock|key>`
- `FORGEFRAME: m4c shell panel-close name=notifications reason=<button|escape|outside|switch|shortcut>`
- `FORGEFRAME: m4c shell notification-add count=<n>`
- `FORGEFRAME: m4c shell notification-dismiss count=<n>`
- `FORGEFRAME: m4c shell notifications-clear count=0`
