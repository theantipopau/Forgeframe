//! Bounds-checked software renderer for a client-owned 32-bit shared buffer.
//!
//! Colours are `0x00RRGGBB`, matching the compositor's window buffer format.
//! Every write checks the active clip rectangle and the backing slice length,
//! so a bad coordinate or a short buffer can never write out of bounds.

pub type Color = u32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

impl Rect {
    pub const EMPTY: Self = Self {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    };

    pub const fn new(x: i64, y: i64, w: i64, h: i64) -> Self {
        Self { x, y, w, h }
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn right(&self) -> i64 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(&self) -> i64 {
        self.y.saturating_add(self.h)
    }

    pub fn contains(&self, x: i64, y: i64) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn intersect(&self, other: Rect) -> Rect {
        if self.is_empty() || other.is_empty() {
            return Rect::EMPTY;
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            Rect::EMPTY
        } else {
            Rect::new(x0, y0, x1 - x0, y1 - y0)
        }
    }

    pub fn union(&self, other: Rect) -> Rect {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return *self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

pub fn inside_rounded(lx: i64, ly: i64, w: i64, h: i64, radius: i64) -> bool {
    if lx < 0 || ly < 0 || lx >= w || ly >= h {
        return false;
    }
    let r = radius.max(0).min(w / 2).min(h / 2);
    if r <= 0 {
        return true;
    }
    let cx = if lx < r {
        r - 1 - lx
    } else if lx >= w - r {
        lx - (w - r)
    } else {
        0
    };
    let cy = if ly < r {
        r - 1 - ly
    } else if ly >= h - r {
        ly - (h - r)
    } else {
        0
    };
    if cx == 0 || cy == 0 {
        return true;
    }
    let dx = cx;
    let dy = cy;
    dx * dx + dy * dy <= r * r
}

pub struct Canvas<'a> {
    pixels: &'a mut [u32],
    width: i64,
    height: i64,
    clip: Rect,
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u32], width: i64, height: i64) -> Self {
        let w = width.max(0);
        let h = height.max(0);
        Self {
            pixels,
            width: w,
            height: h,
            clip: Rect::new(0, 0, w, h),
        }
    }

    pub fn width(&self) -> i64 {
        self.width
    }

    pub fn height(&self) -> i64 {
        self.height
    }

    pub fn clip(&self) -> Rect {
        self.clip
    }

    pub fn set_clip(&mut self, rect: Rect) {
        self.clip = rect.intersect(Rect::new(0, 0, self.width, self.height));
    }

    pub fn reset_clip(&mut self) {
        self.clip = Rect::new(0, 0, self.width, self.height);
    }

    /// Read one pixel if it is inside the clip and the backing buffer.
    pub fn pixel_at(&self, x: i64, y: i64) -> Option<Color> {
        if x < self.clip.x
            || y < self.clip.y
            || x >= self.clip.right()
            || y >= self.clip.bottom()
            || x < 0
            || y < 0
            || x >= self.width
            || y >= self.height
        {
            return None;
        }
        let index = (y as usize)
            .checked_mul(self.width as usize)?
            .checked_add(x as usize)?;
        self.pixels.get(index).copied()
    }

    /// Write one pixel if it is inside the clip and the backing buffer.
    pub fn pixel(&mut self, x: i64, y: i64, color: Color) {
        if x < self.clip.x
            || y < self.clip.y
            || x >= self.clip.right()
            || y >= self.clip.bottom()
            || x < 0
            || y < 0
            || x >= self.width
            || y >= self.height
        {
            return;
        }
        let index = (y as usize)
            .saturating_mul(self.width as usize)
            .saturating_add(x as usize);
        if let Some(slot) = self.pixels.get_mut(index) {
            *slot = color;
        }
    }

    pub fn fill_rect(&mut self, x: i64, y: i64, w: i64, h: i64, color: Color) {
        if w <= 0 || h <= 0 {
            return;
        }
        let area = Rect::new(x, y, w, h).intersect(self.clip);
        if area.is_empty() {
            return;
        }
        let width = self.width as usize;
        let mut py = area.y;
        while py < area.bottom() {
            let row = (py as usize).saturating_mul(width);
            let mut px = area.x;
            while px < area.right() {
                let index = row.saturating_add(px as usize);
                if let Some(slot) = self.pixels.get_mut(index) {
                    *slot = color;
                }
                px += 1;
            }
            py += 1;
        }
    }

    pub fn fill_rounded_rect(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        color: Color,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let area = Rect::new(x, y, w, h).intersect(self.clip);
        if area.is_empty() {
            return;
        }
        let mut py = area.y;
        while py < area.bottom() {
            let mut px = area.x;
            while px < area.right() {
                if inside_rounded(px - x, py - y, w, h, radius) {
                    self.pixel(px, py, color);
                }
                px += 1;
            }
            py += 1;
        }
    }

    /// One-pixel rectangular border, drawn inside the rectangle bounds.
    pub fn stroke_rect(&mut self, x: i64, y: i64, w: i64, h: i64, color: Color) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, color);
        if h > 1 {
            self.fill_rect(x, y + h - 1, w, 1, color);
        }
        if h > 2 {
            self.fill_rect(x, y + 1, 1, h - 2, color);
            if w > 1 {
                self.fill_rect(x + w - 1, y + 1, 1, h - 2, color);
            }
        }
    }

    /// One-pixel rounded border, drawn inside the rectangle bounds.
    pub fn stroke_rounded_rect(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        color: Color,
    ) {
        if w <= 0 || h <= 0 {
            return;
        }
        let area = Rect::new(x, y, w, h).intersect(self.clip);
        if area.is_empty() {
            return;
        }
        let mut py = area.y;
        while py < area.bottom() {
            let mut px = area.x;
            while px < area.right() {
                let lx = px - x;
                let ly = py - y;
                if inside_rounded(lx, ly, w, h, radius)
                    && !inside_rounded(lx - 1, ly - 1, w - 2, h - 2, (radius - 1).max(0))
                {
                    self.pixel(px, py, color);
                }
                px += 1;
            }
            py += 1;
        }
    }

    /// Copy a clipped rectangle from a source pixel slice. Source and
    /// destination bounds are both checked for every pixel.
    pub fn blit(
        &mut self,
        src: &[u32],
        src_w: i64,
        src_h: i64,
        sx: i64,
        sy: i64,
        dx: i64,
        dy: i64,
        w: i64,
        h: i64,
    ) {
        if w <= 0 || h <= 0 || src_w <= 0 || src_h <= 0 {
            return;
        }
        let dst_area = Rect::new(dx, dy, w, h).intersect(self.clip);
        if dst_area.is_empty() {
            return;
        }
        let mut py = dst_area.y;
        while py < dst_area.bottom() {
            let mut px = dst_area.x;
            while px < dst_area.right() {
                let src_x = sx + (px - dx);
                let src_y = sy + (py - dy);
                if src_x >= 0 && src_y >= 0 && src_x < src_w && src_y < src_h {
                    let src_index = (src_y as usize)
                        .saturating_mul(src_w as usize)
                        .saturating_add(src_x as usize);
                    if let Some(value) = src.get(src_index).copied() {
                        self.pixel(px, py, value);
                    }
                }
                px += 1;
            }
            py += 1;
        }
    }

    pub fn clear(&mut self, color: Color) {
        self.fill_rect(0, 0, self.width, self.height, color);
    }
}
