//! Visual enabler: write-combining framebuffer through IA32_PAT.
//!
//! On a CPU that reports PAT (CPUID leaf 1, EDX bit 16) the kernel programs
//! entry 4 of IA32_PAT (MSR 0x277) as write-combining (type 1). Entries 0..3
//! and 5..7 are kept exactly as the firmware left them: PA0 is the normal
//! write-back type that every existing kernel and user mapping relies on.
//! Node 4 was write-back in the reset value and no earlier mapping used the
//! 4 KiB leaf PAT bit, so no existing mapping changes type.
//!
//! The compositor framebuffer grant then uses PAT index 4 (leaf bit 7 set,
//! PCD clear, PWT clear) instead of uncached PCD+PWT. When PAT is missing or
//! the read-back does not keep the other entries, the kernel logs it and the
//! framebuffer stays uncached.
//!
//! `benchmark_full_frame` copies one full frame (pitch * height bytes) into
//! the same framebuffer pages through a temporary kernel window twice: first
//! with the old uncached PCD+PWT mapping, then with the PAT index 4 mapping.
//! The numbers are TSC cycles under QEMU TCG and are not hardware results.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::x86_64::paging::{self, CacheMode, Permissions};
use crate::arch::x86_64::{cpu, cpu::read_cr3, cpu::write_cr3};
use crate::kprintln;
use crate::limine;

/// IA32_PAT model-specific register.
const IA32_PAT_MSR: u32 = 0x277;
/// PAT entry used for write-combining memory (4 KiB leaf bit 7).
pub const PAT_WC_INDEX: u32 = 4;
/// PAT memory type encodings used here.
const PAT_TYPE_WC: u64 = 0x01;
/// Temporary kernel window for the copy timing (between the heap and PCI).
const BENCH_VIRT_BASE: u64 = 0xffff_ffff_b200_0000;
/// Upper bound on framebuffer pages the benchmark maps (16 MiB).
const BENCH_MAX_PAGES: u64 = 4096;

static WC_READY: AtomicBool = AtomicBool::new(false);

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// True when PAT entry 4 is programmed as write-combining.
pub fn write_combining_ready() -> bool {
    WC_READY.load(Ordering::SeqCst)
}

/// Cache mode for the framebuffer grant: WC when PAT is ready, else uncached.
pub fn framebuffer_cache_mode() -> CacheMode {
    if write_combining_ready() {
        CacheMode::WriteCombining
    } else {
        CacheMode::Uncached
    }
}

/// Check CPUID for PAT, program entry 4 as write-combining, keep every other
/// entry, flush the TLB by reloading CR3, and log the result.
pub fn init() {
    let supported = core::arch::x86_64::__cpuid(1).edx & (1 << 16) != 0;
    if !supported {
        kprintln!(
            "FORGEFRAME: m4v pat supported=no enabled=no action=uncached-fallback reason=cpuid-pat-absent"
        );
        return;
    }
    let before = cpu::read_msr(IA32_PAT_MSR);
    let mut after = before & !(0xffu64 << (PAT_WC_INDEX * 8));
    after |= PAT_TYPE_WC << (PAT_WC_INDEX * 8);
    // SAFETY: CPUID reports PAT; only the 8-bit memory-type field of entry 4
    // changes, to the architectural write-combining type 1. Every other
    // entry is preserved bit for bit.
    unsafe { cpu::write_msr(IA32_PAT_MSR, after) };
    let readback = cpu::read_msr(IA32_PAT_MSR);
    let mask = !(0xffu64 << (PAT_WC_INDEX * 8));
    let others_kept = (readback & mask) == (before & mask);
    let pa4_wc = ((readback >> (PAT_WC_INDEX * 8)) & 0xff) == PAT_TYPE_WC;
    if !others_kept || !pa4_wc {
        // Put the old value back so no partial change remains.
        // SAFETY: restoring the value read from the same MSR at boot.
        unsafe { cpu::write_msr(IA32_PAT_MSR, before) };
        kprintln!(
            "FORGEFRAME: m4v pat supported=yes enabled=no action=uncached-fallback reason=readback-mismatch before=0x{:016x} after=0x{:016x} kept={} pa4-wc={}",
            before,
            readback,
            yes_no(others_kept),
            yes_no(pa4_wc)
        );
        return;
    }
    // Reload CR3 to discard any cached translation that used PAT entry 4.
    let cr3 = read_cr3();
    // SAFETY: CR3 holds the active kernel root that already maps the running
    // code, data and stack; reloading the same value only flushes the TLB.
    unsafe { write_cr3(cr3) };
    WC_READY.store(true, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m4v pat supported=yes enabled=yes msr=0x277 before=0x{:016x} after=0x{:016x} pa4=wc-type1 index={} others-kept={} tlb=reloaded pa0={}",
        before,
        readback,
        PAT_WC_INDEX,
        yes_no(others_kept),
        pat_name((readback & 0xff) as u8)
    );
}

fn pat_name(value: u8) -> &'static str {
    match value & 0x7 {
        0 => "uc",
        1 => "wc",
        4 => "wt",
        5 => "wp",
        6 => "wb",
        7 => "uc-minus",
        _ => "reserved",
    }
}

#[inline]
fn rdtsc() -> u64 {
    // SAFETY: reads the TSC; it changes no state.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Time a full-frame copy into the framebuffer pages with the old uncached
/// mapping and then with the PAT index 4 (write-combining) mapping.
///
/// The numbers are TSC cycles under QEMU TCG, not hardware results.
pub fn benchmark_full_frame(fb: &limine::Framebuffer) {
    let Some(hhdm) = limine::hhdm_offset() else {
        return;
    };
    if fb.address.is_null() || fb.width == 0 || fb.height == 0 || fb.pitch == 0 {
        return;
    }
    let Some(bytes) = fb.pitch.checked_mul(fb.height) else {
        return;
    };
    let address = fb.address as usize as u64;
    let mapping = paging::probe(address, Some(hhdm));
    if !mapping.walked || !mapping.mapped {
        return;
    }
    let offset = address & 0xfff;
    let Some(total) = offset.checked_add(bytes) else {
        return;
    };
    let pages = (total + 4095) / 4096;
    if pages == 0 || pages > BENCH_MAX_PAGES {
        return;
    }
    let start_phys = mapping.physical & !0xfff;
    let pitch = fb.pitch as usize;
    let height = fb.height as usize;
    let source = alloc::vec![0x5a_u8; pitch];
    let uncached = Permissions::io();
    let wc = Permissions::write_combining();
    // Map the frame uncached (the pre-slice mapping).
    for page in 0..pages {
        let virt = BENCH_VIRT_BASE + page * 4096;
        let phys = start_phys + page * 4096;
        if !paging::map_active_4k(virt, phys, uncached, hhdm) {
            unmap_bench_range(pages, hhdm);
            kprintln!(
                "FORGEFRAME: m4v fb copy skipped reason=map-failed page={}",
                page
            );
            return;
        }
    }
    let base = BENCH_VIRT_BASE + offset;
    let uncached_cycles = time_copy(base, pitch, height, &source);
    let mut wc_cycles = 0u64;
    let mut wc_ok = false;
    if write_combining_ready() {
        let mut remapped = true;
        for page in 0..pages {
            let virt = BENCH_VIRT_BASE + page * 4096;
            let phys = start_phys + page * 4096;
            if !paging::unmap_active_4k(virt, hhdm)
                || !paging::map_active_4k(virt, phys, wc, hhdm)
            {
                remapped = false;
                break;
            }
        }
        if remapped {
            let walk = paging::probe(BENCH_VIRT_BASE, Some(hhdm));
            wc_ok = walk.walked
                && walk.mapped
                && walk.pat
                && !walk.pcd
                && !walk.pwt
                && walk.no_execute;
            if wc_ok {
                wc_cycles = time_copy(base, pitch, height, &source);
            }
        }
    }
    unmap_bench_range(pages, hhdm);
    let ratio_milli = if uncached_cycles != 0 {
        wc_cycles.saturating_mul(1000) / uncached_cycles
    } else {
        0
    };
    kprintln!(
        "FORGEFRAME: m4v fb copy mode=full-frame bytes={} width={} height={} pitch={} uncached-cycles={} wc-cycles={} wc-vs-uncached-milli={} wc-walked={} unit=rdtsc-cycles source=qemu-tcg note=tcg-numbers-not-hardware-results",
        bytes,
        fb.width,
        fb.height,
        fb.pitch,
        uncached_cycles,
        wc_cycles,
        ratio_milli,
        yes_no(wc_ok)
    );
}

fn time_copy(base: u64, pitch: usize, height: usize, source: &[u8]) -> u64 {
    let start = rdtsc();
    let mut row = 0usize;
    while row < height {
        let destination = (base + (row as u64) * pitch as u64) as *mut u8;
        // SAFETY: every page of the frame is mapped writable through the
        // benchmark window and each row lies inside `pitch * height` bytes.
        unsafe {
            core::ptr::copy_nonoverlapping(source.as_ptr(), destination, pitch);
        }
        row += 1;
    }
    core::sync::atomic::compiler_fence(Ordering::SeqCst);
    rdtsc().saturating_sub(start)
}

fn unmap_bench_range(pages: u64, hhdm: u64) {
    for page in 0..pages {
        let _ = paging::unmap_active_4k(BENCH_VIRT_BASE + page * 4096, hhdm);
    }
}
