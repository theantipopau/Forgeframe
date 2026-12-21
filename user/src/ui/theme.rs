//! Forgeframe theme tokens: colour, spacing, radius, typography and motion.
//!
//! The names and values follow `docs/specs/tokens.md`. Dark, light and
//! high-contrast themes share the same semantic token names; one accent colour
//! drives highlights, selection and key controls.

use super::draw::Color;
use super::scale;

/// Default accent colour shared by all themes.
pub const ACCENT: Color = 0x004C_9AFF;

/// One selectable accent token. `text` is black or white, chosen so the
/// accent text contrast is at least 4.5:1 for every token (M4K).
#[derive(Clone, Copy)]
pub struct AccentToken {
    pub name: &'static str,
    pub hex: &'static [u8],
    pub rgb: Color,
    pub text: Color,
}

pub const ACCENT_COUNT: usize = 8;

pub const ACCENT_PALETTE: [AccentToken; ACCENT_COUNT] = [
    AccentToken { name: "blue", hex: b"#4c9aff", rgb: 0x004C_9AFF, text: 0x0000_0000 },
    AccentToken { name: "teal", hex: b"#2ec4b6", rgb: 0x002E_C4B6, text: 0x0000_0000 },
    AccentToken { name: "green", hex: b"#4cc46a", rgb: 0x004C_C46A, text: 0x0000_0000 },
    AccentToken { name: "amber", hex: b"#e0a130", rgb: 0x00E0_A130, text: 0x0000_0000 },
    AccentToken { name: "orange", hex: b"#ff8a3d", rgb: 0x00FF_8A3D, text: 0x0000_0000 },
    AccentToken { name: "rose", hex: b"#f06292", rgb: 0x00F0_6292, text: 0x0000_0000 },
    AccentToken { name: "violet", hex: b"#a78bfa", rgb: 0x00A7_8BFA, text: 0x0000_0000 },
    AccentToken { name: "plum", hex: b"#7c3aed", rgb: 0x007C_3AED, text: 0x00FF_FFFF },
];

/// Fixed solid wallpaper choices (logical palette order).
pub const SOLID_PALETTE: [Color; 4] = [0x0024_506E, 0x007A_3B52, 0x004D_5D2E, 0x003C_3A78];

/// Return the accent token for an index, falling back to the default.
pub fn accent_token(index: usize) -> AccentToken {
    ACCENT_PALETTE[if index < ACCENT_COUNT { index } else { 0 }]
}

/// Resolve a theme index (0 dark, 1 light, 2 high-contrast) and an accent
/// index. Dark and light use the chosen accent for accent and selection with
/// the contrast-checked accent text. High contrast ignores the accent.
pub fn resolved(index: u64, accent_index: usize) -> Theme {
    if index == 2 {
        return HIGH_CONTRAST;
    }
    let base = if index == 1 { LIGHT } else { DARK };
    let token = accent_token(accent_index);
    Theme {
        color_accent: token.rgb,
        color_accent_text: token.text,
        color_selection: token.rgb,
        color_selection_text: token.text,
        ..base
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    pub name: &'static str,
    pub color_bg: Color,
    pub color_surface: Color,
    pub color_surface_alt: Color,
    pub color_text: Color,
    pub color_text_muted: Color,
    pub color_border: Color,
    pub color_accent: Color,
    pub color_accent_text: Color,
    pub color_focus: Color,
    pub color_hover: Color,
    pub color_pressed: Color,
    pub color_disabled: Color,
    pub color_selection: Color,
    pub color_selection_text: Color,
    pub color_field_bg: Color,
    pub color_list_bg: Color,
    pub color_button: Color,
    pub color_button_text: Color,
    pub color_title_bg: Color,
    pub color_title_text: Color,
    pub color_cursor: Color,
    pub space_xs: i64,
    pub space_sm: i64,
    pub space_md: i64,
    pub space_lg: i64,
    pub space_xl: i64,
    pub radius_sm: i64,
    pub radius_md: i64,
    pub radius_lg: i64,
    pub font_scale_body: i64,
    pub font_scale_heading: i64,
    pub focus_width: i64,
    pub motion_fast_ms: u64,
    pub motion_normal_ms: u64,
    pub motion_slow_ms: u64,
}

impl Theme {
    /// Copy this theme with its spacing, radius, focus and glyph tokens
    /// scaled for `percent` display scaling. Colours are unchanged.
    pub fn scaled(&self, percent: i64) -> Theme {
        let px = |value: i64| scale::px_at(value, percent);
        Theme {
            name: self.name,
            color_bg: self.color_bg,
            color_surface: self.color_surface,
            color_surface_alt: self.color_surface_alt,
            color_text: self.color_text,
            color_text_muted: self.color_text_muted,
            color_border: self.color_border,
            color_accent: self.color_accent,
            color_accent_text: self.color_accent_text,
            color_focus: self.color_focus,
            color_hover: self.color_hover,
            color_pressed: self.color_pressed,
            color_disabled: self.color_disabled,
            color_selection: self.color_selection,
            color_selection_text: self.color_selection_text,
            color_field_bg: self.color_field_bg,
            color_list_bg: self.color_list_bg,
            color_button: self.color_button,
            color_button_text: self.color_button_text,
            color_title_bg: self.color_title_bg,
            color_title_text: self.color_title_text,
            color_cursor: self.color_cursor,
            space_xs: px(self.space_xs),
            space_sm: px(self.space_sm),
            space_md: px(self.space_md),
            space_lg: px(self.space_lg),
            space_xl: px(self.space_xl),
            radius_sm: px(self.radius_sm),
            radius_md: px(self.radius_md),
            radius_lg: px(self.radius_lg),
            font_scale_body: scale::font_scale_at(self.font_scale_body, percent),
            font_scale_heading: scale::font_scale_at(self.font_scale_heading, percent),
            focus_width: px(self.focus_width),
            motion_fast_ms: self.motion_fast_ms,
            motion_normal_ms: self.motion_normal_ms,
            motion_slow_ms: self.motion_slow_ms,
        }
    }
}

impl Theme {
    /// Shared context-menu fill token used by Files, Editor and Terminal.
    pub fn menu_fill(&self) -> Color {
        self.color_surface_alt
    }

    /// Shared context-menu border token used by Files, Editor and Terminal.
    pub fn menu_border(&self) -> Color {
        self.color_border
    }

    /// Shared context-menu focused-item fill, matching list selection.
    pub fn menu_selection(&self) -> Color {
        self.color_selection
    }

    /// Shared context-menu focused-item text, matching list selection text.
    pub fn menu_selection_text(&self) -> Color {
        self.color_selection_text
    }
}

pub const DARK: Theme = Theme {
    name: "dark",
    color_bg: 0x001B_2430,
    color_surface: 0x0024_303F,
    color_surface_alt: 0x002B_3A4D,
    color_text: 0x00E8_EBF1,
    color_text_muted: 0x009A_A7B8,
    color_border: 0x003A_4A5E,
    color_accent: ACCENT,
    color_accent_text: 0x0000_0000,
    color_focus: 0x00FF_FFFF,
    color_hover: 0x0034_465C,
    color_pressed: 0x001F_5FA8,
    color_disabled: 0x004A_5565,
    color_selection: ACCENT,
    color_selection_text: 0x0000_0000,
    color_field_bg: 0x0018_212C,
    color_list_bg: 0x001E_2937,
    color_button: 0x002E_4055,
    color_button_text: 0x00E8_EBF1,
    color_title_bg: 0x002B_3A4D,
    color_title_text: 0x00E8_EBF1,
    color_cursor: 0x00E8_EBF1,
    space_xs: 4,
    space_sm: 8,
    space_md: 12,
    space_lg: 16,
    space_xl: 24,
    radius_sm: 4,
    radius_md: 8,
    radius_lg: 12,
    font_scale_body: 1,
    font_scale_heading: 2,
    focus_width: 2,
    motion_fast_ms: 90,
    motion_normal_ms: 160,
    motion_slow_ms: 220,
};

pub const LIGHT: Theme = Theme {
    name: "light",
    color_bg: 0x00F3_F5F8,
    color_surface: 0x00FF_FFFF,
    color_surface_alt: 0x00E6_EBF2,
    color_text: 0x001B_2430,
    color_text_muted: 0x005A_6678,
    color_border: 0x00C5_CDEB,
    color_accent: ACCENT,
    color_accent_text: 0x0000_0000,
    color_focus: 0x001B_2430,
    color_hover: 0x00EA_F1FF,
    color_pressed: 0x00BF_D6FF,
    color_disabled: 0x00D5_DAE2,
    color_selection: ACCENT,
    color_selection_text: 0x0000_0000,
    color_field_bg: 0x00FF_FFFF,
    color_list_bg: 0x00F7_F9FC,
    color_button: 0x00E6_EBF2,
    color_button_text: 0x001B_2430,
    color_title_bg: 0x00E6_EBF2,
    color_title_text: 0x001B_2430,
    color_cursor: 0x001B_2430,
    space_xs: 4,
    space_sm: 8,
    space_md: 12,
    space_lg: 16,
    space_xl: 24,
    radius_sm: 4,
    radius_md: 8,
    radius_lg: 12,
    font_scale_body: 1,
    font_scale_heading: 2,
    focus_width: 2,
    motion_fast_ms: 90,
    motion_normal_ms: 160,
    motion_slow_ms: 220,
};

pub const HIGH_CONTRAST: Theme = Theme {
    name: "high-contrast",
    color_bg: 0x0000_0000,
    color_surface: 0x0000_0000,
    color_surface_alt: 0x0016_1616,
    color_text: 0x00FF_FFFF,
    color_text_muted: 0x00D8_D8D8,
    color_border: 0x00FF_FFFF,
    color_accent: ACCENT,
    color_accent_text: 0x0000_0000,
    color_focus: 0x00FF_FF00,
    color_hover: 0x0026_2626,
    color_pressed: 0x004A_4A4A,
    color_disabled: 0x0033_3333,
    color_selection: 0x00FF_FF00,
    color_selection_text: 0x0000_0000,
    color_field_bg: 0x0000_0000,
    color_list_bg: 0x0000_0000,
    color_button: 0x001C_1C1C,
    color_button_text: 0x00FF_FFFF,
    color_title_bg: 0x0016_1616,
    color_title_text: 0x00FF_FFFF,
    color_cursor: 0x00FF_FFFF,
    space_xs: 4,
    space_sm: 8,
    space_md: 12,
    space_lg: 16,
    space_xl: 24,
    radius_sm: 4,
    radius_md: 8,
    radius_lg: 12,
    font_scale_body: 1,
    font_scale_heading: 2,
    focus_width: 3,
    motion_fast_ms: 90,
    motion_normal_ms: 160,
    motion_slow_ms: 220,
};

/// Map a desktop theme index to the toolkit theme with the default accent:
/// 0 dark, 1 light, 2 high-contrast. Other values fall back to dark.
pub fn from_index(index: u64) -> Theme {
    resolved(index, 0)
}
