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
