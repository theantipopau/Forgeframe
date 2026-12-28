//! Forgeframe M4K shared settings model, parser and persistence.
//!
//! The compositor, shell and Settings app include this module by path. The
//! file `/disk/etc/settings.cfg` is plain UTF-8 `key=value` lines, bounded to
//! 256 bytes, written to a temporary name and renamed into place. It is
//! untrusted input: unknown keys are ignored, invalid values fall back to
//! their default with a logged reason, and oversize or non-UTF-8 files are
//! rejected to defaults.
//!
//! Shared by the compositor, shell and Settings app; each binary uses a
//! different subset of this API, so unused items are allowed here.

#![allow(dead_code)]

use crate::sys;
use crate::ui::theme::{accent_token, ACCENT_COUNT, ACCENT_PALETTE, SOLID_PALETTE};
use crate::ui::theme::Theme;

pub const MAX_BYTES: usize = 256;
pub const PATH: &[u8] = b"/disk/etc/settings.cfg";
pub const TMP_PATH: &[u8] = b"/disk/etc/settings.cfg.tmp";
pub const WALLPAPER_DEFAULT: u32 = 0xFFFF_FFFF;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub theme: u64,
    pub accent: usize,
    /// `WALLPAPER_DEFAULT` or a solid `0x00RRGGBB` colour.
    pub wallpaper: u32,
    /// M4V-2 reduced-motion mode: disables all UI animations.
    pub reduced_motion: bool,
}

impl Settings {
    pub const DEFAULT: Self = Self {
        theme: 0,
        accent: 0,
        wallpaper: WALLPAPER_DEFAULT,
        reduced_motion: false,
    };

    pub fn wallpaper_mode(&self) -> u64 {
        if self.wallpaper == WALLPAPER_DEFAULT {
            sys::WALLPAPER_MODE_DEFAULT
        } else {
            sys::WALLPAPER_MODE_SOLID
        }
    }

    pub fn resolved_theme(&self) -> Theme {
        crate::ui::theme::resolved(self.theme, self.accent)
    }
}

pub fn theme_name(index: u64) -> &'static [u8] {
    match index {
        1 => b"light",
        2 => b"high-contrast",
        _ => b"dark",
    }
}

pub fn accent_name(index: usize) -> &'static str {
    accent_token(index).name
}

fn hex_digit(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}

/// Parse `#rrggbb` into `0x00RRGGBB`.
pub fn parse_hex(value: &[u8]) -> Option<u32> {
    if value.len() != 7 || value[0] != b'#' {
        return None;
    }
    let mut rgb = 0u32;
    let mut i = 1usize;
    while i < 7 {
        let digit = hex_digit(value[i])? as u32;
        rgb = (rgb << 4) | digit;
        i += 1;
    }
    Some(rgb)
}

pub fn write_hex(out: &mut [u8], mut len: usize, rgb: u32) -> usize {
    let digits = b"0123456789abcdef";
    let chars = [b'#', 0, 0, 0, 0, 0, 0];
    let mut buf = chars;
    let mut shift = 20i32;
    let mut i = 1usize;
    while i < 7 {
        buf[i] = digits[((rgb >> (shift as u32)) & 0xf) as usize];
        shift -= 4;
        i += 1;
    }
    let mut i = 0usize;
    while i < 7 && len < out.len() {
        out[len] = buf[i];
        len += 1;
        i += 1;
    }
    len
}

fn push(out: &mut [u8], len: &mut usize, bytes: &[u8]) {
    let mut i = 0usize;
    while i < bytes.len() && *len < out.len() {
        out[*len] = bytes[i];
        *len += 1;
        i += 1;
    }
}

/// Serialise settings into the bounded file format. Returns the byte count.
pub fn format(settings: &Settings, out: &mut [u8]) -> usize {
    let mut len = 0usize;
    push(out, &mut len, b"theme=");
    push(out, &mut len, theme_name(settings.theme));
    push(out, &mut len, b"\naccent=");
    push(out, &mut len, accent_token(settings.accent).hex);
    push(out, &mut len, b"\nwallpaper=");
    if settings.wallpaper == WALLPAPER_DEFAULT {
        push(out, &mut len, b"default");
    } else {
        len = write_hex(out, len, settings.wallpaper);
    }
    push(out, &mut len, b"\n");
    if settings.reduced_motion {
        push(out, &mut len, b"reduced-motion=on\n");
    }
    len
}

fn log_parts(log: fn(&[u8]), prefix: &[u8], parts: &[&[u8]]) {
    log(b"FORGEFRAME: m4k ");
    log(prefix);
    log(b" settings ");
    let mut i = 0usize;
    while i < parts.len() {
        log(parts[i]);
        i += 1;
    }
    log(b"\r\n");
}

fn log_state(log: fn(&[u8]), prefix: &[u8], tag: &[u8], s: &Settings) {
    let accent = accent_token(s.accent);
    let mut hex_buf = [0u8; 8];
    let hex_len = if s.wallpaper == WALLPAPER_DEFAULT {
        0
    } else {
        write_hex(&mut hex_buf, 0, s.wallpaper)
    };
    let wallpaper: &[u8] = if hex_len == 0 {
        b"default"
    } else {
        &hex_buf[..hex_len]
    };
    log_parts(
        log,
        prefix,
        &[
            tag,
            b" theme=",
            theme_name(s.theme),
            b" accent=",
            accent.name.as_bytes(),
            b" wallpaper=",
            wallpaper,
        ],
    );
}

fn trim_cr(line: &[u8]) -> &[u8] {
    if let Some((b'\r', rest)) = line.split_last() {
        rest
    } else {
        line
    }
}

fn parse_line(
    log: fn(&[u8]),
    prefix: &[u8],
    line: &[u8],
    out: &mut Settings,
) {
    let mut eq = None;
    let mut i = 0usize;
    while i < line.len() {
        if line[i] == b'=' {
            eq = Some(i);
            break;
        }
        i += 1;
    }
    let Some(eq) = eq else {
        log_parts(log, prefix, &[b"invalid key=<line> reason=no-equals action=ignore"]);
        return;
    };
    let key = &line[..eq];
    let value = &line[eq + 1..];
    if key == b"theme" {
        let parsed = match value {
            b"dark" => Some(0u64),
            b"light" => Some(1),
            b"high-contrast" => Some(2),
            _ => None,
        };
        if let Some(theme) = parsed {
            out.theme = theme;
        } else {
            out.theme = Settings::DEFAULT.theme;
            log_parts(
                log,
                prefix,
                &[b"invalid key=theme reason=bad-value action=default"],
            );
        }
    } else if key == b"accent" {
        let found = parse_hex(value).and_then(|rgb| {
            let mut i = 0usize;
            while i < ACCENT_COUNT {
                if ACCENT_PALETTE[i].rgb == rgb {
                    return Some(i);
                }
                i += 1;
            }
            None
        });
        if let Some(accent) = found {
            out.accent = accent;
        } else {
            out.accent = Settings::DEFAULT.accent;
            let reason: &[u8] = if parse_hex(value).is_some() {
                b"not-in-palette"
            } else {
                b"bad-format"
            };
            log_parts(
                log,
                prefix,
                &[b"invalid key=accent reason=", reason, b" action=default"],
            );
        }
    } else if key == b"wallpaper" {
        if value == b"default" {
            out.wallpaper = WALLPAPER_DEFAULT;
        } else if let Some(rgb) = parse_hex(value) {
            out.wallpaper = rgb;
        } else {
            out.wallpaper = Settings::DEFAULT.wallpaper;
            log_parts(
                log,
                prefix,
                &[b"invalid key=wallpaper reason=bad-value action=default"],
            );
        }
    } else if key == b"reduced-motion" {
        match value {
            b"on" | b"true" | b"1" => out.reduced_motion = true,
            b"off" | b"false" | b"0" => out.reduced_motion = false,
            _ => {
                out.reduced_motion = false;
                log_parts(
                    log,
                    prefix,
                    &[b"invalid key=reduced-motion reason=bad-value action=default"],
                );
            }
        }
    } else {
        log_parts(log, prefix, &[b"unknown key=", key, b" action=ignore"]);
    }
}

/// Parse settings bytes already read from disk, logging parsing outcomes.
pub fn parse_bytes(log: fn(&[u8]), prefix: &[u8], bytes: &[u8]) -> Settings {
    let mut out = Settings::DEFAULT;
    if bytes.len() > MAX_BYTES {
        log_parts(log, prefix, &[b"rejected reason=too-large action=defaults"]);
        return out;
    }
    if core::str::from_utf8(bytes).is_err() {
        log_parts(log, prefix, &[b"rejected reason=not-utf8 action=defaults"]);
        return out;
    }
    let mut start = 0usize;
    let mut i = 0usize;
    while i <= bytes.len() {
        if i == bytes.len() || bytes[i] == b'\n' {
            let line = trim_cr(&bytes[start..i]);
            if !line.is_empty() {
                parse_line(log, prefix, line, &mut out);
            }
            start = i + 1;
        }
        i += 1;
    }
    out
}

/// Load `/disk/etc/settings.cfg`, logging `source=file` or `source=defaults`.
pub fn load(log: fn(&[u8]), prefix: &[u8]) -> Settings {
    load_with_source(log, prefix).0
}

/// Load settings and report whether they came from the file (`true`) or fell
/// back to defaults (`false`). The compositor passes both to the shell at
/// startup so the shell does not need a second blocking disk read.
pub fn load_with_source(log: fn(&[u8]), prefix: &[u8]) -> (Settings, bool) {
    let fd = sys::open_flags(PATH, sys::O_READ);
    if fd < 0 {
        let mut number = [0u8; 8];
        let len = fmt_i64(fd, &mut number);
        log_parts(
            log,
            prefix,
            &[b"source=defaults reason=no-file ret=", &number[..len]],
        );
        return (Settings::DEFAULT, false);
    }
    let mut buffer = [0u8; MAX_BYTES + 1];
    let mut len = 0usize;
    loop {
        if len >= buffer.len() {
            break;
        }
        let got = sys::read(fd as u64, &mut buffer[len..]);
        if got < 0 {
            let _ = sys::close(fd as u64);
            let mut number = [0u8; 8];
            let n = fmt_i64(got, &mut number);
            log_parts(
                log,
                prefix,
                &[b"source=defaults reason=read-error ret=", &number[..n]],
            );
            return (Settings::DEFAULT, false);
        }
        if got == 0 {
            break;
        }
        len += got as usize;
    }
    let _ = sys::close(fd as u64);
    if len > MAX_BYTES {
        log_parts(log, prefix, &[b"rejected reason=too-large action=defaults"]);
        log_state(log, prefix, b"source=defaults", &Settings::DEFAULT);
        return (Settings::DEFAULT, false);
    }
    if core::str::from_utf8(&buffer[..len]).is_err() {
        log_parts(log, prefix, &[b"rejected reason=not-utf8 action=defaults"]);
        log_state(log, prefix, b"source=defaults", &Settings::DEFAULT);
        return (Settings::DEFAULT, false);
    }
    let settings = parse_bytes(log, prefix, &buffer[..len]);
    log_state(log, prefix, b"source=file", &settings);
    (settings, true)
}

/// Log a settings state received from the compositor under the same format as
/// `load`, using the source flag carried with it.
pub fn log_source(log: fn(&[u8]), prefix: &[u8], from_file: bool, s: &Settings) {
    let tag: &[u8] = if from_file {
        b"source=file"
    } else {
        b"source=defaults"
    };
    log_state(log, prefix, tag, s);
}

fn fmt_i64(value: i64, out: &mut [u8]) -> usize {
    let mut len = 0usize;
    let mut n = value;
    if n < 0 {
        out[len] = b'-';
        len += 1;
        n = -n;
    }
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if n == 0 {
        digits[0] = b'0';
        count = 1;
    } else {
        while n != 0 && count < 20 {
            digits[count] = b'0' + (n % 10) as u8;
            n /= 10;
            count += 1;
        }
    }
    while count != 0 && len < out.len() {
        count -= 1;
        out[len] = digits[count];
        len += 1;
    }
    len
}

/// Map a raw syscall error to the short user-facing reason shown after
/// `Settings will not be saved: `.
pub fn save_reason(code: i64) -> &'static [u8] {
    match code {
        -5 => b"/disk is missing",
        -3 => b"volume is read-only",
        -6 => b"too many open files",
        -11 | -12 => b"disk full",
        -14 => b"I/O error",
        _ => b"storage error",
    }
}

/// Write settings to `/disk/etc/settings.cfg` through a temporary name and a
/// rename. Returns `Ok(())` or the error code that caused the failure.
pub fn save(settings: &Settings) -> Result<(), i64> {
    let mut content = [0u8; MAX_BYTES];
    let len = format(settings, &mut content);
    let _ = sys::mkdir(b"/disk/etc");
    let fd = sys::open_flags(
        TMP_PATH,
        sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC,
    );
    if fd < 0 {
        return Err(fd);
    }
    let mut written = 0usize;
    while written < len {
        let result = sys::write(fd as u64, &content[written..len]);
        if result <= 0 {
            let _ = sys::close(fd as u64);
            let _ = sys::unlink(TMP_PATH);
            return Err(if result == 0 { -14 } else { result });
        }
        written += result as usize;
    }
    let sync = sys::fsync(fd as u64);
    let _ = sys::close(fd as u64);
    if sync < 0 {
        let _ = sys::unlink(TMP_PATH);
        return Err(sync);
    }
    let _ = sys::unlink(PATH);
    let renamed = sys::rename(TMP_PATH, PATH);
    if renamed < 0 {
        let _ = sys::unlink(TMP_PATH);
        return Err(renamed);
    }
    Ok(())
}

/// Log helper for a full settings state line (used after accepted changes).
pub fn log_settings(log: fn(&[u8]), prefix: &[u8], tag: &[u8], s: &Settings) {
    log_state(log, prefix, tag, s);
}

#[allow(dead_code)]
pub fn solid_colour(index: usize) -> u32 {
    SOLID_PALETTE[if index < SOLID_PALETTE.len() { index } else { 0 }]
}
