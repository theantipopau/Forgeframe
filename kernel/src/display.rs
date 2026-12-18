//! Milestone 4F: display scaling selection.
//!
//! The scale is one of 100, 125, 150 or 200 percent. The default comes from
//! the framebuffer width with this documented rule:
//!
//! * width < 1600                     -> 100 percent
//! * 1600 <= width < 2240             -> 125 percent
//! * 2240 <= width < 2880             -> 150 percent
//! * width >= 2880                    -> 200 percent
//!
//! The boot option `forgeframe.scale=100|125|150|200` overrides the rule. An
//! unrecognised value is ignored and leaves the rule result in force.
//!
//! The console font follows the scale with the two bitmap cell sizes the
//! font blob stores: 8x16 at 100, 125 and 150 percent, 16x32 at 200 percent.

use core::sync::atomic::{AtomicU64, Ordering};

static SCALE_PERCENT: AtomicU64 = AtomicU64::new(100);

/// Choose the scale for a framebuffer of `width` pixels.
pub fn scale_for_resolution(width: u64) -> u64 {
    if width < 1600 {
        100
    } else if width < 2240 {
        125
    } else if width < 2880 {
        150
    } else {
        200
    }
}

/// True when `value` is one of the four documented scale percentages.
pub fn valid_scale(value: u64) -> bool {
    matches!(value, 100 | 125 | 150 | 200)
}

/// Initialise the active display scale once, after the bootloader framebuffer
/// is known and before the compositor can start.
pub fn init(width: u64, height: u64) -> u64 {
    let rule = if width == 0 || height == 0 {
        100
    } else {
        scale_for_resolution(width)
    };
    let override_value = crate::limine::scale_override_percent();
    let (percent, source) = match override_value {
        Some(value) if valid_scale(value) => (value, "cmdline"),
        Some(_) => (rule, "rule-invalid-cmdline-ignored"),
        None => (rule, "rule"),
    };
    SCALE_PERCENT.store(percent, Ordering::Relaxed);
    let console_font = if console_font_scale() == 2 {
        "16x32"
    } else {
        "8x16"
    };
    crate::kprintln!(
        "FORGEFRAME: m4f display scale={} percent source={} resolution={}x{} rule=width<1600:100,width<2240:125,width<2880:150,else:200 console-font={}",
        percent,
        source,
        width,
        height,
        console_font
    );
    percent
}

/// Active display scale in percent.
#[inline]
pub fn scale_percent() -> u64 {
    SCALE_PERCENT.load(Ordering::Relaxed)
}

/// Console glyph cell multiplier: 1 for the 8x16 font, 2 for the 16x32 font.
#[inline]
pub fn console_font_scale() -> i64 {
    if scale_percent() >= 200 {
        2
    } else {
        1
    }
}
