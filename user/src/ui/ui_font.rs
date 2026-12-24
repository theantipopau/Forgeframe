//! FFFONT2 UI font parser, layout and coverage blender.
//!
//! FFFONT2 is the compact multi-atlas UI font format built from Inter by
//! `scripts/ui_font_asset.py`. Every offset, length, count, table entry and
//! glyph descriptor is checked as untrusted input before use. The parser never
//! allocates and every pixel write goes through the bounds-checked [`Canvas`].
//!
//! Coverage is 8-bit grayscale, blended in linear light through the
//! gamma-corrected coverage table below. There is no RGB subpixel colour.

use super::draw::{Canvas, Color};

pub const MAGIC: &[u8; 8] = b"FFFONT2\0";
pub const VERSION: u8 = 2;
pub const HEADER_LEN: usize = 64;
pub const ATLAS_HEADER_LEN: usize = 40;
pub const GLYPH_DESC_LEN: usize = 16;
pub const KERN_ENTRY_LEN: usize = 6;
pub const ATLAS_MAGIC: &[u8; 4] = b"ATL2";
pub const REPLACEMENT: u32 = 0xFFFD;
pub const MAX_GLYPHS: usize = 512;
pub const MAX_SIZES: usize = 32;
pub const MAX_STYLES: usize = 8;
pub const MAX_DIMENSION: u8 = 127;
pub const MAX_ADVANCE_Q: u16 = 4096;

/// sRGB-ish gamma 2.0 linear coverage lookup. Index is 8-bit coverage, value
/// is linear-light coverage in 0..255.
pub const GAMMA_COVERAGE: [u8; 256] = build_gamma_linear();
/// Inverse gamma 2.0 table: linear 0..255 to encoded 0..255.
pub const GAMMA_ENCODE: [u8; 256] = build_gamma_encode();

const fn build_gamma_linear() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = ((i * i + 127) / 255) as u8;
        i += 1;
    }
    table
}

const fn isqrt_floor(value: u32) -> u32 {
    let mut n = 0u32;
    while (n + 1) * (n + 1) <= value {
        n += 1;
    }
    n
}

const fn build_gamma_encode() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let target = (i * 255) as u32;
        let mut n = isqrt_floor(target);
        let low = target - n * n;
        let high = (n + 1) * (n + 1) - target;
        if high < low {
            n += 1;
        }
        table[i] = if n > 255 { 255 } else { n as u8 };
        i += 1;
    }
    table
}

#[derive(Clone, Copy)]
pub struct Glyph<'a> {
    pub coverage: &'a [u8],
    pub width: i64,
    pub height: i64,
    pub x_offset: i64,
    pub y_offset: i64,
    pub advance_q: i64,
}

#[derive(Clone, Copy)]
pub struct AtlasInfo {
    pub pixel_size: u16,
    pub weight: u16,
    pub ascent: i64,
    pub descent: i64,
    pub line_height: i64,
    pub glyph_count: usize,
    pub kerning_count: usize,
}

#[derive(Clone, Copy)]
pub struct UiFont<'a> {
    data: &'a [u8],
    valid: bool,
    reason: &'static str,
    atlas_count: usize,
    glyph_count: usize,
    fallback_index: usize,
    style_count: usize,
    size_count: usize,
    code_offset: usize,
    style_offset: usize,
    size_offset: usize,
    atlas_table_offset: usize,
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes = data.get(offset..end)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_i16(data: &[u8], offset: usize) -> Option<i16> {
    read_u16(data, offset).map(|value| value as i16)
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes = data.get(offset..end)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u8(data: &[u8], offset: usize) -> Option<u8> {
    data.get(offset).copied()
}

fn valid_scalar(code: u32) -> bool {
    code <= 0x10FFFF && !(0xD800..=0xDFFF).contains(&code)
}

impl<'a> UiFont<'a> {
    pub const fn fallback(reason: &'static str) -> Self {
        Self {
            data: &[],
            valid: false,
            reason,
            atlas_count: 0,
            glyph_count: 0,
            fallback_index: 0,
            style_count: 0,
            size_count: 0,
            code_offset: 0,
            style_offset: 0,
            size_offset: 0,
            atlas_table_offset: 0,
        }
    }

    #[inline(never)]
    pub fn parse(data: &'a [u8]) -> Result<Self, &'static str> {
        if data.len() < HEADER_LEN {
            return Err("font2-truncated");
        }
        if &data[..8] != &MAGIC[..] {
            return Err("font2-bad-magic");
        }
        if data[8] != VERSION {
            return Err("font2-bad-version");
        }
        let flags = data[9];
        let header_bytes = read_u16(data, 10).ok_or("font2-truncated")? as usize;
        let atlas_count = read_u16(data, 12).ok_or("font2-truncated")? as usize;
        let glyph_count = read_u16(data, 14).ok_or("font2-truncated")? as usize;
        let fallback_index = read_u16(data, 16).ok_or("font2-truncated")? as usize;
        let style_count = read_u16(data, 18).ok_or("font2-truncated")? as usize;
        let size_count = read_u16(data, 20).ok_or("font2-truncated")? as usize;
        let reserved16 = read_u16(data, 22).ok_or("font2-truncated")?;
        let total_bytes = read_u32(data, 24).ok_or("font2-truncated")? as usize;
        let code_offset = read_u32(data, 28).ok_or("font2-truncated")? as usize;
        let code_bytes = read_u32(data, 32).ok_or("font2-truncated")? as usize;
        let style_offset = read_u32(data, 36).ok_or("font2-truncated")? as usize;
        let style_bytes = read_u32(data, 40).ok_or("font2-truncated")? as usize;
        let size_offset = read_u32(data, 44).ok_or("font2-truncated")? as usize;
        let size_bytes = read_u32(data, 48).ok_or("font2-truncated")? as usize;
        let atlas_table_offset = read_u32(data, 52).ok_or("font2-truncated")? as usize;
        let atlas_table_bytes = read_u32(data, 56).ok_or("font2-truncated")? as usize;
        let reserved32 = read_u32(data, 60).ok_or("font2-truncated")?;

        if header_bytes != HEADER_LEN || flags != 0 || reserved16 != 0 || reserved32 != 0 {
            return Err("font2-bad-header");
        }
        if total_bytes != data.len() {
            return Err("font2-bad-total");
        }
        if glyph_count == 0
            || glyph_count > MAX_GLYPHS
            || style_count == 0
            || style_count > MAX_STYLES
            || size_count == 0
            || size_count > MAX_SIZES
            || atlas_count != style_count.saturating_mul(size_count)
            || fallback_index >= glyph_count
        {
            return Err("font2-bad-count");
        }
        let expected_code_bytes = glyph_count.checked_mul(4).ok_or("font2-bad-count")?;
        let expected_style_bytes = style_count.checked_mul(8).ok_or("font2-bad-count")?;
        let expected_size_bytes = size_count.checked_mul(4).ok_or("font2-bad-count")?;
        let expected_atlas_table = atlas_count.checked_mul(12).ok_or("font2-bad-count")?;
        let style_expected_offset = code_offset.checked_add(code_bytes).ok_or("font2-bad-table")?;
        let size_expected_offset = style_offset.checked_add(style_bytes).ok_or("font2-bad-table")?;
        let atlas_expected_offset = size_offset.checked_add(size_bytes).ok_or("font2-bad-table")?;
        let atlas_table_end = atlas_table_offset
            .checked_add(atlas_table_bytes)
            .ok_or("font2-bad-table")?;
        if code_offset != HEADER_LEN
            || code_bytes != expected_code_bytes
            || style_offset != style_expected_offset
            || style_bytes != expected_style_bytes
            || size_offset != size_expected_offset
            || size_bytes != expected_size_bytes
            || atlas_table_offset != atlas_expected_offset
            || atlas_table_bytes != expected_atlas_table
            || atlas_table_end > data.len()
        {
            return Err("font2-bad-table");
        }

        // Code table must be strictly increasing, valid scalar values and
        // cover ASCII, Latin-1 (except soft hyphen which is stored blank) and
        // U+FFFD. U+00AD is part of Latin-1 coverage and must be present.
        let mut previous: Option<u32> = None;
        let mut index = 0usize;
        while index < glyph_count {
            let code = read_u32(data, code_offset + index * 4).ok_or("font2-truncated")?;
            if !valid_scalar(code) {
                return Err("font2-bad-codes");
            }
            if let Some(prev) = previous {
                if code <= prev {
                    return Err("font2-bad-codes");
                }
            }
            previous = Some(code);
            index += 1;
        }
        let mut required = 0x20u32;
        while required <= 0x7E {
            if Self::find_code(data, code_offset, glyph_count, required).is_none() {
                return Err("font2-bad-codes");
            }
            required += 1;
        }
        required = 0xA0;
        while required <= 0xFF {
            if Self::find_code(data, code_offset, glyph_count, required).is_none() {
                return Err("font2-bad-codes");
            }
            required += 1;
        }
        if Self::find_code(data, code_offset, glyph_count, REPLACEMENT).is_none() {
            return Err("font2-bad-codes");
        }
        let fallback_code =
            read_u32(data, code_offset + fallback_index * 4).ok_or("font2-truncated")?;
        if fallback_code != REPLACEMENT {
            return Err("font2-bad-codes");
        }

        // Styles: non-zero weight, zero flags/reserved, no duplicates.
        let mut s = 0usize;
        while s < style_count {
            let base = style_offset + s * 8;
            let weight = read_u16(data, base).ok_or("font2-truncated")?;
            let flags = read_u16(data, base + 2).ok_or("font2-truncated")?;
            let reserved = read_u32(data, base + 4).ok_or("font2-truncated")?;
            if weight == 0 || weight > 1000 || flags != 0 || reserved != 0 {
                return Err("font2-bad-styles");
            }
            let mut t = 0usize;
            while t < s {
                let other = read_u16(data, style_offset + t * 8).ok_or("font2-truncated")?;
                if other == weight {
                    return Err("font2-bad-styles");
                }
                t += 1;
            }
            s += 1;
        }

        // Sizes: strictly increasing positive pixel sizes with zero reserved.
        let mut last_size = 0u16;
        let mut z = 0usize;
        while z < size_count {
            let base = size_offset + z * 4;
            let px = read_u16(data, base).ok_or("font2-truncated")?;
            let reserved = read_u16(data, base + 2).ok_or("font2-truncated")?;
            if px == 0 || px > MAX_DIMENSION as u16 || reserved != 0 {
                return Err("font2-bad-sizes");
            }
            if z > 0 && px <= last_size {
                return Err("font2-bad-sizes");
            }
            last_size = px;
            z += 1;
        }

        // Atlas directory: every block must be inside the file, after the
        // fixed tables, and must not overlap another atlas. Re-read earlier
        // directory entries instead of keeping stack arrays (the user stack
        // is only 4 KiB); the directory is bounded by MAX_SIZES * MAX_STYLES.
        if atlas_count > MAX_SIZES * MAX_STYLES {
            return Err("font2-bad-count");
        }
        let mut a = 0usize;
        while a < atlas_count {
            let base = atlas_table_offset + a * 12;
            let offset = read_u32(data, base).ok_or("font2-truncated")? as usize;
            let bytes = read_u32(data, base + 4).ok_or("font2-truncated")? as usize;
            let reserved = read_u32(data, base + 8).ok_or("font2-truncated")?;
            if reserved != 0 {
                return Err("font2-bad-table");
            }
            let end = offset.checked_add(bytes).ok_or("font2-bad-table")?;
            if offset < atlas_table_end || end > data.len() {
                return Err("font2-bad-table");
            }
            let mut b = 0usize;
            while b < a {
                let other_base = atlas_table_offset + b * 12;
                let other_start = read_u32(data, other_base).ok_or("font2-bad-table")? as usize;
                let other_bytes = read_u32(data, other_base + 4).ok_or("font2-bad-table")? as usize;
                let other_end = other_start.checked_add(other_bytes).ok_or("font2-bad-table")?;
                if offset < other_end && other_start < end {
                    return Err("font2-overlap");
                }
                b += 1;
            }
            a += 1;
        }

        let font = Self {
            data,
            valid: true,
            reason: "ok",
            atlas_count,
            glyph_count,
            fallback_index,
            style_count,
            size_count,
            code_offset,
            style_offset,
            size_offset,
            atlas_table_offset,
        };

        // Validate each atlas header, glyph table and kerning table.
        let mut index = 0usize;
        while index < atlas_count {
            let size_index = index / style_count;
            let style_index = index % style_count;
            font.validate_atlas(index, size_index, style_index)?;
            index += 1;
        }
        Ok(font)
    }

    fn find_code(
        data: &[u8],
        code_offset: usize,
        glyph_count: usize,
        wanted: u32,
    ) -> Option<usize> {
        let mut lo = 0usize;
        let mut hi = glyph_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let code = read_u32(data, code_offset + mid * 4)?;
            if code == wanted {
                return Some(mid);
            }
            if code < wanted {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        None
    }

    fn validate_atlas(
        &self,
        atlas_index: usize,
        size_index: usize,
        style_index: usize,
    ) -> Result<(), &'static str> {
        let (offset, bytes) = self.atlas_directory(atlas_index).ok_or("font2-truncated")?;
        if bytes < ATLAS_HEADER_LEN {
            return Err("font2-bad-atlas");
        }
        if &self.data[offset..offset + 4] != &ATLAS_MAGIC[..] {
            return Err("font2-bad-atlas");
        }
        let ascent = read_i16(self.data, offset + 4).ok_or("font2-truncated")?;
        let descent = read_i16(self.data, offset + 6).ok_or("font2-truncated")?;
        let line_height = read_i16(self.data, offset + 8).ok_or("font2-truncated")?;
        let px = read_u16(self.data, offset + 10).ok_or("font2-truncated")?;
        let glyph_table_offset = read_u32(self.data, offset + 12).ok_or("font2-truncated")? as usize;
        let glyph_table_bytes = read_u32(self.data, offset + 16).ok_or("font2-truncated")? as usize;
        let pixel_offset = read_u32(self.data, offset + 20).ok_or("font2-truncated")? as usize;
        let pixel_bytes = read_u32(self.data, offset + 24).ok_or("font2-truncated")? as usize;
        let kerning_offset = read_u32(self.data, offset + 28).ok_or("font2-truncated")? as usize;
        let kerning_bytes = read_u32(self.data, offset + 32).ok_or("font2-truncated")? as usize;
        let weight = read_u16(self.data, offset + 36).ok_or("font2-truncated")?;
        let reserved = read_u16(self.data, offset + 38).ok_or("font2-truncated")?;

        let expected_glyph_bytes = self.glyph_count.checked_mul(GLYPH_DESC_LEN).ok_or("font2-bad-atlas")?;
        let expected_pixel_offset = ATLAS_HEADER_LEN
            .checked_add(expected_glyph_bytes)
            .ok_or("font2-bad-atlas")?;
        let expected_kerning_offset = expected_pixel_offset
            .checked_add(pixel_bytes)
            .ok_or("font2-bad-atlas")?;
        let expected_end = expected_kerning_offset
            .checked_add(kerning_bytes)
            .ok_or("font2-bad-atlas")?;
        if ascent <= 0
            || descent < 0
            || line_height <= 0
            || ascent as i32 + descent as i32 != line_height as i32
            || px == 0
            || glyph_table_offset != ATLAS_HEADER_LEN
            || glyph_table_bytes != expected_glyph_bytes
            || pixel_offset != expected_pixel_offset
            || kerning_offset != expected_kerning_offset
            || kerning_bytes % KERN_ENTRY_LEN != 0
            || expected_end != bytes
            || reserved != 0
        {
            return Err("font2-bad-atlas");
        }
        let expected_size = self.pixel_size_at(size_index).ok_or("font2-bad-atlas")?;
        let expected_weight = self.style_weight_at(style_index).ok_or("font2-bad-atlas")?;
        if px != expected_size || weight != expected_weight || px > MAX_DIMENSION as u16 {
            return Err("font2-bad-atlas");
        }

        // Glyph descriptors.
        let mut g = 0usize;
        while g < self.glyph_count {
            let base = offset + glyph_table_offset + g * GLYPH_DESC_LEN;
            let data_offset = read_u32(self.data, base).ok_or("font2-truncated")? as usize;
            let advance_q = read_u16(self.data, base + 4).ok_or("font2-truncated")?;
            let res32 = read_u32(self.data, base + 12).ok_or("font2-truncated")?;
            let width = read_u8(self.data, base + 10).ok_or("font2-truncated")?;
            let height = read_u8(self.data, base + 11).ok_or("font2-truncated")?;
            if width > MAX_DIMENSION
                || height > MAX_DIMENSION
                || (width == 0) != (height == 0)
                || advance_q > MAX_ADVANCE_Q
                || res32 != 0
            {
                return Err("font2-bad-glyph");
            }
            if width == 0 {
                if data_offset != 0 {
                    return Err("font2-bad-glyph");
                }
            } else {
                let glyph_bytes = (width as usize)
                    .checked_mul(height as usize)
                    .ok_or("font2-bad-glyph")?;
                let start = data_offset;
                let end = start.checked_add(glyph_bytes).ok_or("font2-bad-glyph")?;
                let pixel_end = pixel_offset
                    .checked_add(pixel_bytes)
                    .ok_or("font2-bad-glyph")?;
                if data_offset < pixel_offset || end > pixel_end || end > bytes {
                    return Err("font2-bad-glyph");
                }
            }
            g += 1;
        }

        // Kerning entries: sorted strictly by (left, right) key.
        let kerning_count = kerning_bytes / KERN_ENTRY_LEN;
        let mut previous_key: Option<u32> = None;
        let mut k = 0usize;
        while k < kerning_count {
            let base = offset + kerning_offset + k * KERN_ENTRY_LEN;
            let left = read_u16(self.data, base).ok_or("font2-truncated")? as usize;
            let right = read_u16(self.data, base + 2).ok_or("font2-truncated")? as usize;
            let delta = read_i16(self.data, base + 4).ok_or("font2-truncated")?;
            if left >= self.glyph_count || right >= self.glyph_count || delta == 0 {
                return Err("font2-bad-kerning");
            }
            let key = (left as u32)
                .checked_mul(self.glyph_count as u32)
                .and_then(|value| value.checked_add(right as u32))
                .ok_or("font2-bad-kerning")?;
            if let Some(prev) = previous_key {
                if key <= prev {
                    return Err("font2-bad-kerning");
                }
            }
            previous_key = Some(key);
            k += 1;
        }
        Ok(())
    }

    fn atlas_directory(&self, index: usize) -> Option<(usize, usize)> {
        if !self.valid || index >= self.atlas_count {
            return None;
        }
        let base = self.atlas_table_offset + index * 12;
        let offset = read_u32(self.data, base)? as usize;
        let bytes = read_u32(self.data, base + 4)? as usize;
        Some((offset, bytes))
    }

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

    pub fn byte_len(&self) -> usize {
        self.data.len()
    }

    pub fn glyph_count(&self) -> usize {
        self.glyph_count
    }

    pub fn atlas_count(&self) -> usize {
        self.atlas_count
    }

    pub fn size_count(&self) -> usize {
        self.size_count
    }

    pub fn style_count(&self) -> usize {
        self.style_count
    }

    pub fn fallback_index(&self) -> usize {
        self.fallback_index
    }

    pub fn pixel_size_at(&self, index: usize) -> Option<u16> {
        if !self.valid || index >= self.size_count {
            return None;
        }
        read_u16(self.data, self.size_offset + index * 4)
    }

    pub fn style_weight_at(&self, index: usize) -> Option<u16> {
        if !self.valid || index >= self.style_count {
            return None;
        }
        read_u16(self.data, self.style_offset + index * 8)
    }

    pub fn find_size_index(&self, pixel_size: i64) -> Option<usize> {
        if !self.valid || pixel_size <= 0 || pixel_size > MAX_DIMENSION as i64 {
            return None;
        }
        let mut index = 0usize;
        while index < self.size_count {
            if self.pixel_size_at(index)? as i64 == pixel_size {
                return Some(index);
            }
            index += 1;
        }
        None
    }

    pub fn find_style_index(&self, weight: u16) -> Option<usize> {
        if !self.valid {
            return None;
        }
        let mut index = 0usize;
        while index < self.style_count {
            if self.style_weight_at(index)? == weight {
                return Some(index);
            }
            index += 1;
        }
        None
    }

    /// Return the atlas index for a physical pixel size and weight.
    pub fn atlas_index(&self, pixel_size: i64, weight: u16) -> Option<usize> {
        let size = self.find_size_index(pixel_size)?;
        let style = self.find_style_index(weight)?;
        Some(size * self.style_count + style)
    }

    pub fn atlas_info(&self, atlas_index: usize) -> Option<AtlasInfo> {
        let (offset, bytes) = self.atlas_directory(atlas_index)?;
        let ascent = read_i16(self.data, offset + 4)? as i64;
        let descent = read_i16(self.data, offset + 6)? as i64;
        let line_height = read_i16(self.data, offset + 8)? as i64;
        let pixel_size = read_u16(self.data, offset + 10)?;
        let weight = read_u16(self.data, offset + 36)?;
        let kerning_bytes = read_u32(self.data, offset + 32)? as usize;
        let _ = bytes;
        Some(AtlasInfo {
            pixel_size,
            weight,
            ascent,
            descent,
            line_height,
            glyph_count: self.glyph_count,
            kerning_count: kerning_bytes / KERN_ENTRY_LEN,
        })
    }

    /// Binary search the sorted code table; returns the glyph index.
    pub fn code_index(&self, code: u32) -> Option<usize> {
        if !self.valid {
            return None;
        }
        Self::find_code(self.data, self.code_offset, self.glyph_count, code)
    }

    pub fn code_at(&self, index: usize) -> Option<u32> {
        if !self.valid || index >= self.glyph_count {
            return None;
        }
        read_u32(self.data, self.code_offset + index * 4)
    }

    pub fn glyph_by_index(&self, atlas_index: usize, glyph_index: usize) -> Option<Glyph<'a>> {
        if !self.valid || glyph_index >= self.glyph_count {
            return None;
        }
        let (offset, bytes) = self.atlas_directory(atlas_index)?;
        let base = offset + ATLAS_HEADER_LEN + glyph_index * GLYPH_DESC_LEN;
        let data_offset = read_u32(self.data, base)? as usize;
        let advance_q = read_u16(self.data, base + 4)? as i64;
        let x_offset = read_i16(self.data, base + 6)? as i64;
        let y_offset = read_i16(self.data, base + 8)? as i64;
        let width = read_u8(self.data, base + 10)? as usize;
        let height = read_u8(self.data, base + 11)? as usize;
        if width == 0 || height == 0 {
            return Some(Glyph {
                coverage: &[],
                width: 0,
                height: 0,
                x_offset,
                y_offset,
                advance_q,
            });
        }
        let start = offset.checked_add(data_offset)?;
        let length = width.checked_mul(height)?;
        let end = start.checked_add(length)?;
        let block_end = offset.checked_add(bytes)?;
        if end > block_end {
            return None;
        }
        Some(Glyph {
            coverage: self.data.get(start..end)?,
            width: width as i64,
            height: height as i64,
            x_offset,
            y_offset,
            advance_q,
        })
    }

    pub fn glyph(&self, atlas_index: usize, code: u32) -> Option<Glyph<'a>> {
        let index = self.code_index(code).unwrap_or(self.fallback_index);
        self.glyph_by_index(atlas_index, index)
    }

    pub fn kerning(&self, atlas_index: usize, left: usize, right: usize) -> i64 {
        if !self.valid || left >= self.glyph_count || right >= self.glyph_count {
            return 0;
        }
        let Some((offset, bytes)) = self.atlas_directory(atlas_index) else {
            return 0;
        };
        let Some(kerning_offset) = read_u32(self.data, offset + 28) else {
            return 0;
        };
        let Some(kerning_bytes) = read_u32(self.data, offset + 32) else {
            return 0;
        };
        let count = (kerning_bytes as usize) / KERN_ENTRY_LEN;
        let key = (left * self.glyph_count + right) as u32;
        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let base = offset + kerning_offset as usize + mid * KERN_ENTRY_LEN;
            let Some(l) = read_u16(self.data, base) else { break };
            let Some(r) = read_u16(self.data, base + 2) else { break };
            let mid_key = l as u32 * self.glyph_count as u32 + r as u32;
            if mid_key == key {
                return read_i16(self.data, base + 4).unwrap_or(0) as i64;
            }
            if mid_key < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let _ = bytes;
        0
    }

    /// Advance width in logical pixels at the active display percentage. The
    /// caller supplies the atlas selected for that percentage.
    pub fn text_width(&self, atlas_index: usize, text: &[u8]) -> i64 {
        let mut index = 0usize;
        let mut prev: Option<usize> = None;
        let mut cursor_q = 0i64;
        while index < text.len() {
            let code = decode_utf8(text, &mut index);
            let glyph_index = self.code_index(code).unwrap_or(self.fallback_index);
            if let Some(p) = prev {
                cursor_q += self.kerning(atlas_index, p, glyph_index);
            }
            if let Some(glyph) = self.glyph_by_index(atlas_index, glyph_index) {
                cursor_q += glyph.advance_q;
            }
            prev = Some(glyph_index);
        }
        round_q(cursor_q)
    }

    /// Draw UTF-8 text with the baseline at `baseline_y`. Returns the advance
    /// width in pixels.
    #[inline(never)]
    pub fn draw_text_baseline(
        &self,
        canvas: &mut Canvas,
        atlas_index: usize,
        x: i64,
        baseline_y: i64,
        text: &[u8],
        color: Color,
    ) -> i64 {
        let mut index = 0usize;
        let mut prev: Option<usize> = None;
        let mut cursor_q = 0i64;
        while index < text.len() {
            let code = decode_utf8(text, &mut index);
            let glyph_index = self.code_index(code).unwrap_or(self.fallback_index);
            if let Some(p) = prev {
                cursor_q += self.kerning(atlas_index, p, glyph_index);
            }
            if let Some(glyph) = self.glyph_by_index(atlas_index, glyph_index) {
                if glyph.width > 0 && glyph.height > 0 {
                    let pen_x = x + (cursor_q >> 2) + glyph.x_offset;
                    let pen_y = baseline_y + glyph.y_offset;
                    let mut row = 0i64;
                    while row < glyph.height {
                        let mut col = 0i64;
                        let base = (row as usize) * (glyph.width as usize);
                        while col < glyph.width {
                            let coverage = glyph.coverage[base + col as usize];
                            if coverage != 0 {
                                blend_pixel(
                                    canvas,
                                    pen_x + col,
                                    pen_y + row,
                                    color,
                                    coverage,
                                );
                            }
                            col += 1;
                        }
                        row += 1;
                    }
                }
                cursor_q += glyph.advance_q;
            }
            prev = Some(glyph_index);
        }
        round_q(cursor_q)
    }

    /// Draw UTF-8 text with its top edge at `y` (line box uses the atlas
    /// ascent). Returns the advance width in pixels.
    #[inline(never)]
    pub fn draw_text_top(
        &self,
        canvas: &mut Canvas,
        atlas_index: usize,
        x: i64,
        y: i64,
        text: &[u8],
        color: Color,
    ) -> i64 {
        let ascent = self
            .atlas_info(atlas_index)
            .map(|info| info.ascent)
            .unwrap_or(0);
        self.draw_text_baseline(canvas, atlas_index, x, y + ascent, text, color)
    }
}

fn round_q(value: i64) -> i64 {
    if value >= 0 {
        (value + 2) / 4
    } else {
        -((-value + 2) / 4)
    }
}

fn blend_channel(dst: u8, src: u8, linear_coverage: u32) -> u8 {
    let dl = GAMMA_COVERAGE[dst as usize] as i64;
    let sl = GAMMA_COVERAGE[src as usize] as i64;
    let delta = sl - dl;
    let mixed = if delta >= 0 {
        (delta * linear_coverage as i64 + 127) / 255
    } else {
        -((-delta * linear_coverage as i64 + 127) / 255)
    };
    let linear = (dl + mixed).clamp(0, 255) as usize;
    GAMMA_ENCODE[linear]
}

/// Blend one coverage sample into a clipped Canvas pixel. No RGB subpixel
/// colour is used: coverage scales the source colour in linear light.
pub fn blend_pixel(canvas: &mut Canvas, x: i64, y: i64, color: Color, coverage: u8) {
    if coverage == 0 {
        return;
    }
    let Some(dst) = canvas.pixel_at(x, y) else {
        return;
    };
    if coverage == 255 {
        canvas.pixel(x, y, color);
        return;
    }
    let cov = GAMMA_COVERAGE[coverage as usize] as u32;
    let r = blend_channel(((dst >> 16) & 0xFF) as u8, ((color >> 16) & 0xFF) as u8, cov);
    let g = blend_channel(((dst >> 8) & 0xFF) as u8, ((color >> 8) & 0xFF) as u8, cov);
    let b = blend_channel((dst & 0xFF) as u8, (color & 0xFF) as u8, cov);
    let out = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
    canvas.pixel(x, y, out);
}

/// Decode one UTF-8 scalar value; invalid sequences return U+FFFD and consume
/// one byte (same rules as the console renderer).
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
