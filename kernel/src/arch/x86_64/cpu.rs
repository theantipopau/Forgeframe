//! CPU register and descriptor-table access used by the fault path.
//!
//! Everything here is a direct instruction wrapper. There is no state and no
//! policy: the callers in `gdt.rs`, `idt.rs`, and `exceptions.rs` decide what to
//! do with the values.

use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

/// True while the hardware IRQ dispatcher runs a handler. IRQ handlers must
/// not print; test builds assert this in `serial::write_byte`.
static IN_IRQ_HANDLER: AtomicBool = AtomicBool::new(false);

/// Mark entry to the hardware IRQ handler dispatch.
pub fn irq_handler_enter() {
    IN_IRQ_HANDLER.store(true, Ordering::Relaxed);
}

/// Mark exit from the hardware IRQ handler dispatch.
pub fn irq_handler_leave() {
    IN_IRQ_HANDLER.store(false, Ordering::Relaxed);
}

/// True while a hardware IRQ handler is running. Called by the serial
/// assertion in test builds that keep that assertion enabled.
#[cfg(all(feature = "qemu-test-exit", not(feature = "m1g-irq-alloc-test")))]
pub fn in_irq_handler() -> bool {
    IN_IRQ_HANDLER.load(Ordering::Relaxed)
}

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

/// Disable maskable interrupts on this CPU.
#[inline]
pub fn disable_interrupts() {
    // SAFETY: `cli` is CPL0-only and changes only IF.
    unsafe { asm!("cli", options(nomem, nostack)) };
}

/// Enable maskable interrupts on this CPU.
///
/// # Safety
/// Every interrupt source that can fire must already have a present IDT gate,
/// and nothing its handler touches may be half-initialised.
#[inline]
pub unsafe fn enable_interrupts() {
    // SAFETY: the caller guarantees the tables and devices are ready. `sti`
    // changes only IF and takes effect after the next instruction.
    unsafe { asm!("sti", options(nomem, nostack)) };
}

/// Read RFLAGS.
pub fn read_rflags() -> u64 {
    let flags: u64;
    // SAFETY: `pushfq` writes the flags to the stack and `pop` reads them back;
    // the stack pointer ends where it started. `nostack` is not claimed because
    // the two instructions do touch the stack while they run.
    unsafe {
        asm!("pushfq", "pop {}", out(reg) flags, options(preserves_flags));
    }
    flags
}

/// True when RFLAGS.IF is set.
pub fn interrupts_enabled() -> bool {
    read_rflags() & (1 << 9) != 0
}

/// Restore the interrupt flag saved by a caller that ran `cli`.
///
/// Enables interrupts only when the saved RFLAGS had `IF` set, so a critical
/// section entered with interrupts already disabled leaves them disabled.
pub fn restore_interrupts(flags: u64) {
    if flags & (1 << 9) != 0 {
        // SAFETY: `flags` came from `read_rflags` in this kernel after the IDT
        // gates and interrupt sources were ready; setting IF only re-enables
        // the state that was already active.
        unsafe { enable_interrupts() };
    }
}

/// Invalidate one linear page in the translation lookaside buffer.
///
/// Needed after changing a present leaf entry in the active page tables (the
/// M1G heap maps pages on demand after the CR3 switch).
pub fn invlpg(address: u64) {
    // SAFETY: `invlpg` only discards cached translations for `address`; it
    // changes no memory and is CPL0-only.
    unsafe {
        asm!("invlpg [{}]", in(reg) address, options(nostack, preserves_flags));
    }
}

/// Halt until the next interrupt. Returns on any wake-up: a maskable interrupt,
/// NMI, or SMI.
#[inline]
pub fn hlt() {
    // SAFETY: `hlt` parks the CPU until an interrupt arrives. It touches no
    // memory and no stack.
    unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) };
}

/// Enable interrupts and halt as one `sti; hlt` pair, then disable interrupts
/// again immediately on resume. The interrupt shadow of `sti` covers the `hlt`,
/// so a pending IRQ wakes the CPU instead of being delivered before the halt
/// and losing the wake-up. The pair is the final operation after the caller's
/// "nothing ready" check; the asm is not `nomem` so the compiler cannot move
/// memory accesses across the halt.
///
/// # Safety
/// Same requirements as [`enable_interrupts`], plus no locks held and the
/// caller expects to resume with interrupts disabled (the trailing `cli`).
#[inline]
pub unsafe fn wait_for_interrupt() {
    // SAFETY: the caller provides the interrupt-ready environment. `sti`
    // changes IF; `hlt` sleeps until the next interrupt; `cli` restores IF=0
    // before the caller touches scheduler state.
    unsafe { asm!("sti; hlt; cli", options(nostack)) }
}

/// IA32_APIC_BASE model-specific register.
pub const APIC_BASE_MSR: u32 = 0x1B;
/// Global enable bit in IA32_APIC_BASE (bit 11).
pub const APIC_BASE_ENABLE: u64 = 1 << 11;
/// x2APIC mode bit in IA32_APIC_BASE (bit 10).
pub const APIC_BASE_X2APIC: u64 = 1 << 10;

/// True when CPUID reports a local APIC (leaf 1, EDX bit 9).
pub fn supports_apic() -> bool {
    core::arch::x86_64::__cpuid(1).edx & (1 << 9) != 0
}

/// True when CPUID reports the x2APIC feature (leaf 1, ECX bit 21).
///
/// Used by the M1D audit image, the M1E x2APIC timer gate and the timer path
/// when firmware hands over in x2APIC mode.
#[cfg(any(feature = "m1d-x2apic-test", not(feature = "legacy-pic-timer")))]
pub fn supports_x2apic() -> bool {
    core::arch::x86_64::__cpuid(1).ecx & (1 << 21) != 0
}

/// Enter x2APIC with the two legal writes, simulating firmware that hands over
/// in x2APIC mode. Gate use only (`m1e-x2apic-test`).
///
/// From disabled the sequence is `0,0 -> 1,0 -> 1,1`; from xAPIC it is the one
/// `1,0 -> 1,1` write. A direct `0,0 -> 1,1` write passes through the invalid
/// `EN=0,EXTD=1` state and raises #GP.
#[cfg(feature = "m1e-x2apic-test")]
pub unsafe fn enter_x2apic() -> Result<(), &'static str> {
    if !supports_x2apic() {
        return Err("cpuid-no-x2apic");
    }
    let before = read_msr(APIC_BASE_MSR);
    if before & APIC_BASE_ENABLE == 0 {
        // SAFETY: the legal disabled -> xAPIC step (EXTD stays clear).
        unsafe { write_msr(APIC_BASE_MSR, before | APIC_BASE_ENABLE) };
    }
    let xapic = read_msr(APIC_BASE_MSR);
    // SAFETY: EN is set, so setting EXTD is the legal xAPIC -> x2APIC step.
    unsafe {
        write_msr(
            APIC_BASE_MSR,
            xapic | APIC_BASE_ENABLE | APIC_BASE_X2APIC,
        )
    };
    let after = read_msr(APIC_BASE_MSR);
    if after & (APIC_BASE_ENABLE | APIC_BASE_X2APIC) == (APIC_BASE_ENABLE | APIC_BASE_X2APIC) {
        Ok(())
    } else {
        Err("x2apic-entry-readback")
    }
}

/// Read IA32_APIC_BASE.
#[cfg(any(feature = "m1d-x2apic-test", feature = "m1e-x2apic-test"))]
pub fn read_apic_base() -> u64 {
    read_msr(APIC_BASE_MSR)
}

/// The local APIC state as `IA32_APIC_BASE` reports it.
#[cfg(not(feature = "legacy-pic-timer"))]
pub struct ApicState {
    /// Page-aligned MMIO base.
    pub base: u64,
    /// Global enable bit (EN).
    pub enabled: bool,
    /// x2APIC mode bit (EXTD).
    pub x2apic: bool,
}

/// Read the APIC base, global enable and mode from `IA32_APIC_BASE`.
#[cfg(not(feature = "legacy-pic-timer"))]
pub fn apic_state() -> ApicState {
    let value = read_msr(APIC_BASE_MSR);
    ApicState {
        base: value & !0xfff,
        enabled: value & APIC_BASE_ENABLE != 0,
        x2apic: value & APIC_BASE_X2APIC != 0,
    }
}

/// Initial APIC ID of the boot CPU (CPUID leaf 1, EBX bits 31:24).
pub fn initial_apic_id() -> u8 {
    let leaf = core::arch::x86_64::__cpuid(1);
    ((leaf.ebx >> 24) & 0xFF) as u8
}

/// Page-aligned local APIC MMIO base, or `None` when CPUID reports no APIC.
pub fn apic_base() -> Option<u64> {
    if !supports_apic() {
        return None;
    }
    Some(read_msr(APIC_BASE_MSR) & !0xfff)
}

/// Set the global enable bit. EXTD is left clear, so this is the legal
/// `0,0 -> 1,0` step and cannot become the illegal x2APIC to xAPIC write.
///
/// # Safety
/// This resets the APIC register state. The caller must program SVR and the LVT
/// afterwards, and must not call it while EXTD is set.
#[cfg(not(feature = "legacy-pic-timer"))]
pub unsafe fn enable_local_apic() {
    let value = read_msr(APIC_BASE_MSR);
    // SAFETY: the caller guarantees EXTD is clear.
    unsafe { write_msr(APIC_BASE_MSR, value | APIC_BASE_ENABLE) };
}

/// Turn the local APIC off and report its base.
///
/// A UEFI firmware leaves the APIC enabled, and while it is enabled the 8259's
/// output reaches the CPU only through LINT0 in ExtINT mode. OVMF masks LINT0
/// before it hands control over, so a legacy PIC interrupt would sit pending in
/// the PIC forever (that is exactly what the first M1D run showed). With the
/// APIC disabled, the 8259 drives the CPU's INTR pin directly, which is the
/// mode this slice uses. Milestone 1D does not program the APIC in any other
/// way.
///
/// # The transition
///
/// The x2APIC specification (Section 2.7) gives the only valid states as
/// `EN=0,EXTD=0` (disabled), `EN=1,EXTD=0` (xAPIC), and `EN=1,EXTD=1` (x2APIC);
/// `EN=0,EXTD=1` is invalid. A write that would take x2APIC straight to xAPIC
/// (`EN=1,EXTD=0`) raises #GP, and a write that clears EN while EXTD stays set
/// would enter the invalid state, also #GP. So the only legal way from x2APIC
/// to disabled is **one** write that clears EXTD and EN together. From xAPIC
/// the same write is just "disable". This function never writes `EN=1,EXTD=0`
/// while EXTD is set, so it never attempts the illegal x2APIC to xAPIC step.
///
/// The old code cleared EXTD first and EN second. QEMU accepted it, but on
/// hardware that is the illegal transition. The audit caught it.
///
/// Returns `(disabled, present, base)`. A CPU without an APIC is reported as
/// already absent, not as a failure.
#[cfg(any(feature = "legacy-pic-timer", feature = "m1d-x2apic-test"))]
pub fn disable_local_apic() -> (bool, bool, u64) {
    if !supports_apic() {
        return (true, false, 0);
    }
    let base = read_msr(APIC_BASE_MSR);
    let disabled = base & !(APIC_BASE_X2APIC | APIC_BASE_ENABLE);
    if base != disabled {
        // SAFETY: one write that clears both mode bits. See the transition
        // rules above; this is the only legal path from x2APIC to disabled, and
        // it is the ordinary disable path from xAPIC.
        unsafe { write_msr(APIC_BASE_MSR, disabled) };
    }
    let after = read_msr(APIC_BASE_MSR);
    (
        after & (APIC_BASE_ENABLE | APIC_BASE_X2APIC) == 0,
        true,
        after & !0xfff,
    )
}

/// Read RSP. Used to describe the boot stack window.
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

pub fn read_cr4() -> u64 {
    let value: u64;
    // SAFETY: read-only control-register access at CPL0.
    unsafe {
        asm!("mov {}, cr4", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Write CR4.
///
/// # Safety
/// The caller must preserve required bits and must not set a bit the CPU does
/// not support.
pub unsafe fn write_cr4(value: u64) {
    // SAFETY: raw control-register write; the caller owns the bit choice.
    unsafe {
        asm!("mov cr4, {value}", value = in(reg) value, options(nostack, preserves_flags));
    }
}

/// Supervisor Mode Execution Prevention in CR4: kernel fetches from user pages fault.
pub const CR4_SMEP: u64 = 1 << 20;
/// Supervisor Mode Access Prevention in CR4: kernel data access to user pages faults
/// unless AC is set by STAC.
pub const CR4_SMAP: u64 = 1 << 21;

static SMAP_ACTIVE: AtomicBool = AtomicBool::new(false);

/// True when SMAP was enabled and user copies must bracket with STAC/CLAC.
pub fn smap_enabled() -> bool {
    SMAP_ACTIVE.load(Ordering::SeqCst)
}

/// State after enabling SMEP/SMAP, for the boot report.
#[derive(Clone, Copy)]
pub struct SmepSmapState {
    pub smep_supported: bool,
    pub smap_supported: bool,
    pub smep_enabled: bool,
    pub smap_enabled: bool,
}

/// True when CPUID leaf 7 subleaf 0 reports the requested EBX bit.
fn cpuid_7_ebx_bit(bit: u32) -> bool {
    let max_leaf = core::arch::x86_64::__cpuid(0).eax;
    if max_leaf < 7 {
        return false;
    }
    core::arch::x86_64::__cpuid_count(7, 0).ebx & (1 << bit) != 0
}

/// Enable SMEP and, when the CPU reports it, SMAP.
///
/// All user memory data reads and writes go through the explicit copy-in and
/// copy-out helpers in `process.rs`, which bracket with STAC/CLAC when SMAP is
/// active. Only supported bits are set; both are read back from CR4.
pub fn enable_smep_smap() -> SmepSmapState {
    let smep_supported = cpuid_7_ebx_bit(7);
    let smap_supported = cpuid_7_ebx_bit(20);
    let mut cr4 = read_cr4();
    if smep_supported {
        cr4 |= CR4_SMEP;
    }
    if smap_supported {
        cr4 |= CR4_SMAP;
    }
    // SAFETY: only bits CPUID reports as supported are set; other CR4 bits are
    // preserved. This runs at CPL0 before any user process starts.
    unsafe { write_cr4(cr4) };
    let after = read_cr4();
    let smep_enabled = after & CR4_SMEP != 0;
    let smap_enabled = after & CR4_SMAP != 0;
    SMAP_ACTIVE.store(smap_enabled, Ordering::SeqCst);
    SmepSmapState {
        smep_supported,
        smap_supported,
        smep_enabled,
        smap_enabled,
    }
}

/// Set EFLAGS.AC so SMAP allows supervisor access to user pages during a copy.
#[inline]
pub fn stac() {
    // SAFETY: CPL0 instruction, used only around validated user copies.
    unsafe { asm!("stac", options(nomem, nostack, preserves_flags)) };
}

/// Clear EFLAGS.AC so SMAP blocks accidental supervisor access to user pages.
#[inline]
pub fn clac() {
    // SAFETY: CPL0 instruction; clears the temporary SMAP bypass.
    unsafe { asm!("clac", options(nomem, nostack, preserves_flags)) };
}

/// Extended Feature Enable Register (EFER).
pub const EFER_MSR: u32 = 0xC000_0080;
/// System Call Extensions in EFER: enables SYSCALL/SYSRET.
pub const EFER_SCE: u64 = 1 << 0;
/// No-Execute Enable in EFER.
pub const EFER_NXE: u64 = 1 << 11;
/// Write Protect in CR0: supervisor writes honour read-only pages.
pub const CR0_WP: u64 = 1 << 16;

/// IA32_GS_BASE: current GS base.
pub const IA32_GS_BASE: u32 = 0xC000_0101;
/// IA32_KERNEL_GS_BASE: base swapped in by `swapgs` on SYSCALL entry.
pub const IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;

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
