//! Kernel-owned GDT, TSS, and the dedicated IST stacks.
//!
//! Milestone 0 ran on the GDT that Limine installs. The bootloader's GDT has no
//! task-state segment, so a double fault could not use an IST stack. This module
//! replaces the GDT with one this kernel owns and adds a 64-bit TSS whose IST1
//! entry points at a dedicated 16 KiB double-fault stack and whose IST2 entry
//! points at a dedicated 16 KiB NMI stack (M1F).
//!
//! Only vector 8 and vector 2 use an IST slot. No IRQ vector does: an IRQ runs
//! on the stack it interrupted, and putting it on an IST would overwrite the
//! interrupted frame if a second IRQ nested on the same IST entry. `rsp0` is
//! still unused because there is no CPL3 yet.
//!
//! Layout (index, selector, purpose):
//!
//! | index | selector | descriptor                        |
//! |-------|----------|-----------------------------------|
//! | 0     | 0x00     | null                              |
//! | 1     | 0x08     | kernel code, 64-bit, DPL0         |
//! | 2     | 0x10     | kernel data, DPL0                 |
//! | 3     | 0x18     | user data, DPL3                   |
//! | 4     | 0x20     | user code, 64-bit, DPL3           |
//! | 5..6  | 0x28     | 64-bit TSS (takes two descriptors) |
//!
//! M2A adds the user descriptors in the order SYSRET requires: user data
//! directly before user code, so `IA32_STAR[63:48] = 0x10` makes SYSRET load
//! SS = 0x18|3 and CS = 0x20|3. The TSS `rsp0` is set to the current process
//! kernel stack top before entering ring 3 and cleared during teardown.
//!
//! Each IST stack lives in its own page-aligned linker region: `.ist_stack` and
//! `.nmi_stack` are 16 KiB each, base and top are 4 KiB aligned, and the page
//! directly below each one is a linker-reserved hole (`__ist_guard_start` and
//! `__nmi_guard_start`). No other object may be placed there. Milestone 1A ran
//! on Limine's tables, so a guard was only a reserved range until M1C mapped the
//! page tables and left it unmapped; M1F adds the second stack and guard.

use core::arch::asm;
use core::mem::size_of;

use crate::kprintln;

use super::cpu::{self, TablePointer};
use super::paging;

pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
pub const KERNEL_DATA_SELECTOR: u16 = 0x10;
pub const USER_DATA_SELECTOR: u16 = 0x18;
pub const USER_CODE_SELECTOR: u16 = 0x20;
pub const TSS_SELECTOR: u16 = 0x28;

/// IST slot used by vector 8 (double fault). IST1 is index 1; the TSS stores it
/// at `ist[0]`.
pub const DOUBLE_FAULT_IST_INDEX: u8 = 1;

/// IST slot used by vector 2 (NMI). IST2 is index 2; the TSS stores it at
/// `ist[1]`. NMI gets its own stack so a nested NMI cannot overwrite a #DF
/// frame, and a #DF caused by a bad NMI stack cannot loop on the same stack.
pub const NMI_IST_INDEX: u8 = 2;

const GDT_ENTRY_COUNT: usize = 7;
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

/// One IST stack. Page aligned at both ends, in its own input section so the
/// linker cannot share its pages with another object.
#[repr(C, align(4096))]
struct IstStack([u8; IST_STACK_SIZE]);

#[link_section = ".ist_stack"]
static mut IST_STACK: IstStack = IstStack([0; IST_STACK_SIZE]);

/// The NMI stack. Separate from the double-fault stack, with its own guard.
#[link_section = ".nmi_stack"]
static mut NMI_STACK: IstStack = IstStack([0; IST_STACK_SIZE]);

// Provided by `linker.ld`. Each guard is one page with no input section.
extern "C" {
    static __ist_guard_start: u8;
    static __ist_stack_start: u8;
    static __ist_stack_end: u8;
    static __nmi_guard_start: u8;
    static __nmi_stack_start: u8;
    static __nmi_stack_end: u8;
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

/// First byte of the dedicated NMI stack.
pub fn nmi_base() -> u64 {
    core::ptr::addr_of!(NMI_STACK) as u64
}

/// One past the last byte of the dedicated NMI stack.
pub fn nmi_top() -> u64 {
    nmi_base() + IST_STACK_SIZE as u64
}

/// First byte of the unmapped guard page directly below the NMI stack.
pub fn nmi_guard_start() -> u64 {
    core::ptr::addr_of!(__nmi_guard_start) as u64
}

/// True when `stack_pointer` lies inside the dedicated NMI stack.
pub fn nmi_contains(stack_pointer: u64) -> bool {
    stack_pointer >= nmi_base() && stack_pointer < nmi_top()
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

/// The same layout check for the NMI stack and its guard page.
pub fn nmi_layout_ok() -> bool {
    let (stack_start, stack_end) = (
        core::ptr::addr_of!(__nmi_stack_start) as u64,
        core::ptr::addr_of!(__nmi_stack_end) as u64,
    );
    let base = core::hint::black_box(nmi_base());
    let top = core::hint::black_box(nmi_top());
    let guard = core::hint::black_box(nmi_guard_start());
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
        (*tss).ist[(NMI_IST_INDEX - 1) as usize] = nmi_top();

        let gdt = core::ptr::addr_of_mut!(GDT);
        (*gdt)[0] = 0;
        (*gdt)[1] = CODE_DESCRIPTOR;
        (*gdt)[2] = DATA_DESCRIPTOR;
        (*gdt)[3] = USER_DATA_DESCRIPTOR;
        (*gdt)[4] = USER_CODE_DESCRIPTOR;
        let [tss_low, tss_high] = tss_descriptor(tss as u64);
        (*gdt)[5] = tss_low;
        (*gdt)[6] = tss_high;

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

/// Corroborate both IST stacks with a read-only walk of the active page tables.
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
    let nmi_base_map = paging::probe(nmi_base(), hhdm);
    let nmi_top_map = paging::probe(nmi_top() - 1, hhdm);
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
    kprintln!(
        "FORGEFRAME: nmi stack page-tables base=0x{:016x} walked={} mapped={} writable={} nx={} top-walked={} top-mapped={}",
        nmi_base(),
        yes_no(nmi_base_map.walked),
        yes_no(nmi_base_map.mapped),
        yes_no(nmi_base_map.writable),
        yes_no(nmi_base_map.no_execute),
        yes_no(nmi_top_map.walked),
        yes_no(nmi_top_map.mapped)
    );
    if !base.walked || !top.walked || !nmi_base_map.walked || !nmi_top_map.walked {
        kprintln!(
            "FORGEFRAME: ist stacks page-tables not corroborated (no direct map or non-canonical address); the write probes above are the evidence"
        );
        return true;
    }
    let agrees = base.mapped
        && base.writable
        && top.mapped
        && top.writable
        && nmi_base_map.mapped
        && nmi_base_map.writable
        && nmi_top_map.mapped
        && nmi_top_map.writable;
    if !agrees {
        kprintln!(
            "FORGEFRAME: ist stacks page-tables CONTRADICT the write probes; the walker is not trustworthy for fault targets"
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
    let gdt_ok = gdtr.base() == gdt_expected && gdtr.limit() == 55;
    kprintln!(
        "FORGEFRAME: gdt installed ({} descriptors) read-back base=0x{:016x} limit=0x{:x} match={}",
        GDT_ENTRY_COUNT,
        gdtr.base(),
        gdtr.limit(),
        yes_no(gdt_ok)
    );

    let tr = cpu::read_task_register();
    // Read the two IST pointers back from the TSS the CPU is using, not just
    // from the link-time constants they were built from.
    // SAFETY: single-threaded boot owns the TSS; the fields are 4-byte aligned
    // within the packed structure and only read here.
    let (tss_ist1, tss_ist2) = unsafe {
        let tss = &*core::ptr::addr_of!(TSS);
        (tss.ist[0], tss.ist[1])
    };
    let tss_ok = tr == TSS_SELECTOR
        && tss_ist1 == ist_top()
        && tss_ist2 == nmi_top()
        && tss_ist1 != tss_ist2;
    kprintln!(
        "FORGEFRAME: tss installed task-register=0x{:04x} expected=0x{:04x} match={} rsp0=0 (set per process in M2A) ist1=0x{:016x} ist2=0x{:016x} read-back={}",
        tr,
        TSS_SELECTOR,
        yes_no(tr == TSS_SELECTOR),
        tss_ist1,
        tss_ist2,
        yes_no(tss_ok)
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

    let nmi_ok = nmi_layout_ok();
    kprintln!(
        "FORGEFRAME: nmi ist stack base=0x{:016x} top=0x{:016x} bytes={} aligned4096={} guard=0x{:016x} guard-bytes=4096 layout={} vector=2",
        nmi_base(),
        nmi_top(),
        IST_STACK_SIZE,
        yes_no(nmi_base() % 4096 == 0 && nmi_top() % 4096 == 0),
        nmi_guard_start(),
        if nmi_ok { "ok" } else { "BAD" }
    );

    let write_ok = probe_stack_write(ist_base());
    let nmi_write_ok = probe_stack_write(nmi_base());
    kprintln!(
        "FORGEFRAME: ist stack probe write-read-back={} nmi-probe={}",
        if write_ok { "ok" } else { "FAILED" },
        if nmi_write_ok { "ok" } else { "FAILED" }
    );

    gdt_ok
        && tss_ok
        && ist_top() % 16 == 0
        && layout_ok
        && nmi_ok
        && write_ok
        && nmi_write_ok
}

/// Write a pattern to the first and last 8 bytes of one IST stack and read it
/// back. This proves the active mappings cover the stack with write access; it
/// is not a check of its guard page. M1C maps both stacks and leaves both
/// guards unmapped, and verifies that through the new root.
fn probe_stack_write(base: u64) -> bool {
    let low = base as *mut u64;
    let high = (base + IST_STACK_SIZE as u64 - 8) as *mut u64;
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

// The two normal kernel descriptors. Bits: access 0x9A = present, DPL0, code,
// readable; 0x92 = present, DPL0, data, writable. Flags 0xA for code (long
// mode) and 0xC for data (4 KiB granularity, 32-bit default).
const CODE_DESCRIPTOR: u64 = 0x00af_9a00_0000_ffff;
const DATA_DESCRIPTOR: u64 = 0x00cf_9200_0000_ffff;

// User descriptors: access 0xFA = present, DPL3, code, readable; 0xF2 =
// present, DPL3, data, writable. Same flags as the kernel descriptors.
const USER_CODE_DESCRIPTOR: u64 = 0x00af_fa00_0000_ffff;
const USER_DATA_DESCRIPTOR: u64 = 0x00cf_f200_0000_ffff;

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

/// Set the TSS ring-0 stack pointer used when ring 3 traps into the kernel.
pub fn set_rsp0(value: u64) {
    // SAFETY: single core, CPL0. `rsp0` is at offset 4 in the packed TSS; an
    // unaligned write keeps the architecture-defined layout.
    unsafe {
        let pointer = (tss_base() + core::mem::offset_of!(TaskStateSegment, rsp0) as u64) as *mut u64;
        core::ptr::write_unaligned(pointer, value);
    }
}

/// Read back the TSS ring-0 stack pointer.
pub fn rsp0() -> u64 {
    // SAFETY: as `set_rsp0`; single-core read of the live TSS field.
    unsafe {
        let pointer = (tss_base() + core::mem::offset_of!(TaskStateSegment, rsp0) as u64) as *const u64;
        core::ptr::read_unaligned(pointer)
    }
}
