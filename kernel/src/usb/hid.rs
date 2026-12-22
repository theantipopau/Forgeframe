//! USB HID boot-protocol decoding shared with the input event layout.
//!
//! Boot reports use fixed formats: an 8-byte keyboard report (modifier bitmap,
//! reserved byte, six key usages) and a 3/4-byte mouse report (buttons, X, Y,
//! optional wheel). Key usages are translated to PS/2 scan-code-set-1 codes
//! (with bit 8 set for E0-prefixed keys) so the desktop sees the same events
//! as the PS/2 path.

#![allow(dead_code)]

use crate::input;

/// USB HID keyboard modifier bit index to PS/2 set-1 key code.
pub fn modifier_code(bit: usize) -> Option<u32> {
    match bit {
        0 => Some(0x1D),  // Left Ctrl
        1 => Some(0x2A),  // Left Shift
        2 => Some(0x38),  // Left Alt
        3 => Some(0x15B), // Left GUI
        4 => Some(0x11D), // Right Ctrl
        5 => Some(0x36),  // Right Shift
        6 => Some(0x138), // Right Alt
        7 => Some(0x15C), // Right GUI
        _ => None,
    }
}

pub fn is_modifier_usage(usage: u8) -> bool {
    (0xE0..=0xE7).contains(&usage)
}

/// Map the boot-protocol modifier byte to the shared input modifier bits.
pub fn mods_to_input(usb_mods: u8) -> u32 {
    let mut mods = 0u32;
    if usb_mods & 0x22 != 0 {
        mods |= input::MOD_SHIFT;
    }
    if usb_mods & 0x11 != 0 {
        mods |= input::MOD_CTRL;
    }
    if usb_mods & 0x44 != 0 {
        mods |= input::MOD_ALT;
    }
    if usb_mods & 0x88 != 0 {
        mods |= input::MOD_WIN;
    }
    mods
}

/// Map a HID keyboard usage (page 0x07) to a PS/2 set-1 key code.
pub fn map_usage(usage: u8) -> Option<u32> {
    let code = match usage {
        // Letters a..z (HID 0x04..0x1D).
        0x04 => 0x1E,
        0x05 => 0x30,
        0x06 => 0x2E,
        0x07 => 0x20,
        0x08 => 0x12,
        0x09 => 0x21,
        0x0A => 0x22,
        0x0B => 0x23,
        0x0C => 0x17,
        0x0D => 0x24,
        0x0E => 0x25,
        0x0F => 0x26,
        0x10 => 0x32,
        0x11 => 0x31,
        0x12 => 0x18,
        0x13 => 0x19,
        0x14 => 0x10,
        0x15 => 0x13,
        0x16 => 0x1F,
        0x17 => 0x14,
        0x18 => 0x16,
        0x19 => 0x2F,
        0x1A => 0x11,
        0x1B => 0x2D,
        0x1C => 0x15,
        0x1D => 0x2C,
        // Digits 1..0 (HID 0x1E..0x27).
        0x1E => 0x02,
        0x1F => 0x03,
        0x20 => 0x04,
        0x21 => 0x05,
        0x22 => 0x06,
        0x23 => 0x07,
        0x24 => 0x08,
        0x25 => 0x09,
        0x26 => 0x0A,
        0x27 => 0x0B,
        0x28 => 0x1C, // Enter
        0x29 => 0x01, // Escape
        0x2A => 0x0E, // Backspace
        0x2B => 0x0F, // Tab
        0x2C => 0x39, // Space
        0x2D => 0x0C, // -
        0x2E => 0x0D, // =
        0x2F => 0x1A, // [
        0x30 => 0x1B, // ]
        0x31 => 0x2B, // backslash
        0x32 => 0x2B, // Non-US # and ~
        0x33 => 0x27, // ;
        0x34 => 0x28, // '
        0x35 => 0x29, // `
        0x36 => 0x33, // ,
        0x37 => 0x34, // .
        0x38 => 0x35, // /
        0x39 => 0x3A, // Caps Lock
        0x3A => 0x3B, // F1
        0x3B => 0x3C,
        0x3C => 0x3D,
        0x3D => 0x3E,
        0x3E => 0x3F,
        0x3F => 0x40,
        0x40 => 0x41,
        0x41 => 0x42,
        0x42 => 0x43,
        0x43 => 0x44, // F10
        0x44 => 0x57, // F11
        0x45 => 0x58, // F12
        0x46 => 0x137, // Print Screen
        0x47 => 0x46,  // Scroll Lock
        0x49 => 0x152, // Insert
        0x4A => 0x147, // Home
        0x4B => 0x149, // Page Up
        0x4C => 0x153, // Delete
        0x4D => 0x14F, // End
        0x4E => 0x151, // Page Down
        0x4F => 0x14D, // Right Arrow
        0x50 => 0x14B, // Left Arrow
        0x51 => 0x150, // Down Arrow
        0x52 => 0x148, // Up Arrow
        0x53 => 0x45,  // Num Lock
        0x54 => 0x135, // Keypad /
        0x55 => 0x37,  // Keypad *
        0x56 => 0x4A,  // Keypad -
        0x57 => 0x4E,  // Keypad +
        0x58 => 0x11C, // Keypad Enter
        0x59 => 0x4F,  // Keypad 1
        0x5A => 0x50,
        0x5B => 0x51,
        0x5C => 0x4B,
        0x5D => 0x4C,
        0x5E => 0x4D,
        0x5F => 0x47,
        0x60 => 0x48,
        0x61 => 0x49,
        0x62 => 0x52,  // Keypad 0
        0x63 => 0x53,  // Keypad .
        0x64 => 0x56,  // Non-US backslash
        0x65 => 0x15D, // Application
        0x67 => 0x59,  // Keypad =
        _ => return None,
    };
    Some(code)
}
