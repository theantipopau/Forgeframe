//! M4F display scale shared by the toolkit, shell and applications.
//!
//! The kernel selects 100, 125, 150 or 200 percent from the framebuffer
//! resolution (or the boot option override) and publishes it through SYSINFO.
//! Geometry is stored in logical pixels at 100 percent; [`px`] converts a
//! logical length to physical pixels. Glyph scales stay integers: the body
//! face is 8x16 up to 150 percent and the hand-drawn 16x32 face at 200.

use core::sync::atomic::{AtomicI64, Ordering};

static PERCENT: AtomicI64 = AtomicI64::new(100);

pub fn set_percent(percent: i64) {
    if matches!(percent, 100 | 125 | 150 | 200) {
        PERCENT.store(percent, Ordering::Relaxed);
    }
}

pub fn percent() -> i64 {
    PERCENT.load(Ordering::Relaxed)
}

/// Round a logical length to physical pixels at `percent`.
pub fn px_at(base: i64, percent: i64) -> i64 {
    if base == 0 {
        return 0;
    }
    if base < 0 {
        return -((-base * percent + 50) / 100);
    }
    let scaled = (base * percent + 50) / 100;
    if scaled < 1 {
        1
    } else {
        scaled
    }
}

/// Round a logical length to physical pixels at the active scale.
pub fn px(base: i64) -> i64 {
    px_at(base, percent())
}

/// Integer glyph scale at `percent`. 100/125/150 keep tokens at 1x/2x;
/// 200 doubles the physical cell (body 16x32, heading 4x).
pub fn font_scale_at(base: i64, percent: i64) -> i64 {
    if percent >= 200 {
        (base * 2).max(1)
    } else {
        base.max(1)
    }
}

/// Read the display scale published by the kernel through SYSINFO.
pub fn from_sysinfo() -> i64 {
    let mut info = crate::sys::SysInfo::ZERO;
    let result = crate::sys::sysinfo_raw(
        &mut info,
        core::mem::size_of::<crate::sys::SysInfo>() as u64,
    );
    if result == 0 && matches!(info.display_scale_percent, 100 | 125 | 150 | 200) {
        info.display_scale_percent as i64
    } else {
        100
    }
}
