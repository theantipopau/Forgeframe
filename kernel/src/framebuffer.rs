//! Boot screen.
//!
//! This is not the desktop. It draws the Forgeframe logo (mark above the
//! wordmark) into the framebuffer that the bootloader provided, honouring the
//! reported pitch, bits per pixel, and channel masks. The logo is generated at
//! build time from the source PNGs in `imgs/` by `scripts/logo_asset.py` as a
//! palette-plus-RLE stream with alpha, embedded as `build/generated/boot_logo.bin`.
//!
//! The embedded logo is untrusted input. Every header, dimension, run, palette
//! index, and framebuffer write is bounds-checked; malformed data falls back to
//! the text status line. The Forgeframe Console 8x16 bitmap font (with its
//! hand-drawn 16x32 ASCII high-resolution form; other ranges 2x2 generated)
//! draws the status line under the logo
//! and the framebuffer shell console; its embedded blob is validated as
//! untrusted input too. All visible pixels are alpha-blended onto the
//! documented dark background colour [`BACKGROUND`].

use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::limine::Framebuffer;

#[path = "font.rs"]
mod font;

#[derive(Clone, Copy)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

/// Documented dark background colour (`#0c0f14`) for the boot screen.
const BACKGROUND: Rgb = Rgb { r: 0x0c, g: 0x0f, b: 0x14 };
const MUTED: Rgb = Rgb { r: 0x93, g: 0x9d, b: 0xad };
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
const TEXT: Rgb = Rgb { r: 0xe8, g: 0xeb, b: 0xf1 };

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
        let valid = |m: (u8, u8)| {
            m.0 >= 1 && m.0 <= 8 && (m.1 as u32 + m.0 as u32) <= fb.bpp as u32
        };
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

    /// Alpha-blend one logo pixel onto the documented background colour.
    /// Out-of-range coordinates are ignored, so a malformed layout can never
    /// write outside the canvas.
    #[inline]
    fn blend_pixel(&self, x: i64, y: i64, r: u8, g: u8, b: u8, a: u8) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height || a == 0 {
            return;
        }
        let blend = |src: u8, bg: u8| -> u8 {
            if a == 255 {
                src
            } else {
                ((src as u32 * a as u32 + bg as u32 * (255 - a as u32) + 127) / 255) as u8
            }
        };
        let color = Rgb {
            r: blend(r, BACKGROUND.r),
            g: blend(g, BACKGROUND.g),
            b: blend(b, BACKGROUND.b),
        };
        self.store(x, y, self.pack(color));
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

    fn clear(&self, color: Rgb) {
        self.fill_rect(0, 0, self.width, self.height, color);
    }

    fn draw_text(
        &self,
        font: &font::ConsoleFont<'_>,
        x: i64,
        y: i64,
        text: &str,
        scale: i64,
        color: Rgb,
    ) {
        let mut cursor = x;
        for ch in text.chars() {
            font.for_each_run(ch as u32, scale, |dx, dy, w, h| {
                self.fill_rect(cursor + dx, y + dy, w, h, color);
            });
            cursor += font::CELL_WIDTH * scale;
        }
    }
}

/// Width in pixels of `text` at `scale` in 8-pixel cells.
fn text_width(text: &str, scale: i64) -> i64 {
    text.chars().count() as i64 * font::CELL_WIDTH * scale
}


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

// ---------------------------------------------------------------------------
// Embedded boot logo: palette + RLE, alpha-blended onto BACKGROUND.
// ---------------------------------------------------------------------------

static BOOT_LOGO: &[u8] = include_bytes!("../../build/generated/boot_logo.bin");

const LOGO_MAGIC: &[u8; 8] = b"FFLOGO1\0";
const LOGO_VERSION: u8 = 1;
const LOGO_IMAGE_COUNT: u8 = 2;
const MAX_LOGO_DIMENSION: u32 = 4096;
const MAX_LOGO_PIXELS: u64 = 1_000_000;
const MAX_LOGO_DIVISOR: u32 = 8;

struct Cursor<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], &'static str> {
        let end = self
            .position
            .checked_add(count)
            .ok_or("logo-truncated")?;
        if end > self.data.len() {
            return Err("logo-truncated");
        }
        let slice = &self.data[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, &'static str> {
        let bytes = self.take(2)?;
        Ok((bytes[0] as u16) | ((bytes[1] as u16) << 8))
    }

    fn u32(&mut self) -> Result<u32, &'static str> {
        let bytes = self.take(4)?;
        Ok((bytes[0] as u32)
            | ((bytes[1] as u32) << 8)
            | ((bytes[2] as u32) << 16)
            | ((bytes[3] as u32) << 24))
    }
}

struct LogoImage<'a> {
    width: u32,
    height: u32,
    palette: &'a [u8],
    palette_count: usize,
    stream: &'a [u8],
}

struct LogoAssets<'a> {
    mark: LogoImage<'a>,
    wordmark: LogoImage<'a>,
}

impl<'a> LogoImage<'a> {
    fn pixels(&self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

fn parse_logo_image<'a>(cursor: &mut Cursor<'a>) -> Result<LogoImage<'a>, &'static str> {
    let width = cursor.u16()? as u32;
    let height = cursor.u16()? as u32;
    let palette_count = cursor.u16()? as usize;
    let flags = cursor.u8()?;
    let reserved = cursor.u8()?;
    let stream_length = cursor.u32()? as usize;
    if width == 0
        || height == 0
        || width > MAX_LOGO_DIMENSION
        || height > MAX_LOGO_DIMENSION
    {
        return Err("logo-bad-dimensions");
    }
    let pixels = width as u64 * height as u64;
    if pixels > MAX_LOGO_PIXELS {
        return Err("logo-bad-dimensions");
    }
    if palette_count == 0 || palette_count > 256 {
        return Err("logo-bad-palette");
    }
    if flags != 0 || reserved != 0 {
        return Err("logo-bad-flags");
    }
    let palette = cursor.take(palette_count.checked_mul(4).ok_or("logo-truncated")?)?;
    let stream = cursor.take(stream_length)?;
    let image = LogoImage { width, height, palette, palette_count, stream };
    // Validate every run and palette index without writing anywhere.
    decode_rle(&image, |_, _, _, _, _, _| {})?;
    Ok(image)
}

fn parse_logo_blob<'a>(data: &'a [u8]) -> Result<LogoAssets<'a>, &'static str> {
    let mut cursor = Cursor::new(data);
    if cursor.take(8)? != LOGO_MAGIC {
        return Err("logo-bad-magic");
    }
    if cursor.u8()? != LOGO_VERSION {
        return Err("logo-bad-version");
    }
    if cursor.u8()? != LOGO_IMAGE_COUNT {
        return Err("logo-bad-image-count");
    }
    if cursor.u16()? != 0 {
        return Err("logo-bad-reserved");
    }
    let mark = parse_logo_image(&mut cursor)?;
    let wordmark = parse_logo_image(&mut cursor)?;
    if cursor.position != data.len() {
        return Err("logo-trailing-data");
    }
    Ok(LogoAssets { mark, wordmark })
}

/// Walk a validated RLE stream. Calls `run(start_pixel, count, r, g, b, a)`
/// for each run after bounds-checking its palette index and pixel range.
fn decode_rle(
    image: &LogoImage<'_>,
    mut run: impl FnMut(u64, u32, u8, u8, u8, u8),
) -> Result<(), &'static str> {
    let total = image.pixels();
    let stream = image.stream;
    let mut position = 0usize;
    let mut pixel = 0u64;
    while position < stream.len() {
        let first = stream[position];
        position += 1;
        let count: u32 = if first == 0 {
            return Err("logo-bad-run");
        } else if first == 255 {
            if position + 2 > stream.len() {
                return Err("logo-truncated");
            }
            let extended = (stream[position] as u32) | ((stream[position + 1] as u32) << 8);
            position += 2;
            if extended == 0 {
                return Err("logo-bad-run");
            }
            extended
        } else {
            first as u32
        };
        if position >= stream.len() {
            return Err("logo-truncated");
        }
        let index = stream[position] as usize;
        position += 1;
        if index >= image.palette_count {
            return Err("logo-palette-index");
        }
        let end = pixel.checked_add(count as u64).ok_or("logo-run-past-end")?;
        if end > total {
            return Err("logo-run-past-end");
        }
        let entry = &image.palette[index * 4..index * 4 + 4];
        run(pixel, count, entry[0], entry[1], entry[2], entry[3]);
        pixel = end;
    }
    if pixel != total {
        return Err("logo-short-image");
    }
    Ok(())
}

fn draw_logo_image(
    canvas: &Canvas,
    image: &LogoImage<'_>,
    origin_x: i64,
    origin_y: i64,
    divisor: u32,
) -> Result<(), &'static str> {
    let width = image.width;
    decode_rle(image, |start, count, r, g, b, a| {
        if a == 0 {
            return;
        }
        let mut offset = 0u32;
        while offset < count {
            let position = start + offset as u64;
            let source_x = (position % width as u64) as u32;
            let source_y = (position / width as u64) as u32;
            if source_x % divisor == 0 && source_y % divisor == 0 {
                let x = origin_x + (source_x / divisor) as i64;
                let y = origin_y + (source_y / divisor) as i64;
                // `blend_pixel` bounds-checks the destination write itself.
                canvas.blend_pixel(x, y, r, g, b, a);
            }
            offset += 1;
        }
    })
}

// ---------------------------------------------------------------------------
// Text status line and boot-screen layout.
// ---------------------------------------------------------------------------

fn build_status_lines(
    width: i64,
    height: i64,
    pitch: i64,
    bpp: u16,
    usable_mib: u64,
) -> [Line; 4] {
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
        pitch,
        bpp
    );
    let _ = write!(&mut lines[3], "SERIAL COM1 ONLINE - KERNEL ENTRY OK");
    lines
}

fn status_scale_for(lines: &[Line; 4], width: i64) -> i64 {
    let mut widest = 0i64;
    for line in lines {
        widest = widest.max(text_width(line.as_str(), 2));
    }
    if widest + 16 <= width {
        2
    } else {
        1
    }
}

fn status_block_height(scale: i64) -> i64 {
    // Four lines of 8x16 cells.
    4 * font::CELL_HEIGHT * scale
}

fn draw_status_block(
    canvas: &Canvas,
    lines: &[Line; 4],
    scale: i64,
    top: i64,
) {
    let font = font::console_font();
    let mut widest = 0i64;
    for line in lines {
        widest = widest.max(text_width(line.as_str(), scale));
    }
    let left = (canvas.width - widest) / 2;
    for (index, line) in lines.iter().enumerate() {
        canvas.draw_text(
            &font,
            left,
            top + index as i64 * font::CELL_HEIGHT * scale,
            line.as_str(),
            scale,
            MUTED,
        );
    }
}

#[derive(Clone, Copy)]
struct BootLayout {
    divisor: u32,
    mark_width: u32,
    mark_height: u32,
    wordmark_width: u32,
    wordmark_height: u32,
    gap: u32,
    logo_y: i64,
    status_y: i64,
    status_scale: i64,
}

fn choose_layout(
    width: i64,
    height: i64,
    mark_width: u32,
    mark_height: u32,
    wordmark_width: u32,
    wordmark_height: u32,
    status_scale: i64,
) -> Option<BootLayout> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let status_height = status_block_height(status_scale);
    let status_gap = 28;
    let mut divisor = 1;
    while divisor <= MAX_LOGO_DIVISOR {
        let mark_w = (mark_width / divisor).max(1);
        let mark_h = (mark_height / divisor).max(1);
        let word_w = (wordmark_width / divisor).max(1);
        let word_h = (wordmark_height / divisor).max(1);
        let gap = (20 / divisor).max(4);
        let logo_w = mark_w.max(word_w);
        let logo_h = mark_h
            .saturating_add(gap)
            .saturating_add(word_h);
        let total_h = logo_h as i64 + status_gap + status_height;
        let fits = (logo_w as i64) + 16 <= width && total_h + 16 <= height;
        if fits {
            let logo_y = (height - total_h) / 2;
            return Some(BootLayout {
                divisor,
                mark_width: mark_w,
                mark_height: mark_h,
                wordmark_width: word_w,
                wordmark_height: word_h,
                gap,
                logo_y,
                status_y: logo_y + logo_h as i64 + status_gap,
                status_scale,
            });
        }
        divisor += 1;
    }
    None
}

/// Result of one boot-screen render, logged by the caller.
pub enum BootScreenOutcome {
    Logo {
        divisor: u32,
        mark_width: u32,
        mark_height: u32,
        wordmark_width: u32,
        wordmark_height: u32,
        status_scale: i64,
    },
    TextFallback {
        reason: &'static str,
    },
    Unsupported,
}

/// Render the boot screen into a validated canvas. The logo data is untrusted:
/// any header, dimension, run, or palette error falls back to the text status
/// line after filling the screen with `BACKGROUND`.
fn render_on_canvas(
    canvas: &Canvas,
    fb_width: i64,
    fb_height: i64,
    pitch: i64,
    bpp: u16,
    usable_mib: u64,
    logo_data: &[u8],
) -> BootScreenOutcome {
    canvas.clear(BACKGROUND);
    let lines = build_status_lines(fb_width, fb_height, pitch, bpp, usable_mib);
    let status_scale = status_scale_for(&lines, fb_width);

    let draw_text_fallback = |reason: &'static str| -> BootScreenOutcome {
        canvas.clear(BACKGROUND);
        let status_height = status_block_height(status_scale);
        let top = ((canvas.height - status_height) / 2).max(0);
        draw_status_block(canvas, &lines, status_scale, top);
        BootScreenOutcome::TextFallback { reason }
    };

    let assets = match parse_logo_blob(logo_data) {
        Ok(assets) => assets,
        Err(reason) => return draw_text_fallback(reason),
    };
    let Some(layout) = choose_layout(
        fb_width,
        fb_height,
        assets.mark.width,
        assets.mark.height,
        assets.wordmark.width,
        assets.wordmark.height,
        status_scale,
    ) else {
        return draw_text_fallback("logo-too-small");
    };

    let mark_x = (fb_width - layout.mark_width as i64) / 2;
    let word_x = (fb_width - layout.wordmark_width as i64) / 2;
    let word_y = layout.logo_y + layout.mark_height as i64 + layout.gap as i64;
    if draw_logo_image(canvas, &assets.mark, mark_x, layout.logo_y, layout.divisor).is_err()
        || draw_logo_image(canvas, &assets.wordmark, word_x, word_y, layout.divisor).is_err()
    {
        return draw_text_fallback("logo-decode-failed");
    }
    draw_status_block(canvas, &lines, layout.status_scale, layout.status_y);
    BootScreenOutcome::Logo {
        divisor: layout.divisor,
        mark_width: layout.mark_width,
        mark_height: layout.mark_height,
        wordmark_width: layout.wordmark_width,
        wordmark_height: layout.wordmark_height,
        status_scale: layout.status_scale,
    }
}

/// Draw the boot screen with the embedded logo.
///
/// Returns `Unsupported` when the framebuffer format cannot be written safely.
/// Malformed or oversized logo data returns `TextFallback` with a stable reason.
pub fn draw_boot_screen(fb: &Framebuffer, usable_mib: u64) -> BootScreenOutcome {
    let Some(canvas) = Canvas::new(fb) else {
        return BootScreenOutcome::Unsupported;
    };
    render_on_canvas(
        &canvas,
        fb.width as i64,
        fb.height as i64,
        fb.pitch as i64,
        fb.bpp,
        usable_mib,
        BOOT_LOGO,
    )
}

/// On-screen boot log (`forgeframe.bootlog=screen`): text lines drawn with the
/// console font on the validated framebuffer, no allocator. When the option is
/// absent every function returns at once and the normal boot screen is used.
const BOOTLOG_MAX_LINES: usize = 48;
const BOOTLOG_LINE_BYTES: usize = 80;
const BOOTLOG_TEXT: Rgb = Rgb { r: 0xe8, g: 0xeb, b: 0xf1 };
const BOOTLOG_HEADER: &str = "FORGEFRAME BOOT LOG - forgeframe.bootlog=screen";

struct BootLog {
    count: usize,
    lines: [[u8; BOOTLOG_LINE_BYTES]; BOOTLOG_MAX_LINES],
    lengths: [usize; BOOTLOG_MAX_LINES],
}

impl BootLog {
    const fn new() -> Self {
        Self {
            count: 0,
            lines: [[0; BOOTLOG_LINE_BYTES]; BOOTLOG_MAX_LINES],
            lengths: [0; BOOTLOG_MAX_LINES],
        }
    }
}

static BOOTLOG_ENABLED: AtomicBool = AtomicBool::new(false);
static mut BOOTLOG: BootLog = BootLog::new();

/// True when the on-screen boot log is enabled for this boot.
pub fn bootlog_active() -> bool {
    BOOTLOG_ENABLED.load(Ordering::Acquire)
}

fn bootlog_redraw() {
    let Some(fb) = crate::limine::framebuffer() else {
        return;
    };
    let Some(canvas) = Canvas::new(fb) else {
        return;
    };
    canvas.clear(BACKGROUND);
    let font = font::console_font();
    let cell_h = font::CELL_HEIGHT;
    let margin = cell_h;
    canvas.draw_text(&font, margin, margin, BOOTLOG_HEADER, 1, MUTED);
    // SAFETY: single-threaded early boot; bootlog_stage and bootlog_redraw
    // only run with interrupts disabled on the boot path.
    let log = unsafe { &*core::ptr::addr_of!(BOOTLOG) };
    let max_rows = (((canvas.height - 2 * margin).max(cell_h)) / cell_h) as usize;
    let visible = max_rows.saturating_sub(1).min(BOOTLOG_MAX_LINES);
    let total = log.count.min(visible);
    let start = log.count - total;
    for row in 0..total {
        let index = (start + row) % BOOTLOG_MAX_LINES;
        let len = log.lengths[index].min(BOOTLOG_LINE_BYTES);
        if let Ok(text) = core::str::from_utf8(&log.lines[index][..len]) {
            let y = margin + (row as i64 + 1) * cell_h;
            canvas.draw_text(&font, margin, y, text, 1, BOOTLOG_TEXT);
        }
    }
}

/// Enable the on-screen log when the command line asks for it and draw the
/// header. The owned boot screen is skipped later while this is active.
pub fn bootlog_begin() {
    if !crate::limine::bootlog_screen_requested() {
        return;
    }
    // SAFETY: single-threaded early boot; reset before any stage is added.
    unsafe {
        *core::ptr::addr_of_mut!(BOOTLOG) = BootLog::new();
    }
    BOOTLOG_ENABLED.store(true, Ordering::Release);
    bootlog_redraw();
    crate::kprintln!("FORGEFRAME: bootlog enabled mode=screen source=cmdline target=framebuffer");
}

/// Add one `> stage` line to the on-screen log and redraw the visible lines.
pub fn bootlog_stage(stage: &str) {
    if !bootlog_active() {
        return;
    }
    let bytes = stage.as_bytes();
    // SAFETY: single-threaded early boot; BOOTLOG was reset by bootlog_begin.
    unsafe {
        let log = &mut *core::ptr::addr_of_mut!(BOOTLOG);
        let slot = log.count % BOOTLOG_MAX_LINES;
        log.lines[slot][0] = b'>';
        log.lines[slot][1] = b' ';
        let copy_len = bytes.len().min(BOOTLOG_LINE_BYTES - 2);
        log.lines[slot][2..2 + copy_len].copy_from_slice(&bytes[..copy_len]);
        log.lengths[slot] = 2 + copy_len;
        log.count = log.count.wrapping_add(1);
    }
    bootlog_redraw();
}

/// Malformed-data fixtures and layout checks for the M3B gate. Each malformed
/// blob must fall back to the text status line without a fault or an
/// out-of-bounds write (proved by canaries around a stack canvas).
#[cfg(feature = "m3b-gate-test")]
pub fn run_boot_logo_fixtures() -> bool {
    use crate::kprintln;

    // Two valid 1x1 images, except where the fixture mutates one field.
    const BAD_RUN_PAST_END: [u8; 48] = [
        b'F', b'F', b'L', b'O', b'G', b'O', b'1', 0, // magic
        1, 2, 0, 0, // version, count, reserved
        1, 0, 1, 0, 1, 0, 0, 0, 2, 0, 0, 0, // image 1: 1x1, 1 palette, stream 2
        0, 0, 0, 255, // palette
        1, 0, // one pixel, index 0
        1, 0, 1, 0, 1, 0, 0, 0, 2, 0, 0, 0, // image 2: 1x1, 1 palette, stream 2
        0, 0, 0, 255, // palette
        2, 0, // run of 2 pixels on a 1-pixel image: past the end
    ];
    const BAD_DIMENSIONS: [u8; 48] = [
        b'F', b'F', b'L', b'O', b'G', b'O', b'1', 0,
        1, 2, 0, 0,
        0, 0, 1, 0, 1, 0, 0, 0, 2, 0, 0, 0, // width = 0
        0, 0, 0, 255,
        1, 0,
        1, 0, 1, 0, 1, 0, 0, 0, 2, 0, 0, 0,
        0, 0, 0, 255,
        1, 0,
    ];

    let mut tests = [false; 3];
    let truncated = &BOOT_LOGO[..BOOT_LOGO.len().saturating_sub(8)];
    let fixtures: [(&'static str, &[u8], &'static str); 3] = [
        ("truncated", truncated, "logo-truncated"),
        ("run-past-end", &BAD_RUN_PAST_END, "logo-run-past-end"),
        ("bad-dimensions", &BAD_DIMENSIONS, "logo-bad-dimensions"),
    ];

    let width = 64usize;
    let height = 32usize;
    let mut buffer = [0xDEAD_BEEFu32; 64 * 32 + 4];
    let canvas = Canvas {
        // SAFETY: the slice lives for this whole test and is 4-byte aligned.
        base: unsafe { buffer.as_mut_ptr().add(2) as *mut u8 },
        width: width as i64,
        height: height as i64,
        pitch: (width * 4) as i64,
        kind: PixelKind::U32,
        red: Mask { size: 8, shift: 16 },
        green: Mask { size: 8, shift: 8 },
        blue: Mask { size: 8, shift: 0 },
    };
    for (index, (name, data, expected)) in fixtures.iter().enumerate() {
        let outcome = render_on_canvas(
            &canvas,
            width as i64,
            height as i64,
            (width * 4) as i64,
            32,
            201,
            data,
        );
        let actual = match outcome {
            BootScreenOutcome::TextFallback { reason } => reason,
            _ => "no-fallback",
        };
        let canaries_ok = buffer[0] == 0xDEAD_BEEF
            && buffer[1] == 0xDEAD_BEEF
            && buffer[2 + width * height] == 0xDEAD_BEEF
            && buffer[3 + width * height] == 0xDEAD_BEEF;
        let filled = buffer[2..2 + width * height]
            .iter()
            .all(|pixel| *pixel != 0xDEAD_BEEF);
        let pass = actual == *expected && canaries_ok && filled;
        tests[index] = pass;
        kprintln!(
            "FORGEFRAME: boot-logo fixture name={} expected={} actual={} fallback=text canaries={} fill={} pass={}",
            name,
            expected,
            actual,
            if canaries_ok { "ok" } else { "corrupt" },
            if filled { "ok" } else { "missing" },
            if pass { "yes" } else { "no" }
        );
    }

    // Layout selection: 1280x800 uses the source pixels (divisor 1), 800x600
    // scales down by 2, and 160x100 is too small even at the maximum divisor.
    let layout_large = choose_layout(1280, 800, 227, 242, 1064, 163, 2);
    let layout_small = choose_layout(800, 600, 227, 242, 1064, 163, 2);
    let layout_tiny = choose_layout(160, 100, 227, 242, 1064, 163, 1);
    let large_ok = matches!(layout_large, Some(layout) if layout.divisor == 1);
    let small_ok = matches!(layout_small, Some(layout) if layout.divisor == 2);
    let tiny_ok = layout_tiny.is_none();
    kprintln!(
        "FORGEFRAME: boot-logo layout name=1280x800 downscale={} pass={}",
        layout_large.map(|l| l.divisor).unwrap_or(0),
        if large_ok { "yes" } else { "no" }
    );
    kprintln!(
        "FORGEFRAME: boot-logo layout name=800x600 downscale={} pass={}",
        layout_small.map(|l| l.divisor).unwrap_or(0),
        if small_ok { "yes" } else { "no" }
    );
    kprintln!(
        "FORGEFRAME: boot-logo layout name=160x100 downscale={} fallback=logo-too-small pass={}",
        layout_tiny.map(|l| l.divisor).unwrap_or(0),
        if tiny_ok { "yes" } else { "no" }
    );

    let font_ok = font::run_font_fixtures();
    let passed = tests.iter().filter(|ok| **ok).count();
    let layout_passed = [large_ok, small_ok, tiny_ok].iter().filter(|ok| **ok).count();
    let all = passed == tests.len() && layout_passed == 3 && font_ok;
    kprintln!(
        "FORGEFRAME: boot-logo fixtures passed={} total={} layout-checks={} total-layout-checks=3 all-safe={}",
        passed,
        tests.len(),
        layout_passed,
        if all { "yes" } else { "no" }
    );
    all
}

/// Framebuffer shell console. It is armed when the normal build starts the
/// shell supervisor, becomes visible only after the user supplies console
/// input (so the boot logo remains until input), and mirrors only user-space
/// stdout (`SYS_WRITE`). Kernel logs stay on COM1. Fixed-size storage, no
/// allocator, and all bounds are clamped to the framebuffer.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
const TERM_MAX_COLS: usize = 96;
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
const TERM_MAX_ROWS: usize = 32;

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
#[derive(Clone, Copy)]
struct TerminalGeometry {
    scale: i64,
    cell_w: i64,
    cell_h: i64,
    cols: usize,
    rows: usize,
    origin_x: i64,
    origin_y: i64,
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
struct TerminalBuffer {
    armed: bool,
    input_seen: bool,
    active: bool,
    cols: usize,
    rows: usize,
    col: usize,
    row: usize,
    escape: u8,
    utf8_code: u32,
    utf8_need: u8,
    font: Option<font::ConsoleFont<'static>>,
    grid: [u32; TERM_MAX_COLS * TERM_MAX_ROWS],
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
impl TerminalBuffer {
    const fn new() -> Self {
        Self {
            armed: false,
            input_seen: false,
            active: false,
            cols: 80,
            rows: 24,
            col: 0,
            row: 0,
            escape: 0,
            utf8_code: 0,
            utf8_need: 0,
            font: None,
            grid: [0x20; TERM_MAX_COLS * TERM_MAX_ROWS],
        }
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
static mut TERMINAL: TerminalBuffer = TerminalBuffer::new();

/// True while the M4A compositor owns the framebuffer. The kernel keeps
/// writing serial output but stops drawing the text console to the screen.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
static CONSOLE_SUSPENDED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
pub fn console_is_suspended() -> bool {
    CONSOLE_SUSPENDED.load(core::sync::atomic::Ordering::Acquire)
}

/// Stop drawing the kernel text console when the compositor maps the screen.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
pub fn console_suspend_for_compositor() {
    CONSOLE_SUSPENDED.store(true, core::sync::atomic::Ordering::Release);
    crate::kprintln!("FORGEFRAME: m4a console suspended action=serial-only");
}

/// Take the screen back after the compositor dies and redraw the text console.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
pub fn console_restore_after_compositor() {
    CONSOLE_SUSPENDED.store(false, core::sync::atomic::Ordering::Release);
    let t = terminal_mut();
    if t.armed {
        t.active = true;
        let font = terminal_font(t);
        terminal_paint_full(t, &font);
    }
    crate::kprintln!("FORGEFRAME: m4a console restored action=redraw");
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_mut() -> &'static mut TerminalBuffer {
    // SAFETY: single core. All callers run with IF=0 in syscall or syscall/shell
    // context; the terminal is only used from those paths in the normal build.
    unsafe { &mut *core::ptr::addr_of_mut!(TERMINAL) }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_font(t: &mut TerminalBuffer) -> font::ConsoleFont<'static> {
    if let Some(font) = t.font {
        return font;
    }
    let font = font::console_font();
    t.font = Some(font);
    font
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_geometry(fb: &Framebuffer) -> TerminalGeometry {
    let width = fb.width as i64;
    let height = fb.height as i64;
    // M4F: the console cell follows the display scale, using the two stored
    // font sizes: 8x16 up to 150 percent, 16x32 at 200 percent.
    let scale = crate::display::console_font_scale();
    let cell_w = font::CELL_WIDTH * scale;
    let cell_h = font::CELL_HEIGHT * scale;
    let margin_x = 2 * cell_w;
    let margin_y = cell_h;
    let usable_w = (width - 2 * margin_x).max(cell_w);
    let usable_h = (height - 2 * margin_y).max(cell_h);
    let cols = ((usable_w / cell_w) as usize).clamp(1, TERM_MAX_COLS);
    let rows = ((usable_h / cell_h) as usize).clamp(1, TERM_MAX_ROWS);
    let origin_x = ((width - cols as i64 * cell_w) / 2).max(0);
    let origin_y = ((height - rows as i64 * cell_h) / 2).max(0);
    TerminalGeometry {
        scale,
        cell_w,
        cell_h,
        cols,
        rows,
        origin_x,
        origin_y,
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_clear_grid(t: &mut TerminalBuffer) {
    t.grid.fill(0x20);
    t.col = 0;
    t.row = 0;
    t.utf8_code = 0;
    t.utf8_need = 0;
}

/// Arm the framebuffer shell console for the normal shell supervisor.
#[allow(dead_code)]
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
pub fn terminal_arm() {
    let t = terminal_mut();
    *t = TerminalBuffer::new();
    t.armed = true;
    if let Some(fb) = crate::limine::framebuffer() {
        let geometry = terminal_geometry(fb);
        t.cols = geometry.cols;
        t.rows = geometry.rows;
    }
}

/// Note that the user supplied console input. Called when the shell pops bytes
/// from the console ring.
#[allow(dead_code)]
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
pub fn terminal_note_input() {
    let t = terminal_mut();
    t.input_seen = true;
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
enum TerminalPaint {
    None,
    Cell(usize, usize),
    Full,
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_scroll(t: &mut TerminalBuffer) {
    let mut row = 0usize;
    while row + 1 < t.rows {
        let mut col = 0usize;
        while col < TERM_MAX_COLS {
            t.grid[row * TERM_MAX_COLS + col] = t.grid[(row + 1) * TERM_MAX_COLS + col];
            col += 1;
        }
        row += 1;
    }
    if t.rows > 0 {
        let last = (t.rows - 1) * TERM_MAX_COLS;
        let mut col = 0usize;
        while col < TERM_MAX_COLS {
            t.grid[last + col] = 0x20;
            col += 1;
        }
    }
}

/// Advance to a new line. Returns true when the screen scrolled.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_newline(t: &mut TerminalBuffer) -> bool {
    t.col = 0;
    if t.row + 1 < t.rows {
        t.row += 1;
        false
    } else {
        terminal_scroll(t);
        t.row = t.rows.saturating_sub(1);
        true
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_put(t: &mut TerminalBuffer, code: u32) -> TerminalPaint {
    let mut full = false;
    if t.col >= t.cols {
        full = terminal_newline(t);
    }
    if t.row >= t.rows || t.col >= t.cols {
        return TerminalPaint::None;
    }
    let row = t.row;
    let col = t.col;
    t.grid[row * TERM_MAX_COLS + col] = code;
    t.col += 1;
    if full {
        TerminalPaint::Full
    } else {
        TerminalPaint::Cell(row, col)
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_apply(t: &mut TerminalBuffer, byte: u8) -> TerminalPaint {
    if t.escape == 1 {
        if byte == b'[' {
            t.escape = 2;
        } else {
            t.escape = 0;
        }
        return TerminalPaint::None;
    }
    if t.escape == 2 {
        if (0x40..=0x7e).contains(&byte) {
            t.escape = 0;
            if byte == b'J' {
                terminal_clear_grid(t);
                return TerminalPaint::Full;
            }
            if byte == b'H' {
                t.col = 0;
                t.row = 0;
                return TerminalPaint::Full;
            }
        }
        return TerminalPaint::None;
    }
    if t.utf8_need > 0 {
        if byte & 0xC0 == 0x80 {
            t.utf8_code = (t.utf8_code << 6) | (byte & 0x3F) as u32;
            t.utf8_need -= 1;
            if t.utf8_need == 0 {
                let code = t.utf8_code;
                t.utf8_code = 0;
                if code >= 0x80 && code <= 0x10FFFF && !(0xD800..=0xDFFF).contains(&code) {
                    return terminal_put(t, code);
                }
            }
            return TerminalPaint::None;
        }
        t.utf8_code = 0;
        t.utf8_need = 0;
    }
    match byte {
        0x1b => {
            t.escape = 1;
            TerminalPaint::None
        }
        b'\r' => {
            t.col = 0;
            TerminalPaint::None
        }
        b'\n' => {
            if terminal_newline(t) {
                TerminalPaint::Full
            } else {
                TerminalPaint::None
            }
        }
        0x08 => {
            if t.col > 0 && t.row < t.rows {
                t.col -= 1;
                let index = t.row * TERM_MAX_COLS + t.col;
                t.grid[index] = 0x20;
                TerminalPaint::Cell(t.row, t.col)
            } else {
                TerminalPaint::None
            }
        }
        b'\t' => {
            let next = ((t.col / 8) + 1) * 8;
            t.col = next.min(t.cols.saturating_sub(1));
            TerminalPaint::None
        }
        0x20..=0x7e => terminal_put(t, byte as u32),
        0xC2..=0xDF => {
            t.utf8_code = (byte & 0x1F) as u32;
            t.utf8_need = 1;
            TerminalPaint::None
        }
        0xE0..=0xEF => {
            t.utf8_code = (byte & 0x0F) as u32;
            t.utf8_need = 2;
            TerminalPaint::None
        }
        0xF0..=0xF4 => {
            t.utf8_code = (byte & 0x07) as u32;
            t.utf8_need = 3;
            TerminalPaint::None
        }
        _ => TerminalPaint::None,
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_paint_full(t: &TerminalBuffer, font: &font::ConsoleFont<'static>) {
    let Some(fb) = crate::limine::framebuffer() else {
        return;
    };
    let Some(canvas) = Canvas::new(fb) else {
        return;
    };
    let geometry = terminal_geometry(fb);
    canvas.clear(BACKGROUND);
    let rows = t.rows.min(geometry.rows);
    let cols = t.cols.min(geometry.cols);
    let mut row = 0usize;
    while row < rows {
        let mut col = 0usize;
        while col < cols {
            let code = t.grid[row * TERM_MAX_COLS + col];
            if code != 0x20 {
                let x = geometry.origin_x + col as i64 * geometry.cell_w;
                let y = geometry.origin_y + row as i64 * geometry.cell_h;
                font.for_each_run(code, geometry.scale, |dx, dy, w, h| {
                    canvas.fill_rect(x + dx, y + dy, w, h, TEXT);
                });
            }
            col += 1;
        }
        row += 1;
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
fn terminal_paint_cell(
    t: &TerminalBuffer,
    row: usize,
    col: usize,
    font: &font::ConsoleFont<'static>,
) {
    let Some(fb) = crate::limine::framebuffer() else {
        return;
    };
    let Some(canvas) = Canvas::new(fb) else {
        return;
    };
    let geometry = terminal_geometry(fb);
    if row >= geometry.rows || col >= geometry.cols {
        return;
    }
    let x = geometry.origin_x + col as i64 * geometry.cell_w;
    let y = geometry.origin_y + row as i64 * geometry.cell_h;
    canvas.fill_rect(x, y, geometry.cell_w, geometry.cell_h, BACKGROUND);
    let code = t.grid[row * TERM_MAX_COLS + col];
    if code != 0x20 {
        font.for_each_run(code, geometry.scale, |dx, dy, w, h| {
            canvas.fill_rect(x + dx, y + dy, w, h, TEXT);
        });
    }
}

/// Mirror one byte of user-space stdout into the framebuffer terminal.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "framebuffer-console"))]
pub fn terminal_user_byte(byte: u8) {
    if console_is_suspended() {
        return;
    }
    let t = terminal_mut();
    if !t.armed {
        return;
    }
    let paint = terminal_apply(t, byte);
    if t.input_seen && !t.active {
        t.active = true;
        let font = terminal_font(t);
        terminal_paint_full(t, &font);
        return;
    }
    if !t.active {
        return;
    }
    match paint {
        TerminalPaint::Full => {
            let font = terminal_font(t);
            terminal_paint_full(t, &font);
        }
        TerminalPaint::Cell(row, col) => {
            let font = terminal_font(t);
            terminal_paint_cell(t, row, col, &font);
        }
        TerminalPaint::None => {}
    }
}
