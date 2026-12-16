//! Kernel-owned IDT with stubs for every architectural exception vector.
//!
//! Vectors 0..31 are present. Vector 8 (double fault) uses IST1; every other
//! vector uses the stack that was interrupted. Vectors 32..255 are left not
//! present on purpose: this slice enables no hardware interrupts, so a stray
//! software vector becomes a #GP (or a #DF if the #GP cannot be delivered) and
//! is reported instead of being silently accepted.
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

    isr_no_error 0
    isr_no_error 1
    isr_no_error 2
    isr_no_error 3
    isr_no_error 4
    isr_no_error 5
    isr_no_error 6
    isr_no_error 7
    isr_with_error 8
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
    "#
);

extern "C" {
    /// 32 handler addresses, in vector order.
    static isr_vector_table: [u64; 32];
}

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
                let ist = if vector == 8 {
                    gdt::DOUBLE_FAULT_IST_INDEX
                } else {
                    0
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
    let ok = idtr.base() == expected_base && idtr.limit() == 4095;
    kprintln!(
        "FORGEFRAME: idt installed read-back base=0x{:016x} limit=0x{:x} match={}",
        idtr.base(),
        idtr.limit(),
        if ok { "yes" } else { "no" }
    );
    kprintln!(
        "FORGEFRAME: idt gates vectors 0..31 present (vector 8 uses ist{}), vectors 32..255 absent; interrupt gates clear IF on entry",
        gdt::DOUBLE_FAULT_IST_INDEX
    );
    ok
}
