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

/// Premultiplied alpha blend of `src` over `dst` with 8-bit coverage. The
/// source is premultiplied before the add so every blend path uses one
/// arithmetic rule and stays inside 0..255.
#[inline]
pub fn blend_over(dst: Color, src: Color, alpha: u8) -> Color {
    let a = alpha as u32;
    let inv = 255 - a;
    let blend = |s: u32, d: u32| -> u32 {
        // Premultiplied source over destination: (src*a + dst*(255-a))/255.
        let out = (s * a + d * inv + 127) / 255;
        out.min(255)
    };
    let r = blend((src >> 16) & 0xff, (dst >> 16) & 0xff);
    let g = blend((src >> 8) & 0xff, (dst >> 8) & 0xff);
    let b = blend(src & 0xff, dst & 0xff);
    (r << 16) | (g << 8) | b
}

/// Integer square root for the shadow falloff profile.
pub fn isqrt(value: u32) -> u32 {
    let mut op = value;
    let mut res = 0u32;
    let mut one = 1u32 << 30;
    while one > op {
        one >>= 2;
    }
    while one != 0 {
        if op >= res + one {
            op -= res + one;
            res = (res >> 1) + one;
        } else {
            res >>= 1;
        }
        one >>= 2;
    }
    res
}

fn inside_rounded16(lx: i64, ly: i64, w: i64, h: i64, radius: i64) -> bool {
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
    cx * cx + cy * cy <= r * r
}

/// Anti-aliased coverage (0..16) of an integer rounded rectangle pixel.
/// Straight interior and exterior pixels use the exact fast path; corner
/// pixels take a 4x4 sub-pixel sample so the curve is smooth.
pub fn rounded_coverage(lx: i64, ly: i64, w: i64, h: i64, radius: i64) -> u32 {
    if w <= 0 || h <= 0 || lx < -1 || ly < -1 || lx > w || ly > h {
        return 0;
    }
    let r = radius.max(0).min(w / 2).min(h / 2);
    let near = r > 0
        && ((lx < r + 1 && ly < r + 1)
            || (lx >= w - r - 1 && ly < r + 1)
            || (lx < r + 1 && ly >= h - r - 1)
            || (lx >= w - r - 1 && ly >= h - r - 1));
    if !near {
        return if inside_rounded(lx, ly, w, h, r) { 16 } else { 0 };
    }
    let w4 = w * 16;
    let h4 = h * 16;
    let r4 = r * 16;
    let mut hits = 0u32;
    let offsets = [2i64, 6, 10, 14];
    let mut sy = 0usize;
    while sy < 4 {
        let py = ly * 16 + offsets[sy];
        let mut sx = 0usize;
        while sx < 4 {
            let px = lx * 16 + offsets[sx];
            if inside_rounded16(px, py, w4, h4, r4) {
                hits += 1;
            }
            sx += 1;
        }
        sy += 1;
    }
    hits
}

/// Anti-aliased coverage (0..16) of a rounded stroke of `width` pixels
/// drawn inside the rectangle bounds.
pub fn stroke_coverage(lx: i64, ly: i64, w: i64, h: i64, radius: i64, width: i64) -> u32 {
    let outer = rounded_coverage(lx, ly, w, h, radius);
    if outer == 0 || width <= 0 {
        return outer;
    }
    let inner = rounded_coverage(
        lx - width,
        ly - width,
        w - 2 * width,
        h - 2 * width,
        (radius - width).max(0),
    );
    outer.saturating_sub(inner)
}

/// Deterministic fine noise in -amp..=amp for acrylic textures.
pub fn noise(x: i64, y: i64, seed: u32) -> i32 {
    let mut h = (x as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (y as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9)
        ^ (seed as u64).wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 29;
    h = h.wrapping_mul(0x94D0_49BB_1331_11EB);
    h ^= h >> 32;
    (h & 7) as i32 - 3
}

fn perturb(color: Color, delta: i32) -> Color {
    let clamp = |v: u32| -> u32 {
        let n = v as i32 + delta;
        n.clamp(0, 255) as u32
    };
    let r = clamp((color >> 16) & 0xff);
    let g = clamp((color >> 8) & 0xff);
    let b = clamp(color & 0xff);
    (r << 16) | (g << 8) | b
}

pub struct Canvas<'a> {
    pixels: &'a mut [u32],
    width: i64,
    height: i64,
    clip: Rect,
    opacity: u8,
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
            opacity: 255,
        }
    }

    /// Set a whole-canvas opacity in 0..=255. Writes blend over the pixels
    /// already in the buffer; used for short menu fades. 255 is opaque.
    pub fn set_opacity(&mut self, opacity: u8) {
        self.opacity = opacity;
    }

    pub fn opacity(&self) -> u8 {
        self.opacity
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
    fn write_raw(&mut self, x: i64, y: i64, color: Color) {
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
            .saturating_add((x as usize).min(self.width as usize - 1));
        if let Some(slot) = self.pixels.get_mut(index) {
            *slot = color;
        }
    }

    pub fn pixel(&mut self, x: i64, y: i64, color: Color) {
        if self.opacity == 255 {
            self.write_raw(x, y, color);
            return;
        }
        let Some(dst) = self.pixel_at(x, y) else {
            return;
        };
        let out = blend_over(dst & 0x00ff_ffff, color & 0x00ff_ffff, self.opacity);
        self.write_raw(x, y, out);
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
                if self.opacity == 255 {
                    if let Some(slot) = self.pixels.get_mut(index) {
                        *slot = color;
                    }
                } else {
                    self.pixel(px, py, color);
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

    /// Blend one pixel with premultiplied alpha. The destination pixel is
    /// read through the same clip/bounds checks as every other write.
    pub fn blend_pixel(&mut self, x: i64, y: i64, color: Color, alpha: u8) {
        let alpha = ((alpha as u32 * self.opacity as u32 + 127) / 255).min(255) as u8;
        if alpha == 0 {
            return;
        }
        let dst = match self.pixel_at(x, y) {
            Some(value) => value,
            None => return,
        };
        let out = if (dst >> 24) == 0xFF {
            // Shell flyout sentinel: the compositor supplies the acrylic
            // backdrop behind this pixel, so keep it opaque here.
            color & 0x00FF_FFFF
        } else {
            blend_over(dst, color, alpha)
        };
        self.write_raw(x, y, out);
    }

    pub fn fill_rect_alpha(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        color: Color,
        alpha: u8,
    ) {
        if w <= 0 || h <= 0 || alpha == 0 {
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
                self.blend_pixel(px, py, color, alpha);
                px += 1;
            }
            py += 1;
        }
    }

    /// Anti-aliased rounded rectangle fill with alpha coverage.
    pub fn fill_rounded_rect_aa(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        color: Color,
        alpha: u8,
    ) {
        if w <= 0 || h <= 0 || alpha == 0 {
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
                let cov = rounded_coverage(px - x, py - y, w, h, radius);
                if cov != 0 {
                    let a = ((alpha as u32 * cov + 8) / 16).min(255) as u8;
                    self.blend_pixel(px, py, color, a);
                }
                px += 1;
            }
            py += 1;
        }
    }

    /// Anti-aliased rounded rectangle fill with fine noise (acrylic menus).
    pub fn fill_rounded_rect_noise(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        color: Color,
        alpha: u8,
        seed: u32,
    ) {
        if w <= 0 || h <= 0 || alpha == 0 {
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
                let cov = rounded_coverage(px - x, py - y, w, h, radius);
                if cov != 0 {
                    let a = ((alpha as u32 * cov + 8) / 16).min(255) as u8;
                    let tinted = perturb(color, noise(px, py, seed));
                    self.blend_pixel(px, py, tinted, a);
                }
                px += 1;
            }
            py += 1;
        }
    }

    /// Anti-aliased rounded border of `width` pixels with 8-bit alpha.
    pub fn stroke_rounded_rect_alpha(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        radius: i64,
        color: Color,
        alpha: u8,
        width: i64,
    ) {
        if w <= 0 || h <= 0 || alpha == 0 || width <= 0 {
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
                let cov = stroke_coverage(px - x, py - y, w, h, radius, width);
                if cov != 0 {
                    let a = ((alpha as u32 * cov + 8) / 16).min(255) as u8;
                    self.blend_pixel(px, py, color, a);
                }
                px += 1;
            }
            py += 1;
        }
    }

    /// Vertical gradient fill with premultiplied alpha blending.
    pub fn fill_gradient_v(
        &mut self,
        x: i64,
        y: i64,
        w: i64,
        h: i64,
        top: Color,
        bottom: Color,
        alpha: u8,
    ) {
        if w <= 0 || h <= 0 || alpha == 0 {
            return;
        }
        let area = Rect::new(x, y, w, h).intersect(self.clip);
        if area.is_empty() {
            return;
        }
        let denom = (h - 1).max(1);
        let mix = |a: u32, b: u32, t: i64| -> u32 {
            (a as i64 + ((b as i64 - a as i64) * t) / 255).clamp(0, 255) as u32
        };
        let mut py = area.y;
        while py < area.bottom() {
            let t = ((py - y) * 255) / denom;
            let r = mix((top >> 16) & 0xff, (bottom >> 16) & 0xff, t);
            let g = mix((top >> 8) & 0xff, (bottom >> 8) & 0xff, t);
            let b = mix(top & 0xff, bottom & 0xff, t);
            let color = (r << 16) | (g << 8) | b;
            let mut px = area.x;
            while px < area.right() {
                self.blend_pixel(px, py, color, alpha);
                px += 1;
            }
            py += 1;
        }
    }

    pub fn clear(&mut self, color: Color) {
        self.fill_rect(0, 0, self.width, self.height, color);
    }
}
