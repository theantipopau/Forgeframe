# M4C notification flyout specification

Status: **Specification** for M4C. Shared rules, metrics, open and close
reasons and log formats are in [`shell.md`](shell.md); tokens are in
[`tokens.md`](tokens.md). Dimensions are logical pixels at 100% display scale.
`W` and `H` are the screen size.

## Surface and layout

- Flyout surface 384 wide, height `h = min(480, H - 64)`, fill
  `color_surface`, 1 px `color_border`, clipped to `radius_lg` (12) by the
  compositor.
- Position: `x = W - 8 - 384`, `y = H - 56 - h`. With the full 480 height that
  is (888, 264) on 1280x800 and (408, 64) on 800x600. On screens shorter than
  544 px the content is clipped to the capped height.
- Inner padding 16 on all sides. Sections from top to bottom: clock and date,
  calendar, notifications.
- Opens from the tray notifications button, the taskbar clock button or
  Win+N; closes for the reasons in [`shell.md`](shell.md).

## Clock and date

- Time `HH:MM` in local time (fixed boot-configured offset), `font_scale_heading` (16x32 cell, 80 px wide) at
  `(x + 16, y + 16)`, `color_text`.
- Date below at `(x + 16, y + 56)`, body scale, `color_text_muted`, formatted
  `Thu 17 Dec 2026` (three-letter weekday, day, three-letter month, four-digit
  year).
- With a rejected RTC the kernel falls back to the fixed start time; the
  notification header shows that fixed local time and date rather than a fake
  clock.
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
- With a rejected RTC the kernel uses the fixed fallback start time, so the
  header, weekday row and grid show that documented fixed local time and date.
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
- Dismissal and focus:
  - Clicking a row, or Enter/Space on the focused row, removes that
    notification, shifts later rows up and decreases `count`. Focus moves to
    the row now at the same index (the next newer notification), or to the
    previous row when the last row was removed. When the list becomes empty,
    focus is cleared (no control); the empty state shows and the flyout still
    closes with Escape, the clock, the tray button or an outside press.
  - `Clear all` removes all notifications, shows the empty state, removes the
    button and clears focus. Focusing `Clear all` via keyboard and pressing
    Enter or Space does the same.
  - If more than four notifications exist, the pointer wheel scrolls the list
    by one row (clamped to `0..count - 4`), and moving focus to a row outside
    the visible window scrolls by one row to keep it visible. The focused row
    is always visible. After a removal, scroll clamps to the new maximum.
  - Dismissing or clearing damages only the list area and header button.
  - Closing the flyout keeps stored notifications. Reopening shows them with
    scroll at the top.

## Input and focus

- On open, focus goes to the first notification row when any exist, otherwise
  no control has focus and Escape, clock, tray button or outside press close
  the flyout.
- The arrow and Tab order is the rows in order followed by `Clear all` when it
  is visible. Down and Tab move forward and wrap to the first row after
  `Clear all`; Up and Shift+Tab move back and wrap from the first row to
  `Clear all`. Enter and Space activate the focused row or `Clear all`.
- Pointer events use flyout-local coordinates; clicking the clock/date,
  calendar or empty space does nothing and does not close the panel.
- The calendar is read-only in M4C. There is no month navigation, no
  notification badge, no sound and no toast.

## Logs

Notifications use the shared lines in [`shell.md`](shell.md): `panel-open name=notifications`,
`panel-close name=notifications`, `notification-add`, `notification-dismiss`
and `notifications-clear`.
