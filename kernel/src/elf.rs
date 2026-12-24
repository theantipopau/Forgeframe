//! Milestone 2B: static ELF64 loader.
//!
//! Every input is treated as untrusted. The validator reads raw file bytes
//! only through [`checked_bytes`], checks each read against the file length,
//! uses checked arithmetic for every offset/count/size sum, and completes all
//! validation before the caller allocates a process page table or frame.
//! `process.rs` never indexes the image; it passes the embedded bytes here and
//! logs only the metadata returned in [`LoadedImage`].
//!
//! Supported input: little-endian ELF64 for x86_64, `ET_EXEC` only, no
//! interpreter or dynamic section, fixed lower-half virtual addresses. Each
//! `PT_LOAD` segment must be R only, R+X, or R+W; writable+executable is
//! refused. The loader maps only pages covered by validated segments; each
//! frame is allocated from M1B, zeroed through the HHDM **before** mapping,
//! then receives the segment's `p_filesz` bytes. The zeroing covers the rest of
//! `p_memsz`, every partial page, and the padding beyond the last mapped page.
//! Teardown does not zero again; the next allocation zeroes its frames before
//! mapping.

use crate::arch::x86_64::paging;
use crate::memory::frames;

/// Documented maximum program headers in one file.
pub const MAX_PROGRAM_HEADERS: usize = 32;
/// Documented maximum loadable (`PT_LOAD`) segments.
pub const MAX_LOAD_SEGMENTS: usize = 8;
/// Documented maximum user pages mapped by one ELF image (512 KiB).
///
/// Raised from 64 to 128 pages for M4G: the desktop compositor's bounded
/// static caches (wallpaper run-length cache, window title/icon masks) place
/// its image at 63 of 64 pages. 128 pages leave 65 pages (260 KiB) headroom
/// while MAX_USER_FRAMES (145 = 128 ELF pages + 16 user stack pages + 1 argument
/// page) and MAX_PROCESS_TABLES (400) keep per-process frames and page tables
/// bounded. The spawn-from-disk file-size cap
/// (`MAX_SPAWN_FILE_BYTES`, 256 KiB) is separate and unchanged.
pub const MAX_LOAD_PAGES: usize = 128;
/// Maximum bytes of mapped user pages (128 * 4 KiB).
pub const MAX_LOAD_BYTES: u64 = MAX_LOAD_PAGES as u64 * 4096;

const PAGE_SIZE: u64 = 4096;
const ELF_HEADER_SIZE: u64 = 64;
const PHDR_SIZE: u64 = 56;
const SHDR_SIZE: u64 = 64;
const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

/// Stable refusal reason codes. The strings are part of the loader ABI used by
/// the malformed-file gate; never reuse a code for a different rule.
pub mod reason {
    pub const FILE_TOO_SMALL: &str = "file-too-small";
    pub const BAD_MAGIC: &str = "bad-magic";
    pub const BAD_CLASS: &str = "bad-class";
    pub const BAD_DATA: &str = "bad-data";
    pub const BAD_VERSION: &str = "bad-version";
    pub const BAD_MACHINE: &str = "bad-machine";
    pub const BAD_TYPE: &str = "bad-type";
    pub const BAD_EHSIZE: &str = "bad-ehsize";
    pub const BAD_PHENTSIZE: &str = "bad-phentsize";
    pub const BAD_SHENTSIZE: &str = "bad-shentsize";
    pub const TOO_MANY_PROGRAM_HEADERS: &str = "too-many-program-headers";
    pub const PHDR_TABLE_OVERFLOW: &str = "phdr-table-overflow";
    pub const PHDR_TABLE_OUT_OF_FILE: &str = "phdr-table-out-of-file";
    pub const TOO_MANY_SEGMENTS: &str = "too-many-segments";
    pub const NO_LOAD_SEGMENTS: &str = "no-load-segments";
    pub const PT_INTERP: &str = "pt-interp";
    pub const PT_DYNAMIC: &str = "pt-dynamic";
    pub const SEGMENT_WX: &str = "segment-wx";
    pub const SEGMENT_INVALID_FLAGS: &str = "segment-invalid-flags";
    pub const SEGMENT_EMPTY: &str = "segment-empty";
    pub const SEGMENT_FILESZ_GT_MEMSZ: &str = "segment-filesz-gt-memsz";
    pub const SEGMENT_OFFSET_OVERFLOW: &str = "segment-offset-overflow";
    pub const SEGMENT_OUTSIDE_FILE: &str = "segment-outside-file";
    pub const SEGMENT_VADDR_OVERFLOW: &str = "segment-vaddr-overflow";
    pub const SEGMENT_OUTSIDE_USER_HALF: &str = "segment-outside-user-half";
    pub const SEGMENT_BAD_ALIGNMENT: &str = "segment-bad-alignment";
    pub const SEGMENT_OVERLAP: &str = "segment-overlap";
    pub const SEGMENT_OVERLAPS_STACK: &str = "overlaps-user-stack";
    pub const TOO_MANY_TOTAL_BYTES: &str = "too-many-total-bytes";
    pub const ENTRY_OUTSIDE_SEGMENTS: &str = "entry-outside-segments";
    pub const ENTRY_NOT_EXECUTABLE: &str = "entry-not-executable";
}

/// One validated `PT_LOAD` segment. Contains metadata only; raw file bytes are
/// never exposed outside this module.
#[derive(Clone, Copy)]
pub struct Segment {
    pub offset: u64,
    pub vaddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub flags: u32,
    pub page_start: u64,
    pub page_end: u64,
    pub pages: u32,
}

impl Segment {
    const EMPTY: Self = Self {
        offset: 0,
        vaddr: 0,
        filesz: 0,
        memsz: 0,
        flags: 0,
        page_start: 0,
        page_end: 0,
        pages: 0,
    };

    pub fn perms(&self) -> &'static str {
        match self.flags & (PF_R | PF_W | PF_X) {
            PF_R => "r--",
            flags if flags == PF_R | PF_X => "r-x",
            flags if flags == PF_R | PF_W => "rw-",
            _ => "---",
        }
    }
}

/// A fully validated image, ready to map. Created only by [`validate`].
#[derive(Clone, Copy)]
pub struct ValidatedElf {
    entry: u64,
    file_bytes: u64,
    segments: [Segment; MAX_LOAD_SEGMENTS],
    segment_count: usize,
    page_count: u32,
}


/// The result of mapping a validated image into a process address space.
pub struct LoadedImage {
    pub entry: u64,
    pub file_bytes: u64,
    pub segments: [Segment; MAX_LOAD_SEGMENTS],
    pub segment_count: usize,
    pub page_count: u32,
    /// Physical frames owned by this image in mapping order, for teardown.
    pub frames: [u64; MAX_LOAD_PAGES],
    pub frame_count: usize,
}

impl LoadedImage {
    pub fn segments(&self) -> &[Segment] {
        &self.segments[..self.segment_count]
    }
}

/// A reason a validated image could not be mapped. A refused read should be
/// impossible after [`validate`], but it is still handled without panicking.
pub enum LoadError {
    OutOfFrames,
    MapFailed(u64),
    Refused(&'static str),
}

struct RawHeader {
    entry: u64,
    phoff: u64,
    phnum: u16,
}

struct RawPhdr {
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
}

/// Return `len` bytes at `offset` only after proving `offset + len` is inside
/// `image` and both fit in `usize`. This is the only raw-byte access path.
fn checked_bytes(image: &[u8], offset: u64, len: u64) -> Option<&[u8]> {
    let end = offset.checked_add(len)?;
    if end > image.len() as u64 {
        return None;
    }
    let start_index = usize::try_from(offset).ok()?;
    let end_index = usize::try_from(end).ok()?;
    image.get(start_index..end_index)
}

fn read_u8(image: &[u8], offset: u64, error: &'static str) -> Result<u8, &'static str> {
    checked_bytes(image, offset, 1)
        .and_then(|bytes| bytes.first().copied())
        .ok_or(error)
}

fn read_u16(image: &[u8], offset: u64, error: &'static str) -> Result<u16, &'static str> {
    let bytes = checked_bytes(image, offset, 2).ok_or(error)?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(image: &[u8], offset: u64, error: &'static str) -> Result<u32, &'static str> {
    let bytes = checked_bytes(image, offset, 4).ok_or(error)?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(image: &[u8], offset: u64, error: &'static str) -> Result<u64, &'static str> {
    let bytes = checked_bytes(image, offset, 8).ok_or(error)?;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn parse_header(image: &[u8]) -> Result<RawHeader, &'static str> {
    if image.len() < ELF_HEADER_SIZE as usize {
        return Err(reason::FILE_TOO_SMALL);
    }
    let magic = checked_bytes(image, 0, 4).ok_or(reason::FILE_TOO_SMALL)?;
    if magic != b"\x7fELF" {
        return Err(reason::BAD_MAGIC);
    }
    let class = read_u8(image, 4, reason::FILE_TOO_SMALL)?;
    if class != 2 {
        return Err(reason::BAD_CLASS);
    }
    let data = read_u8(image, 5, reason::FILE_TOO_SMALL)?;
    if data != 1 {
        return Err(reason::BAD_DATA);
    }
    let ident_version = read_u8(image, 6, reason::FILE_TOO_SMALL)?;
    if ident_version != 1 {
        return Err(reason::BAD_VERSION);
    }
    let e_type = read_u16(image, 16, reason::FILE_TOO_SMALL)?;
    if e_type != 2 {
        return Err(reason::BAD_TYPE);
    }
    let e_machine = read_u16(image, 18, reason::FILE_TOO_SMALL)?;
    if e_machine != 62 {
        return Err(reason::BAD_MACHINE);
    }
    let e_version = read_u32(image, 20, reason::FILE_TOO_SMALL)?;
    if e_version != 1 {
        return Err(reason::BAD_VERSION);
    }
    let entry = read_u64(image, 24, reason::FILE_TOO_SMALL)?;
    let phoff = read_u64(image, 32, reason::FILE_TOO_SMALL)?;
    let e_ehsize = read_u16(image, 52, reason::FILE_TOO_SMALL)?;
    if e_ehsize != ELF_HEADER_SIZE as u16 {
        return Err(reason::BAD_EHSIZE);
    }
    let e_phentsize = read_u16(image, 54, reason::FILE_TOO_SMALL)?;
    if e_phentsize != PHDR_SIZE as u16 {
        return Err(reason::BAD_PHENTSIZE);
    }
    let phnum = read_u16(image, 56, reason::FILE_TOO_SMALL)?;
    let e_shentsize = read_u16(image, 58, reason::FILE_TOO_SMALL)?;
    let e_shnum = read_u16(image, 60, reason::FILE_TOO_SMALL)?;
    if e_shnum != 0 {
        if e_shentsize != SHDR_SIZE as u16 {
            return Err(reason::BAD_SHENTSIZE);
        }
    } else if e_shentsize != 0 && e_shentsize != SHDR_SIZE as u16 {
        // No section header table: ELF permits e_shentsize to be zero, and some
        // producers keep the ELF64 size of 64; both are accepted.
        return Err(reason::BAD_SHENTSIZE);
    }
    if phnum as usize > MAX_PROGRAM_HEADERS {
        return Err(reason::TOO_MANY_PROGRAM_HEADERS);
    }
    let table_size = u64::from(phnum)
        .checked_mul(u64::from(e_phentsize))
        .ok_or(reason::PHDR_TABLE_OVERFLOW)?;
    let table_end = phoff
        .checked_add(table_size)
        .ok_or(reason::PHDR_TABLE_OVERFLOW)?;
    if table_end > image.len() as u64 {
        return Err(reason::PHDR_TABLE_OUT_OF_FILE);
    }
    Ok(RawHeader {
        entry,
        phoff,
        phnum,
    })
}

fn parse_phdr(
    image: &[u8],
    header: &RawHeader,
    index: u16,
) -> Result<RawPhdr, &'static str> {
    let offset = u64::from(index)
        .checked_mul(PHDR_SIZE)
        .and_then(|value| header.phoff.checked_add(value))
        .ok_or(reason::PHDR_TABLE_OVERFLOW)?;
    let error = reason::PHDR_TABLE_OUT_OF_FILE;
    Ok(RawPhdr {
        p_type: read_u32(image, offset, error)?,
        p_flags: read_u32(image, offset + 4, error)?,
        p_offset: read_u64(image, offset + 8, error)?,
        p_vaddr: read_u64(image, offset + 16, error)?,
        p_filesz: read_u64(image, offset + 32, error)?,
        p_memsz: read_u64(image, offset + 40, error)?,
        p_align: read_u64(image, offset + 48, error)?,
    })
}

/// Validate an ELF64 image as untrusted input.
///
/// Rejects with a stable code from [`reason`] before the caller allocates any
/// frames. `reserved_start..reserved_end` is the reserved user window; since
/// M3E callers pass the argument page base, it covers the argument page, the
/// stack guard and the user stack. No mapped segment page may overlap it.
pub fn validate(
    image: &[u8],
    reserved_start: u64,
    reserved_end: u64,
) -> Result<ValidatedElf, &'static str> {
    let header = parse_header(image)?;
    let mut segments = [Segment::EMPTY; MAX_LOAD_SEGMENTS];
    let mut segment_count = 0usize;
    let mut total_pages = 0u64;

    for index in 0..header.phnum {
        let ph = parse_phdr(image, &header, index)?;
        if ph.p_type == PT_INTERP {
            return Err(reason::PT_INTERP);
        }
        if ph.p_type == PT_DYNAMIC {
            return Err(reason::PT_DYNAMIC);
        }
        if ph.p_type != PT_LOAD {
            continue;
        }
        if segment_count == MAX_LOAD_SEGMENTS {
            return Err(reason::TOO_MANY_SEGMENTS);
        }
        if ph.p_flags & PF_W != 0 && ph.p_flags & PF_X != 0 {
            return Err(reason::SEGMENT_WX);
        }
        let flags_ok = ph.p_flags == PF_R
            || ph.p_flags == (PF_R | PF_X)
            || ph.p_flags == (PF_R | PF_W);
        if !flags_ok {
            return Err(reason::SEGMENT_INVALID_FLAGS);
        }
        if ph.p_memsz == 0 {
            return Err(reason::SEGMENT_EMPTY);
        }
        if ph.p_filesz > ph.p_memsz {
            return Err(reason::SEGMENT_FILESZ_GT_MEMSZ);
        }
        let file_end = ph
            .p_offset
            .checked_add(ph.p_filesz)
            .ok_or(reason::SEGMENT_OFFSET_OVERFLOW)?;
        if file_end > image.len() as u64 {
            return Err(reason::SEGMENT_OUTSIDE_FILE);
        }
        let vaddr_end = ph
            .p_vaddr
            .checked_add(ph.p_memsz)
            .ok_or(reason::SEGMENT_VADDR_OVERFLOW)?;
        if ph.p_vaddr >= paging::USER_ADDRESS_LIMIT || vaddr_end > paging::USER_ADDRESS_LIMIT {
            return Err(reason::SEGMENT_OUTSIDE_USER_HALF);
        }
        if ph.p_align > 1 {
            if !ph.p_align.is_power_of_two() {
                return Err(reason::SEGMENT_BAD_ALIGNMENT);
            }
            if ph.p_vaddr % ph.p_align != ph.p_offset % ph.p_align {
                return Err(reason::SEGMENT_BAD_ALIGNMENT);
            }
        }
        let page_start = ph.p_vaddr & !(PAGE_SIZE - 1);
        let page_end = vaddr_end
            .checked_add(PAGE_SIZE - 1)
            .ok_or(reason::SEGMENT_VADDR_OVERFLOW)?
            & !(PAGE_SIZE - 1);
        let pages = (page_end - page_start) / PAGE_SIZE;
        let pages_u32 = u32::try_from(pages).map_err(|_| reason::TOO_MANY_TOTAL_BYTES)?;
        total_pages = total_pages
            .checked_add(pages)
            .ok_or(reason::TOO_MANY_TOTAL_BYTES)?;
        if total_pages > MAX_LOAD_PAGES as u64 || total_pages * PAGE_SIZE > MAX_LOAD_BYTES {
            return Err(reason::TOO_MANY_TOTAL_BYTES);
        }
        if page_start < reserved_end && reserved_start < page_end {
            return Err(reason::SEGMENT_OVERLAPS_STACK);
        }
        for existing in &segments[..segment_count] {
            if page_start < existing.page_end && existing.page_start < page_end {
                return Err(reason::SEGMENT_OVERLAP);
            }
        }
        segments[segment_count] = Segment {
            offset: ph.p_offset,
            vaddr: ph.p_vaddr,
            filesz: ph.p_filesz,
            memsz: ph.p_memsz,
            flags: ph.p_flags,
            page_start,
            page_end,
            pages: pages_u32,
        };
        segment_count += 1;
    }

    if segment_count == 0 {
        return Err(reason::NO_LOAD_SEGMENTS);
    }
    let entry_inside = segments[..segment_count].iter().any(|segment| {
        header.entry >= segment.vaddr && header.entry < segment.vaddr + segment.memsz
    });
    if !entry_inside {
        return Err(reason::ENTRY_OUTSIDE_SEGMENTS);
    }
    let entry_executable = segments[..segment_count].iter().any(|segment| {
        segment.flags & PF_X != 0
            && header.entry >= segment.vaddr
            && header.entry < segment.vaddr + segment.memsz
    });
    if !entry_executable {
        return Err(reason::ENTRY_NOT_EXECUTABLE);
    }

    Ok(ValidatedElf {
        entry: header.entry,
        file_bytes: image.len() as u64,
        segments,
        segment_count,
        page_count: total_pages as u32,
    })
}

fn release_frames(frames_list: &[u64]) {
    for frame in frames_list {
        let _ = frames::free_frame(*frame);
    }
}

/// Map a validated image into `tables`, allocating and zeroing each frame
/// before mapping it and copying `p_filesz` bytes from checked file ranges.
///
/// On failure all frames this call allocated are freed before returning.
pub fn load_into(
    image: &[u8],
    validated: &ValidatedElf,
    hhdm: u64,
    tables: &mut paging::ProcessTables,
) -> Result<LoadedImage, LoadError> {
    let mut loaded = LoadedImage {
        entry: validated.entry,
        file_bytes: validated.file_bytes,
        segments: validated.segments,
        segment_count: validated.segment_count,
        page_count: validated.page_count,
        frames: [0; MAX_LOAD_PAGES],
        frame_count: 0,
    };

    for segment_index in 0..validated.segment_count {
        let segment = validated.segments[segment_index];
        let writable = segment.flags & PF_W != 0;
        let no_execute = segment.flags & PF_X == 0;
        let mut virt = segment.page_start;
        while virt < segment.page_end {
            let Some(frame) = frames::alloc_frame() else {
                release_frames(&loaded.frames[..loaded.frame_count]);
                return Err(LoadError::OutOfFrames);
            };
            // SAFETY: fresh process frame, HHDM covers managed frames, and
            // nothing else references it. Zero before mapping so no previous
            // process or kernel bytes can leak.
            unsafe {
                core::ptr::write_bytes((hhdm + frame) as *mut u8, 0, PAGE_SIZE as usize);
            }
            if !tables.map_4k(virt, frame, writable, no_execute, true) {
                let _ = frames::free_frame(frame);
                release_frames(&loaded.frames[..loaded.frame_count]);
                return Err(LoadError::MapFailed(virt));
            }
            loaded.frames[loaded.frame_count] = frame;
            loaded.frame_count += 1;

            let file_data_start = segment.vaddr;
            let file_data_end = segment.vaddr + segment.filesz;
            let copy_start = if file_data_start > virt {
                file_data_start
            } else {
                virt
            };
            let page_limit = virt + PAGE_SIZE;
            let copy_end = if file_data_end < page_limit {
                file_data_end
            } else {
                page_limit
            };
            if copy_start < copy_end {
                let file_offset = segment.offset + (copy_start - segment.vaddr);
                let length = copy_end - copy_start;
                let Some(bytes) = checked_bytes(image, file_offset, length) else {
                    release_frames(&loaded.frames[..loaded.frame_count]);
                    return Err(LoadError::Refused(reason::SEGMENT_OUTSIDE_FILE));
                };
                let destination =
                    (hhdm + frame + (copy_start - virt)) as *mut u8;
                // SAFETY: `bytes` is a validated slice inside the ELF image,
                // `destination` is inside this freshly zeroed owned frame, and
                // the ranges do not overlap.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        destination,
                        length as usize,
                    );
                }
            }
            virt += PAGE_SIZE;
        }
    }

    Ok(loaded)
}
