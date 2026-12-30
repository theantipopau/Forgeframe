"""Shared layout helper for the desktop gates (M4J, M4L2 and DESKTOP).

Every rectangle is derived from the runtime layout log lines that the
compositor, shell and applications already print:

* ``FORGEFRAME: m4a compositor window-create owner=.. id=.. x=.. y=.. w=.. h=.. outer=WxH z=..``
* ``FORGEFRAME: m4f shell layout scale=.. screen=WxH taskbar-h=.. start=WxH@X,Y ..``
* ``FORGEFRAME: m4f files layout scale=.. window=WxH at=X,Y ..``
* the menu ``open kind=context x=.. y=..`` lines of the Files, Editor and
  Terminal apps.

Nothing here uses fixed screen coordinates, so the same helpers work at any
resolution and window size.
"""
from __future__ import annotations

import re
from dataclasses import dataclass, replace

WINDOW_CREATE_RE = re.compile(
    r"FORGEFRAME: m4a compositor window-create owner=(\d+) id=(\d+) "
    r"x=(-?\d+) y=(-?\d+) w=(\d+) h=(\d+) outer=(\d+)x(\d+) z=(\d+)"
)
SHELL_LAYOUT_RE = re.compile(
    r"FORGEFRAME: m4f shell layout scale=(\d+) screen=(\d+)x(\d+) taskbar-h=(\d+) "
    r"label-cap=(\d+) start=(\d+)x(\d+)@(-?\d+),(-?\d+) qs=(\d+)x(\d+) "
    r"notif=(\d+)x(\d+) clipped=(yes|no)"
)
FILES_LAYOUT_RE = re.compile(
    r"FORGEFRAME: m4f files layout scale=(\d+) window=(\d+)x(\d+) at=(-?\d+),(-?\d+)"
)


def pct(base: int, percent: int = 100) -> int:
    """Match user/src/ui/scale.rs px_at."""
    if base == 0:
        return 0
    if base < 0:
        return -((-base * percent + 50) // 100)
    return max(1, (base * percent + 50) // 100)


def tr(a: int, b: int) -> int:
    """Integer division that truncates toward zero, like Rust."""
    q = abs(a) // b
    return q if a >= 0 else -q


def center(rect: tuple[int, int, int, int]) -> tuple[int, int]:
    """Centre of an (x, y, w, h) rectangle."""
    x, y, w, h = rect
    return (x + w // 2, y + h // 2)


@dataclass(frozen=True)
class Window:
    """A compositor window from a ``window-create`` log line."""

    owner: int
    id: int
    x: int
    y: int
    w: int
    h: int
    outer_w: int
    outer_h: int
    z: int = 0

    @property
    def border(self) -> int:
        return (self.outer_w - self.w) // 2

    @property
    def title_h(self) -> int:
        return self.outer_h - self.h - 2 * self.border

    @property
    def client_x(self) -> int:
        return self.x + self.border

    @property
    def client_y(self) -> int:
        return self.y + self.border + self.title_h

    @property
    def right(self) -> int:
        return self.x + self.outer_w

    @property
    def bottom(self) -> int:
        return self.y + self.outer_h

    @property
    def title_y(self) -> int:
        return self.y + self.border + self.title_h // 2

    def client(self, lx: int, ly: int) -> tuple[int, int]:
        """Screen point of a client-local point."""
        return (self.client_x + lx, self.client_y + ly)

    def title(self, dx: int | None = None) -> tuple[int, int]:
        """A point on the title bar, away from the caption buttons."""
        if dx is None:
            dx = max(self.outer_w // 4, 1)
        return (self.x + dx, self.title_y)

    def button(self, slot: int) -> tuple[int, int]:
        """Centre of a caption button: 0 minimize, 1 maximize, 2 close."""
        b = self.border
        bw = self.title_h
        start = self.outer_w - b - 3 * bw
        return (self.x + start + slot * bw + bw // 2, self.title_y)

    @property
    def minimize(self) -> tuple[int, int]:
        return self.button(0)

    @property
    def maximize(self) -> tuple[int, int]:
        return self.button(1)

    @property
    def close(self) -> tuple[int, int]:
        return self.button(2)

    def moved(self, dx: int, dy: int) -> "Window":
        return replace(self, x=self.x + dx, y=self.y + dy)

    def inside_client(self, sx: int, sy: int) -> bool:
        return (
            self.client_x <= sx < self.client_x + self.w
            and self.client_y <= sy < self.client_y + self.h
        )

    def drag_to(self, nx: int, ny: int) -> "Window":
        return replace(self, x=nx, y=ny)


def windows(text: str, offset: int = 0) -> list[Window]:
    return [Window(*(int(g) for g in m.groups())) for m in WINDOW_CREATE_RE.finditer(text, offset)]


def last_window(text: str, offset: int = 0, owner: int | None = None, wid: int | None = None) -> Window:
    """Latest ``window-create`` line, optionally filtered by owner pid / id."""
    found = None
    for win in windows(text, offset):
        if owner is not None and win.owner != owner:
            continue
        if wid is not None and win.id != wid:
            continue
        found = win
    if found is None:
        raise LookupError(f"no window-create line (owner={owner} id={wid}) in log")
    return found


@dataclass(frozen=True)
class ShellLayout:
    """Shell layout from the ``m4f shell layout`` log line."""

    scale: int
    screen_w: int
    screen_h: int
    taskbar_h: int
    label_cap: int
    start_x: int
    start_y: int
    start_w: int
    start_h: int
    qs_w: int
    qs_h: int
    notif_w: int
    notif_h: int
    clipped: bool

    def p(self, value: int) -> int:
        return pct(value, self.scale)

    def start_cell(self, index: int) -> tuple[int, int]:
        """Centre of a Start pinned cell (Files 0, Terminal 1, Editor 2, ...)."""
        col, row = index % 3, index // 3
        x = self.start_x + self.p(20) + col * self.p(200) + self.p(192) // 2
        y = self.start_y + self.p(88) + row * self.p(84) + self.p(80) // 2
        return (x, y)

    def taskbar(self, run_n: int = 0) -> dict[str, tuple[int, int, int, int]]:
        """Taskbar button rectangles in screen coordinates for ``run_n``
        unpinned running groups (match user/src/shell.rs taskbar layout)."""
        p = self.p
        w, h = self.screen_w, self.screen_h
        pinned_w = 3 * p(40) + 2 * p(4)
        total = p(40) + p(8) + p(96) + p(8) + pinned_w
        if run_n > 0:
            total += p(8) + run_n * p(40) + (run_n - 1) * p(4)
        centered = tr(w - total, 2)
        limit = w - p(184) - p(8) - total
        start_x = limit if centered > limit else centered
        top = h - self.taskbar_h
        by = top + p(4)
        pin_x = start_x + p(40) + p(8) + p(96) + p(8)
        run_x = pin_x + pinned_w + p(8)
        clock_x = w - p(8) - p(64)
        notif_x = clock_x - p(4) - p(40)
        qs_x = notif_x - p(4) - p(64)
        rects = {
            "start": (start_x, by, p(40), p(40)),
            "search": (start_x + p(48), top + p(8), p(96), p(32)),
            "pin0": (pin_x, by, p(40), p(40)),
            "pin1": (pin_x + p(44), by, p(40), p(40)),
            "pin2": (pin_x + 2 * p(44), by, p(40), p(40)),
            "clock": (clock_x, by, p(64), p(40)),
            "notif": (notif_x, by, p(40), p(40)),
            "qs": (qs_x, by, p(64), p(40)),
        }
        for index in range(max(0, min(run_n, 4))):
            rects[f"run{index}"] = (run_x + index * p(44), by, p(40), p(40))
        return rects


def shell_layout(text: str) -> ShellLayout:
    match = None
    for match in SHELL_LAYOUT_RE.finditer(text):
        pass
    if match is None:
        raise LookupError("shell layout line not found in log")
    g = [int(v) for v in match.groups()[:13]]
    return ShellLayout(
        scale=g[0],
        screen_w=g[1],
        screen_h=g[2],
        taskbar_h=g[3],
        label_cap=g[4],
        start_w=g[5],
        start_h=g[6],
        start_x=g[7],
        start_y=g[8],
        qs_w=g[9],
        qs_h=g[10],
        notif_w=g[11],
        notif_h=g[12],
        clipped=match.group(14) == "yes",
    )


class FilesGeom:
    """Files window controls in screen coordinates (user/src/m4c_files.rs)."""

    ROW_H = 24

    def __init__(self, win: Window, percent: int = 100):
        self.win = win
        self.percent = percent
        self.ox = win.client_x
        self.oy = win.client_y
        self.w = win.w
        self.h = win.h
        self.base_w = pct(512, percent)
        self.extra = max(self.w - self.base_w, 0)

    @classmethod
    def from_log(cls, text: str) -> "FilesGeom":
        match = None
        for match in FILES_LAYOUT_RE.finditer(text):
            pass
        if match is None:
            raise LookupError("files layout line not found in log")
        scale, w, h, at_x, at_y = (int(v) for v in match.groups())
        border = pct(2, scale)
        title = pct(32, scale)
        win = Window(
            owner=0,
            id=0,
            x=at_x,
            y=at_y,
            w=w,
            h=h,
            outer_w=w + 2 * border,
            outer_h=h + 2 * border + title,
        )
        return cls(win, scale)

    def sc(self, value: int) -> int:
        return pct(value, self.percent)

    def at(self, lx: int, ly: int) -> tuple[int, int]:
        """Screen point of a client-local point."""
        return (self.ox + self.sc(lx), self.oy + self.sc(ly))

    def action(self, bx: int, by: int, bw: int, bh: int) -> tuple[int, int]:
        x = self.sc(bx) + (self.extra * self.sc(bx)) // self.base_w
        w = max(self.sc(bw) + (self.extra * self.sc(bw)) // self.base_w, self.sc(16))
        return (self.ox + x + w // 2, self.oy + self.sc(by) + self.sc(bh) // 2)

    @property
    def row_x(self) -> int:
        return self.ox + self.sc(150)

    @property
    def row_y0(self) -> int:
        return self.oy + self.sc(110)

    @property
    def row_h(self) -> int:
        return self.sc(self.ROW_H)

    def row(self, index: int) -> tuple[int, int]:
        return (self.row_x, self.row_y0 + index * self.row_h)

    back = property(lambda self: self.at(22, 21))
    forward = property(lambda self: self.at(54, 21))
    up = property(lambda self: self.at(90, 21))
    search = property(lambda self: self.at(430, 21))
    crumb = property(lambda self: self.at(230, 21))
    new_folder = property(lambda self: self.action(8, 40, 52, 26))
    paste = property(lambda self: self.action(182, 40, 62, 26))
    copy = property(lambda self: self.action(126, 40, 54, 26))
    rename = property(lambda self: self.action(246, 40, 70, 26))
    delete = property(lambda self: self.action(318, 40, 70, 26))
    disk_side = property(lambda self: self.at(60, 119))
    ram_side = property(lambda self: self.at(60, 153))
    recycle_side = property(lambda self: self.at(60, 187))
    confirm = property(lambda self: self.at(244, 240))
    cancel = property(lambda self: self.at(352, 240))
    rename_field = property(lambda self: self.at(250, 190))


class EditorGeom:
    """Editor click points in screen coordinates (user/src/editor.rs)."""

    ROW_H = 24
    FILE_ITEMS = {"New": (20, 41), "Open": (20, 67), "Save": (20, 93), "Save As": (20, 119)}

    def __init__(self, win: Window, percent: int = 100):
        self.win = win
        self.percent = percent
        self.ex = win.client_x
        self.ey = win.client_y

    def sc(self, value: int) -> int:
        return pct(value, self.percent)

    def pt(self, lx: int, ly: int) -> tuple[int, int]:
        return (self.ex + self.sc(lx), self.ey + self.sc(ly))

    def cell(self, col: int, row: int) -> tuple[int, int]:
        """Text cell centre; glyph cells are fixed 8x16 px."""
        return (self.ex + 8 + col * 8 + 4, self.ey + 34 + row * 16 + 8)

    file_btn = property(lambda self: self.pt(26, 14))
    edit_btn = property(lambda self: self.pt(74, 14))
    wrap_btn = property(lambda self: self.pt(144, 14))
    prompt_save = property(lambda self: self.pt(239, 288))
    prompt_discard = property(lambda self: self.pt(367, 288))
    prompt_cancel = property(lambda self: self.pt(488, 288))
    picker_row_x = property(lambda self: self.ex + self.sc(300))
    picker_row_y0 = property(lambda self: self.ey + self.sc(148))
    picker_field = property(lambda self: self.pt(360, 356))
    picker_primary = property(lambda self: self.pt(586, 412))
    picker_cancel = property(lambda self: self.pt(482, 412))

    def file_item(self, name: str) -> tuple[int, int]:
        return self.pt(*self.FILE_ITEMS[name])

    def picker_row(self, index: int) -> tuple[int, int]:
        return (self.picker_row_x, self.picker_row_y0 + index * self.sc(self.ROW_H))


class TerminalGeom:
    """Terminal click points in screen coordinates (user/src/terminal.rs)."""

    def __init__(self, win: Window, percent: int = 100):
        self.win = win
        self.percent = percent
        self.ex = win.client_x
        self.ey = win.client_y

    def at(self, lx: int, ly: int) -> tuple[int, int]:
        return (self.ex + lx, self.ey + ly)

    def cell(self, col: int, row: int) -> tuple[int, int]:
        """Terminal glyph cell centre; cells are fixed 8x16 px."""
        return (self.ex + 8 + col * 8 + 4, self.ey + 8 + row * 16 + 8)


class SettingsGeom:
    """Settings click points in screen coordinates (user/src/m4k_settings.rs)."""

    THEMES = {"dark": (138, 58), "light": (230, 58), "high-contrast": (340, 58)}

    def __init__(self, win: Window, percent: int = 100):
        self.win = win
        self.percent = percent
        self.cx = win.client_x + max((win.w - pct(600, percent)) // 2, 0)
        self.cy = win.client_y + max((win.h - pct(480, percent)) // 2, 0)

    def theme(self, name: str) -> tuple[int, int]:
        lx, ly = self.THEMES[name]
        return (self.cx + pct(lx, self.percent), self.cy + pct(ly, self.percent))


MENU_OPEN_RE = re.compile(r"menu open kind=context\b[^\n]*?x=(-?\d+) y=(-?\d+)")


def menu_open(text: str, needle: str, offset: int = 0) -> tuple[int, int]:
    """Client-local (x, y) of the latest context-menu open line after ``needle``.

    ``text[offset:]`` is scanned for lines that contain ``needle`` and
    ``menu open kind=context``; returns the logged click point.
    """
    pos = text.find(needle, offset)
    if pos < 0:
        raise LookupError(f"menu open marker not found: {needle!r}")
    line_end = text.find("\n", pos)
    line = text[pos : line_end if line_end >= 0 else len(text)]
    match = MENU_OPEN_RE.search(line)
    if match is None:
        raise LookupError(f"no menu open x=/y= in line: {line!r}")
    return (int(match.group(1)), int(match.group(2)))


def context_menu_rect(
    win: Window,
    open_x: int,
    open_y: int,
    width: int,
    row_h: int,
    count: int,
    percent: int = 100,
) -> tuple[int, int, int, int]:
    """Screen rectangle of a context menu opened at client-local (open_x, open_y).

    Matches ``ContextMenu::open_at`` in user/src/ui/widgets.rs.
    """
    w = max(1, min(pct(width, percent), win.w))
    h = max(1, min(count * pct(row_h, percent), win.h))
    mx = open_x
    my = open_y
    if mx + w > win.w:
        mx = win.w - w
    if my + h > win.h:
        my = win.h - h
    mx = max(mx, 0)
    my = max(my, 0)
    return (win.client_x + mx, win.client_y + my, w, h)
