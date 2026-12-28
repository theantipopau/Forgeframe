//! Forgeframe shared no_std UI toolkit (M4D-core).
//!
//! Every Forgeframe app links this library: a bounds-checked software renderer,
//! the untrusted Forgeframe Console bitmap-font parser, theme tokens, widgets
//! and the compositor window client helpers. No external crates are used.

#![allow(dead_code)]

pub mod app;
pub mod draw;
pub mod font;
pub mod icons;
pub mod scale;
pub mod surface;
pub mod text;
pub mod theme;
pub mod ui_font;
pub mod ui_font_loader;
pub mod icon_loader;
pub mod motion;
pub mod widgets;
