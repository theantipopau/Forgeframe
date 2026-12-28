//! Kernel-owned IDT with stubs for every architectural exception vector.
//!
//! Vectors 0..31 are present from [`init`]. Vector 8 (double fault) uses IST1
//! and vector 2 (NMI) uses IST2; every other exception vector uses the stack
//! that was interrupted. No IRQ vector uses an IST slot (M1F): an IRQ runs on
//! the stack it interrupted, and reusing an IST entry on nesting would overwrite
//! the interrupted frame. Vectors
//! 32..255 stay absent until Milestone 1D calls [`install_irq_gates`], which
//! adds interrupt gates for the 16 remapped PIC lines (32..47). Any other
//! vector is still absent on purpose: a stray software vector becomes a #GP (or
//! a #DF if the #GP cannot be delivered) and is reported instead of being
//! silently accepted.
//!
//! The IRQ stubs differ from the exception stubs in one essential way: they
//! return. They save every general-purpose register, call the Rust dispatcher,
//! restore the interrupted context, and execute `iretq`. The dispatcher must not
//! panic: a fault inside it runs on a frame the CPU built for an interrupt, and
//! the exception report would describe a context the handler created.
//!
//! The stubs normalise the frame. x86 pushes an error code for vectors 8, 10,
//! 11, 12, 13, 14, 17, 21, 29, and 30 and pushes none for the rest, so every
//! stub that lacks one pushes a zero. In 64-bit mode the CPU also pushes
//! `SS:RSP` unconditionally (SDM Vol 3A, "64-Bit Mode Stack Frame") and aligns
//! the push base down to 16 bytes, so the result is one uniform 56-byte frame:
//!
//! ```text
//! [rsp + 0]  vector        (pushed by the stub)
//! [rsp + 8]  error code    (pushed by the CPU, or zero by the stub)
//! [rsp + 16] RIP           (hardware)
//! [rsp + 24] CS            (hardware)
//! [rsp + 32] RFLAGS        (hardware)
//! [rsp + 40] RSP           (hardware, the interrupted RSP)
//! [rsp + 48] SS            (hardware)
//! ```
//!
//! The stub captures RSP in R10 before any push. That value is the stack
//! pointer the CPU left after building the hardware frame, and it is the value
//! reported as the handler stack. `frame + 40` is the *address* of the saved
//! RSP slot; the interrupted RSP is the value stored there, and for a
//! same-privilege fault the reporter checks `frame + 56 == saved RSP & !15`
//! before it presents it. An IST-delivered fault also has the slot, but the #DF
//! handler does not trust it.

use core::arch::global_asm;
use core::mem::size_of;

use crate::kprintln;

use super::cpu::{self, TablePointer};
use super::gdt::{self, KERNEL_CODE_SELECTOR};

/// One saved interrupt frame, exactly as `irq_common` leaves it at the call to
/// the Rust dispatcher. The CPU frame is at offsets 136..176; the 15 general
/// registers are at offsets 0..120; vector and error code are at 120 and 128.
/// The layout is also reused as the saved user context in each process control
/// block, so the offsets are part of the scheduler ABI.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

const _: () = {
    assert!(size_of::<TrapFrame>() == 176);
    assert!(core::mem::offset_of!(TrapFrame, vector) == 120);
    assert!(core::mem::offset_of!(TrapFrame, rip) == 136);
    assert!(core::mem::offset_of!(TrapFrame, cs) == 144);
    assert!(core::mem::offset_of!(TrapFrame, rflags) == 152);
    assert!(core::mem::offset_of!(TrapFrame, rsp) == 160);
    assert!(core::mem::offset_of!(TrapFrame, ss) == 168);
};

impl TrapFrame {
    pub const EMPTY: Self = Self {
        r15: 0,
        r14: 0,
        r13: 0,
        r12: 0,
        r11: 0,
        r10: 0,
        r9: 0,
        r8: 0,
        rdi: 0,
        rsi: 0,
        rbp: 0,
        rbx: 0,
        rdx: 0,
        rcx: 0,
        rax: 0,
        vector: 0,
        error_code: 0,
        rip: 0,
        cs: 0,
        rflags: 0,
        rsp: 0,
        ss: 0,
    };
}

/// One 16-byte IDT gate.
#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    reserved: u32,
}

const _: () = assert!(size_of::<IdtEntry>() == 16);

impl IdtEntry {
    const fn absent() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            reserved: 0,
        }
    }

    /// A present 64-bit interrupt gate at DPL0. Interrupt gates clear `IF` on
    /// entry, so a handler cannot be interrupted by a maskable interrupt.
    fn interrupt_gate(handler: u64, ist: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector: KERNEL_CODE_SELECTOR,
            ist: ist & 0x7,
            type_attr: 0x8e,
            offset_mid: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            reserved: 0,
        }
    }
}

#[repr(C, align(16))]
struct Idt([IdtEntry; 256]);

static mut IDT: Idt = Idt([IdtEntry::absent(); 256]);

// The exception stubs and the vector table.
//
// `isr_common` never returns: the Rust dispatcher reports and halts (or exits
// through the QEMU test port). The stack is aligned to 16 bytes before the
// call so the System V ABI entry requirement holds even though the interrupted
// stack alignment is unknown.
global_asm!(
    r#"
    .section .text._isr, "ax"

    .macro isr_no_error vector
    .global isr_\vector
    isr_\vector:
        mov r10, rsp
        mov rdx, -1
        push 0
        push \vector
        jmp isr_common
    .endm

    .macro isr_with_error vector
    .global isr_\vector
    isr_\vector:
        mov r10, rsp
        mov rdx, -1
        push \vector
        jmp isr_common
    .endm

    .macro isr_page_fault
    .global isr_14
    isr_14:
        mov r10, rsp
        mov rdx, cr2
        push 14
        jmp isr_common
    .endm

    /* The double-fault stub also captures CR2. A #DF raised while delivering a
     * #PF leaves CR2 at the last page-fault address, which is how an overflow
     * of the kernel stack guard is identified (M1F). */
    .global isr_8
    isr_8:
        mov r10, rsp
        mov rdx, cr2
        push 8
        jmp isr_common

    isr_no_error 0
    isr_no_error 1
    isr_no_error 2
    isr_no_error 3
    isr_no_error 4
    isr_no_error 5
    isr_no_error 6
    isr_no_error 7
    isr_no_error 9
    isr_with_error 10
    isr_with_error 11
    isr_with_error 12
    isr_with_error 13
    isr_page_fault
    isr_no_error 15
    isr_no_error 16
    isr_with_error 17
    isr_no_error 18
    isr_no_error 19
    isr_no_error 20
    isr_with_error 21
    isr_no_error 22
    isr_no_error 23
    isr_no_error 24
    isr_no_error 25
    isr_no_error 26
    isr_no_error 27
    isr_no_error 28
    isr_with_error 29
    isr_with_error 30
    isr_no_error 31

    /* Hardware IRQ stubs: vectors 32..47, the remapped PIC lines. They push a
     * zero error code so the frame matches the exception frame, then save every
     * general-purpose register because this path returns to the interrupted
     * code. `mov rdi, [rsp + 120]` reads the vector after 15 pushes (120 bytes).
     * RSP is 16-byte aligned before the call: the CPU leaves it 8 mod 16 at
     * entry, the two pushes keep it there, and 15 pushes move it to 0 mod 16. */
    .macro irq_stub vector
    .global irq_\vector
    irq_\vector:
        push 0
        push \vector
        jmp irq_common
    .endm

    irq_stub 32
    irq_stub 33
    irq_stub 34
    irq_stub 35
    irq_stub 36
    irq_stub 37
    irq_stub 38
    irq_stub 39
    irq_stub 40
    irq_stub 41
    irq_stub 42
    irq_stub 43
    irq_stub 44
    irq_stub 45
    irq_stub 46
    irq_stub 47

    /* M1E: two APIC vectors. The stubs share irq_common, so the dispatcher
     * still sees the vector number. */
    irq_stub 64
    irq_stub 255

    /* M3B: two IOAPIC device vectors (keyboard IRQ1 and COM1 IRQ4). */
    irq_stub 65
    irq_stub 66
    /* M4B: PS/2 mouse on IOAPIC IRQ12. */
    irq_stub 67
    /* M5A: virtio-blk completion (MSI-X or IOAPIC INTx). */
    irq_stub 68
    /* M5B: virtio-net RX/TX completion (MSI-X or IOAPIC INTx). */
    irq_stub 69
    /* M6: xHCI USB completion (MSI-X, MSI or IOAPIC INTx). */
    irq_stub 70

    irq_common:
        cld
        push rax
        push rcx
        push rdx
        push rbx
        push rbp
        push rsi
        push rdi
        push r8
        push r9
        push r10
        push r11
        push r12
        push r13
        push r14
        push r15
        mov rdi, rsp
        call forgeframe_irq_dispatch
        pop r15
        pop r14
        pop r13
        pop r12
        pop r11
        pop r10
        pop r9
        pop r8
        pop rdi
        pop rsi
        pop rbp
        pop rbx
        pop rdx
        pop rcx
        pop rax
        add rsp, 16        /* drop the vector and the zero error code */
        iretq

    isr_common:
        cld
        mov rdi, rsp        /* uniform frame: vector, error, RIP, CS, RFLAGS */
        mov rsi, r10        /* RSP at handler entry, after the hardware frame */
        and rsp, -16        /* ABI: 16-byte aligned before the call */
        call forgeframe_exception_dispatch
    2:
        cli
        hlt
        jmp 2b

    .section .rodata._isr_table, "a"
    .p2align 3
    .global isr_vector_table
    isr_vector_table:
        .quad isr_0,  isr_1,  isr_2,  isr_3,  isr_4,  isr_5,  isr_6,  isr_7
        .quad isr_8,  isr_9,  isr_10, isr_11, isr_12, isr_13, isr_14, isr_15
        .quad isr_16, isr_17, isr_18, isr_19, isr_20, isr_21, isr_22, isr_23
        .quad isr_24, isr_25, isr_26, isr_27, isr_28, isr_29, isr_30, isr_31

    .section .rodata._irq_table, "a"
    .p2align 3
    .global irq_vector_table
    irq_vector_table:
        .quad irq_32, irq_33, irq_34, irq_35, irq_36, irq_37, irq_38, irq_39
        .quad irq_40, irq_41, irq_42, irq_43, irq_44, irq_45, irq_46, irq_47

    .section .rodata._apic_table, "a"
    .p2align 3
    .global apic_vector_table
    apic_vector_table:
        .quad irq_64, irq_255

    .section .rodata._ioapic_table, "a"
    .p2align 3
    .global ioapic_vector_table
    ioapic_vector_table:
        .quad irq_65, irq_66, irq_67

    .section .rodata._disk_table, "a"
    .p2align 3
    .global disk_vector_table
    disk_vector_table:
        .quad irq_68

    .section .rodata._net_table, "a"
    .p2align 3
    .global net_vector_table
    net_vector_table:
        .quad irq_69

    .section .rodata._usb_table, "a"
    .p2align 3
    .global usb_vector_table
    usb_vector_table:
        .quad irq_70
    "#
);

extern "C" {
    /// 32 handler addresses, in vector order.
    static isr_vector_table: [u64; 32];
    /// 16 IRQ handler addresses, in vector order (32..47).
    #[cfg(feature = "legacy-pic-timer")]
    static irq_vector_table: [u64; 16];
    /// Two APIC handler addresses: vector 64 (tick) and 255 (spurious).
    #[cfg(not(feature = "legacy-pic-timer"))]
    static apic_vector_table: [u64; 2];
    /// Three IOAPIC handler addresses: 65 (keyboard), 66 (COM1), 67 (mouse).
    static ioapic_vector_table: [u64; 3];
    /// One virtio-blk completion handler at vector 68.
    static disk_vector_table: [u64; 1];
    /// One virtio-net completion handler at vector 69.
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
    static net_vector_table: [u64; 1];
    /// One xHCI USB completion handler at vector 70.
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m6-usb-gate-test"))]
    static usb_vector_table: [u64; 1];
}

/// Vector of the M1E periodic tick.
#[cfg(not(feature = "legacy-pic-timer"))]
pub const LAPIC_TICK_VECTOR: usize = 64;
/// Vector the APIC raises for its spurious interrupt.
#[cfg(not(feature = "legacy-pic-timer"))]
pub const LAPIC_SPURIOUS_VECTOR: usize = 255;
/// Documented M3B vector for IOAPIC IRQ1 (PS/2 keyboard).
pub const IOAPIC_KEYBOARD_VECTOR: usize = 65;
/// Documented M3B vector for IOAPIC IRQ4 (COM1 receive).
pub const IOAPIC_COM1_VECTOR: usize = 66;
/// Documented M4B vector for IOAPIC IRQ12 (PS/2 mouse auxiliary port).
pub const IOAPIC_MOUSE_VECTOR: usize = 67;
/// Documented M5A vector for virtio-blk completion (MSI-X or IOAPIC INTx).
pub const DISK_VECTOR: usize = 68;
/// Documented M5B vector for virtio-net RX/TX completion (MSI-X or IOAPIC INTx).
#[allow(dead_code)]
pub const NET_VECTOR: usize = 69;
/// Documented M6 vector for xHCI USB completion (MSI-X, MSI or IOAPIC INTx).
#[allow(dead_code)]
pub const USB_VECTOR: usize = 70;

/// First byte of the kernel IDT.
pub fn idt_base() -> u64 {
    core::ptr::addr_of!(IDT) as u64
}

/// Install the IDT. Returns true when the read-back matches.
///
/// # Safety
/// Must run once at CPL0 with interrupts disabled, after `gdt::init`.
pub unsafe fn init() -> bool {
    // SAFETY: single-threaded boot code owns the static.
    unsafe {
        let idt = core::ptr::addr_of_mut!(IDT);
        for (vector, entry) in (*idt).0.iter_mut().enumerate() {
            *entry = if vector < 32 {
                let handler = isr_vector_table[vector];
                let ist = match vector {
                    2 => gdt::NMI_IST_INDEX,
                    8 => gdt::DOUBLE_FAULT_IST_INDEX,
                    _ => 0,
                };
                IdtEntry::interrupt_gate(handler, ist)
            } else {
                IdtEntry::absent()
            };
        }

        let pointer = TablePointer::new(
            (256 * size_of::<IdtEntry>() - 1) as u16,
            idt as u64,
        );
        cpu::load_idtr(&pointer);
    }

    let idtr = cpu::read_idtr();
    let expected_base = core::ptr::addr_of!(IDT) as u64;
    // Read back the two IST gates from the live IDT: NMI must name IST2 and
    // #DF must name IST1. A wrong slot would run a fault on the wrong stack.
    // SAFETY: the IDT is installed and single-threaded boot owns it; indices 2
    // and 8 are inside its 256 entries.
    let (nmi_ist, df_ist) = unsafe {
        let idt = &*core::ptr::addr_of!(IDT);
        (idt.0[2].ist & 0x7, idt.0[8].ist & 0x7)
    };
    let ist_ok = nmi_ist == gdt::NMI_IST_INDEX && df_ist == gdt::DOUBLE_FAULT_IST_INDEX;
    let ok = idtr.base() == expected_base && idtr.limit() == 4095 && ist_ok;
    kprintln!(
        "FORGEFRAME: idt installed read-back base=0x{:016x} limit=0x{:x} match={}",
        idtr.base(),
        idtr.limit(),
        if ok { "yes" } else { "no" }
    );
    kprintln!(
        "FORGEFRAME: idt ist gates read-back vector=2 ist={} vector=8 ist={} expected=ist{},ist{} match={}",
        nmi_ist,
        df_ist,
        gdt::NMI_IST_INDEX,
        gdt::DOUBLE_FAULT_IST_INDEX,
        if ist_ok { "yes" } else { "no" }
    );
    kprintln!(
        "FORGEFRAME: idt gates vectors 0..31 present (vector 2 uses ist{}, vector 8 uses ist{}), other vectors absent until a milestone installs them (M1D: 32..47, M1E: 64 and 255); interrupt gates clear IF on entry",
        gdt::NMI_IST_INDEX,
        gdt::DOUBLE_FAULT_IST_INDEX
    );
    ok
}

/// Install interrupt gates for vectors 32..47, the remapped PIC lines.
///
/// The IDT address does not change, so `lidt` is not repeated: the CPU reads the
/// table from memory on every interrupt. Each gate is still read back and its
/// handler address compared with the stub table, so a mismatch fails the boot
/// instead of delivering an IRQ to the wrong place.
///
/// # Safety
/// Must run once at CPL0 with interrupts disabled, after [`init`], before any
/// PIC line is unmasked or `sti` executes.
#[cfg(feature = "legacy-pic-timer")]
pub unsafe fn install_irq_gates() -> bool {
    // SAFETY: single-threaded boot code owns the static, and interrupts are
    // disabled, so no other context can read the table while it is rewritten.
    unsafe {
        let idt = core::ptr::addr_of_mut!(IDT);
        for offset in 0..16usize {
            let handler = irq_vector_table[offset];
            (*(*idt).0.as_mut_ptr().add(32 + offset)) = IdtEntry::interrupt_gate(handler, 0);
        }
    }

    let mut present = 0u32;
    let mut matched = 0u32;
    let mut ist_zero = 0u32;
    for offset in 0..16usize {
        // SAFETY: `IDT` has 256 entries and `32 + offset` is below 48.
        let entry = unsafe { &(*core::ptr::addr_of!(IDT)).0[32 + offset] };
        if entry.type_attr & 0x80 != 0 {
            present += 1;
        }
        if entry.ist == 0 {
            ist_zero += 1;
        }
        // SAFETY: reading the handler table the stubs were generated into.
        let handler = unsafe { irq_vector_table[offset] };
        let entry_handler = entry.offset_low as u64
            | ((entry.offset_mid as u64) << 16)
            | ((entry.offset_high as u64) << 32);
        if entry_handler == handler && entry.selector == KERNEL_CODE_SELECTOR {
            matched += 1;
        }
    }

    // Every IRQ gate must have `ist == 0`: no IRQ may run on an IST stack.
    let ok = present == 16 && matched == 16 && ist_zero == 16;
    kprintln!(
        "FORGEFRAME: m1d idt gates vectors=32..47 present={} handler-match={} selector=0x{:04x} ist=0 ist-zero={}/16 base=0x{:016x}",
        present,
        matched,
        KERNEL_CODE_SELECTOR,
        ist_zero,
        idt_base()
    );
    ok
}

/// Install interrupt gates for vectors 64 and 255, the M1E APIC vectors.
///
/// The IDT address does not change, so `lidt` is not repeated. Each gate is
/// read back and its handler compared with the stub table.
///
/// # Safety
/// Must run once at CPL0 with interrupts disabled, after [`init`], before the
/// APIC timer is started or `sti` executes.
#[cfg(not(feature = "legacy-pic-timer"))]
pub unsafe fn install_apic_gates() -> bool {
    let vectors = [LAPIC_TICK_VECTOR, LAPIC_SPURIOUS_VECTOR];
    // SAFETY: single-threaded boot code owns the static, and interrupts are
    // disabled, so no other context can read the table while it is rewritten.
    unsafe {
        let idt = core::ptr::addr_of_mut!(IDT);
        for (index, vector) in vectors.iter().enumerate() {
            (*(*idt).0.as_mut_ptr().add(*vector)) =
                IdtEntry::interrupt_gate(apic_vector_table[index], 0);
        }
    }

    let mut present = 0u32;
    let mut matched = 0u32;
    let mut ist_zero = 0u32;
    for (index, vector) in vectors.iter().enumerate() {
        // SAFETY: `IDT` has 256 entries and both vectors are below 256.
        let entry = unsafe { &(*core::ptr::addr_of!(IDT)).0[*vector] };
        if entry.type_attr & 0x80 != 0 {
            present += 1;
        }
        if entry.ist == 0 {
            ist_zero += 1;
        }
        // SAFETY: reading the handler table the stubs were generated into.
        let handler = unsafe { apic_vector_table[index] };
        let entry_handler = entry.offset_low as u64
            | ((entry.offset_mid as u64) << 16)
            | ((entry.offset_high as u64) << 32);
        if entry_handler == handler && entry.selector == KERNEL_CODE_SELECTOR {
            matched += 1;
        }
    }

    // The APIC vectors are IRQs: neither may run on an IST stack.
    let ok = present == 2 && matched == 2 && ist_zero == 2;
    kprintln!(
        "FORGEFRAME: m1e idt gates vectors=64,255 present={} handler-match={} selector=0x{:04x} ist=0 ist-zero={}/2 base=0x{:016x}",
        present,
        matched,
        KERNEL_CODE_SELECTOR,
        ist_zero,
        idt_base()
    );
    ok
}

/// Install interrupt gates for vectors 65 (keyboard) and 66 (COM1), plus
/// vector 67 (mouse IRQ12) when `include_mouse` is true. The M3B gate and
/// non-desktop boots keep the exact two-vector form.
///
/// # Safety
/// Must run once at CPL0 with interrupts disabled, after [`init`], before the
/// IOAPIC entries are unmasked or `sti` executes.
pub unsafe fn install_ioapic_gates(include_mouse: bool) -> bool {
    let mut vectors = [IOAPIC_KEYBOARD_VECTOR, IOAPIC_COM1_VECTOR, IOAPIC_MOUSE_VECTOR];
    let count = if include_mouse { 3 } else { 2 };
    vectors[0] = IOAPIC_KEYBOARD_VECTOR;
    vectors[1] = IOAPIC_COM1_VECTOR;
    // SAFETY: single-threaded boot code owns the static and interrupts are
    // disabled while the gates are written.
    unsafe {
        let idt = core::ptr::addr_of_mut!(IDT);
        for (index, vector) in vectors.iter().take(count).enumerate() {
            (*(*idt).0.as_mut_ptr().add(*vector)) =
                IdtEntry::interrupt_gate(ioapic_vector_table[index], 0);
        }
    }
    let mut present = 0u32;
    let mut matched = 0u32;
    let mut ist_zero = 0u32;
    for (index, vector) in vectors.iter().take(count).enumerate() {
        // SAFETY: every vector is below 256 and the IDT is installed.
        let entry = unsafe { &(*core::ptr::addr_of!(IDT)).0[*vector] };
        if entry.type_attr & 0x80 != 0 {
            present += 1;
        }
        if entry.ist == 0 {
            ist_zero += 1;
        }
        // SAFETY: reading the generated handler table.
        let handler = unsafe { ioapic_vector_table[index] };
        let entry_handler = entry.offset_low as u64
            | ((entry.offset_mid as u64) << 16)
            | ((entry.offset_high as u64) << 32);
        if entry_handler == handler && entry.selector == KERNEL_CODE_SELECTOR {
            matched += 1;
        }
    }
    let ok = present == count as u32
        && matched == count as u32
        && ist_zero == count as u32;
    if include_mouse {
        kprintln!(
            "FORGEFRAME: m4b idt gates vectors=65,66,67 present={} handler-match={} selector=0x{:04x} ist=0 ist-zero={}/3 base=0x{:016x} verified={}",
            present,
            matched,
            KERNEL_CODE_SELECTOR,
            ist_zero,
            idt_base(),
            if ok { "yes" } else { "no" }
        );
    } else {
        kprintln!(
            "FORGEFRAME: m3b idt gates vectors=65,66 present={} handler-match={} selector=0x{:04x} ist=0 ist-zero={}/2 base=0x{:016x} verified={}",
            present,
            matched,
            KERNEL_CODE_SELECTOR,
            ist_zero,
            idt_base(),
            if ok { "yes" } else { "no" }
        );
    }
    ok
}

/// Install the M5B virtio-net completion gate at vector 69. It is present for
/// every build that compiles the network driver so MSI-X or IOAPIC INTx can be
/// enabled before the timer starts.
///
/// # Safety
/// Must run once at CPL0 with interrupts disabled, after [`init`], before the
/// device interrupt is enabled or `sti` executes.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
pub unsafe fn install_net_gate() -> bool {
    // SAFETY: single-threaded boot code owns the static and interrupts are
    // disabled while the gate is written.
    unsafe {
        let idt = core::ptr::addr_of_mut!(IDT);
        let handler = net_vector_table[0];
        *(*idt).0.as_mut_ptr().add(NET_VECTOR) = IdtEntry::interrupt_gate(handler, 0);
        let entry = &(*idt).0[NET_VECTOR];
        let entry_handler = entry.offset_low as u64
            | ((entry.offset_mid as u64) << 16)
            | ((entry.offset_high as u64) << 32);
        let present = entry.type_attr & 0x80 != 0;
        let matched = entry_handler == handler && entry.selector == KERNEL_CODE_SELECTOR;
        let ok = present && matched && entry.ist == 0;
        kprintln!(
            "FORGEFRAME: m5b idt gate vector={} present={} handler-match={} selector=0x{:04x} ist=0 verified={}",
            NET_VECTOR,
            if present { "yes" } else { "no" },
            if matched { "yes" } else { "no" },
            KERNEL_CODE_SELECTOR,
            if ok { "yes" } else { "no" }
        );
        ok
    }
}

/// Install the M6 xHCI USB completion gate at vector 70.
///
/// # Safety
/// Must run once at CPL0 with interrupts disabled, after [`init`], before the
/// controller interrupt is enabled or `sti` executes.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m6-usb-gate-test"))]
pub unsafe fn install_usb_gate() -> bool {
    // SAFETY: single-threaded boot code owns the static and interrupts are
    // disabled while the gate is written.
    unsafe {
        let idt = core::ptr::addr_of_mut!(IDT);
        let handler = usb_vector_table[0];
        *(*idt).0.as_mut_ptr().add(USB_VECTOR) = IdtEntry::interrupt_gate(handler, 0);
        let entry = &(*idt).0[USB_VECTOR];
        let entry_handler = entry.offset_low as u64
            | ((entry.offset_mid as u64) << 16)
            | ((entry.offset_high as u64) << 32);
        let present = entry.type_attr & 0x80 != 0;
        let matched = entry_handler == handler && entry.selector == KERNEL_CODE_SELECTOR;
        let ok = present && matched && entry.ist == 0;
        kprintln!(
            "FORGEFRAME: m6 idt gate vector={} present={} handler-match={} selector=0x{:04x} ist=0 verified={}",
            USB_VECTOR,
            if present { "yes" } else { "no" },
            if matched { "yes" } else { "no" },
            KERNEL_CODE_SELECTOR,
            if ok { "yes" } else { "no" }
        );
        ok
    }
}

/// Install the M5A virtio-blk completion gate at vector 68. It is present for
/// every M3B+ boot so MSI-X or IOAPIC INTx can be enabled before the timer.
///
/// # Safety
/// Must run once at CPL0 with interrupts disabled, after [`init`], before the
/// device interrupt is enabled or `sti` executes.
pub unsafe fn install_disk_gate() -> bool {
    // SAFETY: single-threaded boot code owns the static and interrupts are
    // disabled while the gate is written.
    unsafe {
        let idt = core::ptr::addr_of_mut!(IDT);
        let handler = disk_vector_table[0];
        *(*idt).0.as_mut_ptr().add(DISK_VECTOR) = IdtEntry::interrupt_gate(handler, 0);
        let entry = &(*idt).0[DISK_VECTOR];
        let entry_handler = entry.offset_low as u64
            | ((entry.offset_mid as u64) << 16)
            | ((entry.offset_high as u64) << 32);
        let present = entry.type_attr & 0x80 != 0;
        let matched = entry_handler == handler && entry.selector == KERNEL_CODE_SELECTOR;
        let ok = present && matched && entry.ist == 0;
        kprintln!(
            "FORGEFRAME: m5a idt gate vector={} present={} handler-match={} selector=0x{:04x} ist=0 verified={}",
            DISK_VECTOR,
            if present { "yes" } else { "no" },
            if matched { "yes" } else { "no" },
            KERNEL_CODE_SELECTOR,
            if ok { "yes" } else { "no" }
        );
        ok
    }
}
