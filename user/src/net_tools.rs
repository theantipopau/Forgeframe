//! Shared formatting and argument helpers for the M5B-2 `/disk/bin` network
//! tools (ping, ipconfig, nslookup, hostname). No Microsoft branding or text:
//! only ordinary command syntax and field names.
#![allow(dead_code)]

use crate::sys;

pub const HOSTNAME: &[u8] = b"forgeframe";

pub fn write_all(bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let result = sys::write(1, &bytes[offset..]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
    }
}

pub fn puts(bytes: &[u8]) {
    write_all(bytes);
}

pub fn crlf() {
    write_all(b"\r\n");
}

pub fn put_dec(mut value: u64) {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if value == 0 {
        write_all(b"0");
        return;
    }
    while value > 0 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    let mut out = [0u8; 20];
    let mut index = 0usize;
    while index < count {
        out[index] = digits[count - 1 - index];
        index += 1;
    }
    write_all(&out[..count]);
}

pub fn put_i64(value: i64) {
    if value < 0 {
        write_all(b"-");
        put_dec(value.unsigned_abs());
    } else {
        put_dec(value as u64);
    }
}

fn put_padded(value: u64, width: usize) {
    let mut digits = [b'0'; 20];
    let mut remaining = value;
    let mut index = 20usize;
    loop {
        index -= 1;
        digits[index] = b'0' + (remaining % 10) as u8;
        remaining /= 10;
        if remaining == 0 || index == 0 {
            break;
        }
    }
    let start = if 20 - index < width { 20 - width } else { index };
    let mut out = [b'0'; 20];
    out.copy_from_slice(&digits);
    write_all(&out[start..]);
}

/// Packed kernel IP: bits 31..24 are the first dotted octet.
pub fn put_ip_packed(packed: u64) {
    put_dec((packed >> 24) & 0xff);
    write_all(b".");
    put_dec((packed >> 16) & 0xff);
    write_all(b".");
    put_dec((packed >> 8) & 0xff);
    write_all(b".");
    put_dec(packed & 0xff);
}

pub fn put_ip(ip: [u8; 4]) {
    put_dec(ip[0] as u64);
    write_all(b".");
    put_dec(ip[1] as u64);
    write_all(b".");
    put_dec(ip[2] as u64);
    write_all(b".");
    put_dec(ip[3] as u64);
}

fn hex_upper(nibble: u8) -> u8 {
    match nibble {
        0..=9 => b'0' + nibble,
        _ => b'A' + (nibble - 10),
    }
}

pub fn put_mac(packed: u64) {
    let mut index = 0usize;
    while index < 6 {
        if index > 0 {
            write_all(b"-");
        }
        let byte = ((packed >> (index * 8)) & 0xff) as u8;
        write_all(&[hex_upper(byte >> 4), hex_upper(byte & 0x0f)]);
        index += 1;
    }
}

/// Format a Unix epoch in local time using the kernel timezone offset, in
/// `YYYY-MM-DD HH:MM:SS` form. Dates before 1970 clamp to the epoch.
pub fn put_epoch(epoch: u64, timezone_minutes: i64) {
    let seconds = (epoch as i64).saturating_add(timezone_minutes.saturating_mul(60));
    let days = seconds.div_euclid(86400);
    let second_of_day = seconds.rem_euclid(86400) as u64;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe as i64 + era * 400 + if (doe - (365 * yoe + yoe / 4 - yoe / 100)) >= 306 { 1 } else { 0 };
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    put_padded(year.max(0) as u64, 4);
    write_all(b"-");
    put_padded(month, 2);
    write_all(b"-");
    put_padded(day, 2);
    write_all(b" ");
    put_padded(second_of_day / 3600, 2);
    write_all(b":");
    put_padded((second_of_day % 3600) / 60, 2);
    write_all(b":");
    put_padded(second_of_day % 60, 2);
}

/// Parse a dotted-quad IPv4 literal. Returns None for names and bad input.
pub fn parse_ipv4(text: &[u8]) -> Option<[u8; 4]> {
    let mut result = [0u8; 4];
    let mut part = 0usize;
    let mut value: u32 = 0;
    let mut digits = 0usize;
    let mut index = 0usize;
    while index < text.len() {
        let byte = text[index];
        if byte == b'.' {
            if digits == 0 || part >= 3 {
                return None;
            }
            result[part] = value as u8;
            part += 1;
            value = 0;
            digits = 0;
        } else if byte.is_ascii_digit() {
            value = value * 10 + (byte - b'0') as u32;
            digits += 1;
            if value > 255 || digits > 3 {
                return None;
            }
        } else {
            return None;
        }
        index += 1;
    }
    if part != 3 || digits == 0 {
        return None;
    }
    result[3] = value as u8;
    Some(result)
}

pub fn format_ip(ip: [u8; 4]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let mut index = 0usize;
    let mut part = 0usize;
    while part < 4 {
        let mut value = ip[part] as u32;
        let mut digits = [0u8; 3];
        let mut count = 0usize;
        if value == 0 {
            digits[0] = b'0';
            count = 1;
        } else {
            while value > 0 {
                digits[count] = b'0' + (value % 10) as u8;
                value /= 10;
                count += 1;
            }
        }
        while count > 0 {
            count -= 1;
            if index < out.len() {
                out[index] = digits[count];
                index += 1;
            }
        }
        if part < 3 && index < out.len() {
            out[index] = b'.';
            index += 1;
        }
        part += 1;
    }
    out
}

pub fn put_format_ip(ip: [u8; 4]) {
    let formatted = format_ip(ip);
    let mut end = 0usize;
    while end < formatted.len() && formatted[end] != 0 {
        end += 1;
    }
    write_all(&formatted[..end]);
}

pub fn lower(byte: u8) -> u8 {
    if byte.is_ascii_uppercase() {
        byte + 32
    } else {
        byte
    }
}

pub fn equals_ignore_case(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0usize;
    while index < a.len() {
        if lower(a[index]) != lower(b[index]) {
            return false;
        }
        index += 1;
    }
    true
}

pub fn parse_u64(text: &[u8]) -> Option<u64> {
    if text.is_empty() {
        return None;
    }
    let mut value: u64 = 0;
    let mut index = 0usize;
    while index < text.len() {
        let byte = text[index];
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((byte - b'0') as u64)?;
        index += 1;
    }
    Some(value)
}
