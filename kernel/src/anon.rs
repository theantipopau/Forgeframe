//! M4V anonymous memory for user processes: `map_anon(pages)` and
//! `unmap_anon(addr)`.
//!
//! Each process gets a fixed private virtual window at `0x5000_0000` of
//! 32 MiB (8192 pages), above the shared-memory window and below the
//! framebuffer mapping at `0x7000_0000`. Mappings are zeroed, read/write,
//! NX user pages backed by managed frames. The per-process live cap is 1024
//! pages (4 MiB) across at most 32 mappings; the system cap is
//! `min(free_frames / 8, 4096)` pages, checked on every allocation. Frames
//! are freed on `unmap_anon`, process exit and fault teardown.

use crate::arch::x86_64::paging;
use crate::kprintln;
use crate::limine;
use crate::memory::frames;
use crate::process::{ProcessResources, E_INVALID_ARGUMENT, E_NO_SPACE, E_TOO_LARGE};
use crate::sched::MAX_PROCESSES;

/// Base of the documented per-process anonymous window.
pub const ANON_WINDOW_BASE: u64 = 0x5000_0000;
/// Size of the per-process anonymous window in pages (32 MiB).
pub const ANON_WINDOW_PAGES: u64 = 8192;
/// Per-process live anonymous page cap (4 MiB).
pub const ANON_MAX_PAGES_PER_PROCESS: u64 = 1024;
/// System-wide anonymous page cap (16 MiB, further limited to free_frames / 8).
pub const ANON_MAX_PAGES_SYSTEM: u64 = 4096;
/// Maximum live mappings per process.
pub const MAX_ANON_MAPPINGS: usize = 32;

#[derive(Clone, Copy)]
struct AnonMapping {
    used: bool,
    base: u64,
    frame_start: u16,
    pages: u16,
}

impl AnonMapping {
    const EMPTY: Self = Self {
        used: false,
        base: 0,
        frame_start: 0,
        pages: 0,
    };
}

static mut MAPPINGS: [[AnonMapping; MAX_ANON_MAPPINGS]; MAX_PROCESSES] =
    [[AnonMapping::EMPTY; MAX_ANON_MAPPINGS]; MAX_PROCESSES];
/// Frame backings per process slot; 0 means the slot is free.
static mut FRAME_SLOTS: [[u64; ANON_MAX_PAGES_PER_PROCESS as usize]; MAX_PROCESSES] =
    [[0; ANON_MAX_PAGES_PER_PROCESS as usize]; MAX_PROCESSES];
static mut USED_PAGES: [u64; MAX_PROCESSES] = [0; MAX_PROCESSES];
static mut SYSTEM_USED_PAGES: u64 = 0;

fn mappings() -> &'static mut [[AnonMapping; MAX_ANON_MAPPINGS]; MAX_PROCESSES] {
    // SAFETY: single core, IF=0 in every syscall/scheduler path.
    unsafe { &mut *core::ptr::addr_of_mut!(MAPPINGS) }
}

fn frame_slots() -> &'static mut [[u64; ANON_MAX_PAGES_PER_PROCESS as usize]; MAX_PROCESSES] {
    // SAFETY: as `mappings`.
    unsafe { &mut *core::ptr::addr_of_mut!(FRAME_SLOTS) }
}

fn used_pages() -> &'static mut [u64; MAX_PROCESSES] {
    // SAFETY: as `mappings`.
    unsafe { &mut *core::ptr::addr_of_mut!(USED_PAGES) }
}

fn system_used() -> &'static mut u64 {
    // SAFETY: as `mappings`.
    unsafe { &mut *core::ptr::addr_of_mut!(SYSTEM_USED_PAGES) }
}

/// Live anonymous pages across all processes (gate check).
#[allow(dead_code)]
pub fn system_used_pages() -> u64 {
    *system_used()
}

fn effective_system_cap() -> u64 {
    let free_cap = frames::stats().map(|s| s.free / 8).unwrap_or(0);
    free_cap.min(ANON_MAX_PAGES_SYSTEM)
}

fn free_mapping_slot(slot: usize) -> Option<usize> {
    for index in 0..MAX_ANON_MAPPINGS {
        if !mappings()[slot][index].used {
            return Some(index);
        }
    }
    None
}

/// Find `pages` consecutive free frame slots for `slot`.
fn free_frame_run(slot: usize, pages: usize) -> Option<usize> {
    let table = frame_slots();
    let mut run = 0usize;
    for index in 0..ANON_MAX_PAGES_PER_PROCESS as usize {
        if table[slot][index] == 0 {
            run += 1;
            if run == pages {
                return Some(index + 1 - pages);
            }
        } else {
            run = 0;
        }
    }
    None
}

/// First-fit virtual placement inside the per-process window.
fn place_window(slot: usize, pages: usize) -> Option<u64> {
    let bytes = (pages as u64) * 4096;
    let window_end = ANON_WINDOW_BASE + ANON_WINDOW_PAGES * 4096;
    let mut candidate = ANON_WINDOW_BASE;
    loop {
        let mut moved = false;
        for index in 0..MAX_ANON_MAPPINGS {
            let mapping = mappings()[slot][index];
            if !mapping.used {
                continue;
            }
            let end = mapping.base + (mapping.pages as u64) * 4096;
            if candidate < end && candidate + bytes > mapping.base {
                candidate = end;
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    if candidate + bytes <= window_end {
        Some(candidate)
    } else {
        None
    }
}

fn zero_frame(physical: u64, hhdm: u64) {
    // SAFETY: `physical` is a managed frame mapped writable in the HHDM and
    // owned by this mapping; nobody else reads it yet.
    unsafe { core::ptr::write_bytes((hhdm + physical) as *mut u8, 0, 4096) }
}

fn count_mappings(slot: usize) -> usize {
    let mut count = 0usize;
    for index in 0..MAX_ANON_MAPPINGS {
        if mappings()[slot][index].used {
            count += 1;
        }
    }
    count
}

fn release_mapping_frames(slot: usize, frame_start: usize, pages: usize) -> u64 {
    let mut freed = 0u64;
    let table = frame_slots();
    for page in 0..pages {
        let index = frame_start + page;
        let physical = table[slot][index];
        if physical != 0 {
            if frames::free_frame(physical).is_ok() {
                freed += 1;
            }
            table[slot][index] = 0;
        }
    }
    freed
}

/// `map_anon(pages)` for the current process. Returns the mapping base or a
/// negative error: -1 invalid page count, -12 over the per-process cap, -11
/// out of frames, mapping slots or virtual window, or the system cap.
pub fn map(
    slot: usize,
    pid: u64,
    root: u64,
    resources: &mut ProcessResources,
    pages: u64,
) -> u64 {
    if slot >= MAX_PROCESSES {
        return E_INVALID_ARGUMENT;
    }
    if pages == 0 {
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason=bad-pages pages=0 ret=-1",
            pid
        );
        return E_INVALID_ARGUMENT;
    }
    if pages > ANON_MAX_PAGES_PER_PROCESS {
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason=per-process-cap pages={} max={} ret=-12",
            pid,
            pages,
            ANON_MAX_PAGES_PER_PROCESS
        );
        return E_TOO_LARGE;
    }
    let current_used = used_pages()[slot];
    if current_used + pages > ANON_MAX_PAGES_PER_PROCESS {
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason=per-process-cap used={} want={} max={} ret=-12",
            pid,
            current_used,
            pages,
            ANON_MAX_PAGES_PER_PROCESS
        );
        return E_TOO_LARGE;
    }
    let Some(mapping_slot) = free_mapping_slot(slot) else {
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason=mapping-limit max={} ret=-11",
            pid,
            MAX_ANON_MAPPINGS
        );
        return E_NO_SPACE;
    };
    let cap = effective_system_cap();
    let used_system = *system_used();
    if used_system + pages > cap {
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason=system-cap used={} want={} cap={} ret=-11",
            pid,
            used_system,
            pages,
            cap
        );
        return E_NO_SPACE;
    }
    let Some(base) = place_window(slot, pages as usize) else {
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason=window-full pages={} ret=-11",
            pid,
            pages
        );
        return E_NO_SPACE;
    };
    let Some(frame_start) = free_frame_run(slot, pages as usize) else {
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason=frame-slot-limit pages={} ret=-11",
            pid,
            pages
        );
        return E_NO_SPACE;
    };
    let Some(hhdm) = limine::hhdm_offset() else {
        return E_NO_SPACE;
    };
    let mut mapped = 0u64;
    let mut frames_allocated = 0usize;
    let mut failure = "out-of-frames";
    for page in 0..pages {
        let Some(physical) = frames::alloc_frame() else {
            failure = "out-of-frames";
            break;
        };
        frame_slots()[slot][frame_start + page as usize] = physical;
        frames_allocated += 1;
        zero_frame(physical, hhdm);
        let virt = base + page * 4096;
        if let Err(reason) = paging::map_user_page_runtime(
            root,
            hhdm,
            virt,
            physical,
            true,
            true,
            paging::CacheMode::WriteBack,
            &mut resources.table_frames,
            &mut resources.table_frame_count,
        ) {
            failure = reason;
            break;
        }
        mapped += 1;
    }
    if mapped != pages {
        for page in 0..mapped {
            let _ = paging::unmap_user_page_runtime(root, hhdm, base + page * 4096);
        }
        let _ = release_mapping_frames(slot, frame_start, frames_allocated);
        kprintln!(
            "FORGEFRAME: m4v anon refused pid={} reason={} pages={} ret=-11",
            pid,
            failure,
            pages
        );
        return E_NO_SPACE;
    }
    mappings()[slot][mapping_slot] = AnonMapping {
        used: true,
        base,
        frame_start: frame_start as u16,
        pages: pages as u16,
    };
    used_pages()[slot] = current_used + pages;
    *system_used() += pages;
    kprintln!(
        "FORGEFRAME: m4v anon map pid={} base=0x{:x} pages={} bytes={} zeroed=yes rw=yes nx=yes user=yes walked=yes cache=wb window=0x{:x}-0x{:x} used={} max={} mappings={}/{} system-used={} system-cap={}",
        pid,
        base,
        pages,
        pages * 4096,
        ANON_WINDOW_BASE,
        ANON_WINDOW_BASE + ANON_WINDOW_PAGES * 4096,
        used_pages()[slot],
        ANON_MAX_PAGES_PER_PROCESS,
        count_mappings(slot),
        MAX_ANON_MAPPINGS,
        *system_used(),
        effective_system_cap()
    );
    base
}

/// `unmap_anon(addr)` for the current process.
pub fn unmap(slot: usize, pid: u64, root: u64, address: u64) -> u64 {
    if slot >= MAX_PROCESSES {
        return E_INVALID_ARGUMENT;
    }
    if address & 0xfff != 0 {
        kprintln!(
            "FORGEFRAME: m4v anon unmap refused pid={} addr=0x{:x} reason=unaligned ret=-1",
            pid,
            address
        );
        return E_INVALID_ARGUMENT;
    }
    let mut found = MAX_ANON_MAPPINGS;
    for index in 0..MAX_ANON_MAPPINGS {
        let mapping = mappings()[slot][index];
        if mapping.used && mapping.base == address {
            found = index;
            break;
        }
    }
    if found == MAX_ANON_MAPPINGS {
        kprintln!(
            "FORGEFRAME: m4v anon unmap refused pid={} addr=0x{:x} reason=not-mapped ret=-1",
            pid,
            address
        );
        return E_INVALID_ARGUMENT;
    }
    let mapping = mappings()[slot][found];
    if let Some(hhdm) = limine::hhdm_offset() {
        for page in 0..mapping.pages as u64 {
            let _ = paging::unmap_user_page_runtime(root, hhdm, address + page * 4096);
        }
    }
    let freed = release_mapping_frames(slot, mapping.frame_start as usize, mapping.pages as usize);
    mappings()[slot][found] = AnonMapping::EMPTY;
    used_pages()[slot] = used_pages()[slot].saturating_sub(mapping.pages as u64);
    let system = system_used();
    *system = system.saturating_sub(mapping.pages as u64);
    kprintln!(
        "FORGEFRAME: m4v anon unmap pid={} base=0x{:x} pages={} freed-frames={} used={} system-used={}",
        pid,
        address,
        mapping.pages,
        freed,
        used_pages()[slot],
        *system_used()
    );
    0
}

/// Release every anonymous mapping of a reaped process (exit, fault or kill).
/// Runs in scheduler context before the page-table frames are freed.
pub fn release_process(slot: usize, pid: u64, root: u64, reason: &'static str) {
    if slot >= MAX_PROCESSES {
        return;
    }
    let hhdm = limine::hhdm_offset();
    let mut mappings_count = 0u64;
    let mut pages = 0u64;
    let mut freed = 0u64;
    for index in 0..MAX_ANON_MAPPINGS {
        let mapping = mappings()[slot][index];
        if !mapping.used {
            continue;
        }
        if let Some(hhdm) = hhdm {
            for page in 0..mapping.pages as u64 {
                let _ = paging::unmap_user_page_runtime(
                    root,
                    hhdm,
                    mapping.base + page * 4096,
                );
            }
        }
        freed += release_mapping_frames(
            slot,
            mapping.frame_start as usize,
            mapping.pages as usize,
        );
        pages += mapping.pages as u64;
        mappings_count += 1;
        mappings()[slot][index] = AnonMapping::EMPTY;
    }
    if mappings_count != 0 {
        let system = system_used();
        *system = system.saturating_sub(pages);
        used_pages()[slot] = 0;
        kprintln!(
            "FORGEFRAME: m4v anon release pid={} reason={} mappings={} pages={} freed-frames={} system-used={}",
            pid,
            reason,
            mappings_count,
            pages,
            freed,
            *system_used()
        );
    }
}
