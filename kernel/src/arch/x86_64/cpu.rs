//! CPU register and descriptor-table access used by the fault path.
//!
//! Everything here is a direct instruction wrapper. There is no state and no
//! policy: the callers in `gdt.rs`, `idt.rs`, and `exceptions.rs` decide what to
//! do with the values.

use core::arch::asm;

/// A descriptor-table register value, as `sgdt`/`sidt` report it.
///
/// The structure is packed and exactly 10 bytes: a 16-bit limit followed by a
/// 64-bit base. That is also the operand format of `lgdt`/`lidt`, so the same
/// type is used to load and to read back.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct TablePointer {
    pub limit: u16,
    pub base: u64,
}

impl TablePointer {
    pub const fn new(limit: u16, base: u64) -> Self {
        Self { limit, base }
    }

    /// Field access on a packed structure must copy first.
    pub fn limit(&self) -> u16 {
        self.limit
    }

    /// Field access on a packed structure must copy first.
    pub fn base(&self) -> u64 {
        self.base
    }
}

const _: () = assert!(core::mem::size_of::<TablePointer>() == 10);

/// Read CR3: the physical base of the current PML4 (bits 51:12 plus flags).
pub fn read_rsp() -> u64 {
    let value: u64;
    // SAFETY: reads a register; no memory access.
    unsafe {
        asm!("mov {}, rsp", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

pub fn read_cr3() -> u64 {
    let value: u64;
    // SAFETY: read-only control-register access at CPL0.
    unsafe {
        asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Replace CR3. The new root must map the code, stack, and data that run
/// immediately after the write.
///
/// # Safety
/// `value` must be a valid PML4 physical address whose mappings cover the
/// current instruction stream, stack, and every object used before the next
/// mapping change.
pub unsafe fn write_cr3(value: u64) {
    // SAFETY: the caller guarantees the new tables map the running code and
    // stack. No memory operand is used.
    unsafe {
        asm!("mov cr3, {value}", value = in(reg) value, options(nostack, preserves_flags));
    }
}

pub fn read_cr0() -> u64 {
    let value: u64;
    // SAFETY: read-only control-register access at CPL0.
    unsafe {
        asm!("mov {}, cr0", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Write CR0.
///
/// # Safety
/// The caller must preserve required bits (PE, PG, ET, NE) and must not set a
/// bit the CPU does not support.
pub unsafe fn write_cr0(value: u64) {
    // SAFETY: raw control-register write; the caller owns the bit choice.
    unsafe {
        asm!("mov cr0, {value}", value = in(reg) value, options(nostack, preserves_flags));
    }
}

/// Extended Feature Enable Register (EFER).
pub const EFER_MSR: u32 = 0xC000_0080;
/// No-Execute Enable in EFER.
pub const EFER_NXE: u64 = 1 << 11;
/// Write Protect in CR0: supervisor writes honour read-only pages.
pub const CR0_WP: u64 = 1 << 16;

/// Read one model-specific register.
pub fn read_msr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: `rdmsr` is a CPL0 read of the named MSR.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((high as u64) << 32) | low as u64
}

/// Write one model-specific register.
///
/// # Safety
/// Only bits the CPU documents may be changed, and the caller must understand
/// the effect on the running system.
pub unsafe fn write_msr(msr: u32, value: u64) {
    // SAFETY: the caller owns the MSR and the value.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nostack, preserves_flags)
        );
    }
}

/// True when CPUID reports the no-execute feature (leaf 0x80000001, EDX bit 20).
pub fn supports_nx() -> bool {
    let max_extended = core::arch::x86_64::__cpuid(0x8000_0000).eax;
    if max_extended < 0x8000_0001 {
        return false;
    }
    core::arch::x86_64::__cpuid(0x8000_0001).edx & (1 << 20) != 0
}

/// State after the NX and WP setup, for the boot report.
#[derive(Clone, Copy)]
pub struct NxWpState {
    pub nx_supported: bool,
    pub efer_nxe: bool,
    pub cr0_wp: bool,
}

/// Enable EFER.NXE (after checking CPUID) and CR0.WP, then read both back.
///
/// Returning `efer_nxe == false` on a CPU without NX is deliberate: the caller
/// fails closed instead of running with NX bits that the CPU ignores or faults
/// on.
pub fn enable_nx_and_wp() -> NxWpState {
    let nx_supported = supports_nx();
    let mut efer_nxe = read_msr(EFER_MSR) & EFER_NXE != 0;
    if nx_supported && !efer_nxe {
        // SAFETY: NX is supported; only the NXE enable bit changes.
        unsafe { write_msr(EFER_MSR, read_msr(EFER_MSR) | EFER_NXE) };
        efer_nxe = read_msr(EFER_MSR) & EFER_NXE != 0;
    }

    let cr0 = read_cr0();
    if cr0 & CR0_WP == 0 {
        // SAFETY: WP is architectural on x86_64; every other CR0 bit is kept.
        unsafe { write_cr0(cr0 | CR0_WP) };
    }
    let cr0_wp = read_cr0() & CR0_WP != 0;

    NxWpState {
        nx_supported,
        efer_nxe,
        cr0_wp,
    }
}

/// Read the active GDT pointer.
pub fn read_gdtr() -> TablePointer {
    let mut pointer = TablePointer::new(0, 0);
    // SAFETY: `sgdt` writes 10 bytes to the given memory operand at CPL0. The
    // operand is a live, aligned local; the asm has no `nomem` so the compiler
    // assumes memory may change.
    unsafe {
        asm!("sgdt [{}]", in(reg) &mut pointer, options(nostack, preserves_flags));
    }
    pointer
}

/// Read the active IDT pointer.
pub fn read_idtr() -> TablePointer {
    let mut pointer = TablePointer::new(0, 0);
    // SAFETY: as in `read_gdtr`; `sidt` writes 10 bytes.
    unsafe {
        asm!("sidt [{}]", in(reg) &mut pointer, options(nostack, preserves_flags));
    }
    pointer
}

/// Read the task register (the selector loaded by `ltr`).
pub fn read_task_register() -> u16 {
    let selector: u16;
    // SAFETY: `str` is a CPL0 read of a 16-bit register. The upper bits of the
    // chosen register are left unspecified, which `str {0:x}` does not use.
    unsafe {
        asm!("str {0:x}", out(reg) selector, options(nomem, nostack, preserves_flags));
    }
    selector
}

/// Load a GDT and its pointer.
///
/// # Safety
/// `pointer` must describe a valid GDT, and the code and data selectors in the
/// current `CS`/`SS` must stay valid until the caller reloads them.
pub unsafe fn load_gdtr(pointer: &TablePointer) {
    // SAFETY: `lgdt` only reads the 10 bytes at `pointer`; it does not touch
    // memory elsewhere or the stack.
    unsafe {
        asm!("lgdt [{}]", in(reg) pointer, options(readonly, nostack, preserves_flags));
    }
}

/// Load an IDT and its pointer.
///
/// # Safety
/// `pointer` must describe an IDT whose every present entry has a handler that
/// can run with the current stack state.
pub unsafe fn load_idtr(pointer: &TablePointer) {
    // SAFETY: as in `load_gdtr`; `lidt` reads 10 bytes.
    unsafe {
        asm!("lidt [{}]", in(reg) pointer, options(readonly, nostack, preserves_flags));
    }
}

/// Load the task register with a selector for a valid 64-bit TSS.
///
/// # Safety
/// The selector must name a present, available 64-bit TSS descriptor in the
/// active GDT. The TSS becomes busy when loaded.
pub unsafe fn load_task_register(selector: u16) {
    // SAFETY: `ltr` reads the descriptor through the GDT. The caller owns the
    // selector validity.
    unsafe {
        asm!("ltr {0:x}", in(reg) selector, options(nomem, nostack, preserves_flags));
    }
}
