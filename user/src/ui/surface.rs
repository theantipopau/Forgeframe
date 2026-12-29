//! Layered surface painting: precomputed 9-slice shadows, alpha strokes and
//! acrylic menu fills shared by the compositor, shell and toolkit apps.
//!
//! The four elevation tokens in `ui::theme::Theme` are turned into small
//! corner tiles once per theme/scale and then drawn or sampled as 9-slice
//! images. High contrast has zero-alpha shadows, so no tile is built and no
//! blur, tint or noise is drawn.

use super::draw::{blend_over, isqrt, Canvas, Color, Rect};
use super::theme::{Shadow, Stroke, Theme};

/// Maximum 9-slice corner size (blur + radius) at 200% display scale.
pub const MAX_CORNER: usize = 80;
pub const MAX_LEVELS: usize = 4;

#[derive(Clone, Copy)]
struct ShadowTile {
    ready: bool,
    dy: i64,
    blur: i64,
    alpha: u8,
    radius: i64,
    corner: usize,
    pixels: [u8; MAX_CORNER * MAX_CORNER],
}

const EMPTY_TILE: ShadowTile = ShadowTile {
    ready: false,
    dy: 0,
    blur: 0,
    alpha: 0,
    radius: 0,
    corner: 0,
    pixels: [0; MAX_CORNER * MAX_CORNER],
};

static mut SHADOW_TILES: [ShadowTile; MAX_LEVELS] = [EMPTY_TILE; MAX_LEVELS];

fn tiles() -> &'static mut [ShadowTile; MAX_LEVELS] {
    // SAFETY: single-threaded user process; tiles are rebuilt on theme/scale
    // change and then only read.
    unsafe { &mut *core::ptr::addr_of_mut!(SHADOW_TILES) }
}

fn build_tile(tile: &mut ShadowTile, shadow: Shadow, radius: i64) {
    tile.ready = true;
    tile.dy = shadow.dy as i64;
    tile.blur = shadow.blur as i64;
    tile.alpha = shadow.alpha;
    tile.radius = radius.max(0);
    tile.corner = 0;
    if shadow.alpha == 0 || shadow.blur <= 0 {
        return;
    }
    let blur = shadow.blur as i64;
    let radius = radius.max(1);
    let corner = (blur + radius).clamp(1, MAX_CORNER as i64) as usize;
    tile.corner = corner;
    let b4 = blur * 4;
    let r4 = radius * 4;
    let cx = b4 + r4;
    let mut y = 0usize;
    while y < corner {
        let py4 = y as i64 * 4 + 2;
        let mut x = 0usize;
        while x < corner {
            let px4 = x as i64 * 4 + 2;
            // Signed distance to the rounded top-left corner, positive outside.
            let d4: i64 = if px4 < cx && py4 < cx {
                let dx = cx - px4;
                let dy = cx - py4;
                let dist4 = isqrt((dx * dx + dy * dy) as u32) as i64;
                dist4 - r4
            } else if py4 < b4 {
                b4 - py4
            } else if px4 < b4 {
                b4 - px4
            } else {
                -((py4 - b4).min(px4 - b4))
            };
            // Smooth falloff across the blur width: u=1 deep inside, 0 outside.
            let mut u = ((b4 - d4) * 256) / (2 * b4);
            if u < 0 {
                u = 0;
            }
            if u > 256 {
                u = 256;
            }
            let cov = u * u * (3 * 256 - 2 * u) / 65536;
            let a = (cov * shadow.alpha as i64) / 255;
            tile.pixels[y * MAX_CORNER + x] = a.clamp(0, 255) as u8;
            x += 1;
        }
        y += 1;
    }
}

fn shadow_tile(elevation: usize, theme: &Theme, radius: i64) -> &'static ShadowTile {
    let index = elevation.min(MAX_LEVELS - 1);
    let shadow = theme.elevations[index];
    let entry = &mut tiles()[index];
    if !entry.ready
        || entry.dy != shadow.dy as i64
        || entry.blur != shadow.blur as i64
        || entry.alpha != shadow.alpha
        || entry.radius != radius.max(0)
    {
        build_tile(entry, shadow, radius);
    }
    // SAFETY: the entry is initialised above and shared read-only afterwards.
    unsafe { &*core::ptr::addr_of!(SHADOW_TILES[index]) }
}

/// Build every elevation tile for `theme` and return the bytes used by the
/// precomputed 9-slice corner images.
pub fn prepare_shadows(theme: &Theme, radius: i64) -> usize {
    let mut bytes = 0usize;
    let mut level = 0usize;
    while level < MAX_LEVELS {
        let tile = shadow_tile(level, theme, radius);
        bytes += tile.corner * tile.corner;
        level += 1;
    }
    bytes
}

/// Reserved bytes for the four static 9-slice shadow caches.
pub fn shadow_cache_reserved() -> usize {
    MAX_LEVELS * MAX_CORNER * MAX_CORNER
}

/// Alpha (0..255) of the precomputed 9-slice shadow for an elevation at one
/// screen pixel. `x,y,w,h` is the surface rectangle; the shadow uses the
/// token's downward offset and blur falloff.
#[allow(clippy::too_many_arguments)]
pub fn shadow_alpha_at(
    theme: &Theme,
    elevation: usize,
    px: i64,
    py: i64,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    radius: i64,
) -> u8 {
    if elevation >= MAX_LEVELS || w <= 0 || h <= 0 {
        return 0;
    }
    let token = theme.elevations[elevation];
    if token.alpha == 0 || token.blur <= 0 {
        return 0;
    }
    let blur = token.blur as i64;
    let ix = x - blur;
    let iy = y + token.dy as i64 - blur;
    let iw = w + 2 * blur;
    let ih = h + 2 * blur;
    let lx = px - ix;
    let ly = py - iy;
    if lx < 0 || ly < 0 || lx >= iw || ly >= ih {
        return 0;
    }
    let tile = shadow_tile(elevation, theme, radius);
    let corner = tile.corner as i64;
    if corner <= 0 {
        return 0;
    }
    // Mirror the top-left corner tile for the right and bottom edges: the
    // outer image edge maps to tile row/column 0, the inner edge to corner-1.
    let tx = if lx < corner {
        lx
    } else if lx >= iw - corner {
        iw - 1 - lx
    } else {
        corner - 1
    };
    let ty = if ly < corner {
        ly
    } else if ly >= ih - corner {
        ih - 1 - ly
    } else {
        corner - 1
    };
    if tx < 0 || ty < 0 || tx >= corner || ty >= corner {
        return 0;
    }
    tile.pixels[ty as usize * MAX_CORNER + tx as usize]
}

/// Draw a 9-slice shadow behind `rect` onto a bounds-checked canvas.
pub fn draw_shadow(
    canvas: &mut Canvas,
    theme: &Theme,
    rect: Rect,
    radius: i64,
    elevation: usize,
) {
    if elevation >= MAX_LEVELS || rect.w <= 0 || rect.h <= 0 {
        return;
    }
    let token = theme.elevations[elevation];
    if token.alpha == 0 || token.blur <= 0 {
        return;
    }
    let blur = token.blur as i64;
    let ix = rect.x - blur;
    let iy = rect.y + token.dy as i64 - blur;
    let iw = rect.w + 2 * blur;
    let ih = rect.h + 2 * blur;
    let area = Rect::new(ix, iy, iw, ih).intersect(canvas.clip());
    if area.is_empty() {
        return;
    }
    let mut py = area.y;
    while py < area.bottom() {
        let mut px = area.x;
        while px < area.right() {
            let alpha = shadow_alpha_at(
                theme,
                elevation,
                px,
                py,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                radius,
            );
            if alpha != 0 {
                canvas.blend_pixel(px, py, 0x0000_0000, alpha);
            }
            px += 1;
        }
        py += 1;
    }
}

/// Draw a complete layered surface: optional 9-slice shadow, anti-aliased
/// rounded fill (with optional fine acrylic noise), and a 1 px alpha stroke.
#[allow(clippy::too_many_arguments)]
pub fn draw_surface(
    canvas: &mut Canvas,
    theme: &Theme,
    rect: Rect,
    radius: i64,
    fill: Color,
    stroke: Stroke,
    elevation: usize,
    acrylic_noise: bool,
) {
    if rect.w <= 0 || rect.h <= 0 {
        return;
    }
    draw_shadow(canvas, theme, rect, radius, elevation);
    let high_contrast = theme.name == "high-contrast";
    if acrylic_noise && !high_contrast {
        canvas.fill_rounded_rect_noise(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            radius,
            fill,
            255,
            0x4D34_5631,
        );
    } else {
        canvas.fill_rounded_rect_aa(rect.x, rect.y, rect.w, rect.h, radius, fill, 255);
    }
    let width = theme.stroke_width.max(1);
    if stroke.alpha != 0 {
        canvas.stroke_rounded_rect_alpha(
            rect.x,
            rect.y,
            rect.w,
            rect.h,
            radius,
            stroke.rgb,
            stroke.alpha,
            width,
        );
    }
}

/// Acrylic-style context menu surface: flyout fill with fine noise, a strong
/// 1 px edge stroke and a precomputed flyout-level 9-slice shadow. High
/// contrast uses an opaque black fill and solid white stroke with no shadow.
pub fn draw_context_menu(canvas: &mut Canvas, theme: &Theme, rect: Rect) {
    let high_contrast = theme.name == "high-contrast";
    draw_surface(
        canvas,
        theme,
        rect,
        theme.radius_lg,
        theme.surface_flyout,
        theme.stroke_strong,
        2,
        !high_contrast,
    );
}

/// Alpha-blend a stroke colour over an existing opaque pixel. Used by the
/// compositor's per-pixel chrome and flyout paths.
pub fn blend_stroke(dst: Color, stroke: Stroke) -> Color {
    blend_over(dst, stroke.rgb, stroke.alpha)
}
