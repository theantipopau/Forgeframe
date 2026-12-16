//! Read-only page-table walk over the *current* (bootloader-built) tables.
//!
//! Milestone 1A does not install page tables. It only needs to answer one
//! question honestly: is this linear address mapped right now? The exception
//! tests use the answer to pick fault targets, and boot uses it to corroborate
//! the write probe on the double-fault stack.
//!
//! The walk reads page tables through the Limine higher-half direct map
//! (HHDM), so a physical page-table address `p` is read at `hhdm + p`. It never
//! writes. A wrong answer is therefore a diagnostic error, not memory damage;
//! the exception tests are still driven by a real CPU access, so a wrong
//! "not mapped" answer cannot turn into a false pass (the access simply does
//! not fault, and the test times out or misses its marker).

use super::cpu;

/// Physical-address bits in a page-table entry (bits 51:12).
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const PAGE_SIZE: u64 = 1 << 7;
const NO_EXECUTE: u64 = 1 << 63;

/// Result of walking one linear address.
#[derive(Clone, Copy)]
pub struct Mapping {
    /// The walk ran and the address translates.
    pub mapped: bool,
    /// The walk actually read page tables (canonical address and HHDM available).
    pub walked: bool,
    /// The page size that contains the address (4 KiB, 2 MiB, or 1 GiB), or 0
    /// when the walk stopped at a non-present entry.
    pub page_size: u64,
    /// Physical address of the byte, when `mapped`.
    pub physical: u64,
    /// Effective writability: every level on the path has the writable bit.
    pub writable: bool,
    /// Effective user accessibility: every level has the user bit.
    pub user: bool,
    /// The last entry on the path has the no-execute bit.
    pub no_execute: bool,
}

impl Mapping {
    const UNKNOWN: Self = Self {
        mapped: false,
        walked: false,
        page_size: 0,
        physical: 0,
        writable: false,
        user: false,
        no_execute: false,
    };
}

/// True when `address` is canonical for 48-bit paging.
///
/// Limine may enable 5-level paging, but this kernel is built for 4-level
/// translation and QEMU's `pc` machine uses it. A 5-level linear address would
/// need a different walk; it is reported as not walked instead of guessed.
fn is_canonical(address: u64) -> bool {
    let sign = (address >> 47) & 1;
    let upper = address >> 48;
    (sign == 1 && upper == 0xffff) || (sign == 0 && upper == 0)
}

/// Walk the current page tables for `address`.
///
/// `hhdm` is the Limine direct-map offset. Without it the table pages cannot be
/// read and the result is `walked == false`.
pub fn probe(address: u64, hhdm: Option<u64>) -> Mapping {
    let Some(hhdm) = hhdm else {
        return Mapping::UNKNOWN;
    };
    if !is_canonical(address) {
        return Mapping::UNKNOWN;
    }

    let mut table = cpu::read_cr3() & ADDRESS_MASK;
    let mut writable = true;
    let mut user = true;

    // PML4, PDPT, PD, PT. Shift 39, 30, 21, 12.
    for level in 0..4u32 {
        let shift = 39 - level * 9;
        let index = ((address >> shift) & 0x1ff) as u64;
        // SAFETY: the CR3 base and every present entry point at a page-table
        // page that the bootloader built and that is still active. The HHDM
        // maps all physical memory, so `hhdm + physical` is readable. The read
        // is volatile so the compiler cannot cache a stale entry.
        let entry = unsafe { read_physical_u64(hhdm, table + index * 8) };
        if entry & PRESENT == 0 {
            return Mapping {
                mapped: false,
                walked: true,
                page_size: 0,
                physical: 0,
                writable: false,
                user: false,
                no_execute: false,
            };
        }
        writable &= entry & WRITABLE != 0;
        user &= entry & USER != 0;

        // A large page ends the walk at PDPT (1 GiB) or PD (2 MiB). Bit 12 of
        // a large-page entry is PAT, not an address bit, so the base is masked
        // to the page size before the offset is added.
        if level > 0 && entry & PAGE_SIZE != 0 {
            let page_size = 1u64 << shift;
            let offset = address & (page_size - 1);
            let base = entry & !(page_size - 1) & ADDRESS_MASK;
            return Mapping {
                mapped: true,
                walked: true,
                page_size,
                physical: base + offset,
                writable,
                user,
                no_execute: entry & NO_EXECUTE != 0,
            };
        }
        table = entry & ADDRESS_MASK;
    }

    Mapping {
        mapped: true,
        walked: true,
        page_size: 4096,
        physical: table + (address & 0xfff),
        writable,
        user,
        no_execute: false,
    }
}

/// Read one 64-bit page-table entry from a physical address.
///
/// # Safety
/// `hhdm` must be a direct map of all physical memory and `physical` must be an
/// 8-byte-aligned page-table address that the bootloader owns.
unsafe fn read_physical_u64(hhdm: u64, physical: u64) -> u64 {
    let pointer = (hhdm + physical) as *const u64;
    // SAFETY: see the function contract. `read_volatile` keeps the read from
    // being reordered or elided around the fault tests.
    unsafe { core::ptr::read_volatile(pointer) }
}
