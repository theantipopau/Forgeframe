//! Forgeframe FFICON1 icon set parser and renderer.
//!
//! The embedded blob follows `docs/specs/icons.md`. It is treated as
//! untrusted input: the whole blob is validated before any glyph is drawn,
//! all offsets and lengths use checked arithmetic, and a malformed blob falls
//! back to caller-provided placeholder shapes with a reason code. The blob
//! stores alpha masks; the caller supplies the tint colour, the theme selects
//! the mask variant and the display scale selects the nearest stored size.

use super::draw::{Canvas, Color};
use super::theme::Theme;

pub const MAGIC: &[u8; 8] = b"FFICON1\0";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 20;
pub const THEME_LEN: usize = 8;
pub const SIZE_LEN: usize = 4;
pub const GLYPH_LEN: usize = 12;
pub const THEME_COUNT: usize = 3;
pub const SIZE_COUNT: usize = 4;
pub const VARIANT_COUNT: usize = 2;
pub const SIZES: [u16; SIZE_COUNT] = [16, 24, 32, 48];
pub const MAX_ICONS: usize = 64;
pub const MAX_GLYPH_PIXELS: usize = 48 * 48;
pub const DISPLAY_SCALE_PERCENT: i64 = 100;

/// The compiled FFICON1 blob, embedded in every app that links the toolkit.
pub static ICON_BLOB: &[u8] = include_bytes!("../../../assets/icons/forgeframe-icons.bin");

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes = data.get(offset..end)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes = data.get(offset..end)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[derive(Clone, Copy)]
pub struct IconSet<'a> {
    data: &'a [u8],
    valid: bool,
    reason: &'static str,
    icon_count: usize,
    glyph_count: usize,
    themes: [(u32, u8); THEME_COUNT],
}

impl<'a> IconSet<'a> {
    pub const fn empty(reason: &'static str) -> Self {
        Self {
            data: &[],
            valid: false,
            reason,
            icon_count: 0,
            glyph_count: 0,
            themes: [(0, 0); THEME_COUNT],
        }
    }

    pub fn parse(data: &'a [u8]) -> Result<Self, &'static str> {
        if data.len() < HEADER_LEN {
            return Err("short-header");
        }
        if &data[..8] != &MAGIC[..] {
            return Err("bad-magic");
        }
        let version = data[8];
        let icon_count = data[9] as usize;
        let size_count = data[10] as usize;
        let theme_count = data[11] as usize;
        let variant_count = data[12] as usize;
        let reserved = data[13];
        let glyph_count = read_u16(data, 14).ok_or("short-header")? as usize;
        let total_bytes = read_u32(data, 16).ok_or("short-header")? as usize;
        if version != VERSION {
            return Err("bad-version");
        }
        if icon_count == 0 || icon_count > MAX_ICONS {
            return Err("bad-icon-count");
        }
        if size_count != SIZE_COUNT {
            return Err("bad-size-count");
        }
        if theme_count != THEME_COUNT {
            return Err("bad-theme-count");
        }
        if variant_count != VARIANT_COUNT {
            return Err("bad-variant-count");
        }
        if reserved != 0 {
            return Err("bad-reserved");
        }
        let expected_glyphs = icon_count
            .checked_mul(size_count)
            .and_then(|value| value.checked_mul(variant_count))
            .ok_or("bad-glyph-count")?;
        if glyph_count != expected_glyphs {
            return Err("bad-glyph-count");
        }
        if total_bytes != data.len() {
            return Err("bad-total-bytes");
        }
        let themes_offset = HEADER_LEN;
        let sizes_offset = themes_offset + THEME_COUNT * THEME_LEN;
        let table_offset = sizes_offset + SIZE_COUNT * SIZE_LEN;
        let body_offset = glyph_count
            .checked_mul(GLYPH_LEN)
            .and_then(|bytes| table_offset.checked_add(bytes))
            .ok_or("truncated")?;
        if body_offset > data.len() {
            return Err("truncated");
        }

        let mut themes = [(0u32, 0u8); THEME_COUNT];
        let mut index = 0usize;
        while index < THEME_COUNT {
            let base = themes_offset + index * THEME_LEN;
            let ink = read_u32(data, base).ok_or("truncated")?;
            let variant = *data.get(base + 4).ok_or("truncated")?;
            let r1 = *data.get(base + 5).ok_or("truncated")?;
            let r2 = read_u16(data, base + 6).ok_or("truncated")?;
            if ink & 0xFF00_0000 != 0 {
                return Err("bad-theme-ink");
            }
            if variant as usize >= variant_count {
                return Err("bad-theme-variant");
            }
            if r1 != 0 || r2 != 0 {
                return Err("bad-theme-reserved");
            }
            themes[index] = (ink, variant);
            index += 1;
        }

        let mut sizes = [0u16; SIZE_COUNT];
        index = 0;
        while index < SIZE_COUNT {
            let base = sizes_offset + index * SIZE_LEN;
            let value = read_u16(data, base).ok_or("truncated")?;
            let size_reserved = read_u16(data, base + 2).ok_or("truncated")?;
            if value != 16 && value != 24 && value != 32 && value != 48 {
                return Err("bad-size-value");
            }
            if size_reserved != 0 {
                return Err("bad-size-reserved");
            }
            sizes[index] = value;
            index += 1;
        }
        if sizes != SIZES {
            return Err("bad-size-order");
        }

        let mut expected_offset = body_offset;
        index = 0;
        while index < glyph_count {
            let base = table_offset + index * GLYPH_LEN;
            let icon_id = *data.get(base).ok_or("truncated")? as usize;
            let size_index = *data.get(base + 1).ok_or("truncated")? as usize;
            let variant = *data.get(base + 2).ok_or("truncated")? as usize;
            let glyph_reserved = *data.get(base + 3).ok_or("truncated")?;
            let offset = read_u32(data, base + 4).ok_or("truncated")? as usize;
            let length = read_u32(data, base + 8).ok_or("truncated")? as usize;
            if icon_id >= icon_count {
                return Err("bad-glyph-id");
            }
            if size_index >= size_count {
                return Err("bad-glyph-size");
            }
            if variant >= variant_count {
                return Err("bad-glyph-variant");
            }
            if glyph_reserved != 0 {
                return Err("bad-glyph-reserved");
            }
            let expected_icon = index / (size_count * variant_count);
            let expected_size = (index / variant_count) % size_count;
            let expected_variant = index % variant_count;
            if icon_id != expected_icon
                || size_index != expected_size
                || variant != expected_variant
            {
                return Err("bad-glyph-order");
            }
            if length < 2 {
                return Err("bad-stream-length");
            }
            if offset != expected_offset {
                return Err("bad-stream-offset");
            }
            let end = offset.checked_add(length).ok_or("bad-stream-length")?;
            if end > data.len() {
                return Err("bad-stream-length");
            }
            expected_offset = end;
            index += 1;
        }
        if expected_offset != data.len() {
            return Err("trailing-data");
        }

        // Validate every RLE stream now so drawing never meets bad data.
        index = 0;
        while index < glyph_count {
            let base = table_offset + index * GLYPH_LEN;
            let size_index = *data.get(base + 1).ok_or("truncated")? as usize;
            let offset = read_u32(data, base + 4).ok_or("truncated")? as usize;
            let length = read_u32(data, base + 8).ok_or("truncated")? as usize;
            let size = sizes[size_index] as usize;
            let pixel_count = size.checked_mul(size).ok_or("bad-size-value")?;
            let end = offset.checked_add(length).ok_or("truncated")?;
            let stream = data.get(offset..end).ok_or("truncated")?;
            let mut position = 0usize;
            let mut pixels = 0usize;
            let mut non_zero = false;
            while position < stream.len() {
                let first = stream[position];
                if first == 0 {
                    return Err("bad-run-count");
                }
                let (count, alpha, used) = if first == 255 {
                    if position.checked_add(4).map_or(true, |value| value > stream.len()) {
                        return Err("truncated-run");
                    }
                    let count = u16::from_le_bytes([stream[position + 1], stream[position + 2]])
                        as usize;
                    if count < 255 {
                        return Err("bad-run-count");
                    }
                    (count, stream[position + 3], 4usize)
                } else {
                    if position.checked_add(2).map_or(true, |value| value > stream.len()) {
                        return Err("truncated-run");
                    }
                    (first as usize, stream[position + 1], 2usize)
                };
                if alpha > 15 {
                    return Err("bad-alpha");
                }
                if pixels
                    .checked_add(count)
                    .map_or(true, |value| value > pixel_count)
                {
                    return Err("run-past-end");
                }
                if alpha != 0 {
                    non_zero = true;
                }
                pixels += count;
                position += used;
            }
            if pixels != pixel_count {
                return Err("short-stream");
            }
            if !non_zero {
                return Err("empty-glyph");
            }
            index += 1;
        }

        Ok(Self {
            data,
            valid: true,
            reason: "ok",
            icon_count,
            glyph_count,
            themes,
        })
    }

    pub fn from_blob(data: &'a [u8]) -> Self {
        match Self::parse(data) {
            Ok(set) => set,
            Err(reason) => Self::empty(reason),
        }
    }

    pub fn is_valid(&self) -> bool {
        self.valid
    }

    pub fn reason(&self) -> &'static str {
        self.reason
    }

    pub fn icon_count(&self) -> usize {
        self.icon_count
    }

    pub fn glyph_count(&self) -> usize {
        self.glyph_count
    }

    pub fn byte_len(&self) -> usize {
        self.data.len()
    }

    pub fn glyph(&self, icon_id: usize, size_index: usize, variant: usize) -> Option<Glyph<'a>> {
        if !self.valid
            || icon_id >= self.icon_count
            || size_index >= SIZE_COUNT
            || variant >= VARIANT_COUNT
        {
            return None;
        }
        let table_offset = HEADER_LEN + THEME_COUNT * THEME_LEN + SIZE_COUNT * SIZE_LEN;
        let index = icon_id
            .checked_mul(SIZE_COUNT)?
            .checked_add(size_index)?
            .checked_mul(VARIANT_COUNT)?
            .checked_add(variant)?;
        let base = table_offset.checked_add(index.checked_mul(GLYPH_LEN)?)?;
        let offset = read_u32(self.data, base.checked_add(4)?)? as usize;
        let length = read_u32(self.data, base.checked_add(8)?)? as usize;
        let end = offset.checked_add(length)?;
        let stream = self.data.get(offset..end)?;
        let size = SIZES[size_index] as i64;
        Some(Glyph {
            stream,
            width: size,
            height: size,
        })
    }

    /// Draw one icon in a logical box. The stored size whose pixel size is
    /// nearest to `logical_size * scale_percent / 100` is used (a tie picks
    /// the larger asset), drawn at native size and centred in the scaled box.
    /// Returns false when the set is invalid or the glyph is missing.
    pub fn draw_box(
        &self,
        canvas: &mut Canvas,
        x: i64,
        y: i64,
        logical_size: i64,
        scale_percent: i64,
        icon_id: usize,
        theme: &Theme,
        tint: Color,
    ) -> bool {
        let theme_index = theme_index(theme);
        let variant = self.theme_variant(theme_index);
        let size_index = size_index_for(logical_size, scale_percent);
        let Some(glyph) = self.glyph(icon_id, size_index, variant) else {
            return false;
        };
        let box_px = logical_size.max(0).saturating_mul(scale_percent.max(1)) / 100;
        let offset_x = (box_px - glyph.width) / 2;
        let offset_y = (box_px - glyph.height) / 2;
        glyph.draw(canvas, x + offset_x, y + offset_y, tint);
        true
    }

    fn theme_variant(&self, theme_index: usize) -> usize {
        if theme_index < THEME_COUNT {
            self.themes[theme_index].1 as usize
        } else {
            0
        }
    }
}

/// Map a toolkit theme to the FFICON1 theme table index.
pub fn theme_index(theme: &Theme) -> usize {
    if theme.name == "light" {
        1
    } else if theme.name == "high-contrast" {
        2
    } else {
        0
    }
}

/// Pick the stored size nearest to the scaled logical size; ties go larger.
pub fn size_index_for(logical_size: i64, scale_percent: i64) -> usize {
    let target = logical_size.max(0).saturating_mul(scale_percent.max(1)) / 100;
    let mut best = 0usize;
    let mut best_diff = i64::MAX;
    let mut index = 0usize;
    while index < SIZE_COUNT {
        let candidate = SIZES[index] as i64;
        let diff = (candidate - target).abs();
        if diff < best_diff || (diff == best_diff && candidate > SIZES[best] as i64) {
            best = index;
            best_diff = diff;
        }
        index += 1;
    }
    best
}

pub fn embedded() -> IconSet<'static> {
    IconSet::from_blob(ICON_BLOB)
}

#[derive(Clone, Copy)]
pub struct Glyph<'a> {
    stream: &'a [u8],
    pub width: i64,
    pub height: i64,
}

fn plot(canvas: &mut Canvas, x: i64, y: i64, tint: Color, alpha: u8) {
    if alpha == 0 {
        return;
    }
    if alpha >= 15 {
        canvas.pixel(x, y, tint);
        return;
    }
    let Some(bg) = canvas.pixel_at(x, y) else {
        return;
    };
    canvas.pixel(x, y, blend(tint, bg, alpha as u32));
}

fn blend_channel(fg: u32, bg: u32, alpha: u32) -> u32 {
    (fg * alpha + bg * (15 - alpha) + 7) / 15
}

fn blend(fg: Color, bg: Color, alpha: u32) -> Color {
    let r = blend_channel((fg >> 16) & 0xFF, (bg >> 16) & 0xFF, alpha);
    let g = blend_channel((fg >> 8) & 0xFF, (bg >> 8) & 0xFF, alpha);
    let b = blend_channel(fg & 0xFF, bg & 0xFF, alpha);
    (r << 16) | (g << 8) | b
}

impl<'a> Glyph<'a> {
    /// Draw the validated RLE mask with the caller tint, clipped by canvas.
    pub fn draw(&self, canvas: &mut Canvas, x: i64, y: i64, tint: Color) {
        let size = self.width;
        if size <= 0 || self.height <= 0 {
            return;
        }
        let total = (self.width as usize).saturating_mul(self.height as usize);
        if total == 0 || total > MAX_GLYPH_PIXELS {
            return;
        }
        let mut position = 0usize;
        let mut pixel = 0usize;
        while position < self.stream.len() && pixel < total {
            let first = self.stream[position];
            let (count, alpha, used) = if first == 255 {
                if position + 4 > self.stream.len() {
                    return;
                }
                let count =
                    u16::from_le_bytes([self.stream[position + 1], self.stream[position + 2]])
                        as usize;
                (count, self.stream[position + 3], 4usize)
            } else {
                if first == 0 || position + 2 > self.stream.len() {
                    return;
                }
                (first as usize, self.stream[position + 1], 2usize)
            };
            if alpha > 15 {
                return;
            }
            position += used;
            let mut remaining = count;
            while remaining > 0 && pixel < total {
                let px = (pixel % self.width as usize) as i64;
                let py = (pixel / self.width as usize) as i64;
                plot(canvas, x + px, y + py, tint, alpha);
                pixel += 1;
                remaining -= 1;
            }
        }
    }
}
