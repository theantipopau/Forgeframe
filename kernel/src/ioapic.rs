//! Milestone 3B: IOAPIC MMIO mapping and redirection entries.
//!
//! Every IOAPIC address comes from the MADT, is mapped as its own 4 KiB page in
//! the higher-half MMIO window with uncached NX permissions, and is checked by
//! a page-table walk. Redirection entries for ISA IRQ1 (keyboard) and IRQ4
//! (COM1), plus IRQ12 when the desktop profile needs it, are programmed with
//! source overrides applied; every other entry starts masked. M5A caches the
//! mapped bases and MADT routes so virtio-blk can program its PCI INTx line at
//! runtime and mask it again on teardown.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::acpi::{self, Madt, Route};
use crate::arch::x86_64::paging;
use crate::arch::x86_64::paging::Permissions;
use crate::kprintln;

const REG_ID: u32 = 0x00;
const REG_VERSION: u32 = 0x01;
const REG_REDIR_BASE: u32 = 0x10;
const REG_SELECT: u64 = 0x00;
const REG_WINDOW: u64 = 0x10;

const MASKED_BIT: u32 = 1 << 16;
const POLARITY_LOW_BIT: u32 = 1 << 13;
const TRIGGER_LEVEL_BIT: u32 = 1 << 15;
const LOW_VERIFY_MASK: u32 = 0x0001_AFFF;
const HIGH_DEST_MASK: u32 = 0xFF00_0000;

pub const KEYBOARD_IRQ: u8 = 1;
pub const COM1_IRQ: u8 = 4;
pub const MOUSE_IRQ: u8 = 12;

static IOAPIC_COUNT: AtomicU64 = AtomicU64::new(0);
static IOAPIC_FIRST_ADDRESS: AtomicU64 = AtomicU64::new(0);
static IOAPIC_FIRST_ID: AtomicU64 = AtomicU64::new(0);
static IOAPIC_MASKED_TOTAL: AtomicU64 = AtomicU64::new(0);
static IOAPIC_UNMASKED_TOTAL: AtomicU64 = AtomicU64::new(0);
static IOAPIC_VERIFIED: AtomicBool = AtomicBool::new(false);
static IOAPIC_CACHED_READY: AtomicBool = AtomicBool::new(false);
static mut CACHED_MADT: Madt = Madt::EMPTY;
static mut CACHED_VIRT: [u64; acpi::MAX_IOAPICS] = [0; acpi::MAX_IOAPICS];
static mut CACHED_ENTRIES: [u32; acpi::MAX_IOAPICS] = [0; acpi::MAX_IOAPICS];
static mut CACHED_BOOT_APIC: u8 = 0;

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

unsafe fn read_reg(virt: u64, reg: u32) -> u32 {
    // SAFETY: the caller mapped this IOAPIC page volatile, uncached and NX.
    unsafe {
        core::ptr::write_volatile((virt + REG_SELECT) as *mut u32, reg);
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        core::ptr::read_volatile((virt + REG_WINDOW) as *const u32)
    }
}

unsafe fn write_reg(virt: u64, reg: u32, value: u32) {
    // SAFETY: as in `read_reg`; the caller owns the mapped IOAPIC page.
    unsafe {
        core::ptr::write_volatile((virt + REG_SELECT) as *mut u32, reg);
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
        core::ptr::write_volatile((virt + REG_WINDOW) as *mut u32, value);
        core::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}

fn low_word(vector: u8, active_low: bool, level: bool, masked: bool) -> u32 {
    (vector as u32)
        | if active_low { POLARITY_LOW_BIT } else { 0 }
        | if level { TRIGGER_LEVEL_BIT } else { 0 }
        | if masked { MASKED_BIT } else { 0 }
}

/// Low 32-bit redirection word for an effective route and vector. This is the
/// same word written to the IOAPIC; fixtures check override bits through it.
pub fn redirection_low_word(route: &Route, vector: u8, masked: bool) -> u32 {
    low_word(vector, route.active_low, route.level, masked)
}

#[derive(Clone, Copy)]
struct Target {
    route: Route,
    vector: u8,
    ioapic_index: usize,
    entry: usize,
}

fn find_ioapic(madt: &Madt, gsi: u32, entries: &[u32; acpi::MAX_IOAPICS]) -> Option<(usize, usize)> {
    for index in 0..madt.ioapic_count {
        let base = madt.ioapics[index].gsi_base;
        if gsi >= base {
            let offset = gsi - base;
            if offset < entries[index] {
                return Some((index, offset as usize));
            }
        }
    }
    None
}

/// Map every IOAPIC from the MADT, mask every entry, then program IRQ1 and
/// IRQ4 to vectors 65 and 66 on the boot CPU. When `include_mouse` is true,
/// also program ISA IRQ12 to vector 67; the M3B gate leaves it masked.
pub fn init_and_program(madt: &Madt, hhdm: u64, boot_apic_id: u8, include_mouse: bool) -> bool {
    let mut virt_bases = [0u64; acpi::MAX_IOAPICS];
    let mut entries = [0u32; acpi::MAX_IOAPICS];
    let mut verified = true;

    for index in 0..madt.ioapic_count {
        let entry = madt.ioapics[index];
        let physical = entry.address as u64;
        let virt = paging::IOAPIC_MMIO_VIRT_BASE + (index as u64) * 4096;
        if !paging::map_active_4k(virt, physical, Permissions::io(), hhdm) {
            kprintln!(
                "FORGEFRAME: FATAL: m3b ioapic map failed index={} phys=0x{:x} virt=0x{:016x}",
                index,
                physical,
                virt
            );
            return false;
        }
        let mapping = paging::probe(virt, Some(hhdm));
        let walk_ok = mapping.walked
            && mapping.mapped
            && mapping.physical == physical
            && mapping.writable
            && !mapping.user
            && mapping.no_execute
            && mapping.uncached
            && mapping.pcd
            && mapping.pwt;
        verified &= walk_ok;
        kprintln!(
            "FORGEFRAME: m3b ioapic map index={} phys=0x{:x} virt=0x{:016x} walked={} mapped={} physical-match={} writable={} pcd={} pwt={} nx={} user={} uncached={} verified={}",
            index,
            physical,
            virt,
            yes_no(mapping.walked),
            yes_no(mapping.mapped),
            yes_no(mapping.physical == physical),
            yes_no(mapping.writable),
            yes_no(mapping.pcd),
            yes_no(mapping.pwt),
            yes_no(mapping.no_execute),
            yes_no(mapping.user),
            yes_no(mapping.uncached),
            yes_no(walk_ok)
        );
        if !walk_ok {
            return false;
        }
        virt_bases[index] = virt;
        // SAFETY: the page was mapped and verified above.
        let id = unsafe { read_reg(virt, REG_ID) } >> 24;
        // SAFETY: same mapped page.
        let version = unsafe { read_reg(virt, REG_VERSION) };
        let count = ((version >> 16) & 0xFF) + 1;
        entries[index] = count;
        kprintln!(
            "FORGEFRAME: m3b ioapic id={} madt-id={} index={} phys=0x{:x} virt=0x{:016x} hardware-id={} version=0x{:02x} redir-entries={} gsi-base={}",
            id,
            entry.id,
            index,
            physical,
            virt,
            id,
            version & 0xFF,
            count,
            entry.gsi_base
        );
    }

    let mut targets = [Target {
        route: Route {
            irq: 0,
            gsi: 0,
            active_low: false,
            level: false,
            override_index: None,
        },
        vector: 0,
        ioapic_index: 0,
        entry: 0,
    }; 3];
    let irq_vector_pairs = [
        (KEYBOARD_IRQ, crate::arch::x86_64::idt::IOAPIC_KEYBOARD_VECTOR as u8),
        (COM1_IRQ, crate::arch::x86_64::idt::IOAPIC_COM1_VECTOR as u8),
        (MOUSE_IRQ, crate::arch::x86_64::idt::IOAPIC_MOUSE_VECTOR as u8),
    ];
    let target_count = if include_mouse { 3 } else { 2 };
    for (target_index, (irq, vector)) in irq_vector_pairs.iter().take(target_count).enumerate() {
        let route = match acpi::effective_route(madt, *irq) {
            Ok(route) => route,
            Err(reason) => {
                kprintln!(
                    "FORGEFRAME: FATAL: m3b ioapic route refused irq={} reason={}",
                    irq,
                    reason
                );
                return false;
            }
        };
        let Some((ioapic_index, entry_index)) = find_ioapic(madt, route.gsi, &entries) else {
            kprintln!(
                "FORGEFRAME: FATAL: m3b ioapic route refused irq={} gsi={} reason=missing-ioapic",
                irq,
                route.gsi
            );
            return false;
        };
        targets[target_index] = Target {
            route,
            vector: *vector,
            ioapic_index,
            entry: entry_index,
        };
    }

    // Mask every redirection entry on every IOAPIC first.
    for index in 0..madt.ioapic_count {
        let virt = virt_bases[index];
        for entry in 0..entries[index] {
            let low_reg = REG_REDIR_BASE + entry * 2;
            let high_reg = low_reg + 1;
            // SAFETY: mapped IOAPIC page; masking low word first is safe.
            unsafe {
                write_reg(virt, low_reg, MASKED_BIT);
                write_reg(virt, high_reg, 0);
            }
        }
    }

    // Program the selected targets on their IOAPICs.
    for target in targets.iter().take(target_count) {
        let virt = virt_bases[target.ioapic_index];
        let low_reg = REG_REDIR_BASE + (target.entry as u32) * 2;
        let high_reg = low_reg + 1;
        let low = redirection_low_word(&target.route, target.vector, false);
        let high = (boot_apic_id as u32) << 24;
        // Keep the entry masked while the destination is written, then unmask.
        // SAFETY: mapped IOAPIC page and entry index checked against the
        // hardware redirection table size above.
        unsafe {
            write_reg(virt, low_reg, low | MASKED_BIT);
            write_reg(virt, high_reg, high);
            write_reg(virt, low_reg, low);
        }
        // SAFETY: read back the entry just written.
        let read_low = unsafe { read_reg(virt, low_reg) };
        // SAFETY: read back the high word just written.
        let read_high = unsafe { read_reg(virt, high_reg) };
        let readback_ok = (read_low & LOW_VERIFY_MASK) == (low & LOW_VERIFY_MASK)
            && (read_high & HIGH_DEST_MASK) == (high & HIGH_DEST_MASK);
        kprintln!(
            "FORGEFRAME: m3b ioapic route irq={} gsi={} vector={} ioapic-index={} entry={} polarity={} trigger={} dest-apic={} override={} readback={}",
            target.route.irq,
            target.route.gsi,
            target.vector,
            target.ioapic_index,
            target.entry,
            if target.route.active_low { "active-low" } else { "active-high" },
            if target.route.level { "level" } else { "edge" },
            boot_apic_id,
            match target.route.override_index {
                Some(index) => index as u64 + 1,
                None => 0,
            },
            yes_no(readback_ok)
        );
        if !readback_ok {
            return false;
        }
    }

    // Verify every entry: the selected targets are unmasked, all others masked.
    let mut masked_total = 0u64;
    let mut unmasked_total = 0u64;
    let mut entries_ok = true;
    for index in 0..madt.ioapic_count {
        let virt = virt_bases[index];
        for entry in 0..entries[index] {
            let low_reg = REG_REDIR_BASE + entry * 2;
            // SAFETY: mapped IOAPIC page and bounded register.
            let low = unsafe { read_reg(virt, low_reg) };
            let is_target = targets.iter().take(target_count).any(|target| {
                target.ioapic_index == index && target.entry == entry as usize
            });
            let is_masked = low & MASKED_BIT != 0;
            if is_target {
                if is_masked {
                    entries_ok = false;
                }
                unmasked_total += 1;
            } else {
                if !is_masked {
                    entries_ok = false;
                }
                masked_total += 1;
            }
        }
    }
    let all_ok = verified && entries_ok && unmasked_total == target_count as u64;
    IOAPIC_COUNT.store(madt.ioapic_count as u64, Ordering::Relaxed);
    IOAPIC_FIRST_ADDRESS.store(madt.ioapics[0].address as u64, Ordering::Relaxed);
    let first_id = if madt.ioapic_count != 0 {
        // SAFETY: index 0 was mapped above.
        (unsafe { read_reg(virt_bases[0], REG_ID) }) >> 24
    } else {
        0
    };
    IOAPIC_FIRST_ID.store(first_id as u64, Ordering::Relaxed);
    IOAPIC_MASKED_TOTAL.store(masked_total, Ordering::Relaxed);
    IOAPIC_UNMASKED_TOTAL.store(unmasked_total, Ordering::Relaxed);
    IOAPIC_VERIFIED.store(all_ok, Ordering::SeqCst);
    if all_ok {
        // SAFETY: boot runs on a single core with interrupts disabled; later
        // virtio-blk setup reads the cached MADT routes and mapped IOAPIC pages.
        unsafe {
            *core::ptr::addr_of_mut!(CACHED_MADT) = *madt;
            *core::ptr::addr_of_mut!(CACHED_VIRT) = virt_bases;
            *core::ptr::addr_of_mut!(CACHED_ENTRIES) = entries;
            *core::ptr::addr_of_mut!(CACHED_BOOT_APIC) = boot_apic_id;
        }
        IOAPIC_CACHED_READY.store(true, Ordering::SeqCst);
    }
    if include_mouse {
        kprintln!(
            "FORGEFRAME: m4b ioapic mask ioapics={} total-entries={} masked={} unmasked={} entries-verified={} walker-verified={} dest-apic={} mouse-irq=12 mouse-vector=67",
            madt.ioapic_count,
            masked_total + unmasked_total,
            masked_total,
            unmasked_total,
            yes_no(entries_ok),
            yes_no(verified),
            boot_apic_id
        );
    } else {
        kprintln!(
            "FORGEFRAME: m3b ioapic mask ioapics={} total-entries={} masked={} unmasked={} entries-verified={} walker-verified={} dest-apic={}",
            madt.ioapic_count,
            masked_total + unmasked_total,
            masked_total,
            unmasked_total,
            yes_no(entries_ok),
            yes_no(verified),
            boot_apic_id
        );
    }
    all_ok
}

/// Program one PCI interrupt line through the cached IOAPIC route table.
/// Returns true only when the redirection entry was written and read back.
#[allow(dead_code)] // used by virtio_blk INTx routing in disk-capable builds
pub fn program_irq(irq: u8, vector: u8) -> bool {
    if !IOAPIC_CACHED_READY.load(Ordering::SeqCst) {
        kprintln!("FORGEFRAME: m5a ioapic irq-program irq={} vector={} ok=no reason=not-ready", irq, vector);
        return false;
    }
    // SAFETY: cached values were frozen during boot with interrupts disabled;
    // this runs before the first user process or from scheduler setup.
    let (madt, virt_bases, entries, boot_apic) = unsafe {
        (
            *core::ptr::addr_of!(CACHED_MADT),
            *core::ptr::addr_of!(CACHED_VIRT),
            *core::ptr::addr_of!(CACHED_ENTRIES),
            *core::ptr::addr_of!(CACHED_BOOT_APIC),
        )
    };
    let route = match acpi::effective_route(&madt, irq) {
        Ok(route) => route,
        Err(reason) => {
            kprintln!("FORGEFRAME: m5a ioapic irq-program irq={} vector={} ok=no reason={}", irq, vector, reason);
            return false;
        }
    };
    let Some((index, entry)) = find_ioapic(&madt, route.gsi, &entries) else {
        kprintln!("FORGEFRAME: m5a ioapic irq-program irq={} gsi={} vector={} ok=no reason=missing-ioapic", irq, route.gsi, vector);
        return false;
    };
    let virt = virt_bases[index];
    let low_reg = REG_REDIR_BASE + entry as u32 * 2;
    let high_reg = low_reg + 1;
    let low = redirection_low_word(&route, vector, false);
    let high = (boot_apic as u32) << 24;
    // SAFETY: index/entry are from the cached, boot-verified MADT and IOAPIC
    // entry counts; the page is mapped uncached.
    unsafe {
        write_reg(virt, low_reg, low | MASKED_BIT);
        write_reg(virt, high_reg, high);
        write_reg(virt, low_reg, low);
    }
    // SAFETY: read back the entry just written.
    let (read_low, read_high) = unsafe { (read_reg(virt, low_reg), read_reg(virt, high_reg)) };
    let ok = (read_low & LOW_VERIFY_MASK) == (low & LOW_VERIFY_MASK)
        && (read_high & HIGH_DEST_MASK) == (high & HIGH_DEST_MASK);
    kprintln!(
        "FORGEFRAME: m5a ioapic irq-program irq={} gsi={} vector={} ioapic-index={} entry={} polarity={} trigger={} dest-apic={} readback={}",
        irq,
        route.gsi,
        vector,
        index,
        entry,
        if route.active_low { "active-low" } else { "active-high" },
        if route.level { "level" } else { "edge" },
        boot_apic,
        yes_no(ok)
    );
    ok
}

/// Mask one cached PCI interrupt route (used when leaving INTx completion).
#[allow(dead_code)] // used by virtio_blk INTx routing in disk-capable builds
pub fn mask_irq(irq: u8) -> bool {
    if !IOAPIC_CACHED_READY.load(Ordering::SeqCst) {
        return false;
    }
    // SAFETY: as in `program_irq`.
    let (madt, virt_bases, entries) = unsafe {
        (
            *core::ptr::addr_of!(CACHED_MADT),
            *core::ptr::addr_of!(CACHED_VIRT),
            *core::ptr::addr_of!(CACHED_ENTRIES),
        )
    };
    let Ok(route) = acpi::effective_route(&madt, irq) else {
        return false;
    };
    let Some((index, entry)) = find_ioapic(&madt, route.gsi, &entries) else {
        return false;
    };
    let virt = virt_bases[index];
    let low_reg = REG_REDIR_BASE + entry as u32 * 2;
    // SAFETY: cached mapped IOAPIC entry.
    unsafe {
        let low = read_reg(virt, low_reg);
        write_reg(virt, low_reg, low | MASKED_BIT);
        let readback = read_reg(virt, low_reg);
        readback & MASKED_BIT != 0
    }
}

#[cfg(feature = "m3b-gate-test")]
pub fn ioapic_count() -> u64 {
    IOAPIC_COUNT.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn ioapic_first_address() -> u64 {
    IOAPIC_FIRST_ADDRESS.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn ioapic_first_id() -> u64 {
    IOAPIC_FIRST_ID.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn masked_total() -> u64 {
    IOAPIC_MASKED_TOTAL.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn unmasked_total() -> u64 {
    IOAPIC_UNMASKED_TOTAL.load(Ordering::Relaxed)
}

#[cfg(feature = "m3b-gate-test")]
pub fn verified() -> bool {
    IOAPIC_VERIFIED.load(Ordering::SeqCst)
}
