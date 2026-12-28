//! Forgeframe M4V-2 motion primitives.
//!
//! Motion runs on the monotonic `clock_ns` clock. Frame pacing is 60 Hz; the
//! compositor wakes with `wait_event_ns`. Cubic-Bezier curves use the
//! `MotionCurve` tokens from `ui::theme` (fixed 0..1000 control points), so an
//! animation is a pure function of elapsed nanoseconds. Reduced-motion mode
//! collapses every duration to zero through `Theme::motion_ms`.

use super::draw::{blend_over, Color};
use super::theme::{MotionCurve, Theme};

pub const FRAME_NS: u64 = 16_666_667;
pub const NS_PER_MS: u64 = 1_000_000;
/// Short wake slice during an animation so new input is processed within 2 ms
/// even though the kernel input IRQ does not wake `wait_event_ns`.
pub const INPUT_SLICE_NS: u64 = 2_000_000;

fn bezier_axis(t: i64, p1: i64, p2: i64) -> i64 {
    // 3(1-t)^2 t p1 + 3(1-t)t^2 p2 + t^3, with t in 0..=1024 and result
    // scaled by 1024*1024.
    let inv = 1024 - t;
    let a = 3 * inv * inv * t * p1;
    let b = 3 * inv * t * t * p2;
    let c = t * t * t * 1024;
    a + b + c
}

/// Evaluate a cubic-Bezier motion curve at `x_milli` (0..1000) and return the
/// eased output (0..1000). Uses a fixed 12-step binary search on x(t), so it
/// is deterministic and allocation-free.
pub fn curve_at(curve: MotionCurve, x_milli: u32) -> u32 {
    let x = x_milli.min(1000) as i64;
    if x == 0 {
        return 0;
    }
    if x == 1000 {
        return 1000;
    }
    let target = x * 1024 * 1024 / 1000;
    let mut low = 0i64;
    let mut high = 1024i64;
    let mut step = 0usize;
    while step < 12 {
        let mid = (low + high) / 2;
        let value = bezier_axis(mid, curve.x1 as i64, curve.x2 as i64);
        if value < target {
            low = mid;
        } else {
            high = mid;
        }
        step += 1;
    }
    let t = (low + high) / 2;
    let y = bezier_axis(t, curve.y1 as i64, curve.y2 as i64);
    (y / (1024 * 1024)).clamp(0, 1000) as u32
}

/// Linear elapsed fraction in 0..1000 for a duration token after
/// reduced-motion adjustment. A zero duration is immediately complete.
pub fn elapsed_milli(start_ns: u64, now_ns: u64, duration_ms: u64) -> u32 {
    if duration_ms == 0 {
        return 1000;
    }
    let total = duration_ms.saturating_mul(NS_PER_MS);
    if now_ns <= start_ns {
        return 0;
    }
    let elapsed = now_ns.saturating_sub(start_ns);
    if elapsed >= total {
        return 1000;
    }
    (elapsed.saturating_mul(1000) / total).min(1000) as u32
}

/// Eased progress for an animation started at `start_ns`.
pub fn progress(start_ns: u64, now_ns: u64, duration_ms: u64, curve: MotionCurve) -> u32 {
    curve_at(curve, elapsed_milli(start_ns, now_ns, duration_ms))
}

/// True while an animation started at `start_ns` is still running.
pub fn active(start_ns: u64, now_ns: u64, duration_ms: u64) -> bool {
    start_ns != 0 && elapsed_milli(start_ns, now_ns, duration_ms) < 1000
}

/// Effective duration token for a theme (0 in reduced-motion mode).
pub fn duration_ms(theme: &Theme, token_ms: u64) -> u64 {
    theme.motion_ms(token_ms)
}

/// Blend two `0x00RRGGBB` colours by `amount` in 0..=1000.
pub fn mix(from: Color, to: Color, amount: u32) -> Color {
    let a = amount.min(1000) as u32;
    if a == 0 {
        return from;
    }
    if a >= 1000 {
        return to;
    }
    let inv = 1000 - a;
    let blend = |s: u32, d: u32| -> u32 { (s * a + d * inv + 500) / 1000 };
    let r = blend((to >> 16) & 0xff, (from >> 16) & 0xff);
    let g = blend((to >> 8) & 0xff, (from >> 8) & 0xff);
    let b = blend(to & 0xff, from & 0xff);
    (r << 16) | (g << 8) | b
}

/// Blend `color` over `dst` with an opacity in 0..=255.
pub fn fade(dst: Color, color: Color, alpha: u8) -> Color {
    blend_over(dst & 0x00ff_ffff, color & 0x00ff_ffff, alpha)
}
