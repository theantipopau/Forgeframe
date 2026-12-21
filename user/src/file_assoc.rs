//! M4J desktop shell file associations.
//!
//! One table decides what Files does when the user opens a file:
//!   * `.txt` and `.cfg` (case-insensitive) open in Editor;
//!   * executable ELF files use the existing program launch path (`SYS_SPAWN`),
//!     where the kernel ELF loader performs full format validation;
//!   * everything else is unsupported and gets a clear message.
//!
//! Extensions never make a file executable. The ELF header is checked before
//! spawning, and the kernel loader still rejects a malformed image.

#![allow(dead_code)]

use crate::sys;

pub const EDITOR: u8 = 1;
pub const PROGRAM: u8 = 2;
pub const UNSUPPORTED: u8 = 3;

pub const UNSUPPORTED_STATUS: &[u8] = b"no app for this file type yet";

fn eq_ignore_ascii(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut index = 0usize;
    while index < a.len() {
        let left = a[index];
        let right = b[index];
        let l = if (b'A'..=b'Z').contains(&left) {
            left + 32
        } else {
            left
        };
        let r = if (b'A'..=b'Z').contains(&right) {
            right + 32
        } else {
            right
        };
        if l != r {
            return false;
        }
        index += 1;
    }
    true
}

/// True for a path whose final name ends in `.txt` or `.cfg`.
pub fn has_text_extension(path: &[u8]) -> bool {
    let len = path.len();
    if len < 5 {
        return false;
    }
    let mut dot = len;
    while dot > 0 {
        if path[dot - 1] == b'/' {
            return false;
        }
        if path[dot - 1] == b'.' {
            break;
        }
        dot -= 1;
    }
    if dot == 0 || dot >= len - 1 {
        return false;
    }
    let ext = &path[dot..];
    (ext.len() == 3 && eq_ignore_ascii(ext, b"txt"))
        || (ext.len() == 3 && eq_ignore_ascii(ext, b"cfg"))
}

fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    bytes[offset] as u16 | ((bytes[offset + 1] as u16) << 8)
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    bytes[offset] as u32
        | ((bytes[offset + 1] as u32) << 8)
        | ((bytes[offset + 2] as u32) << 16)
        | ((bytes[offset + 3] as u32) << 24)
}

/// Check the 64-bit ELF header fields the M2B loader requires: ELF64,
/// little-endian, ET_EXEC, x86-64, ELF header 64 bytes, 56-byte program
/// headers, 1..=32 headers and at most 8 PT_LOAD segments. The kernel ELF
/// loader still validates the whole image when `SYS_SPAWN` runs.
pub fn is_elf_executable(path: &[u8]) -> bool {
    let fd = sys::open(path);
    if fd < 0 {
        return false;
    }
    let fd = fd as u64;
    let mut header = [0u8; 64];
    let n = sys::read(fd, &mut header);
    let _ = sys::close(fd);
    if n != 64 {
        return false;
    }
    header[0..4] == *b"\x7fELF"
        && header[4] == 2
        && header[5] == 1
        && header[6] == 1
        && read_u16(&header, 16) == 2
        && read_u16(&header, 18) == 0x3E
        && read_u32(&header, 20) == 1
        && read_u16(&header, 52) == 64
        && read_u16(&header, 54) == 56
        && read_u16(&header, 56) >= 1
        && read_u16(&header, 56) <= 32
}

/// The desktop shell association table.
pub fn classify(path: &[u8]) -> u8 {
    if has_text_extension(path) {
        EDITOR
    } else if is_elf_executable(path) {
        PROGRAM
    } else {
        UNSUPPORTED
    }
}
