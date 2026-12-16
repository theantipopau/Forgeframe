//! Boot memory map reporting and the physical frame allocator.
//!
//! [`report`] reads, classifies, and prints the map the bootloader produced;
//! every number it prints is labelled bootloader data. [`frames`] turns that
//! map into a 4 KiB frame allocator (Milestone 1B) and keeps the kernel's own
//! page tables out of scope: `CR3` stays Limine's.

pub mod frames;

use crate::kprintln;
use crate::limine::{self, memmap_type};

/// Printing every entry is useful while the map is small; cap it so a firmware
/// with hundreds of entries cannot bury the rest of the boot log.
const MAX_PRINTED_ENTRIES: u64 = 64;

/// Print the bootloader memory map and return the total usable bytes.
///
/// Returns `None` if the bootloader did not provide a memory map.
pub fn report() -> Option<u64> {
    let map = limine::memmap()?;
    if map.entries.is_null() {
        kprintln!("FORGEFRAME: memmap unavailable: response has no entry array");
        return None;
    }

    kprintln!(
        "FORGEFRAME: memmap source=bootloader (limine memmap response, revision {})",
        map.revision
    );

    let mut usable_bytes: u64 = 0;
    let mut reclaimable_bytes: u64 = 0;
    let mut kernel_bytes: u64 = 0;
    let mut framebuffer_bytes: u64 = 0;

    for index in 0..map.entry_count {
        // SAFETY: `entries` points to `entry_count` pointers provided by the
        // bootloader, and `index` is below that count.
        let entry = unsafe { *map.entries.add(index as usize) };
        if entry.is_null() {
            continue;
        }
        // SAFETY: each element of the array is a valid bootloader-owned entry.
        let entry = unsafe { &*entry };

        match entry.type_ {
            memmap_type::USABLE => usable_bytes = usable_bytes.saturating_add(entry.length),
            memmap_type::BOOTLOADER_RECLAIMABLE => {
                reclaimable_bytes = reclaimable_bytes.saturating_add(entry.length)
            }
            memmap_type::EXECUTABLE_AND_MODULES => {
                kernel_bytes = kernel_bytes.saturating_add(entry.length)
            }
            memmap_type::FRAMEBUFFER => {
                framebuffer_bytes = framebuffer_bytes.saturating_add(entry.length)
            }
            _ => {}
        }

        if index < MAX_PRINTED_ENTRIES {
            kprintln!(
                "FORGEFRAME: memmap [{}] {} 0x{:012x}..0x{:012x} {} KiB",
                index,
                memmap_type::name(entry.type_),
                entry.base,
                entry.base.saturating_add(entry.length),
                entry.length / 1024
            );
        }
    }

    if map.entry_count > MAX_PRINTED_ENTRIES {
        kprintln!(
            "FORGEFRAME: memmap ... {} more entries not printed",
            map.entry_count - MAX_PRINTED_ENTRIES
        );
    }

    kprintln!("FORGEFRAME: memmap entries={}", map.entry_count);
    kprintln!(
        "FORGEFRAME: memmap usable={} MiB ({} bytes)",
        usable_bytes / (1024 * 1024),
        usable_bytes
    );
    kprintln!(
        "FORGEFRAME: memmap bootloader_reclaimable={} KiB kernel_image={} KiB framebuffer_region={} KiB",
        reclaimable_bytes / 1024,
        kernel_bytes / 1024,
        framebuffer_bytes / 1024
    );
    kprintln!("FORGEFRAME: memmap note=bootloader-provided; consumed by the M1B frame allocator");

    Some(usable_bytes)
}
