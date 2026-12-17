//! Forgeframe Console bitmap font parser and text renderer.
//!
//! The embedded blob is the same `FFFONT1\0` format compiled by
//! `scripts/font_asset.py` for the kernel. It is treated as untrusted input:
//! every header field, table entry, offset and length is validated before use.
//! A malformed blob falls back to a built-in safe replacement glyph and never
//! reads outside the slice or writes outside the canvas clip.

use super::draw::{Canvas, Color};

pub const CELL_WIDTH: i64 = 8;
pub const CELL_HEIGHT: i64 = 16;
pub const HIGH_SCALE: i64 = 2;
pub const REPLACEMENT: u32 = 0xFFFD;

pub const MAGIC: &[u8; 8] = b"FFFONT1\0";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 26;
pub const LOW_STRIDE: usize = 16;
pub const HIGH_STRIDE: usize = 64;
pub const HIGH_ROW_BYTES: usize = 2;
pub const HIGH_ROWS: usize = 32;

/// The compiled Forgeframe Console blob, embedded in every app that links the
/// toolkit. The build generates it before user programs are compiled.
pub static CONSOLE_FONT_BLOB: &[u8] = include_bytes!("../../../build/generated/console_font.bin");

/// Built-in 8x16 replacement glyph used when a blob is invalid. It is the same
/// boxed question mark as U+FFFD in the font source.
pub const SAFE_GLYPH: [u8; LOW_STRIDE] = [
    0b00000000, 0b00000000, 0b11111111, 0b10111001, 0b11000101, 0b10000101,
    0b10001001, 0b10010001, 0b10010001, 0b10000001, 0b10000001, 0b10010001,
    0b10010001, 0b11111111, 0b00000000, 0b00000000,
];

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

/// A validated view of a `FFFONT1` blob, or a safe fallback.
#[derive(Clone, Copy)]
pub struct Font<'a> {
    data: &'a [u8],
    valid: bool,
    reason: &'static str,
    glyph_count: usize,
    fallback_index: usize,
    table_offset: usize,
    low_offset: usize,
    high_offset: usize,
}

impl<'a> Font<'a> {
    pub const fn fallback(reason: &'static str) -> Self {
        Self {
            data: &[],
            valid: false,
            reason,
            glyph_count: 0,
            fallback_index: 0,
            table_offset: 0,
            low_offset: 0,
            high_offset: 0,
        }
    }

    pub fn parse(data: &'a [u8]) -> Result<Self, &'static str> {
        if data.len() < HEADER_LEN {
            return Err("font-truncated");
        }
        if &data[..8] != &MAGIC[..] {
            return Err("font-bad-magic");
        }
        if data[8] != VERSION {
            return Err("font-bad-version");
        }
        if data[9] as i64 != CELL_WIDTH
            || data[10] as i64 != CELL_HEIGHT
            || data[11] as i64 != HIGH_SCALE
        {
            return Err("font-bad-cell");
        }
        let glyph_count = read_u16(data, 12).ok_or("font-truncated")? as usize;
        let fallback_index = read_u16(data, 14).ok_or("font-truncated")? as usize;
        let reserved = read_u16(data, 16).ok_or("font-truncated")?;
        let low_bytes = read_u32(data, 18).ok_or("font-truncated")? as usize;
        let high_bytes = read_u32(data, 22).ok_or("font-truncated")? as usize;
        if glyph_count == 0 {
            return Err("font-bad-count");
        }
        if fallback_index >= glyph_count {
            return Err("font-bad-fallback");
        }
        if reserved != 0 {
            return Err("font-bad-reserved");
        }
        let table_bytes = glyph_count.checked_mul(4).ok_or("font-bad-count")?;
        let expected_low = glyph_count.checked_mul(LOW_STRIDE).ok_or("font-bad-count")?;
        let expected_high = glyph_count
            .checked_mul(HIGH_STRIDE)
            .ok_or("font-bad-count")?;
        if low_bytes != expected_low || high_bytes != expected_high {
            return Err("font-bad-bitmap-length");
        }
        let table_offset = HEADER_LEN;
        let low_offset = table_offset.checked_add(table_bytes).ok_or("font-bad-count")?;
        let high_offset = low_offset.checked_add(low_bytes).ok_or("font-bad-count")?;
        let total = high_offset.checked_add(high_bytes).ok_or("font-bad-count")?;
        if total > data.len() {
            return Err("font-truncated");
        }
        if total < data.len() {
            return Err("font-trailing-data");
        }

        // The code table must be strictly increasing so binary search is safe.
        let mut previous: Option<u32> = None;
        let mut index = 0usize;
        while index < glyph_count {
            let code = read_u32(data, table_offset + index * 4).ok_or("font-truncated")?;
            if code > 0x10FFFF || (0xD800..=0xDFFF).contains(&code) {
                return Err("font-bad-table");
            }
            if let Some(prev) = previous {
                if code <= prev {
                    return Err("font-bad-table");
                }
            }
            previous = Some(code);
            index += 1;
        }
        let fallback_code =
            read_u32(data, table_offset + fallback_index * 4).ok_or("font-truncated")?;
        if fallback_code != REPLACEMENT {
            return Err("font-bad-fallback");
        }
        Ok(Self {
            data,
            valid: true,
            reason: "ok",
            glyph_count,
            fallback_index,
            table_offset,
            low_offset,
            high_offset,
        })
    }

    /// Parse a blob, or return the safe fallback font when it is malformed.
    pub fn from_blob(data: &'a [u8]) -> Self {
        match Self::parse(data) {
            Ok(font) => font,
            Err(reason) => Self::fallback(reason),
        }
    }

    pub fn is_valid(&self) -> bool {
        self.valid
    }

    pub fn reason(&self) -> &'static str {
        self.reason
    }

    pub fn glyph_count(&self) -> usize {
        self.glyph_count
    }

    pub fn fallback_index(&self) -> usize {
        self.fallback_index
    }

    pub fn code_at(&self, index: usize) -> Option<u32> {
        if !self.valid || index >= self.glyph_count {
            return None;
        }
        read_u32(self.data, self.table_offset + index * 4)
    }

    pub fn find(&self, code: u32) -> Option<usize> {
        if !self.valid {
            return None;
        }
        let mut low = 0usize;
        let mut high = self.glyph_count;
        while low < high {
            let mid = low + (high - low) / 2;
            let entry = read_u32(self.data, self.table_offset + mid * 4)?;
            if entry == code {
                return Some(mid);
            }
            if entry < code {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        None
    }

    pub fn index_for(&self, code: u32) -> usize {
        self.find(code).unwrap_or(self.fallback_index)
    }

    /// Emit horizontal pixel runs for one glyph. `run(dx, dy, w, h)` gives
    /// pixel offsets relative to the glyph origin. Scale 2 uses the 16x32
    /// high-resolution bitmap; other positive scales use the 8x16 bitmap.
    pub fn for_each_run(
        &self,
        code: u32,
        scale: i64,
        mut run: impl FnMut(i64, i64, i64, i64),
    ) {
        if scale <= 0 {
            return;
        }
        if !self.valid {
            emit_safe(scale, &mut run);
            return;
        }
        let index = self.index_for(code);
        if scale == HIGH_SCALE {
            let base = self.high_offset + index * HIGH_STRIDE;
            let mut row = 0usize;
            while row < HIGH_ROWS {
                let offset = base + row * HIGH_ROW_BYTES;
                let Some(bytes) = self.data.get(offset..offset + HIGH_ROW_BYTES) else {
                    return;
                };
                let bits = u16::from_be_bytes([bytes[0], bytes[1]]) as u32;
                emit_runs(bits, 16, 1, row as i64, &mut run);
                row += 1;
            }
        } else {
            let base = self.low_offset + index * LOW_STRIDE;
            let mut row = 0usize;
            while row < LOW_STRIDE {
                let Some(byte) = self.data.get(base + row) else {
                    return;
                };
                emit_runs(*byte as u32, 8, scale, row as i64 * scale, &mut run);
                row += 1;
            }
        }
    }
}

pub fn emit_runs(
    bits: u32,
    width: i64,
    scale: i64,
    y: i64,
    run: &mut impl FnMut(i64, i64, i64, i64),
) {
    let mut col = 0i64;
    while col < width {
        let mask = 1u32 << (width - 1 - col);
        if bits & mask != 0 {
            let start = col;
            while col < width && bits & (1u32 << (width - 1 - col)) != 0 {
                col += 1;
            }
            run(start * scale, y, (col - start) * scale, scale);
        } else {
            col += 1;
        }
    }
}

pub fn emit_safe(scale: i64, run: &mut impl FnMut(i64, i64, i64, i64)) {
    let mut row = 0usize;
    while row < LOW_STRIDE {
        emit_runs(
            SAFE_GLYPH[row] as u32,
            8,
            scale,
            row as i64 * scale,
            run,
        );
        row += 1;
    }
}

/// Parse the embedded console font blob. Call once per app.
pub fn embedded_font() -> Font<'static> {
    Font::from_blob(CONSOLE_FONT_BLOB)
}

/// Decode one UTF-8 scalar value from `bytes` starting at `*index`.
/// Invalid sequences consume one byte and return U+FFFD.
pub fn decode_utf8(bytes: &[u8], index: &mut usize) -> u32 {
    let start = *index;
    if start >= bytes.len() {
        return REPLACEMENT;
    }
    let first = bytes[start];
    if first < 0x80 {
        *index = start + 1;
        return first as u32;
    }
    let (len, mut value, min) = if first & 0xE0 == 0xC0 {
        (2usize, (first & 0x1F) as u32, 0x80u32)
    } else if first & 0xF0 == 0xE0 {
        (3usize, (first & 0x0F) as u32, 0x800u32)
    } else if first & 0xF8 == 0xF0 {
        (4usize, (first & 0x07) as u32, 0x10000u32)
    } else {
        *index = start + 1;
        return REPLACEMENT;
    };
    if start + len > bytes.len() {
        *index = start + 1;
        return REPLACEMENT;
    }
    let mut offset = 1usize;
    while offset < len {
        let byte = bytes[start + offset];
        if byte & 0xC0 != 0x80 {
            *index = start + 1;
            return REPLACEMENT;
        }
        value = (value << 6) | (byte & 0x3F) as u32;
        offset += 1;
    }
    if value < min || value > 0x10FFFF || (0xD800..=0xDFFF).contains(&value) {
        *index = start + 1;
        return REPLACEMENT;
    }
    *index = start + len;
    value
}

/// Draw UTF-8 text at `(x, y)` and return the advance width in pixels.
pub fn draw_text(
    canvas: &mut Canvas,
    font: &Font,
    x: i64,
    y: i64,
    text: &[u8],
    scale: i64,
    color: Color,
) -> i64 {
    if scale <= 0 {
        return 0;
    }
    let mut cursor = x;
    let mut index = 0usize;
    while index < text.len() {
        let code = decode_utf8(text, &mut index);
        font.for_each_run(code, scale, |dx, dy, w, h| {
            canvas.fill_rect(cursor + dx, y + dy, w, h, color);
        });
        cursor = cursor.saturating_add(CELL_WIDTH.saturating_mul(scale));
    }
    cursor - x
}

/// Width in pixels of `text` at `scale`.
pub fn text_width(font: &Font, text: &[u8], scale: i64) -> i64 {
    let _ = font;
    if scale <= 0 {
        return 0;
    }
    let mut count = 0i64;
    let mut index = 0usize;
    while index < text.len() {
        let _ = decode_utf8(text, &mut index);
        count += 1;
    }
    count.saturating_mul(CELL_WIDTH.saturating_mul(scale))
}

/// Draw text clipped to `clip` and restore the canvas clip afterwards.
pub fn draw_text_clipped(
    canvas: &mut Canvas,
    font: &Font,
    x: i64,
    y: i64,
    text: &[u8],
    scale: i64,
    color: Color,
    clip: super::draw::Rect,
) -> i64 {
    let old = canvas.clip();
    canvas.set_clip(clip);
    let width = draw_text(canvas, font, x, y, text, scale, color);
    canvas.set_clip(old);
    width
}
