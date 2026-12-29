//! Limine boot protocol definitions used by this kernel.
//!
//! These are hand-translated from the C header `limine-protocol/include/limine.h`
//! (see `docs/dependencies.md` for the pinned revision). Layouts are `repr(C)`
//! and must not be reordered: the bootloader writes into them by offset.
//!
//! Base revision 6 is requested. The bootloader reports compliance by setting
//! the third word of the base revision tag to 0. See
//! `docs/limine-boot-protocol.md` for the handoff contract.

use core::ffi::c_void;

/// Protocol base revision this kernel implements and asks for.
pub const BASE_REVISION: u64 = 6;

const COMMON_MAGIC_0: u64 = 0xc7b1_dd30_df4c_8b88;
const COMMON_MAGIC_1: u64 = 0x0a82_e883_a194_f07b;

/// 3-word base revision tag: `{ magic0, magic1, requested_revision }`.
///
/// Limine overwrites word 2 with 0 when it supports the requested revision, and
/// with the revision it actually used otherwise.
#[repr(C)]
pub struct BaseRevisionTag {
    pub magic: [u64; 2],
    pub revision: u64,
}

#[repr(C)]
pub struct FramebufferRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut FramebufferResponse,
}

#[repr(C)]
pub struct FramebufferResponse {
    pub revision: u64,
    pub framebuffer_count: u64,
    pub framebuffers: *mut *mut Framebuffer,
}

/// One bootloader-provided framebuffer.
///
/// `pitch` is the number of bytes between the start of two rows. `bpp` is bits
/// per pixel. `memory_model` is 1 (`LIMINE_FRAMEBUFFER_RGB`) for the layouts
/// this kernel can draw.
#[repr(C)]
pub struct Framebuffer {
    pub address: *mut c_void,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    pub memory_model: u8,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
    pub unused: [u8; 7],
    pub edid_size: u64,
    pub edid: *mut c_void,
    pub mode_count: u64,
    /// Not used in Milestone 0; kept so the structure size matches the protocol.
    pub modes: *mut *mut c_void,
    /// Response revision 2: clockwise rotation needed to look upright.
    pub upright_rotation: u64,
}

#[repr(C)]
pub struct MemmapRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut MemmapResponse,
}

#[repr(C)]
pub struct MemmapResponse {
    pub revision: u64,
    pub entry_count: u64,
    pub entries: *mut *mut MemmapEntry,
}

#[repr(C)]
pub struct MemmapEntry {
    pub base: u64,
    pub length: u64,
    pub type_: u64,
}

#[repr(C)]
pub struct HhdmRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut HhdmResponse,
}

#[repr(C)]
pub struct HhdmResponse {
    pub revision: u64,
    pub offset: u64,
}

#[repr(C)]
pub struct RsdpRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut RsdpResponse,
}

#[repr(C)]
pub struct RsdpResponse {
    pub revision: u64,
    pub address: *mut c_void,
}

#[repr(C)]
pub struct StackSizeRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut StackSizeResponse,
    pub stack_size: u64,
}

#[repr(C)]
pub struct StackSizeResponse {
    pub revision: u64,
}

/// Executable command line request (Limine protocol). The response points to a
/// NUL-terminated string owned by the bootloader.
#[repr(C)]
pub struct ExecutableCmdlineRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut ExecutableCmdlineResponse,
}

#[repr(C)]
pub struct ExecutableCmdlineResponse {
    pub revision: u64,
    pub cmdline: *const u8,
}

/// Memory map entry types (`LIMINE_MEMMAP_*`).
pub mod memmap_type {
    pub const USABLE: u64 = 0;
    pub const RESERVED: u64 = 1;
    pub const ACPI_RECLAIMABLE: u64 = 2;
    pub const ACPI_NVS: u64 = 3;
    pub const BAD_MEMORY: u64 = 4;
    pub const BOOTLOADER_RECLAIMABLE: u64 = 5;
    pub const EXECUTABLE_AND_MODULES: u64 = 6;
    pub const FRAMEBUFFER: u64 = 7;
    pub const RESERVED_MAPPED: u64 = 8;

    /// Short, stable name used in kernel logs.
    pub const fn name(t: u64) -> &'static str {
        match t {
            USABLE => "usable",
            RESERVED => "reserved",
            ACPI_RECLAIMABLE => "acpi-reclaimable",
            ACPI_NVS => "acpi-nvs",
            BAD_MEMORY => "bad-memory",
            BOOTLOADER_RECLAIMABLE => "bootloader-reclaimable",
            EXECUTABLE_AND_MODULES => "kernel-and-modules",
            FRAMEBUFFER => "framebuffer",
            RESERVED_MAPPED => "reserved-mapped",
            _ => "unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// Requests. Each must sit between the start and end markers, 8-byte aligned.
// Limine refuses to boot an executable that contains the same request twice.
// ---------------------------------------------------------------------------

#[used]
#[link_section = ".limine_requests_start"]
static REQUESTS_START: [u64; 4] = [
    0xf6b8_f4b3_9de7_d1ae,
    0xfab9_1a69_40fc_b9cf,
    0x785c_6ed0_15d3_e316,
    0x181e_920a_7852_b9d9,
];

#[used]
#[link_section = ".limine_requests"]
pub static mut BASE_REVISION_TAG: BaseRevisionTag = BaseRevisionTag {
    magic: [0xf956_2b2d_5c95_a6c8, 0x6a7b_3849_4453_6bdc],
    revision: BASE_REVISION,
};

#[used]
#[link_section = ".limine_requests"]
static mut FRAMEBUFFER_REQUEST: FramebufferRequest = FramebufferRequest {
    id: [
        COMMON_MAGIC_0,
        COMMON_MAGIC_1,
        0x9d58_27dc_d881_dd75,
        0xa314_8604_f6fa_b11b,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut MEMMAP_REQUEST: MemmapRequest = MemmapRequest {
    id: [
        COMMON_MAGIC_0,
        COMMON_MAGIC_1,
        0x67cf_3d9d_378a_806f,
        0xe304_acdf_c50c_3c62,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut HHDM_REQUEST: HhdmRequest = HhdmRequest {
    id: [
        COMMON_MAGIC_0,
        COMMON_MAGIC_1,
        0x48dc_f1cb_8ad2_b852,
        0x6398_4e95_9a98_244b,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut RSDP_REQUEST: RsdpRequest = RsdpRequest {
    id: [
        COMMON_MAGIC_0,
        COMMON_MAGIC_1,
        0xc5e7_7b6b_397e_7b43,
        0x2763_7845_accd_cf3c,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
};

/// 512 KiB stack. Limine allocates it and enters the kernel with it.
const KERNEL_STACK_SIZE: u64 = 512 * 1024;

#[used]
#[link_section = ".limine_requests"]
static mut STACK_SIZE_REQUEST: StackSizeRequest = StackSizeRequest {
    id: [
        COMMON_MAGIC_0,
        COMMON_MAGIC_1,
        0x224e_f046_0a8e_8926,
        0xe1cb_0fc2_5f46_ea3d,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
    stack_size: KERNEL_STACK_SIZE,
};

#[used]
#[link_section = ".limine_requests"]
static mut EXECUTABLE_CMDLINE_REQUEST: ExecutableCmdlineRequest = ExecutableCmdlineRequest {
    id: [
        COMMON_MAGIC_0,
        COMMON_MAGIC_1,
        0x4b16_1536_e598_651e,
        0xb390_ad4a_2f1f_303a,
    ],
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests_end"]
static REQUESTS_END: [u64; 2] = [0xadc0_e053_1bb1_0d03, 0x9572_709f_3176_4c62];

/// Captured executable command line, copied before the M1C CR3 switch.
const CMDLINE_MAX: usize = 256;
static mut CMDLINE_BUFFER: [u8; CMDLINE_MAX] = [0; CMDLINE_MAX];
static mut CMDLINE_LEN: usize = 0;

// ---------------------------------------------------------------------------
// Safe accessors.
//
// Every one of these reads a request/response pair that Limine finished writing
// before it transferred control, while this is still a single-threaded kernel
// with interrupts disabled. No code mutates these structures afterwards.
// ---------------------------------------------------------------------------

/// Returns the base revision tag as `(honoured, revision_word)`.
///
/// `honoured` is true when Limine set the tag's third word to 0, which means it
/// implements the base revision this kernel requested. `revision_word` is that
/// same word: 0 on success, otherwise the revision the bootloader reports. The
/// tag's magic words are fixed constants and never carry the answer.
pub fn base_revision() -> (bool, u64) {
    // SAFETY: read-only access to a request the bootloader has finished writing.
    let tag = unsafe { &*core::ptr::addr_of!(BASE_REVISION_TAG) };
    (tag.revision == 0, tag.revision)
}

/// The first framebuffer, or `None` if the bootloader provided none.
pub fn framebuffer() -> Option<&'static Framebuffer> {
    // SAFETY: as above. `response` is either null or a pointer to memory owned
    // by the bootloader that stays valid for the lifetime of the kernel.
    unsafe {
        let request = &*core::ptr::addr_of!(FRAMEBUFFER_REQUEST);
        let response = request.response;
        if response.is_null() {
            return None;
        }
        let response = &*response;
        if response.framebuffer_count == 0 || response.framebuffers.is_null() {
            return None;
        }
        let first = *response.framebuffers;
        if first.is_null() {
            None
        } else {
            Some(&*first)
        }
    }
}

/// Clockwise rotation needed to make the first framebuffer upright, if the
/// bootloader's framebuffer response is new enough to report it.
///
/// `upright_rotation` was added in framebuffer response revision 2. A bootloader
/// that reports revision 0 or 1 wrote a shorter structure, so the field must not
/// be read; it returns `None` in that case.
pub fn framebuffer_rotation(fb: &Framebuffer) -> Option<u64> {
    // SAFETY: read-only access to a response the bootloader finished writing
    // before handoff. `fb` is the first entry of that same response.
    unsafe {
        let request = &*core::ptr::addr_of!(FRAMEBUFFER_REQUEST);
        if request.response.is_null() {
            return None;
        }
        if (*request.response).revision >= 2 {
            Some(fb.upright_rotation)
        } else {
            None
        }
    }
}

/// Addresses of the bootloader-owned structures the kernel still reads after
/// the M1C `CR3` switch.
///
/// M1C maps these pages explicitly so the framebuffer and HHDM accessors keep
/// working on the kernel's own tables. Zero means the structure is absent.
pub fn live_addresses() -> [u64; 6] {
    let mut addresses = [0u64; 6];
    // SAFETY: the requests were filled in before handoff and are never mutated.
    // The framebuffer response and array are valid when the pointer is non-null.
    unsafe {
        let framebuffer = &*core::ptr::addr_of!(FRAMEBUFFER_REQUEST);
        if !framebuffer.response.is_null() {
            addresses[0] = framebuffer.response as u64;
            let response = &*framebuffer.response;
            if !response.framebuffers.is_null() {
                addresses[1] = response.framebuffers as u64;
                let first = *response.framebuffers;
                if !first.is_null() {
                    addresses[2] = first as u64;
                }
            }
        }
        let hhdm = &*core::ptr::addr_of!(HHDM_REQUEST);
        if !hhdm.response.is_null() {
            addresses[3] = hhdm.response as u64;
        }
        let memmap = &*core::ptr::addr_of!(MEMMAP_REQUEST);
        if !memmap.response.is_null() {
            addresses[4] = memmap.response as u64;
        }
        let rsdp = &*core::ptr::addr_of!(RSDP_REQUEST);
        if !rsdp.response.is_null() {
            addresses[5] = rsdp.response as u64;
        }
    }
    addresses
}

/// RSDP pointer from the Limine RSDP request, if present. This bootloader
/// returns an HHDM virtual pointer; `acpi.rs` resolves either form to a
/// physical address before reading through its bounded scratch mapping.
pub fn rsdp() -> Option<u64> {
    // SAFETY: Limine filled the response before handoff; the response page is
    // mapped by M1C as a live bootloader page.
    unsafe {
        let request = &*core::ptr::addr_of!(RSDP_REQUEST);
        if request.response.is_null() {
            return None;
        }
        let response = &*request.response;
        if response.address.is_null() {
            return None;
        }
        Some(response.address as u64)
    }
}

/// The bootloader memory map response, or `None` if unsupported.
pub fn memmap() -> Option<&'static MemmapResponse> {
    // SAFETY: as in `framebuffer`.
    unsafe {
        let request = &*core::ptr::addr_of!(MEMMAP_REQUEST);
        if request.response.is_null() {
            None
        } else {
            Some(&*request.response)
        }
    }
}

/// The higher-half direct map offset, or `None` if unsupported.
pub fn hhdm_offset() -> Option<u64> {
    // SAFETY: as in `framebuffer`.
    unsafe {
        let request = &*core::ptr::addr_of!(HHDM_REQUEST);
        if request.response.is_null() {
            None
        } else {
            Some((*request.response).offset)
        }
    }
}

/// Copy the executable command line into a static buffer. Must run before the
/// M1C CR3 switch while the bootloader response is still mapped.
pub fn capture_cmdline() {
    let mut length = 0usize;
    // SAFETY: the request was filled in before handoff; the response and its
    // NUL-terminated string are valid bootloader memory at this point.
    unsafe {
        let request = &*core::ptr::addr_of!(EXECUTABLE_CMDLINE_REQUEST);
        if !request.response.is_null() {
            let response = &*request.response;
            if !response.cmdline.is_null() {
                while length < CMDLINE_MAX {
                    let byte = *response.cmdline.add(length);
                    if byte == 0 {
                        break;
                    }
                    (*core::ptr::addr_of_mut!(CMDLINE_BUFFER))[length] = byte;
                    length += 1;
                }
            }
        }
        *core::ptr::addr_of_mut!(CMDLINE_LEN) = length;
    }
}

#[allow(dead_code)]
pub fn cmdline_len() -> usize {
    // SAFETY: single-threaded boot; written once by capture_cmdline.
    unsafe { *core::ptr::addr_of!(CMDLINE_LEN) }
}

/// True when the boot command line asks for the M4A desktop profile.
#[allow(dead_code)]
pub fn desktop_profile_requested() -> bool {
    let needle = b"forgeframe.profile=desktop";
    // SAFETY: single-threaded boot; the buffer is written once before use.
    unsafe {
        let buffer = &*core::ptr::addr_of!(CMDLINE_BUFFER);
        let length = *core::ptr::addr_of!(CMDLINE_LEN);
        if length < needle.len() {
            return false;
        }
        let mut start = 0usize;
        while start + needle.len() <= length {
            let mut matched = true;
            let mut index = 0usize;
            while index < needle.len() {
                if buffer[start + index] != needle[index] {
                    matched = false;
                    break;
                }
                index += 1;
            }
            if matched {
                return true;
            }
            start += 1;
        }
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TimezoneOption {
    Absent,
    Valid(i32),
    Invalid,
}

/// Parse a fixed UTC offset token: `UTC`, `+HH:MM` or `-HH:MM`.
/// The accepted range is -12:00 through +14:00 inclusive.
pub fn parse_timezone_bytes(value: &[u8]) -> Result<i32, &'static str> {
    if value == b"UTC" {
        return Ok(0);
    }
    if value.len() != 6 {
        return Err("bad-timezone-format");
    }
    let sign = match value[0] {
        b'+' => 1i32,
        b'-' => -1i32,
        _ => return Err("bad-timezone-sign"),
    };
    if value[3] != b':' {
        return Err("bad-timezone-format");
    }
    let digits = [value[1], value[2], value[4], value[5]];
    for digit in digits {
        if !digit.is_ascii_digit() {
            return Err("bad-timezone-digits");
        }
    }
    let hours = (value[1] - b'0') as i32 * 10 + (value[2] - b'0') as i32;
    let minutes = (value[4] - b'0') as i32 * 10 + (value[5] - b'0') as i32;
    if minutes >= 60 {
        return Err("bad-timezone-minutes");
    }
    let total = sign * (hours * 60 + minutes);
    if !(-720..=840).contains(&total) {
        return Err("timezone-out-of-range");
    }
    Ok(total)
}

/// Find one token-bounded command line option value. Returns `None` when the
/// option is absent and `Some(value)` (possibly empty) when present.
fn cmdline_value(needle: &[u8]) -> Option<&'static [u8]> {
    // SAFETY: single-threaded boot; the buffer is written once before use and
    // only read here for the lifetime of the kernel.
    unsafe {
        let buffer = &*core::ptr::addr_of!(CMDLINE_BUFFER);
        let length = *core::ptr::addr_of!(CMDLINE_LEN);
        let mut start = 0usize;
        while start < length {
            let at_token_start =
                start == 0 || buffer[start - 1] == b' ' || buffer[start - 1] == b'\t';
            if at_token_start && start + needle.len() <= length {
                let mut matched = true;
                let mut index = 0usize;
                while index < needle.len() {
                    if buffer[start + index] != needle[index] {
                        matched = false;
                        break;
                    }
                    index += 1;
                }
                if matched {
                    let value_start = start + needle.len();
                    let mut cursor = value_start;
                    while cursor < length
                        && buffer[cursor] != b' '
                        && buffer[cursor] != b'\t'
                    {
                        cursor += 1;
                    }
                    return Some(&buffer[value_start..cursor]);
                }
            }
            start += 1;
        }
    }
    None
}

/// `forgeframe.tz=UTC` or `forgeframe.tz=+HH:MM` / `-HH:MM`.
#[allow(dead_code)]
pub fn timezone_option() -> TimezoneOption {
    match cmdline_value(b"forgeframe.tz=") {
        None => TimezoneOption::Absent,
        Some(value) => match parse_timezone_bytes(value) {
            Ok(minutes) => TimezoneOption::Valid(minutes),
            Err(_) => TimezoneOption::Invalid,
        },
    }
}

/// `forgeframe.blk=poll` forces the documented polling fallback for comparison
/// and debugging.
#[allow(dead_code)]
pub fn blk_poll_requested() -> bool {
    matches!(cmdline_value(b"forgeframe.blk="), Some(b"poll"))
}

/// `forgeframe.bootlog=screen` draws each boot stage on the framebuffer so a
/// stuck boot shows where it stopped.
#[allow(dead_code)]
pub fn bootlog_screen_requested() -> bool {
    matches!(cmdline_value(b"forgeframe.bootlog="), Some(b"screen"))
}

/// `forgeframe.nvme_write=<serial>` selects the one protected disk serial
/// (NVMe controller or AHCI ATA disk) that may be mounted read-write. Returns
/// `Some(serial)` only for a non-empty token; the caller compares it byte for
/// byte with the device serial.
#[allow(dead_code)]
pub fn nvme_write_serial() -> Option<&'static [u8]> {
    match cmdline_value(b"forgeframe.nvme_write=") {
        Some(value) if !value.is_empty() => Some(value),
        _ => None,
    }
}

/// Parse `forgeframe.scale=<percent>` from the captured boot command line.
/// Returns `Some(value)` for a token-bounded decimal number; the caller
/// validates that it is one of 100, 125, 150 or 200.
#[allow(dead_code)]
pub fn scale_override_percent() -> Option<u64> {
    let needle = b"forgeframe.scale=";
    // SAFETY: single-threaded boot; the buffer is written once before use.
    unsafe {
        let buffer = &*core::ptr::addr_of!(CMDLINE_BUFFER);
        let length = *core::ptr::addr_of!(CMDLINE_LEN);
        let mut start = 0usize;
        while start < length {
            // Token must start at byte 0 or after whitespace.
            let at_token_start = start == 0 || buffer[start - 1] == b' ' || buffer[start - 1] == b'\t';
            if at_token_start && start + needle.len() < length {
                let mut matched = true;
                let mut index = 0usize;
                while index < needle.len() {
                    if buffer[start + index] != needle[index] {
                        matched = false;
                        break;
                    }
                    index += 1;
                }
                if matched {
                    let mut value = 0u64;
                    let mut digits = 0usize;
                    let mut cursor = start + needle.len();
                    while cursor < length && buffer[cursor].is_ascii_digit() {
                        value = value.saturating_mul(10).saturating_add((buffer[cursor] - b'0') as u64);
                        digits += 1;
                        cursor += 1;
                    }
                    let token_end = cursor == length || buffer[cursor] == b' ' || buffer[cursor] == b'\t';
                    if digits > 0 && token_end {
                        return Some(value);
                    }
                }
            }
            start += 1;
        }
    }
    None
}

/// Parsed `forgeframe.resolution=WxH` boot option.
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub enum ResolutionOption {
    Absent,
    Valid { width: u64, height: u64 },
    Invalid,
}

fn parse_resolution_bytes(bytes: &[u8]) -> Option<(u64, u64)> {
    let mut index = 0usize;
    let mut width = 0u64;
    let mut width_digits = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        width = width.checked_mul(10)?.checked_add((bytes[index] - b'0') as u64)?;
        width_digits += 1;
        if width_digits > 5 {
            return None;
        }
        index += 1;
    }
    if width_digits == 0 || index >= bytes.len() || (bytes[index] != b'x' && bytes[index] != b'X') {
        return None;
    }
    index += 1;
    let mut height = 0u64;
    let mut height_digits = 0usize;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        height = height.checked_mul(10)?.checked_add((bytes[index] - b'0') as u64)?;
        height_digits += 1;
        if height_digits > 5 {
            return None;
        }
        index += 1;
    }
    if height_digits == 0 || index != bytes.len() {
        return None;
    }
    if !(320..=4096).contains(&width) || !(200..=4096).contains(&height) {
        return None;
    }
    Some((width, height))
}

/// Parse `forgeframe.resolution=WxH` from the captured boot command line.
/// The Limine config `resolution:` directive selects the actual GOP mode; this
/// option records the requested mode and is checked against the framebuffer.
#[allow(dead_code)]
pub fn resolution_option() -> ResolutionOption {
    match cmdline_value(b"forgeframe.resolution=") {
        None => ResolutionOption::Absent,
        Some(value) => match parse_resolution_bytes(value) {
            Some((width, height)) => ResolutionOption::Valid { width, height },
            None => ResolutionOption::Invalid,
        },
    }
}

// Layout guards. The bootloader reads and writes these structures by offset, so
// a field reordering, a missing `repr(C)`, or a changed pointer width would
// corrupt every field after it without a compile error. These fail the build
// instead of the boot.
const _: () = {
    use core::mem::{align_of, size_of};
    assert!(size_of::<BaseRevisionTag>() == 24);
    assert!(align_of::<BaseRevisionTag>() == 8);
    assert!(size_of::<FramebufferRequest>() == 48);
    assert!(size_of::<FramebufferResponse>() == 24);
    assert!(size_of::<Framebuffer>() == 88);
    assert!(size_of::<MemmapRequest>() == 48);
    assert!(size_of::<MemmapResponse>() == 24);
    assert!(size_of::<MemmapEntry>() == 24);
    assert!(size_of::<HhdmRequest>() == 48);
    assert!(size_of::<HhdmResponse>() == 16);
    assert!(size_of::<RsdpRequest>() == 48);
    assert!(size_of::<RsdpResponse>() == 16);
    assert!(size_of::<StackSizeRequest>() == 56);
    assert!(size_of::<StackSizeResponse>() == 8);
    assert!(size_of::<ExecutableCmdlineRequest>() == 48);
    assert!(size_of::<ExecutableCmdlineResponse>() == 16);
};
