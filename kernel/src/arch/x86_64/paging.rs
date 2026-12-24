//! Page-table walking and the M1C kernel-owned tables.
//!
//! The walk half answers one question honestly: is this linear address mapped
//! right now? Exception tests use it to pick fault targets, and boot uses it to
//! corroborate the write probe on the double-fault stack. It reads tables
//! through the Limine direct map (HHDM), so a physical table address `p` is read
//! at `hhdm + p`; a wrong answer is a diagnostic error, not memory damage.
//!
//! The build half allocates tables from the M1B frames, maps the kernel image,
//! the direct map, the boot stack, the framebuffer, the live Limine pages, the
//! M1F guarded kernel stack and the higher-half local APIC MMIO page, verifies
//! all of it through the new root, and only then switches `CR3`. Kernel-owned
//! table frames are claimed in the allocator, so `free` rejects them even if a
//! caller has their physical address.

use core::sync::atomic::{AtomicU64, Ordering};

use super::{cpu, gdt, stack};
use crate::kprintln;
use crate::limine::{self, memmap_type};
use crate::memory::frames;

/// First address above the lower half. User addresses are strictly below it.
pub const USER_ADDRESS_LIMIT: u64 = 0x0000_8000_0000_0000;

/// Physical root of the kernel page tables installed by M1C.
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

/// The active kernel page-table root, once M1C has installed it.
pub fn kernel_root() -> Option<u64> {
    let root = KERNEL_ROOT.load(Ordering::SeqCst);
    if root == 0 {
        None
    } else {
        Some(root)
    }
}

/// Four-level root, for M1C.
const PML4_SHIFT: u32 = 39;
const PDPT_SHIFT: u32 = 30;
const PD_SHIFT: u32 = 21;
const PT_SHIFT: u32 = 12;
const ENTRY_FLAGS: u64 = PRESENT | WRITABLE | PWT | PCD | NO_EXECUTE;
const MIB2: u64 = 2 * 1024 * 1024;
const KIB512: u64 = 512 * 1024;
/// Upper bound on page tables one builder may allocate. At 512 MiB the builder
/// uses fewer than 60; the limit fails the boot instead of allocating forever.
const MAX_TABLE_FRAMES: usize = 160;

/// Higher-half virtual window for the local APIC MMIO page (M1F).
///
/// The three fixed kernel virtual windows are: image at `0xffff_ffff_8000_0000`
/// (linker), guarded stack at `0xffff_ffff_9000_0000`, APIC MMIO at
/// `0xffff_ffff_a000_0000`.
///
/// `docs/process-model.md` reserves the lower half for user space, so the xAPIC
/// page is no longer identity mapped. The physical page still comes from
/// `IA32_APIC_BASE`; only its offset is added to this base. The window is in
/// the same 1 GiB region as the kernel image, far above the image and the
/// kernel stack, and nothing else may map these pages.
pub const APIC_MMIO_VIRT_BASE: u64 = 0xffff_ffff_a000_0000;

/// Higher-half MMIO window for IOAPIC pages discovered through ACPI MADT.
/// Each IOAPIC gets one 4 KiB page starting here (index * 0x1000). This is
/// separate from the LAPIC page, the ACPI scratch window and the kernel heap.
pub const IOAPIC_MMIO_VIRT_BASE: u64 = 0xffff_ffff_a100_0000;

/// Physical-address bits in a page-table entry (bits 51:12).
const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;
const PRESENT: u64 = 1 << 0;
const WRITABLE: u64 = 1 << 1;
const USER: u64 = 1 << 2;
const PWT: u64 = 1 << 3;
const PCD: u64 = 1 << 4;
const PAGE_SIZE: u64 = 1 << 7;
/// PAT bit in a 4 KiB leaf PTE (the same bit as PS in a large-page entry).
const PAT_LEAF: u64 = 1 << 7;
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
    /// The leaf entry asks for uncached memory (`PCD` or `PWT`).
    pub uncached: bool,
    /// The leaf entry sets page-level cache disable (M1F checks both bits).
    pub pcd: bool,
    /// The leaf entry sets page-level write-through (M1F checks both bits).
    pub pwt: bool,
    /// The 4 KiB leaf entry sets the PAT bit (bit 7), selecting PAT index 4
    /// when PCD and PWT are clear (M4V write-combining framebuffer).
    pub pat: bool,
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
        uncached: false,
        pcd: false,
        pwt: false,
        pat: false,
    };
}

/// True when `address` is canonical for 48-bit paging.
///
/// Limine may enable 5-level paging, but this kernel is built for 4-level
/// translation and QEMU's `pc` machine uses it. A 5-level linear address would
/// need a different walk; it is reported as not walked instead of guessed.
pub fn is_canonical(address: u64) -> bool {
    let sign = (address >> 47) & 1;
    let upper = address >> 48;
    (sign == 1 && upper == 0xffff) || (sign == 0 && upper == 0)
}

/// Walk the current page tables for `address`.
///
/// `hhdm` is the Limine direct-map offset. Without it the table pages cannot be
/// read and the result is `walked == false`.
pub fn probe(address: u64, hhdm: Option<u64>) -> Mapping {
    probe_from(cpu::read_cr3() & ADDRESS_MASK, address, hhdm)
}

/// Walk a chosen page-table root instead of the active `CR3`.
///
/// M1C uses this to prove the new tables before it switches to them, so a bad
/// mapping cannot take the kernel down before the check has run.
pub fn probe_from(root: u64, address: u64, hhdm: Option<u64>) -> Mapping {
    let Some(hhdm) = hhdm else {
        return Mapping::UNKNOWN;
    };
    if !is_canonical(address) {
        return Mapping::UNKNOWN;
    }

    let mut table = root & ADDRESS_MASK;
    let mut writable = true;
    let mut user = true;
    let mut last = 0u64;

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
                uncached: false,
                pcd: false,
                pwt: false,
                pat: false,
            };
        }
        writable &= entry & WRITABLE != 0;
        user &= entry & USER != 0;
        last = entry;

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
                uncached: entry & (PWT | PCD) != 0,
                pcd: entry & PCD != 0,
                pwt: entry & PWT != 0,
                pat: entry & PAT_LEAF != 0,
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
        // The NX and caching decisions are on the leaf PTE. Large pages
        // returned above read them from their own entry.
        no_execute: last & NO_EXECUTE != 0,
        uncached: last & (PWT | PCD) != 0,
        pcd: last & PCD != 0,
        pwt: last & PWT != 0,
        pat: last & PAT_LEAF != 0,
    }
}

/// Upper bound on page-table pages one walk may visit. A larger count means the
/// table graph is corrupt or cyclic, and the walker refuses to guess.
const MAX_TABLES: u32 = 4096;

/// Visit the physical address of every page-table page reachable from `CR3`.
///
/// Walks all four levels, skips large pages (they have no child table), and
/// stops at the first leaf. Returns the number of table pages visited, or a
/// reason when the graph exceeds [`MAX_TABLES`]. The caller supplies `hhdm`
/// because table pages are only readable through the direct map.
pub fn for_each_table_frame(
    hhdm: u64,
    mut visit: impl FnMut(u64),
) -> Result<u32, &'static str> {
    let mut visited = 0u32;
    walk_tables(
        hhdm,
        cpu::read_cr3() & ADDRESS_MASK,
        4,
        &mut visit,
        &mut visited,
    )?;
    Ok(visited)
}

fn walk_tables(
    hhdm: u64,
    table: u64,
    level: u32,
    visit: &mut impl FnMut(u64),
    visited: &mut u32,
) -> Result<(), &'static str> {
    if *visited >= MAX_TABLES {
        return Err("too many page tables");
    }
    *visited += 1;
    visit(table);
    if level == 1 {
        return Ok(());
    }
    for index in 0..512u64 {
        // SAFETY: `table` is a page-table page reachable from CR3, the HHDM
        // maps it, and `index * 8` stays inside the page.
        let entry = unsafe { read_physical_u64(hhdm, table + index * 8) };
        if entry & PRESENT == 0 {
            continue;
        }
        if entry & PAGE_SIZE != 0 {
            // A large page ends the walk; it has no child table.
            continue;
        }
        walk_tables(hhdm, entry & ADDRESS_MASK, level - 1, visit, visited)?;
    }
    Ok(())
}

/// Read one 64-bit page-table entry from a physical address.
///
/// # Safety
/// `hhdm` must map all physical memory and `physical` must be an 8-byte-aligned
/// page-table address that the kernel or the bootloader owns and that is not
/// concurrently modified.
unsafe fn read_physical_u64(hhdm: u64, physical: u64) -> u64 {
    let pointer = (hhdm + physical) as *const u64;
    // SAFETY: see the function contract. `read_volatile` keeps the read from
    // being reordered or elided around the fault tests.
    unsafe { core::ptr::read_volatile(pointer) }
}

// ---------------------------------------------------------------------------
// Milestone 1C: build kernel-owned tables, verify them, then switch CR3.
// ---------------------------------------------------------------------------

/// Leaf cache mode for user mappings. PAT index 4 is programmed as
/// write-combining by `pat::init`; it is the 4 KiB leaf PAT bit with PCD and
/// PWT clear. WriteBack is the reset-default index 0.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CacheMode {
    WriteBack,
    WriteCombining,
    Uncached,
}

impl CacheMode {
    pub const fn name(self) -> &'static str {
        match self {
            CacheMode::WriteBack => "write-back",
            CacheMode::WriteCombining => "wc",
            CacheMode::Uncached => "uncached",
        }
    }

    const fn leaf_bits(self) -> u64 {
        match self {
            CacheMode::WriteBack => 0,
            CacheMode::WriteCombining => PAT_LEAF,
            CacheMode::Uncached => PCD | PWT,
        }
    }

    fn matches(self, mapping: &Mapping) -> bool {
        match self {
            CacheMode::WriteBack => {
                !mapping.uncached && !mapping.pat && !mapping.pcd && !mapping.pwt
            }
            CacheMode::WriteCombining => {
                mapping.pat && !mapping.pcd && !mapping.pwt && !mapping.uncached
            }
            CacheMode::Uncached => {
                mapping.pcd && mapping.pwt && !mapping.pat && mapping.uncached
            }
        }
    }
}

/// Access permissions for one mapping. `bits()` is the page-table form.
#[derive(Clone, Copy)]
pub struct Permissions {
    pub writable: bool,
    pub no_execute: bool,
    pub uncached: bool,
    pub pat: bool,
}

impl Permissions {
    /// Kernel code: read and execute, not writable.
    pub const fn text() -> Self {
        Self { writable: false, no_execute: false, uncached: false, pat: false }
    }

    /// Constants: read only, no execute.
    pub const fn read_only() -> Self {
        Self { writable: false, no_execute: true, uncached: false, pat: false }
    }

    /// Data, bss, stacks, page tables: read and write, no execute.
    pub const fn read_write() -> Self {
        Self { writable: true, no_execute: true, uncached: false, pat: false }
    }

    /// MMIO such as the framebuffer: read and write, no execute, uncached.
    pub const fn io() -> Self {
        Self { writable: true, no_execute: true, uncached: true, pat: false }
    }

    /// Framebuffer benchmark window: read and write, no execute, PAT index 4
    /// write-combining (PCD and PWT clear).
    pub const fn write_combining() -> Self {
        Self { writable: true, no_execute: true, uncached: false, pat: true }
    }

    const fn bits(self) -> u64 {
        PRESENT
            | if self.writable { WRITABLE } else { 0 }
            | if self.no_execute { NO_EXECUTE } else { 0 }
            | if self.uncached { PWT | PCD } else { 0 }
            | if self.pat { PAT_LEAF } else { 0 }
    }
}

enum Step {
    Table(u64),
    Large(u64),
}

/// A page-table tree built from M1B frames.
///
/// Every table page is allocated from the frame allocator, zeroed through the
/// direct map, and recorded. The tree is not active until
/// [`install_kernel_tables`] switches `CR3` after verification.
pub struct PageTables {
    hhdm: u64,
    root: u64,
    tables: [u64; MAX_TABLE_FRAMES],
    table_count: usize,
    pages: u64,
}

extern "C" {
    static __kernel_start: u8;
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __data_end: u8;
    static __bss_start: u8;
    static __bss_end: u8;
    static __ist_guard_start: u8;
    static __nmi_guard_start: u8;
    static __kernel_end: u8;
}

struct Sections {
    kernel_start: u64,
    text_start: u64,
    text_end: u64,
    rodata_start: u64,
    rodata_end: u64,
    data_start: u64,
    data_end: u64,
    bss_start: u64,
    bss_end: u64,
    guard_start: u64,
    nmi_guard_start: u64,
    kernel_end: u64,
}

impl Sections {
    /// Read the linker symbols. These are addresses, not memory reads.
    fn read() -> Self {
        Self {
            kernel_start: core::ptr::addr_of!(__kernel_start) as u64,
            text_start: core::ptr::addr_of!(__text_start) as u64,
            text_end: core::ptr::addr_of!(__text_end) as u64,
            rodata_start: core::ptr::addr_of!(__rodata_start) as u64,
            rodata_end: core::ptr::addr_of!(__rodata_end) as u64,
            data_start: core::ptr::addr_of!(__data_start) as u64,
            data_end: core::ptr::addr_of!(__data_end) as u64,
            bss_start: core::ptr::addr_of!(__bss_start) as u64,
            bss_end: core::ptr::addr_of!(__bss_end) as u64,
            guard_start: core::ptr::addr_of!(__ist_guard_start) as u64,
            nmi_guard_start: core::ptr::addr_of!(__nmi_guard_start) as u64,
            kernel_end: core::ptr::addr_of!(__kernel_end) as u64,
        }
    }
}

impl PageTables {
    /// Allocate and zero a PML4 frame.
    ///
    /// # Safety
    /// Must run after the frame allocator is published, on one core, with the
    /// direct map covering every allocated frame.
    unsafe fn new(hhdm: u64) -> Option<Self> {
        let mut tables = Self {
            hhdm,
            root: 0,
            tables: [0; MAX_TABLE_FRAMES],
            table_count: 0,
            pages: 0,
        };
        let root = tables.allocate()?;
        tables.root = root;
        Some(tables)
    }

    fn allocate(&mut self) -> Option<u64> {
        if self.table_count == MAX_TABLE_FRAMES {
            return None;
        }
        let physical = frames::alloc_frame()?;
        if !frames::claim_frame(physical) {
            return None;
        }
        // SAFETY: the frame is allocated to this builder for its whole life,
        // the HHDM alias is present and writable, and no other reference to the
        // frame exists. Zeroing is required before it becomes a table.
        unsafe {
            core::ptr::write_bytes((self.hhdm + physical) as *mut u8, 0, 4096);
        }
        self.tables[self.table_count] = physical;
        self.table_count += 1;
        Some(physical)
    }

    fn entry(&self, table: u64, index: u64) -> *mut u64 {
        (self.hhdm + table + index * 8) as *mut u64
    }

    /// The physical root address this builder installs in `CR3`.
    pub fn root(&self) -> u64 {
        self.root
    }

    /// Map one page and verify it through this builder's root.
    ///
    /// M1F maps the kernel stack this way, so the mapping is walked before
    /// `CR3` switches to it.
    pub fn map_verified(&mut self, virt: u64, phys: u64, perms: Permissions) -> bool {
        self.map_4k(virt, phys, perms) && self.check(virt, perms)
    }

    /// True when the walk through this builder's root reaches no mapping.
    pub fn is_absent(&self, virt: u64) -> bool {
        let mapping = probe_from(self.root, virt, Some(self.hhdm));
        mapping.walked && !mapping.mapped
    }

    // (The M1G heap maps pages later through `map_active_4k` below.)

    fn step(&mut self, table: u64, index: u64) -> Option<Step> {
        let pointer = self.entry(table, index);
        // SAFETY: `table` is a table frame owned by this builder and `index`
        // is below 512, so the 8-byte slot is inside it. The read is volatile so
        // the compiler cannot reuse a stale entry.
        let entry = unsafe { core::ptr::read_volatile(pointer) };
        if entry & PRESENT == 0 {
            let child = self.allocate()?;
            // SAFETY: as above; the slot is writable through the direct map.
            unsafe { core::ptr::write_volatile(pointer, child | PRESENT | WRITABLE) };
            Some(Step::Table(child))
        } else if entry & PAGE_SIZE != 0 {
            Some(Step::Large(entry))
        } else {
            Some(Step::Table(entry & ADDRESS_MASK))
        }
    }

    fn large_matches(entry: u64, virt: u64, phys: u64, size: u64, perms: Permissions) -> bool {
        let base = entry & !(size - 1) & ADDRESS_MASK;
        base + (virt & (size - 1)) == phys && entry & ENTRY_FLAGS == perms.bits()
    }

    /// Map one 4 KiB page. Returns false on a conflicting mapping, a large page
    /// with different permissions, or a missing table frame.
    fn map_4k(&mut self, virt: u64, phys: u64, perms: Permissions) -> bool {
        if virt & 0xfff != 0 || phys & 0xfff != 0 {
            return false;
        }
        let Some(Step::Table(pdpt)) = self.step(self.root, (virt >> PML4_SHIFT) & 0x1ff) else {
            return false;
        };
        let pd = match self.step(pdpt, (virt >> PDPT_SHIFT) & 0x1ff) {
            Some(Step::Table(table)) => table,
            Some(Step::Large(entry)) => {
                return Self::large_matches(entry, virt, phys, 1 << 30, perms);
            }
            None => return false,
        };
        let pt = match self.step(pd, (virt >> PD_SHIFT) & 0x1ff) {
            Some(Step::Table(table)) => table,
            Some(Step::Large(entry)) => {
                return Self::large_matches(entry, virt, phys, MIB2, perms);
            }
            None => return false,
        };
        let pointer = self.entry(pt, (virt >> PT_SHIFT) & 0x1ff);
        // SAFETY: `pt` is a table frame owned by this builder and the index is
        // below 512; the slot is writable through the direct map.
        let old = unsafe { core::ptr::read_volatile(pointer) };
        let new = phys | perms.bits();
        if old & PRESENT != 0 {
            return old == new;
        }
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(pointer, new) };
        self.pages += 1;
        true
    }

    /// Map one 2 MiB page. Used for the direct map, where 4 KiB granularity is
    /// not needed.
    fn map_2m(&mut self, virt: u64, phys: u64, perms: Permissions) -> bool {
        if virt & (MIB2 - 1) != 0 || phys & (MIB2 - 1) != 0 {
            return false;
        }
        let Some(Step::Table(pdpt)) = self.step(self.root, (virt >> PML4_SHIFT) & 0x1ff) else {
            return false;
        };
        let pd = match self.step(pdpt, (virt >> PDPT_SHIFT) & 0x1ff) {
            Some(Step::Table(table)) => table,
            Some(Step::Large(entry)) => {
                return Self::large_matches(entry, virt, phys, 1 << 30, perms);
            }
            None => return false,
        };
        let pointer = self.entry(pd, (virt >> PD_SHIFT) & 0x1ff);
        // SAFETY: `pd` is a table frame owned by this builder; the slot is
        // writable through the direct map.
        let old = unsafe { core::ptr::read_volatile(pointer) };
        let new = phys | perms.bits() | PAGE_SIZE;
        if old & PRESENT != 0 {
            return old == new;
        }
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(pointer, new) };
        self.pages += 1;
        true
    }

    /// Make sure a page that the kernel will keep using is mapped at `virt`.
    fn ensure_page(&mut self, virt: u64) -> bool {
        let page = virt & !0xfff;
        let mapping = probe(page, Some(self.hhdm));
        if !mapping.walked || !mapping.mapped {
            return false;
        }
        self.map_4k(page, mapping.physical & !0xfff, Permissions::read_write())
    }

    fn check(&self, virt: u64, perms: Permissions) -> bool {
        let mapping = probe_from(self.root, virt, Some(self.hhdm));
        mapping.walked
            && mapping.mapped
            && mapping.writable == perms.writable
            && mapping.no_execute == perms.no_execute
            && mapping.uncached == perms.uncached
    }

    fn map_section(
        &mut self,
        name: &'static str,
        start: u64,
        end: u64,
        skip: &[u64],
        perms: Permissions,
    ) -> bool {
        let mut virt = start & !0xfff;
        let mut pages = 0u64;
        let mut skipped = 0u64;
        while virt < end {
            if skip.contains(&virt) {
                skipped += 1;
                virt += 4096;
                continue;
            }
            let mapping = probe(virt, Some(self.hhdm));
            if !mapping.walked || !mapping.mapped || mapping.page_size != 4096 {
                kprintln!(
                    "FORGEFRAME: FATAL: m1c section={} virt=0x{:016x} walk={} mapped={} page-size={}",
                    name,
                    virt,
                    yes_no(mapping.walked),
                    yes_no(mapping.mapped),
                    mapping.page_size
                );
                return false;
            }
            if !self.map_4k(virt, mapping.physical & !0xfff, perms) {
                kprintln!(
                    "FORGEFRAME: FATAL: m1c section={} virt=0x{:016x} mapping-conflict",
                    name,
                    virt
                );
                return false;
            }
            if !self.check(virt, perms) {
                let seen = probe_from(self.root, virt, Some(self.hhdm));
                kprintln!(
                    "FORGEFRAME: FATAL: m1c section={} virt=0x{:016x} permission-mismatch want-w={} want-nx={} got-walked={} mapped={} writable={} nx={} phys=0x{:x}",
                    name,
                    virt,
                    yes_no(perms.writable),
                    yes_no(perms.no_execute),
                    yes_no(seen.walked),
                    yes_no(seen.mapped),
                    yes_no(seen.writable),
                    yes_no(seen.no_execute),
                    seen.physical
                );
                return false;
            }
            pages += 1;
            virt += 4096;
        }
        kprintln!(
            "FORGEFRAME: m1c section={} virt=0x{:016x}..0x{:016x} pages={} skipped={} writable={} nx={} verified=yes",
            name,
            start,
            end,
            pages,
            skipped,
            yes_no(perms.writable),
            yes_no(perms.no_execute)
        );
        true
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Map one 4 KiB page into the active page tables (M1G on-demand heap mapping).
///
/// Walks from the live `CR3` through the direct map. A missing intermediate
/// table is allocated from M1B frames, claimed as kernel-owned, zeroed and
/// linked as writable. The leaf must be absent (or already equal); after the
/// write `invlpg` discards any cached translation and a walk through the active
/// root verifies present, physical address, writable, NX and cache bits.
///
/// Returns false on a large-page conflict, an unaligned argument, a frame or
/// table allocation failure, or a failed verification. A data frame that could
/// not be mapped is not left claimed; any intermediate table already installed
/// stays valid and owned.
pub fn map_active_4k(virt: u64, phys: u64, perms: Permissions, hhdm: u64) -> bool {
    if virt & 0xfff != 0 || phys & 0xfff != 0 {
        return false;
    }
    let mut table = cpu::read_cr3() & ADDRESS_MASK;
    for shift in [PML4_SHIFT, PDPT_SHIFT, PD_SHIFT] {
        let index = (virt >> shift) & 0x1ff;
        // SAFETY: `table` is a page-table page reached from the active root,
        // the direct map has been verified by M1C, and the slot is inside the
        // page. Volatile reads/writes keep the walk ordered against the CPU.
        let pointer = (hhdm + table + index * 8) as *mut u64;
        // SAFETY: as above.
        let entry = unsafe { core::ptr::read_volatile(pointer) };
        if entry & PRESENT == 0 {
            let Some(child) = frames::alloc_frame() else {
                return false;
            };
            if !frames::claim_frame(child) {
                let _ = frames::free_frame(child);
                return false;
            }
            // SAFETY: `child` is ours, mapped by the HHDM, and not referenced
            // elsewhere; zeroing is required before it becomes a table.
            unsafe {
                core::ptr::write_bytes((hhdm + child) as *mut u8, 0, 4096);
            }
            // SAFETY: the slot belongs to `table` and is writable through HHDM.
            unsafe { core::ptr::write_volatile(pointer, child | PRESENT | WRITABLE) };
            table = child;
        } else {
            if entry & PAGE_SIZE != 0 {
                return false;
            }
            table = entry & ADDRESS_MASK;
        }
    }
    let pointer = (hhdm + table + ((virt >> PT_SHIFT) & 0x1ff) * 8) as *mut u64;
    // SAFETY: `pointer` is the leaf slot for `virt` in an active table page.
    let old = unsafe { core::ptr::read_volatile(pointer) };
    let new = phys | perms.bits();
    if old & PRESENT != 0 {
        return old == new;
    }
    // SAFETY: as above.
    unsafe { core::ptr::write_volatile(pointer, new) };
    cpu::invlpg(virt);
    let mapping = probe(virt, Some(hhdm));
    mapping.walked
        && mapping.mapped
        && mapping.physical == phys
        && mapping.writable == perms.writable
        && mapping.no_execute == perms.no_execute
        && mapping.uncached == perms.uncached
        && mapping.pat == perms.pat
}

/// Remove one 4 KiB leaf from the active kernel page tables and invalidate
/// its TLB entry. Intermediate tables stay allocated and owned by the kernel,
/// as with [`map_active_4k`]. The page walker must show the address absent.
pub fn unmap_active_4k(virt: u64, hhdm: u64) -> bool {
    if virt & 0xfff != 0 {
        return false;
    }
    let mut table = cpu::read_cr3() & ADDRESS_MASK;
    for shift in [PML4_SHIFT, PDPT_SHIFT, PD_SHIFT] {
        let index = (virt >> shift) & 0x1ff;
        // SAFETY: `table` is a page-table page reached from the active root
        // and the slot is inside it.
        let entry = unsafe { read_physical_u64(hhdm, table + index * 8) };
        if entry & PRESENT == 0 || entry & PAGE_SIZE != 0 {
            return false;
        }
        table = entry & ADDRESS_MASK;
    }
    let slot = table + ((virt >> PT_SHIFT) & 0x1ff) * 8;
    // SAFETY: `slot` is the leaf slot for `virt` in an active table page.
    let old = unsafe { read_physical_u64(hhdm, slot) };
    if old & PRESENT == 0 {
        return false;
    }
    // SAFETY: as above; the leaf belongs to the active kernel tables.
    unsafe { write_physical_u64(hhdm, slot, 0) };
    cpu::invlpg(virt);
    let mapping = probe(virt, Some(hhdm));
    mapping.walked && !mapping.mapped
}

/// Map one 2 MiB page into the active page tables for the PCI ECAM window.
///
/// Mirrors [`map_active_4k`] at the PD level: intermediate tables are
/// allocated from M1B frames, claimed as kernel-owned and zeroed; the PDE is
/// written with `PS=1` and the requested attributes, then `invlpg` and the
/// page walker verify the result. Existing non-matching mappings are refused.
pub fn map_active_2m(virt: u64, phys: u64, perms: Permissions, hhdm: u64) -> bool {
    if virt & (MIB2 - 1) != 0 || phys & (MIB2 - 1) != 0 {
        return false;
    }
    let mut table = cpu::read_cr3() & ADDRESS_MASK;
    for shift in [PML4_SHIFT, PDPT_SHIFT] {
        let index = (virt >> shift) & 0x1ff;
        let pointer = (hhdm + table + index * 8) as *mut u64;
        // SAFETY: `table` is a page-table page reached from the active root,
        // the direct map maps it writable, and `index < 512`.
        let entry = unsafe { core::ptr::read_volatile(pointer) };
        if entry & PRESENT == 0 {
            let Some(child) = frames::alloc_frame() else {
                return false;
            };
            if !frames::claim_frame(child) {
                let _ = frames::free_frame(child);
                return false;
            }
            // SAFETY: `child` is owned here, mapped through HHDM and not
            // referenced elsewhere; zero before linking it as a table.
            unsafe {
                core::ptr::write_bytes((hhdm + child) as *mut u8, 0, 4096);
            }
            // SAFETY: the slot belongs to `table` and is writable through HHDM.
            unsafe { core::ptr::write_volatile(pointer, child | PRESENT | WRITABLE) };
            table = child;
        } else {
            if entry & PAGE_SIZE != 0 {
                return false;
            }
            table = entry & ADDRESS_MASK;
        }
    }
    let pointer = (hhdm + table + ((virt >> PD_SHIFT) & 0x1ff) * 8) as *mut u64;
    // SAFETY: `pointer` is the PDE slot for `virt` in an active table page.
    let old = unsafe { core::ptr::read_volatile(pointer) };
    let new = phys | perms.bits() | PAGE_SIZE;
    if old & PRESENT != 0 {
        if old & PAGE_SIZE == 0 || old != new {
            return false;
        }
    } else {
        // SAFETY: as above.
        unsafe { core::ptr::write_volatile(pointer, new) };
        cpu::invlpg(virt);
    }
    let mapping = probe(virt, Some(hhdm));
    mapping.walked
        && mapping.mapped
        && mapping.page_size == MIB2
        && mapping.physical == phys
        && mapping.writable == perms.writable
        && mapping.no_execute == perms.no_execute
        && mapping.uncached == perms.uncached
        && mapping.pcd == perms.uncached
        && mapping.pwt == perms.uncached
}

/// The bootloader-reclaimable entry that contains `physical`, if any.
fn reclaimable_entry(map: &limine::MemmapResponse, physical: u64) -> Option<(u64, u64)> {
    for index in 0..map.entry_count {
        // SAFETY: `index` is below the bootloader-reported count, and the
        // array is valid for the kernel's lifetime.
        let pointer = unsafe { *map.entries.add(index as usize) };
        if pointer.is_null() {
            continue;
        }
        // SAFETY: each entry pointer is bootloader-owned and valid.
        let entry = unsafe { &*pointer };
        if entry.type_ != memmap_type::BOOTLOADER_RECLAIMABLE {
            continue;
        }
        if physical >= entry.base && physical < entry.base + entry.length {
            return Some((entry.base, entry.base + entry.length));
        }
    }
    None
}

/// Build kernel page tables, prove them, and switch `CR3`.
///
/// Returns false after printing `FATAL`; the caller must halt. `CR3` is only
/// written after every section, the direct map, the framebuffer, the boot
/// stack, and the live Limine pages have been verified through the new root.
pub fn install_kernel_tables(hhdm: u64) -> bool {
    kprintln!();
    kprintln!("FORGEFRAME: m1c kernel page tables begin");

    let state = cpu::enable_nx_and_wp();
    kprintln!(
        "FORGEFRAME: m1c cpu nx-supported={} efer-nxe={} cr0-wp={}",
        yes_no(state.nx_supported),
        yes_no(state.efer_nxe),
        yes_no(state.cr0_wp)
    );
    if !state.nx_supported || !state.efer_nxe || !state.cr0_wp {
        kprintln!("FORGEFRAME: FATAL: m1c NX or CR0.WP is not available, so permissions cannot be enforced");
        return false;
    }

    let Some(stats) = frames::stats() else {
        kprintln!("FORGEFRAME: FATAL: m1c page tables need a published frame allocator");
        return false;
    };

    // SAFETY: single core, interrupts disabled, frames published, direct map
    // present. The builder is the only writer of its tables.
    let Some(mut tables) = (unsafe { PageTables::new(hhdm) }) else {
        kprintln!("FORGEFRAME: FATAL: m1c could not allocate the PML4 frame");
        return false;
    };

    let symbols = Sections::read();
    let guard = gdt::ist_guard_start();
    let nmi_guard = gdt::nmi_guard_start();
    if symbols.kernel_end < symbols.bss_end
        || symbols.guard_start != guard
        || guard + 4096 != gdt::ist_base()
        || !gdt::ist_layout_ok()
        || symbols.nmi_guard_start != nmi_guard
        || nmi_guard + 4096 != gdt::nmi_base()
        || !gdt::nmi_layout_ok()
    {
        kprintln!(
            "FORGEFRAME: FATAL: m1f IST guard layout mismatch (ist-symbol=0x{:x} ist=0x{:x} nmi-symbol=0x{:x} nmi=0x{:x})",
            symbols.guard_start,
            guard,
            symbols.nmi_guard_start,
            nmi_guard
        );
        return false;
    }

    // 1. Kernel image, by section, from linker symbols. 4 KiB pages so the
    //    IST guard page can be left unmapped.
    let guards = [guard, nmi_guard];
    let sections: [(&'static str, u64, u64, &[u64], Permissions); 5] = [
        ("limine-requests", symbols.kernel_start, symbols.text_start, &[], Permissions::read_write()),
        ("text", symbols.text_start, symbols.text_end, &[], Permissions::text()),
        ("rodata", symbols.rodata_start, symbols.rodata_end, &[], Permissions::read_only()),
        ("data", symbols.data_start, symbols.data_end, &[], Permissions::read_write()),
        ("bss", symbols.bss_start, symbols.bss_end, &guards, Permissions::read_write()),
    ];
    for (name, start, end, skip, perms) in sections {
        if end < start || !tables.map_section(name, start, end, skip, perms) {
            kprintln!("FORGEFRAME: FATAL: m1c section {} could not be mapped and verified", name);
            return false;
        }
    }

    // 2. Direct map for every managed frame, 2 MiB pages, NX. Bitmaps, page
    //    tables, the boot stack and all allocated frames live in this range.
    //    The kernel image's physical pages are left out: the HHDM must not be a
    //    writable alias that bypasses the `.text`/`.rodata` permissions.
    let kernel_start_walk = probe(symbols.kernel_start, Some(hhdm));
    let kernel_end_walk = probe(symbols.bss_end - 1, Some(hhdm));
    if !kernel_start_walk.walked
        || !kernel_start_walk.mapped
        || !kernel_end_walk.walked
        || !kernel_end_walk.mapped
    {
        kprintln!("FORGEFRAME: FATAL: m1c cannot resolve the kernel image physical range");
        return false;
    }
    let kernel_phys_start = kernel_start_walk.physical & !0xfff;
    let kernel_phys_end = (kernel_end_walk.physical & !0xfff) + 4096;
    let hhdm_end = (stats.managed_end + MIB2 - 1) & !(MIB2 - 1);
    if kernel_phys_end <= kernel_phys_start || kernel_phys_end > hhdm_end {
        kprintln!(
            "FORGEFRAME: FATAL: m1c kernel image physical range 0x{:x}..0x{:x} is outside 0..0x{:x}",
            kernel_phys_start,
            kernel_phys_end,
            hhdm_end
        );
        return false;
    }
    let mut virt = hhdm;
    let mut hhdm_pages = 0u64;
    let mut hole_pages = 0u64;
    while virt < hhdm + hhdm_end {
        let phys = virt - hhdm;
        let chunk_end = phys + MIB2;
        if chunk_end <= kernel_phys_start || phys >= kernel_phys_end {
            if !tables.map_2m(virt, phys, Permissions::read_write())
                || !tables.check(virt, Permissions::read_write())
            {
                kprintln!("FORGEFRAME: FATAL: m1c direct map failed at 0x{:x}", virt);
                return false;
            }
            hhdm_pages += 1;
        } else {
            // The chunk holds the kernel image: use 4 KiB pages so its pages can
            // be left unmapped while the rest of the chunk stays in the map.
            let mut page = phys;
            while page < chunk_end {
                if page < kernel_phys_start || page >= kernel_phys_end {
                    if !tables.map_4k(hhdm + page, page, Permissions::read_write())
                        || !tables.check(hhdm + page, Permissions::read_write())
                    {
                        kprintln!("FORGEFRAME: FATAL: m1c direct map failed at 0x{:x}", hhdm + page);
                        return false;
                    }
                    hhdm_pages += 1;
                } else {
                    hole_pages += 1;
                }
                page += 4096;
            }
        }
        virt += MIB2;
    }
    for page in (kernel_phys_start..kernel_phys_end).step_by(4096) {
        let alias = probe_from(tables.root, hhdm + page, Some(hhdm));
        if !alias.walked || alias.mapped {
            kprintln!(
                "FORGEFRAME: FATAL: m1c direct-map alias of kernel page 0x{:x} is present",
                page
            );
            return false;
        }
    }
    kprintln!(
        "FORGEFRAME: m1c hhdm virt=0x{:016x}..0x{:016x} pages={} writable=yes nx=yes verified=yes",
        hhdm,
        hhdm + hhdm_end,
        hhdm_pages
    );
    kprintln!(
        "FORGEFRAME: m1c hhdm-kernel-hole phys=0x{:x}..0x{:x} pages={} present=no",
        kernel_phys_start,
        kernel_phys_end,
        hole_pages
    );

    // 3. Framebuffer at the address the bootloader gave, uncached and NX. UC-
    //    (PCD+PWT) is chosen because M1C does not program IA32_PAT; a later
    //    slice can switch to write-combining.
    if let Some(fb) = limine::framebuffer() {
        let Some(bytes) = fb.pitch.checked_mul(fb.height) else {
            kprintln!("FORGEFRAME: FATAL: m1c framebuffer size overflows");
            return false;
        };
        let address = fb.address as u64;
        if address == 0 || bytes == 0 {
            kprintln!("FORGEFRAME: FATAL: m1c framebuffer has no address or size");
            return false;
        }
        let start = address & !0xfff;
        let end = (address + bytes + 0xfff) & !0xfff;
        let mut page = start;
        let mut frames = 0u64;
        while page < end {
            // Limine may cover the framebuffer with a large page; the physical
            // offset from the walk still names the 4 KiB page to map.
            let mapping = probe(page, Some(hhdm));
            if !mapping.walked || !mapping.mapped {
                kprintln!("FORGEFRAME: FATAL: m1c framebuffer page 0x{:x} is not mapped by Limine", page);
                return false;
            }
            if !tables.map_4k(page, mapping.physical & !0xfff, Permissions::io())
                || !tables.check(page, Permissions::io())
            {
                kprintln!("FORGEFRAME: FATAL: m1c framebuffer page 0x{:x} failed", page);
                return false;
            }
            page += 4096;
            frames += 1;
        }
        kprintln!(
            "FORGEFRAME: m1c framebuffer virt=0x{:016x}..0x{:016x} frames={} writable=yes nx=yes cache=uncached verified=yes",
            start,
            end,
            frames
        );
    } else {
        kprintln!("FORGEFRAME: m1c framebuffer absent; serial only");
    }

    // 3b. Local APIC MMIO page: higher-half, uncached (PCD+PWT) and NX (M1F).
    //     The physical base comes from IA32_APIC_BASE, not a constant, so a CPU
    //     that puts the APIC somewhere else still works. The frame is reserved
    //     before the allocator admits anything (frames::init), so it cannot be
    //     handed out. The lower-half identity mapping is absent and this is
    //     proved through the new root before the mapping is accepted.
    if let Some(apic_base) = cpu::apic_base() {
        let physical = apic_base & !0xfff;
        let virt = APIC_MMIO_VIRT_BASE + (apic_base & 0xfff);
        let identity = probe_from(tables.root, physical, Some(hhdm));
        if !identity.walked || identity.mapped {
            kprintln!(
                "FORGEFRAME: FATAL: m1f apic identity page 0x{:x} is mapped or not walkable (walked={} mapped={})",
                physical,
                yes_no(identity.walked),
                yes_no(identity.mapped)
            );
            return false;
        }
        if !tables.map_verified(virt, physical, Permissions::io()) {
            kprintln!(
                "FORGEFRAME: FATAL: m1f apic page virt=0x{:x} phys=0x{:x} failed to map and verify",
                virt,
                physical
            );
            return false;
        }
        let active = probe_from(tables.root, virt, Some(hhdm));
        if !active.walked
            || !active.mapped
            || active.physical != physical
            || !active.writable
            || !active.pcd
            || !active.pwt
            || !active.no_execute
        {
            kprintln!(
                "FORGEFRAME: FATAL: m1f apic page walked phys=0x{:x} writable={} pcd={} pwt={} nx={}",
                active.physical,
                yes_no(active.writable),
                yes_no(active.pcd),
                yes_no(active.pwt),
                yes_no(active.no_execute)
            );
            return false;
        }
        kprintln!(
            "FORGEFRAME: m1f apic mmio virt=0x{:x} phys=0x{:x} pages=1 writable=yes pcd=yes pwt=yes nx=yes walker=verified identity-mapped=no",
            virt, physical
        );
    } else {
        kprintln!("FORGEFRAME: m1f apic absent; no MMIO page mapped");
    }

    // 3c. M1F: the guarded kernel stack. Sixteen frames from M1B, mapped RW NX
    //     and walked through this root before CR3 switches; the page below the
    //     stack is left unmapped. kernel_main moves RSP here after the switch.
    // SAFETY: the frame allocator is published, interrupts are disabled, this
    // is the only call, and this builder becomes the active root below.
    if !unsafe { stack::prepare(&mut tables, hhdm) } {
        return false;
    }

    // 4. Every bootloader-reclaimable range, page by page: the boot stack and
    //    the Limine response structures live there. This does not reclaim them.
    if let Some(map) = limine::memmap() {
        let mut pages = 0u64;
        for index in 0..map.entry_count {
            // SAFETY: `index` is below the bootloader-reported count.
            let pointer = unsafe { *map.entries.add(index as usize) };
            if pointer.is_null() {
                continue;
            }
            // SAFETY: each entry is bootloader-owned and valid.
            let entry = unsafe { &*pointer };
            if entry.type_ != memmap_type::BOOTLOADER_RECLAIMABLE {
                continue;
            }
            let start = entry.base & !0xfff;
            let end = (entry.base + entry.length + 0xfff) & !0xfff;
            let mut phys = start;
            while phys < end {
                if !tables.map_4k(hhdm + phys, phys, Permissions::read_write()) {
                    kprintln!("FORGEFRAME: FATAL: m1c live bootloader page 0x{:x} failed", phys);
                    return false;
                }
                phys += 4096;
                pages += 1;
            }
        }
        kprintln!(
            "FORGEFRAME: m1c live-data pages={} source=bootloader-reclaimable reclaim=no",
            pages
        );
    }

    // 5. The full 512 KiB boot stack. The window ends at the page after the
    //    current RSP and is mapped explicitly; every frame must be unavailable.
    let rsp = cpu::read_rsp();
    let Some(rsp_phys) = rsp.checked_sub(hhdm) else {
        kprintln!("FORGEFRAME: FATAL: m1c RSP 0x{:x} is below the direct map", rsp);
        return false;
    };
    let window_end = (rsp_phys & !0xfff) + 0x1000;
    let window_start = window_end - KIB512;
    let mut stack_free = 0u64;
    let mut stack_pages = 0u64;
    let mut phys = window_start;
    while phys < window_end {
        if frames::is_free_frame(phys / 4096) {
            stack_free += 1;
        }
        if !tables.map_4k(hhdm + phys, phys, Permissions::read_write())
            || !tables.check(hhdm + phys, Permissions::read_write())
        {
            kprintln!("FORGEFRAME: FATAL: m1c boot stack page 0x{:x} failed", phys);
            return false;
        }
        phys += 4096;
        stack_pages += 1;
    }
    let entry_range = limine::memmap().and_then(|map| reclaimable_entry(map, rsp_phys));
    let (entry_start, entry_end) = entry_range.unwrap_or((window_start, window_end));
    let mut entry_free = 0u64;
    for frame in entry_start / 4096..entry_end / 4096 {
        if frames::is_free_frame(frame) {
            entry_free += 1;
        }
    }
    kprintln!(
        "FORGEFRAME: m1c boot-stack rsp=0x{:016x} window=0x{:x}..0x{:x} frames={} free={} entry=0x{:x}..0x{:x} entry-free={} reclaim=forbidden-while-in-use",
        rsp,
        window_start,
        window_end,
        stack_pages,
        stack_free,
        entry_start,
        entry_end,
        entry_free
    );
    if stack_free != 0 || entry_free != 0 {
        kprintln!("FORGEFRAME: FATAL: m1c boot stack has an allocatable frame");
        return false;
    }

    // 6. Limine pages the kernel still reads after the switch: the framebuffer
    //    and HHDM response structures. Map them explicitly, then verify.
    let mut live_pages = 0u64;
    for address in limine::live_addresses() {
        if address == 0 {
            continue;
        }
        if !tables.ensure_page(address) || !tables.check(address & !0xfff, Permissions::read_write()) {
            kprintln!("FORGEFRAME: FATAL: m1c live Limine page 0x{:x} is not usable", address);
            return false;
        }
        live_pages += 1;
    }
    kprintln!("FORGEFRAME: m1c limine-pages pages={} verified=yes", live_pages);

    // 7. Guard page: walked, present=no, and no other object lives there (the
    //    linker reserved it, and the page is inside no mapped section).
    let guard_mapping = probe_from(tables.root, guard, Some(hhdm));
    if !guard_mapping.walked || guard_mapping.mapped {
        kprintln!(
            "FORGEFRAME: FATAL: m1c guard 0x{:x} walked={} present={} (must be walked and absent)",
            guard,
            yes_no(guard_mapping.walked),
            yes_no(guard_mapping.mapped)
        );
        return false;
    }
    let nmi_guard_mapping = probe_from(tables.root, nmi_guard, Some(hhdm));
    if !nmi_guard_mapping.walked || nmi_guard_mapping.mapped {
        kprintln!(
            "FORGEFRAME: FATAL: m1f nmi guard 0x{:x} walked={} present={} (must be walked and absent)",
            nmi_guard,
            yes_no(nmi_guard_mapping.walked),
            yes_no(nmi_guard_mapping.mapped)
        );
        return false;
    }
    let heap_guard_mapping = probe_from(tables.root, crate::heap::HEAP_GUARD_START, Some(hhdm));
    if !heap_guard_mapping.walked || heap_guard_mapping.mapped {
        kprintln!(
            "FORGEFRAME: FATAL: m1g heap guard 0x{:x} walked={} present={} (must be walked and absent)",
            crate::heap::HEAP_GUARD_START,
            yes_no(heap_guard_mapping.walked),
            yes_no(heap_guard_mapping.mapped)
        );
        return false;
    }
    kprintln!(
        "FORGEFRAME: m1c guard virt=0x{:016x} bytes=4096 walked=yes present=no source=linker-hole",
        guard
    );
    kprintln!(
        "FORGEFRAME: m1f guards ist=0x{:016x} nmi=0x{:016x} bytes=4096 walked=yes present=no source=linker-hole",
        guard,
        nmi_guard
    );
    kprintln!(
        "FORGEFRAME: m1g guards heap=0x{:016x} bytes=4096 walked=yes present=no source=virtual-window",
        crate::heap::HEAP_GUARD_START
    );

    // 8. Nothing used after the switch is left unmapped: every object above
    //    was mapped and checked through the new root, and the guard is absent.
    let new_cr3 = tables.root;
    let old_cr3 = cpu::read_cr3();
    kprintln!(
        "FORGEFRAME: m1c cr3 old=0x{:x} new=0x{:x} switching=yes",
        old_cr3,
        new_cr3
    );

    // SAFETY: every mapping used after this point was built and verified above
    // through the new root: code, stack, data, direct map, framebuffer, live
    // Limine pages, and the page tables themselves.
    unsafe { cpu::write_cr3(new_cr3) };
    let active = cpu::read_cr3();
    if active != new_cr3 {
        // SAFETY: the old root is still intact; switch back and fail closed.
        unsafe { cpu::write_cr3(old_cr3) };
        kprintln!(
            "FORGEFRAME: FATAL: m1c CR3 read-back 0x{:x} != 0x{:x}; restored 0x{:x}",
            active,
            new_cr3,
            old_cr3
        );
        return false;
    }

    // 9. Re-verify through the active tables. The walker now reads the new
    //    tables through the new direct map.
    let mut active_ok = true;
    for (name, start, end, skip, perms) in [
        ("limine-requests", symbols.kernel_start, symbols.text_start, &[][..], Permissions::read_write()),
        ("text", symbols.text_start, symbols.text_end, &[][..], Permissions::text()),
        ("rodata", symbols.rodata_start, symbols.rodata_end, &[][..], Permissions::read_only()),
        ("data", symbols.data_start, symbols.data_end, &[][..], Permissions::read_write()),
        ("bss", symbols.bss_start, symbols.bss_end, &guards[..], Permissions::read_write()),
    ] {
        let mut page = start;
        while page < end {
            if !skip.contains(&page) && !tables.check(page, perms) {
                kprintln!(
                    "FORGEFRAME: FATAL: m1c active section={} page=0x{:x} lost its permissions",
                    name,
                    page
                );
                active_ok = false;
                break;
            }
            page += 4096;
        }
        if !active_ok {
            break;
        }
    }
    active_ok &= tables.check(hhdm, Permissions::read_write());
    active_ok &= tables.check(hhdm + window_start, Permissions::read_write());
    active_ok &= tables.check(hhdm + window_end - 4096, Permissions::read_write());
    if let Some(fb) = limine::framebuffer() {
        let start = (fb.address as u64) & !0xfff;
        if let Some(bytes) = fb.pitch.checked_mul(fb.height) {
            let end = (fb.address as u64 + bytes + 0xfff) & !0xfff;
            if !tables.check(start, Permissions::io())
                || !tables.check(end - 4096, Permissions::io())
            {
                active_ok = false;
            }
        } else {
            active_ok = false;
        }
    }
    for page in (stack::KERNEL_STACK_BASE..stack::KERNEL_STACK_TOP).step_by(4096) {
        let mapping = probe(page, Some(hhdm));
        if !mapping.walked || !mapping.mapped || !mapping.writable || !mapping.no_execute {
            kprintln!(
                "FORGEFRAME: FATAL: m1f active kernel stack page 0x{:x} is not mapped RW NX",
                page
            );
            active_ok = false;
            break;
        }
    }
    for (name, absent_at) in [
        ("ist-guard", guard),
        ("nmi-guard", nmi_guard),
        ("kernel-stack-guard", stack::KERNEL_STACK_GUARD_START),
        ("heap-guard", crate::heap::HEAP_GUARD_START),
    ] {
        let mapping = probe(absent_at, Some(hhdm));
        if !mapping.walked || mapping.mapped {
            kprintln!(
                "FORGEFRAME: FATAL: m1f active guard {} 0x{:x} walked={} present={}",
                name,
                absent_at,
                yes_no(mapping.walked),
                yes_no(mapping.mapped)
            );
            active_ok = false;
        }
    }
    active_ok &= !probe(hhdm + kernel_phys_start, Some(hhdm)).mapped;
    active_ok &= cpu::read_cr3() == new_cr3;
    if !active_ok {
        kprintln!("FORGEFRAME: FATAL: m1c active tables failed verification");
        return false;
    }

    // 10. Every table frame is allocated and claimed by the kernel, so `free`
    //     rejects it. This is the invariant the diagnostic sweep relies on.
    let mut free_tables = 0u64;
    let mut unowned = 0u64;
    for index in 0..tables.table_count {
        let frame = tables.tables[index] / 4096;
        if frames::is_free_frame(frame) {
            free_tables += 1;
        }
        if !frames::is_owned_frame(frame) {
            unowned += 1;
        }
    }
    kprintln!(
        "FORGEFRAME: m1c page-tables frames={} pages={} free={} unowned={} allocated={} verified=yes",
        tables.table_count,
        tables.pages,
        free_tables,
        unowned,
        yes_no(free_tables == 0 && unowned == 0)
    );
    if free_tables != 0 || unowned != 0 {
        kprintln!("FORGEFRAME: FATAL: m1c a page-table frame is free or not owned");
        return false;
    }

    kprintln!(
        "FORGEFRAME: m1c CR3 SWITCHED old=0x{:x} new=0x{:x} sections=5 hhdm=yes framebuffer=yes boot-stack=yes guard=yes",
        old_cr3,
        new_cr3
    );
    KERNEL_ROOT.store(new_cr3, Ordering::SeqCst);
    kprintln!("FORGEFRAME: m1c page tables active (kernel-owned, NX and WP on)");
    true
}

// ---------------------------------------------------------------------------
// Milestone 2A: per-process page tables.
// ---------------------------------------------------------------------------

/// PML4 index reserved for the per-process kernel stack. The kernel root must
/// leave it absent; every process maps its private guarded kernel stack there.
pub const PROCESS_STACK_PML4_INDEX: u64 = 510;
/// Upper bound on page-table frames a process may allocate. An image maps
/// at most 128 ELF pages (M4G raise, see `elf::MAX_LOAD_PAGES`), plus the
/// 64 KiB user stack (16 contiguous pages), the optional argument page and
/// the guarded kernel stack. 400 leaves room and keeps the per-process table
/// list bounded even if every one of the eight ELF segments needs its own
/// page-table path.
pub const MAX_PROCESS_TABLES: usize = 400;

/// One process address space.
///
/// The root shares the kernel higher-half PML4 entries (supervisor-only) and
/// owns the lower half plus the private process-kernel-stack PML4 slot. Every
/// table frame is allocated from M1B, zeroed before use, and tracked here, but
/// **not** claimed as kernel-owned: teardown returns all of them to the frame
/// allocator without zeroing (allocation zeroes before mapping).
pub struct ProcessTables {
    hhdm: u64,
    root: u64,
    tables: [u64; MAX_PROCESS_TABLES],
    table_count: usize,
}

impl ProcessTables {
    /// Create a fresh process root that shares the kernel upper half.
    ///
    /// # Safety
    /// Must run on one core with interrupts disabled, after M1C published the
    /// kernel root and with the direct map covering every allocated frame.
    pub unsafe fn new_process(hhdm: u64, kernel_root: u64) -> Option<Self> {
        let root = frames::alloc_frame()?;
        // SAFETY: the frame is newly allocated to this process, its HHDM alias
        // is present and writable, and nothing else references it yet.
        unsafe {
            core::ptr::write_bytes((hhdm + root) as *mut u8, 0, 4096);
        }
        let mut tables = Self {
            hhdm,
            root,
            tables: [0; MAX_PROCESS_TABLES],
            table_count: 0,
        };
        tables.tables[0] = root;
        tables.table_count = 1;

        // Copy only the kernel higher half. The lower half stays empty for user
        // mappings; index 510 is left for the private guarded process stack.
        for index in 256..512u64 {
            // SAFETY: kernel_root and the new root are page-table frames mapped
            // by the HHDM; index < 512 stays inside the root page.
            let source = unsafe { read_physical_u64(hhdm, kernel_root + index * 8) };
            if source & PRESENT != 0 && source & USER != 0 {
                kprintln!(
                    "FORGEFRAME: FATAL: m2a kernel root PML4 entry {} has the user bit set",
                    index
                );
                let _ = frames::free_frame(root);
                return None;
            }
            if index == PROCESS_STACK_PML4_INDEX && source & PRESENT != 0 {
                kprintln!(
                    "FORGEFRAME: FATAL: m2a kernel root already uses the process stack PML4 slot {}",
                    index
                );
                let _ = frames::free_frame(root);
                return None;
            }
            // SAFETY: `root` is ours and index < 512, so the slot is inside it.
            unsafe {
                write_physical_u64(hhdm, root + index * 8, source);
            }
        }
        Some(tables)
    }

    fn allocate_table(&mut self) -> Option<u64> {
        if self.table_count == MAX_PROCESS_TABLES {
            return None;
        }
        let physical = frames::alloc_frame()?;
        // SAFETY: the frame is newly allocated to this builder, mapped writable
        // through the direct map, and has no other user. Zeroing is required
        // before it becomes a page-table page.
        unsafe {
            core::ptr::write_bytes((self.hhdm + physical) as *mut u8, 0, 4096);
        }
        self.tables[self.table_count] = physical;
        self.table_count += 1;
        Some(physical)
    }

    fn follow_child(&mut self, table: u64, index: u64, user: bool) -> Option<u64> {
        let slot = table + index * 8;
        // SAFETY: `table` is a process table frame and index < 512.
        let entry = unsafe { read_physical_u64(self.hhdm, slot) };
        if entry & PRESENT == 0 {
            let child = self.allocate_table()?;
            let mut flags = PRESENT | WRITABLE;
            if user {
                flags |= USER;
            }
            // SAFETY: `slot` is inside `table`, owned by this builder.
            unsafe { write_physical_u64(self.hhdm, slot, child | flags) };
            return Some(child);
        }
        if entry & PAGE_SIZE != 0 {
            return None;
        }
        if (entry & USER != 0) != user {
            return None;
        }
        Some(entry & ADDRESS_MASK)
    }

    /// Map one 4 KiB page and verify it through this process root.
    ///
    /// The writable+executable combination is refused before any table changes.
    #[allow(clippy::too_many_arguments)]
    pub fn map_4k(
        &mut self,
        virt: u64,
        phys: u64,
        writable: bool,
        no_execute: bool,
        user: bool,
    ) -> bool {
        if virt & 0xfff != 0 || phys & 0xfff != 0 || !is_canonical(virt) {
            return false;
        }
        if writable && !no_execute {
            return false;
        }
        let pml4 = (virt >> PML4_SHIFT) & 0x1ff;
        if !user && pml4 >= 256 && pml4 != PROCESS_STACK_PML4_INDEX {
            // Only the private higher-half stack slot may be mapped supervisor
            // in a process root. Shared kernel PML4 entries must never be
            // modified. Lower-half supervisor mappings exist only for the
            // explicit negative-control image and are rejected by the
            // invariant walker before any process can run.
            return false;
        }
        let Some(mut table) = self.follow_child(self.root, pml4, user) else {
            return false;
        };
        for shift in [PDPT_SHIFT, PD_SHIFT] {
            let index = (virt >> shift) & 0x1ff;
            let Some(child) = self.follow_child(table, index, user) else {
                return false;
            };
            table = child;
        }
        let slot = table + ((virt >> PT_SHIFT) & 0x1ff) * 8;
        // SAFETY: `slot` is the physical leaf slot in a table this builder owns.
        let old = unsafe { read_physical_u64(self.hhdm, slot) };
        let mut bits = PRESENT;
        if writable {
            bits |= WRITABLE;
        }
        if no_execute {
            bits |= NO_EXECUTE;
        }
        if user {
            bits |= USER;
        }
        let new = phys | bits;
        if old & PRESENT != 0 {
            return old == new;
        }
        // SAFETY: as above; the leaf slot is writable through the HHDM.
        unsafe { write_physical_u64(self.hhdm, slot, new) };
        let mapping = probe_from(self.root, virt, Some(self.hhdm));
        mapping.walked
            && mapping.mapped
            && mapping.physical == phys
            && mapping.writable == writable
            && mapping.no_execute == no_execute
            && mapping.user == user
    }

        pub fn root(&self) -> u64 {
        self.root
    }

    /// Runtime user mapping helper for M4A shared memory and the compositor
    /// framebuffer grant. It walks an existing process root, allocates and
    /// records any missing lower-half tables in the caller's resource list,
    /// maps one 4 KiB page, and verifies the result through the same root.
    #[allow(clippy::too_many_arguments)]
    pub fn map_user_page_runtime(
        &mut self,
        virt: u64,
        phys: u64,
        writable: bool,
        no_execute: bool,
        cache: CacheMode,
    ) -> Result<(), &'static str> {
        if virt & 0xfff != 0 || phys & 0xfff != 0 || !is_canonical(virt) {
            return Err("bad-address");
        }
        if virt >= USER_ADDRESS_LIMIT {
            return Err("not-user-half");
        }
        if writable && !no_execute {
            return Err("wx-refused");
        }
        let pml4 = (virt >> 39) & 0x1ff;
        if pml4 >= 256 {
            return Err("not-user-half");
        }
        let mut table = self.root & ADDRESS_MASK;
        for shift in [39u32, 30, 21] {
            let index = (virt >> shift) & 0x1ff;
            let slot = table + index * 8;
            // SAFETY: `table` is a page-table frame owned by this process and
            // `slot` is inside it; the HHDM maps every managed frame.
            let entry = unsafe { read_physical_u64(self.hhdm, slot) };
            if entry & PRESENT == 0 {
                let Some(child) = self.allocate_table() else {
                    return Err("table-limit-or-out-of-frames");
                };
                let flags = PRESENT | WRITABLE | USER;
                // SAFETY: `slot` is inside a table owned by this process.
                unsafe { write_physical_u64(self.hhdm, slot, child | flags) };
                table = child;
            } else {
                if entry & PAGE_SIZE != 0 {
                    return Err("large-page");
                }
                if entry & USER == 0 {
                    return Err("not-user");
                }
                table = entry & ADDRESS_MASK;
            }
        }
        let slot = table + ((virt >> 12) & 0x1ff) * 8;
        // SAFETY: `slot` is the leaf slot in a table owned by this process.
        let old = unsafe { read_physical_u64(self.hhdm, slot) };
        let mut bits = PRESENT | USER | cache.leaf_bits();
        if writable {
            bits |= WRITABLE;
        }
        if no_execute {
            bits |= NO_EXECUTE;
        }
        let new = phys | bits;
        if old & PRESENT != 0 {
            if old == new {
                return Ok(());
            }
            return Err("already-mapped");
        }
        // SAFETY: `slot` is the leaf slot in a table owned by this process.
        unsafe { write_physical_u64(self.hhdm, slot, new) };
        let mapping = probe_from(self.root, virt, Some(self.hhdm));
        if mapping.walked
            && mapping.mapped
            && mapping.physical == phys
            && mapping.writable == writable
            && mapping.no_execute == no_execute
            && mapping.user
            && cache.matches(&mapping)
        {
            Ok(())
        } else {
            Err("verify-failed")
        }
    }

    /// Clear one runtime-mapped 4 KiB user leaf and invalidate the TLB entry.
    /// Table frames stay owned by the process until teardown.
    pub fn unmap_user_page_runtime(&mut self, virt: u64) -> Result<(), &'static str> {
        if virt & 0xfff != 0 || !is_canonical(virt) || virt >= USER_ADDRESS_LIMIT {
            return Err("bad-address");
        }
        let mut table = self.root & ADDRESS_MASK;
        for shift in [39u32, 30, 21] {
            let index = (virt >> shift) & 0x1ff;
            let slot = table + index * 8;
            // SAFETY: `table` is a page-table frame owned by this process.
            let entry = unsafe { read_physical_u64(self.hhdm, slot) };
            if entry & PRESENT == 0 {
                return Err("not-mapped");
            }
            if entry & PAGE_SIZE != 0 {
                return Err("large-page");
            }
            table = entry & ADDRESS_MASK;
        }
        let slot = table + ((virt >> 12) & 0x1ff) * 8;
        // SAFETY: `slot` is the leaf slot in a table owned by this process.
        let old = unsafe { read_physical_u64(self.hhdm, slot) };
        if old & PRESENT == 0 {
            return Err("not-mapped");
        }
        // SAFETY: `slot` is the leaf slot in a table owned by this process.
        unsafe { write_physical_u64(self.hhdm, slot, 0) };
        // SAFETY: invlpg is legal at CPL0 and only invalidates one TLB entry.
        unsafe {
            core::arch::asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags));
        }
        let mapping = probe_from(self.root, virt, Some(self.hhdm));
        if mapping.walked && !mapping.mapped {
            Ok(())
        } else {
            Err("verify-failed")
        }
    }

    pub fn table_frames(&self) -> &[u64] {
        &self.tables[..self.table_count]
    }

    pub fn table_frame_count(&self) -> usize {
        self.table_count
    }

    /// Walk every present entry and prove the M2A address-space invariants.
    ///
    /// * lower half: every present entry has the user bit at every level and
    ///   only 4 KiB leaves are used;
    /// * upper half: every present entry is supervisor-only (no user bit);
    /// * no leaf is writable and executable at once.
    pub fn verify_invariants(&self) -> Result<(), &'static str> {
        for index in 0..512u64 {
            let in_upper = index >= 256;
            // SAFETY: root is a page-table frame and index < 512.
            let entry = unsafe { read_physical_u64(self.hhdm, self.root + index * 8) };
            if entry & PRESENT == 0 {
                continue;
            }
            if in_upper && entry & USER != 0 {
                return Err("kernel-page-with-user-bit");
            }
            if !in_upper && entry & USER == 0 {
                return Err("user-page-without-user-bit");
            }
            if entry & PAGE_SIZE != 0 {
                if !in_upper {
                    return Err("lower-half-large-page");
                }
                if entry & WRITABLE != 0 && entry & NO_EXECUTE == 0 {
                    return Err("writable-executable-page");
                }
                continue;
            }
            self.check_tree(entry & ADDRESS_MASK, 3, in_upper)?;
        }
        Ok(())
    }

    fn check_tree(&self, table: u64, level: u32, in_upper: bool) -> Result<(), &'static str> {
        for index in 0..512u64 {
            // SAFETY: `table` is a table frame reachable from this root.
            let entry = unsafe { read_physical_u64(self.hhdm, table + index * 8) };
            if entry & PRESENT == 0 {
                continue;
            }
            if in_upper && entry & USER != 0 {
                return Err("kernel-page-with-user-bit");
            }
            if !in_upper && entry & USER == 0 {
                return Err("user-page-without-user-bit");
            }
            if entry & PAGE_SIZE != 0 {
                if !in_upper {
                    return Err("lower-half-large-page");
                }
                if entry & WRITABLE != 0 && entry & NO_EXECUTE == 0 {
                    return Err("writable-executable-page");
                }
                continue;
            }
            if level == 1 {
                if entry & WRITABLE != 0 && entry & NO_EXECUTE == 0 {
                    return Err("writable-executable-page");
                }
            } else {
                self.check_tree(entry & ADDRESS_MASK, level - 1, in_upper)?;
            }
        }
        Ok(())
    }

    /// Count present 4 KiB leaf pages in the lower half of this process.
    pub fn lower_leaf_pages(&self) -> Result<u32, &'static str> {
        let mut count = 0u32;
        for index in 0..256u64 {
            // SAFETY: root is a page-table frame and index < 256.
            let entry = unsafe { read_physical_u64(self.hhdm, self.root + index * 8) };
            if entry & PRESENT == 0 {
                continue;
            }
            if entry & PAGE_SIZE != 0 {
                return Err("lower-half-large-page");
            }
            count_lower_tree(self.hhdm, entry & ADDRESS_MASK, 3, &mut count)?;
        }
        Ok(count)
    }
}

fn count_lower_tree(
    hhdm: u64,
    table: u64,
    level: u32,
    count: &mut u32,
) -> Result<(), &'static str> {
    for index in 0..512u64 {
        // SAFETY: `table` is reachable from the process root and index < 512.
        let entry = unsafe { read_physical_u64(hhdm, table + index * 8) };
        if entry & PRESENT == 0 {
            continue;
        }
        if entry & PAGE_SIZE != 0 {
            return Err("lower-half-large-page");
        }
        if entry & USER == 0 {
            return Err("user-page-without-user-bit");
        }
        if level == 1 {
            *count += 1;
        } else {
            count_lower_tree(hhdm, entry & ADDRESS_MASK, level - 1, count)?;
        }
    }
    Ok(())
}

/// Write one 64-bit page-table entry at a physical address through the HHDM.
///
/// # Safety
/// `hhdm` must map physical memory and `physical` must be a writable, aligned
/// page-table slot owned by the caller.
unsafe fn write_physical_u64(hhdm: u64, physical: u64, value: u64) {
    let pointer = (hhdm + physical) as *mut u64;
    // SAFETY: see the function contract.
    unsafe { core::ptr::write_volatile(pointer, value) }
}

/// Free-function form of [`ProcessTables::map_user_page_runtime`] for the M4A
/// IPC layer, which owns the process root and its table-frame list directly.
#[allow(clippy::too_many_arguments)]
pub fn map_user_page_runtime(
    root: u64,
    hhdm: u64,
    virt: u64,
    phys: u64,
    writable: bool,
    no_execute: bool,
    cache: CacheMode,
    table_frames: &mut [u64; MAX_PROCESS_TABLES],
    table_count: &mut usize,
) -> Result<(), &'static str> {
    let mut tables = ProcessTables {
        hhdm,
        root,
        tables: *table_frames,
        table_count: *table_count,
    };
    let result = tables.map_user_page_runtime(virt, phys, writable, no_execute, cache);
    *table_frames = tables.tables;
    *table_count = tables.table_count;
    result
}

/// Free-function form of [`ProcessTables::unmap_user_page_runtime`].
pub fn unmap_user_page_runtime(root: u64, hhdm: u64, virt: u64) -> Result<(), &'static str> {
    let mut tables = ProcessTables {
        hhdm,
        root,
        tables: [0; MAX_PROCESS_TABLES],
        table_count: 0,
    };
    tables.unmap_user_page_runtime(virt)
}
