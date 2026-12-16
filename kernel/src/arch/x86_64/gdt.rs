//! Kernel-owned GDT, TSS, and the dedicated double-fault stack.
//!
//! Milestone 0 ran on the GDT that Limine installs. The bootloader's GDT has no
//! task-state segment, so a double fault could not use an IST stack. This module
//! replaces the GDT with one this kernel owns and adds a 64-bit TSS whose IST1
//! entry points at a dedicated 16 KiB stack.
//!
//! Layout (index, selector, purpose):
//!
//! | index | selector | descriptor                        |
//! |-------|----------|-----------------------------------|
//! | 0     | 0x00     | null                              |
//! | 1     | 0x08     | kernel code, 64-bit, DPL0         |
//! | 2     | 0x10     | kernel data, DPL0                 |
//! | 3..4  | 0x18     | 64-bit TSS (takes two descriptors) |
//!
//! There is no user-mode code or data descriptor: this slice has no CPL3, so
//! `rsp0` in the TSS is never used. `rsp0` is left at 0 and the log says so.
//!
//! The IST stack lives in its own page-aligned linker region: `.ist_stack` is
//! 16 KiB, base and top are 4 KiB aligned, and the page directly below it is a
//! linker-reserved hole (`__ist_guard_start`). No other object may be placed
//! there. Milestone 1A still runs on Limine's tables, so the guard is only a
//! reserved range until M1C maps the page tables and leaves it unmapped. The
//! log says which state is active.

use core::arch::asm;
use core::mem::size_of;

use crate::kprintln;

use super::cpu::{self, TablePointer};
use super::paging;

pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
const KERNEL_DATA_SELECTOR: u16 = 0x10;
pub const TSS_SELECTOR: u16 = 0x18;

/// IST slot used by vector 8 (double fault). IST1 is index 1; the TSS stores it
/// at `ist[0]`.
pub const DOUBLE_FAULT_IST_INDEX: u8 = 1;

const GDT_ENTRY_COUNT: usize = 5;
const IST_STACK_SIZE: usize = 16 * 1024;
/// Pattern for the write/read-back probe. "FORGEFRA" in ASCII, little endian.
const IST_PROBE: u64 = 0x4152_4645_4752_4f46;

/// 64-bit task-state segment, as the CPU reads it.
///
/// Offsets are fixed by the architecture: `rsp0` at 4, `ist` at 36, and the I/O
/// map base at 102. The structure is therefore packed to 4-byte alignment; a
/// naturally aligned `repr(C)` layout would move `rsp0` to offset 8 and the CPU
/// would read the wrong bytes. The layout guard fails the build if a field
/// moves.
#[repr(C, packed(4))]
struct TaskStateSegment {
    reserved0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

const _: () = {
    assert!(size_of::<TaskStateSegment>() == 104);
    // The offsets the CPU uses, checked without accessing a static.
    assert!(core::mem::offset_of!(TaskStateSegment, rsp0) == 4);
    assert!(core::mem::offset_of!(TaskStateSegment, ist) == 36);
    assert!(core::mem::offset_of!(TaskStateSegment, iomap_base) == 102);
};

static mut TSS: TaskStateSegment = TaskStateSegment {
    reserved0: 0,
    rsp0: 0,
    rsp1: 0,
    rsp2: 0,
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    // A value past the segment limit means "no I/O permission bitmap".
    iomap_base: size_of::<TaskStateSegment>() as u16,
};

/// The double-fault stack. Page aligned at both ends, in its own input section
/// so the linker cannot share its pages with another object.
#[repr(C, align(4096))]
struct IstStack([u8; IST_STACK_SIZE]);

#[link_section = ".ist_stack"]
static mut IST_STACK: IstStack = IstStack([0; IST_STACK_SIZE]);

// Provided by `linker.ld`. The guard is one page with no input section.
extern "C" {
    static __ist_guard_start: u8;
    static __ist_stack_start: u8;
    static __ist_stack_end: u8;
}

static mut GDT: [u64; GDT_ENTRY_COUNT] = [0; GDT_ENTRY_COUNT];

/// First byte of the kernel GDT.
pub fn gdt_base() -> u64 {
    core::ptr::addr_of!(GDT) as u64
}

/// First byte of the 64-bit TSS.
pub fn tss_base() -> u64 {
    core::ptr::addr_of!(TSS) as u64
}

/// First byte of the dedicated double-fault stack.
pub fn ist_base() -> u64 {
    core::ptr::addr_of!(IST_STACK) as u64
}

/// One past the last byte of the dedicated double-fault stack.
pub fn ist_top() -> u64 {
    ist_base() + IST_STACK_SIZE as u64
}

/// First byte of the unmapped guard page directly below the IST stack.
pub fn ist_guard_start() -> u64 {
    // `addr_of!` takes the linker-defined address; it does not read the
    // reserved page, so no unsafe block is needed.
    core::ptr::addr_of!(__ist_guard_start) as u64
}

/// True when the linked layout puts the stack and guard where M1C expects:
/// both stack ends page aligned, guard exactly one page, symbols consistent.
pub fn ist_layout_ok() -> bool {
    let (stack_start, stack_end) = (
        core::ptr::addr_of!(__ist_stack_start) as u64,
        core::ptr::addr_of!(__ist_stack_end) as u64,
    );
    // `black_box` keeps the comparison real. The compiler may otherwise fold a
    // comparison between two distinct symbols to false even when the linker
    // places them at the same address, which is exactly what this layout does.
    let base = core::hint::black_box(ist_base());
    let top = core::hint::black_box(ist_top());
    let guard = core::hint::black_box(ist_guard_start());
    let start = core::hint::black_box(stack_start);
    let end = core::hint::black_box(stack_end);
    base == start
        && top == end
        && end - start == IST_STACK_SIZE as u64
        && base % 4096 == 0
        && top % 4096 == 0
        && guard + 4096 == base
}

/// True when `stack_pointer` lies inside the dedicated double-fault stack.
///
/// The top address itself is excluded: the first push goes to `top - 8`.
pub fn ist_contains(stack_pointer: u64) -> bool {
    let base = ist_base();
    let top = ist_top();
    stack_pointer >= base && stack_pointer < top
}

/// Install the GDT, TSS, and IST1. Returns true when every read-back and
/// write-probe check passed.
///
/// # Safety
/// Must run once, at CPL0, on the boot stack, with interrupts disabled, before
/// any code that can fault is allowed to run. It reloads `CS`, `SS`, and the
/// data segment registers.
pub unsafe fn install() -> bool {
    // SAFETY: single-threaded boot code; nothing else reads these statics yet.
    unsafe {
        let tss = core::ptr::addr_of_mut!(TSS);
        (*tss).ist[(DOUBLE_FAULT_IST_INDEX - 1) as usize] = ist_top();

        let gdt = core::ptr::addr_of_mut!(GDT);
        (*gdt)[0] = 0;
        (*gdt)[1] = CODE_DESCRIPTOR;
        (*gdt)[2] = DATA_DESCRIPTOR;
        let [tss_low, tss_high] = tss_descriptor(tss as u64);
        (*gdt)[3] = tss_low;
        (*gdt)[4] = tss_high;

        let pointer = TablePointer::new(
            (GDT_ENTRY_COUNT * size_of::<u64>() - 1) as u16,
            gdt as u64,
        );
        cpu::load_gdtr(&pointer);
        reload_segments();
        cpu::load_task_register(TSS_SELECTOR);
    }

    verify_registers()
}

/// Corroborate the IST stack with a read-only walk of the active page tables.
///
/// The write probe in [`install`] is the authoritative check that the stack is
/// mapped and writable. This function only confirms that the walker agrees, so
/// the exception tests (which use the walker to prove a fault target unmapped)
/// can trust their tool. Returns false when the walker actually contradicts the
/// successful write probe; an unavailable walk (no direct map) is reported and
/// does not fail the boot.
pub fn verify_boot_mapping(hhdm: Option<u64>) -> bool {
    let base = paging::probe(ist_base(), hhdm);
    let top = paging::probe(ist_top() - 1, hhdm);
    kprintln!(
        "FORGEFRAME: ist stack page-tables base=0x{:016x} walked={} mapped={} writable={} user={} nx={} page-size={} phys=0x{:x}",
        ist_base(),
        yes_no(base.walked),
        yes_no(base.mapped),
        yes_no(base.writable),
        yes_no(base.user),
        yes_no(base.no_execute),
        base.page_size,
        base.physical
    );
    kprintln!(
        "FORGEFRAME: ist stack page-tables top=0x{:016x} walked={} mapped={} writable={} page-size={}",
        ist_top() - 1,
        yes_no(top.walked),
        yes_no(top.mapped),
        yes_no(top.writable),
        top.page_size
    );
    if !base.walked || !top.walked {
        kprintln!(
            "FORGEFRAME: ist stack page-tables not corroborated (no direct map or non-canonical address); the write probe above is the evidence"
        );
        return true;
    }
    let agrees = base.mapped && base.writable && top.mapped && top.writable;
    if !agrees {
        kprintln!(
            "FORGEFRAME: ist stack page-tables CONTRADICT the write probe; the walker is not trustworthy for fault targets"
        );
    }
    agrees
}

/// Load `CS` from the new GDT with a far return, then reload the data segments.
///
/// # Safety
/// The new GDT must be loaded and must hold a 64-bit kernel code descriptor at
/// `KERNEL_CODE_SELECTOR` and a kernel data descriptor at `KERNEL_DATA_SELECTOR`.
unsafe fn reload_segments() {
    // SAFETY: the two pushes and the far return are balanced (retfq pops both).
    // `cld` is already in effect from the entry trampoline; segment loads do not
    // change flags. AX is the only general register touched, and it is declared.
    unsafe {
        asm!(
            "push {code}",
            "lea {tmp}, [rip + 2f]",
            "push {tmp}",
            "retfq",
            "2:",
            "mov ax, {data}",
            "mov ds, ax",
            "mov es, ax",
            "mov ss, ax",
            "mov fs, ax",
            "mov gs, ax",
            code = const KERNEL_CODE_SELECTOR,
            data = const KERNEL_DATA_SELECTOR,
            tmp = out(reg) _,
            lateout("ax") _,
            options(preserves_flags),
        );
    }
}

/// Read back the active descriptor tables and probe the IST stack.
fn verify_registers() -> bool {
    let gdtr = cpu::read_gdtr();
    let gdt_expected = core::ptr::addr_of!(GDT) as u64;
    let gdt_ok = gdtr.base() == gdt_expected && gdtr.limit() == 39;
    kprintln!(
        "FORGEFRAME: gdt installed ({} descriptors) read-back base=0x{:016x} limit=0x{:x} match={}",
        GDT_ENTRY_COUNT,
        gdtr.base(),
        gdtr.limit(),
        yes_no(gdt_ok)
    );

    let tr = cpu::read_task_register();
    kprintln!(
        "FORGEFRAME: tss installed task-register=0x{:04x} expected=0x{:04x} match={} rsp0=0 (no user mode) ist1=0x{:016x}",
        tr,
        TSS_SELECTOR,
        yes_no(tr == TSS_SELECTOR),
        ist_top()
    );

    let layout_ok = ist_layout_ok();
    kprintln!(
        "FORGEFRAME: ist stack base=0x{:016x} top=0x{:016x} bytes={} aligned16={} aligned4096={} guard=0x{:016x} guard-bytes=4096 layout={}",
        ist_base(),
        ist_top(),
        IST_STACK_SIZE,
        yes_no(ist_top() % 16 == 0),
        yes_no(ist_base() % 4096 == 0 && ist_top() % 4096 == 0),
        ist_guard_start(),
        if layout_ok { "ok" } else { "BAD" }
    );

    let write_ok = probe_ist_write();
    kprintln!(
        "FORGEFRAME: ist stack probe write-read-back={}",
        if write_ok { "ok" } else { "FAILED" }
    );

    gdt_ok && tr == TSS_SELECTOR && ist_top() % 16 == 0 && layout_ok && write_ok
}

/// Write a pattern to the first and last 8 bytes of the IST stack and read it
/// back. This proves the current boot mappings cover the stack with write
/// access; it is not a check of any guard page, because none exists.
fn probe_ist_write() -> bool {
    let low = ist_base() as *mut u64;
    let high = (ist_top() - 8) as *mut u64;
    // SAFETY: both addresses are inside the `IST_STACK` static, which is a
    // writable `.bss` object in the loaded kernel image. Interrupts are off and
    // the stack is not in use yet. The writes are restored to zero.
    unsafe {
        core::ptr::write_volatile(low, IST_PROBE);
        core::ptr::write_volatile(high, !IST_PROBE);
        let ok = core::ptr::read_volatile(low) == IST_PROBE
            && core::ptr::read_volatile(high) == !IST_PROBE;
        core::ptr::write_volatile(low, 0);
        core::ptr::write_volatile(high, 0);
        ok
    }
}

// The two normal descriptors. Bits: access 0x9A = present, DPL0, code,
/// readable; 0x92 = present, DPL0, data, writable. Flags 0xA for code (long
/// mode) and 0xC for data (4 KiB granularity, 32-bit default).
const CODE_DESCRIPTOR: u64 = 0x00af_9a00_0000_ffff;
const DATA_DESCRIPTOR: u64 = 0x00cf_9200_0000_ffff;

/// Build the two GDT slots of a 64-bit TSS descriptor (type 0x9, present).
fn tss_descriptor(base: u64) -> [u64; 2] {
    let limit = (size_of::<TaskStateSegment>() - 1) as u64;
    let low = (limit & 0xffff)
        | ((base & 0xffff) << 16)
        | (((base >> 16) & 0xff) << 32)
        | (0x89 << 40) // access: present, DPL0, system, type 9 (available TSS)
        | (((limit >> 16) & 0xf) << 48)
        | (((base >> 24) & 0xff) << 56);
    let high = (base >> 32) & 0xffff_ffff;
    [low, high]
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
