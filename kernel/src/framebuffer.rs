//! Milestone 0 boot screen.
//!
//! This is not the desktop. It draws an original Forgeframe boot screen into the
//! framebuffer that the bootloader provided, honouring the reported pitch, bits
//! per pixel, and channel masks. Everything here is plain pixel arithmetic: no
//! GPU driver, no compositor, no fonts from other systems. The 5x7 glyphs below
//! were drawn for this project and are stored as row bitmaps.

use core::fmt::Write as _;

use crate::limine::Framebuffer;

#[derive(Clone, Copy)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

const BACKGROUND_TOP: Rgb = Rgb { r: 0x0c, g: 0x0f, b: 0x14 };
const BACKGROUND_BOTTOM: Rgb = Rgb { r: 0x13, g: 0x18, b: 0x22 };
const EMBER: Rgb = Rgb { r: 0xff, g: 0x8a, b: 0x3d };
const AMBER: Rgb = Rgb { r: 0xff, g: 0xc2, b: 0x57 };
const STEEL: Rgb = Rgb { r: 0x5c, g: 0x6b, b: 0x82 };
const TEXT: Rgb = Rgb { r: 0xe8, g: 0xeb, b: 0xf1 };
const MUTED: Rgb = Rgb { r: 0x93, g: 0x9d, b: 0xad };

#[derive(Clone, Copy, PartialEq, Eq)]
enum PixelKind {
    U32,
    U16,
    Bytes3,
}

#[derive(Clone, Copy)]
struct Mask {
    size: u8,
    shift: u8,
}

struct Canvas {
    base: *mut u8,
    width: i64,
    height: i64,
    pitch: i64,
    kind: PixelKind,
    red: Mask,
    green: Mask,
    blue: Mask,
}

impl Canvas {
    /// Validate the bootloader description and build a drawing surface.
    ///
    /// Returns `None` when the format is not one this kernel can write safely.
    /// The caller logs that condition and keeps booting on serial.
    fn new(fb: &Framebuffer) -> Option<Self> {
        if fb.address.is_null() || fb.width == 0 || fb.height == 0 {
            return None;
        }
        // 1 == LIMINE_FRAMEBUFFER_RGB.
        if fb.memory_model != 1 {
            return None;
        }
        let bytes_per_pixel: u64 = match fb.bpp {
            32 => 4,
            24 => 3,
            16 => 2,
            _ => return None,
        };
        // A pitch smaller than one row would make rows overlap.
        if fb.pitch < fb.width * bytes_per_pixel {
            return None;
        }

        let base_addr = fb.address as usize;
        let kind = match bytes_per_pixel {
            // `write_volatile` on a u32/u16 needs a correctly aligned address.
            4 if base_addr % 4 == 0 && fb.pitch % 4 == 0 => PixelKind::U32,
            2 if base_addr % 2 == 0 && fb.pitch % 2 == 0 => PixelKind::U16,
            3 => PixelKind::Bytes3,
            _ => return None,
        };

        // Each channel must be 1..=8 bits and fit in the pixel.
        let valid = |m: (u8, u8)| m.0 >= 1 && m.0 <= 8 && (m.1 as u32 + m.0 as u32) <= fb.bpp as u32;
        if !valid((fb.red_mask_size, fb.red_mask_shift))
            || !valid((fb.green_mask_size, fb.green_mask_shift))
            || !valid((fb.blue_mask_size, fb.blue_mask_shift))
        {
            return None;
        }

        Some(Self {
            base: fb.address as *mut u8,
            width: fb.width as i64,
            height: fb.height as i64,
            pitch: fb.pitch as i64,
            kind,
            red: Mask { size: fb.red_mask_size, shift: fb.red_mask_shift },
            green: Mask { size: fb.green_mask_size, shift: fb.green_mask_shift },
            blue: Mask { size: fb.blue_mask_size, shift: fb.blue_mask_shift },
        })
    }

    #[inline]
    fn pack(&self, c: Rgb) -> u32 {
        fn channel(value: u8, mask: Mask) -> u32 {
            if mask.size == 0 {
                return 0;
            }
            // Keep the top `size` bits so 5-6-5 and 8-8-8 both map sensibly.
            let v = (value as u32) >> (8 - mask.size);
            v << mask.shift
        }
        channel(c.r, self.red) | channel(c.g, self.green) | channel(c.b, self.blue)
    }

    #[inline]
    fn store(&self, x: i64, y: i64, value: u32) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let bytes_per_pixel = match self.kind {
            PixelKind::U32 => 4,
            PixelKind::U16 => 2,
            PixelKind::Bytes3 => 3,
        };
        let offset = y * self.pitch + x * bytes_per_pixel;
        // SAFETY: the bootloader reported a mapped framebuffer of at least
        // `pitch * height` bytes at `base`; `x` and `y` were bounds-checked
        // above, and `Canvas::new` rejected a pitch smaller than one row. The
        // alignment of each write is guaranteed by the kind chosen there.
        let pixel = unsafe { self.base.add(offset as usize) };
        unsafe {
            match self.kind {
                PixelKind::U32 => core::ptr::write_volatile(pixel as *mut u32, value),
                PixelKind::U16 => core::ptr::write_volatile(pixel as *mut u16, value as u16),
                PixelKind::Bytes3 => {
                    core::ptr::write_volatile(pixel, value as u8);
                    core::ptr::write_volatile(pixel.add(1), (value >> 8) as u8);
                    core::ptr::write_volatile(pixel.add(2), (value >> 16) as u8);
                }
            }
        }
    }

    fn fill_rect(&self, x: i64, y: i64, w: i64, h: i64, color: Rgb) {
        if w <= 0 || h <= 0 {
            return;
        }
        let value = self.pack(color);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        let mut py = y0;
        while py < y1 {
            let mut px = x0;
            while px < x1 {
                self.store(px, py, value);
                px += 1;
            }
            py += 1;
        }
    }

    /// Vertical gradient over the whole screen, one row per step.
    fn fill_vertical_gradient(&self, top: Rgb, bottom: Rgb) {
        if self.height <= 0 {
            return;
        }
        let last = (self.height - 1).max(1);
        let mut y = 0;
        while y < self.height {
            let t = y * 255 / last;
            let mix = |a: u8, b: u8| -> u8 {
                ((a as i64 * (255 - t) + b as i64 * t) / 255) as u8
            };
            let color = Rgb {
                r: mix(top.r, bottom.r),
                g: mix(top.g, bottom.g),
                b: mix(top.b, bottom.b),
            };
            self.fill_rect(0, y, self.width, 1, color);
            y += 1;
        }
    }

    fn draw_text(&self, x: i64, y: i64, text: &str, scale: i64, color: Rgb) {
        let mut cursor = x;
        for ch in text.chars() {
            match glyph_index(ch) {
                Some(index) => {
                    draw_glyph(self, cursor, y, index, scale, color);
                }
                None => {}
            }
            cursor += 6 * scale;
        }
    }
}

/// Width in pixels of `text` at `scale` (5 columns plus 1 column of spacing).
fn text_width(text: &str, scale: i64) -> i64 {
    let count = text.chars().count() as i64;
    if count == 0 {
        0
    } else {
        count * 6 * scale - scale
    }
}

fn draw_glyph(canvas: &Canvas, x: i64, y: i64, index: usize, scale: i64, color: Rgb) {
    let rows = FONT[index];
    let mut row = 0;
    while row < 7 {
        let bits = rows[row];
        let mut col = 0;
        while col < 5 {
            if bits & (1 << (4 - col)) != 0 {
                // Merge horizontally adjacent set bits into one fill.
                let start = col;
                while col < 5 && bits & (1 << (4 - col)) != 0 {
                    col += 1;
                }
                canvas.fill_rect(
                    x + start * scale,
                    y + row as i64 * scale,
                    (col - start) * scale,
                    scale,
                    color,
                );
            } else {
                col += 1;
            }
        }
        row += 1;
    }
}

fn glyph_index(ch: char) -> Option<usize> {
    let c = ch.to_ascii_uppercase();
    let index = match c {
        'A'..='Z' => c as usize - 'A' as usize,
        '0'..='9' => 26 + (c as usize - '0' as usize),
        ' ' => 36,
        '-' => 37,
        '/' => 38,
        ':' => 39,
        '.' => 40,
        _ => return None,
    };
    Some(index)
}

/// 5x7 glyphs, row-major. Bit 4 is the leftmost pixel: `0b01110` is `.###.`.
const FONT: [[u8; 7]; 41] = [
    // A
    [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
    // B
    [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
    // C
    [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
    // D
    [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100],
    // E
    [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
    // F
    [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
    // G
    [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111],
    // H
    [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
    // I
    [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
    // J
    [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
    // K
    [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
    // L
    [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
    // M
    [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
    // N
    [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
    // O
    [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
    // P
    [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
    // Q
    [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
    // R
    [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
    // S
    [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
    // T
    [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
    // U
    [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
    // V
    [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
    // W
    [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b11011, 0b10001],
    // X
    [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
    // Y
    [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
    // Z
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
    // 0
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
    // 1
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
    // 2
    [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
    // 3
    [0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110],
    // 4
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
    // 5
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
    // 6
    [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
    // 7
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
    // 8
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
    // 9
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
    // space
    [0, 0, 0, 0, 0, 0, 0],
    // -
    [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000],
    // /
    [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
    // :
    [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
    // .
    [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00100, 0b00100],
];

/// Fixed-size text line, so boot drawing needs no allocator.
struct Line {
    bytes: [u8; 96],
    len: usize,
}

impl Line {
    fn new() -> Self {
        Self { bytes: [0; 96], len: 0 }
    }

    fn as_str(&self) -> &str {
        // SAFETY: only whole `&str` slices are appended below, so the bytes are
        // valid UTF-8. The buffer cannot split a character because `write_str`
        // is only called with complete fragments.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        if self.len + bytes.len() > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.len..self.len + bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
        Ok(())
    }
}

/// Draw the Milestone 0 boot screen.
///
/// Returns `false` if the framebuffer format is unsupported. The caller must
/// report that as a skipped screen, not as a successful draw.
pub fn draw_boot_screen(fb: &Framebuffer, usable_mib: u64) -> bool {
    let Some(canvas) = Canvas::new(fb) else {
        return false;
    };

    canvas.fill_vertical_gradient(BACKGROUND_TOP, BACKGROUND_BOTTOM);

    let width = canvas.width;
    let height = canvas.height;

    // Scale the wordmark with the screen, then derive the smaller text scale.
    let title_scale = (width / 170).clamp(3, 14);
    let small_scale = (title_scale / 3).max(2);
    let title = "FORGEFRAME";
    let subtitle = "MILESTONE 0 / FIRST BOOT";

    let title_w = text_width(title, title_scale);
    let emblem = 8 * title_scale;
    let emblem_gap = 3 * title_scale;
    let header_w = emblem + emblem_gap + title_w;

    let subtitle_w = text_width(subtitle, small_scale);
    let rule_h = (title_scale / 2).max(2);
    let gap_after_title = 2 * title_scale;
    let gap_after_rule = 3 * small_scale;
    let line_step = 11 * small_scale;
    let info_lines = 4;
    let header_h = 7 * title_scale;
    let subtitle_h = 7 * small_scale;
    let info_h = (info_lines as i64 - 1) * line_step + 7 * small_scale;

    let block_h = header_h
        + gap_after_title
        + rule_h
        + gap_after_rule
        + subtitle_h
        + 3 * small_scale
        + info_h;

    let mut y = ((height - block_h) / 2).max(2 * small_scale);
    let header_x = (width - header_w) / 2;

    // Emblem: an original ember diamond, one horizontal span per row.
    let radius = emblem / 2;
    let centre_x = header_x + radius;
    let centre_y = y + header_h / 2;
    let mut dy = -radius;
    while dy <= radius {
        let span = radius - dy.abs();
        canvas.fill_rect(
            centre_x - span,
            centre_y + dy,
            span * 2 + 1,
            (title_scale / 2).max(1),
            if dy < 0 { EMBER } else { AMBER },
        );
        dy += 1;
    }

    canvas.draw_text(
        header_x + emblem + emblem_gap,
        y,
        title,
        title_scale,
        TEXT,
    );

    y += header_h + gap_after_title;

    // Accent rule under the wordmark, fading from ember to steel.
    let rule_w = header_w;
    let rule_x = (width - rule_w) / 2;
    let steps = 32;
    let step_w = (rule_w / steps).max(1);
    let mut i = 0;
    while i < steps {
        let t = i * 255 / (steps - 1);
        let mix = |a: u8, b: u8| -> u8 {
            ((a as i64 * (255 - t) + b as i64 * t) / 255) as u8
        };
        canvas.fill_rect(
            rule_x + i * step_w,
            y,
            step_w,
            rule_h,
            Rgb {
                r: mix(EMBER.r, STEEL.r),
                g: mix(EMBER.g, STEEL.g),
                b: mix(EMBER.b, STEEL.b),
            },
        );
        i += 1;
    }

    y += rule_h + gap_after_rule;

    canvas.draw_text(
        (width - subtitle_w) / 2,
        y,
        subtitle,
        small_scale,
        EMBER,
    );

    y += subtitle_h + 3 * small_scale;

    // The information block is centred as a block, with a shared left edge.
    let mut lines: [Line; 4] = [Line::new(), Line::new(), Line::new(), Line::new()];
    let _ = write!(&mut lines[0], "X86_64 / UEFI / LIMINE");
    let _ = write!(
        &mut lines[1],
        "MEMORY {} MIB USABLE - BOOTLOADER DATA",
        usable_mib
    );
    let _ = write!(
        &mut lines[2],
        "FRAMEBUFFER {}X{} PITCH {} BPP {}",
        width,
        height,
        canvas.pitch,
        fb.bpp
    );
    let _ = write!(&mut lines[3], "SERIAL COM1 ONLINE - KERNEL ENTRY OK");

    let mut widest = 0;
    for text in lines.iter() {
        widest = widest.max(text_width(text.as_str(), small_scale));
    }
    let info_x = (width - widest) / 2;
    for (index, text) in lines.iter().enumerate() {
        canvas.draw_text(
            info_x,
            y + index as i64 * line_step,
            text.as_str(),
            small_scale,
            MUTED,
        );
    }

    // Bottom edge: a thin two-tone strip, the same motif as the top rule.
    let strip_h = (height / 200).max(2);
    canvas.fill_rect(0, height - strip_h, width / 4, strip_h, EMBER);
    canvas.fill_rect(width / 4, height - strip_h, width / 4, strip_h, AMBER);
    canvas.fill_rect(
        width / 2,
        height - strip_h,
        width / 2,
        strip_h,
        BACKGROUND_BOTTOM,
    );

    true
}
