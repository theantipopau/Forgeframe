//! Exception reporting: the only path that runs when the CPU faults.
//!
//! This module is deliberately small and allocation-free. It has no lock, so it
//! cannot deadlock behind a writer that faulted while holding one. Serial
//! polling is bounded by `serial::write_byte`, which drops a byte instead of
//! spinning forever on a wedged UART.
//!
//! # Frame
//!
//! Intel SDM Vol 3A, "64-Bit Mode Stack Frame": in 64-bit mode the processor
//! pushes `SS:RSP` **unconditionally**, with or without a privilege change
//! (legacy mode pushes it only on a CPL change). It also aligns the push base
//! down to 16 bytes, which can leave a gap of up to 15 bytes above the frame.
//! The saved `RSP` is the value before that alignment. The stubs add the vector
//! and, for vectors the CPU does not give an error code, a zero. The result is
//! one uniform 56-byte frame:
//!
//! ```text
//! offset 0   vector      stub
//! offset 8   error code  CPU, or 0 pushed by the stub for vectors without one
//! offset 16  RIP         CPU
//! offset 24  CS          CPU
//! offset 32  RFLAGS      CPU
//! offset 40  RSP         CPU (the interrupted RSP, before alignment)
//! offset 48  SS          CPU
//! ```
//!
//! A vector with an error code makes the CPU push 48 bytes and the stub 8; a
//! vector without one makes the CPU push 40 and the stub 16. Both give 56.
//!
//! # What is hardware-saved and what is derived
//!
//! Every field above is hardware-written except the vector and the synthetic
//! error code, which the stub pushes. The interrupted `RSP` is therefore read
//! from its slot, not reconstructed. The handler stack pointer is captured
//! separately by the stub before it pushes anything, and is reported on its own
//! line: it is the frame base minus the stub's pushes, not the interrupted
//! stack.
//!
//! For a same-privilege fault the report also checks the frame against the
//! documented alignment rule: `frame + 56` must equal `saved RSP & !15`. A
//! mismatch is reported as `frame-check=INCONSISTENT` and the value is not
//! presented as reliable.
//!
//! `CR2` is meaningful for `#PF` and, as the last page-fault address, for `#DF`.
//! Both stubs capture it before anything can overwrite it. Every other vector
//! reports it as "not-read".
//!
//! A double fault runs on IST1 and NMI runs on IST2. The CPU still saves an
//! `RSP` slot for `#DF`, but the frame describes the second delivery attempt,
//! so the handler reports the interrupted RSP as unavailable and labels the
//! saved value untrusted. The report is labelled "kernel stack overflow" only
//! when **both** conditions hold: `CR2` lies inside the M1F kernel-stack guard
//! page, and the saved RSP lies inside
//! `guard-base .. stack-base + 64 bytes`. `CR2` alone can hold a stale address
//! from an earlier unrelated page fault, so each condition is reported on its
//! own and neither one alone earns the label.

use crate::arch::x86_64::{gdt, stack};
#[cfg(not(feature = "qemu-test-exit"))]
use crate::arch::x86_64::halt_forever;
#[cfg(feature = "qemu-test-exit")]
use crate::arch::x86_64::{qemu_test_exit, QEMU_EXCEPTION_EXIT_CODE};
use crate::kprintln;

/// One exception frame, as the stub leaves it.
#[repr(C)]
pub struct ExceptionFrame {
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    /// Interrupted RSP, saved by the CPU before it aligns the push base.
    pub rsp: u64,
    /// SS at the time of the fault.
    pub ss: u64,
}

const _: () = {
    assert!(core::mem::size_of::<ExceptionFrame>() == 56);
};

/// Sentinel the stubs put in RDX when the vector does not capture `CR2`.
const CR2_NOT_CAPTURED: u64 = u64::MAX;

/// Rust side of every exception stub. Called from `isr_common` in `idt.rs`.
///
/// # Safety
/// Called only from the assembly stub, with `frame` pointing at the 56-byte
/// frame described above, `handler_stack` holding the RSP the stub saw on
/// entry, and `cr2_capture` holding either the early `CR2` read or
/// [`CR2_NOT_CAPTURED`].
#[no_mangle]
pub extern "C" fn forgeframe_exception_dispatch(
    frame: *const ExceptionFrame,
    handler_stack: u64,
    cr2_capture: u64,
) -> ! {
    // M1G: an exception context must never allocate; the heap refuses it.
    crate::heap::enter_interrupt_context();
    // SAFETY: the stub built this frame on the current stack and has not
    // returned; the pointer is 8-byte aligned because the CPU pushes 8-byte
    // values. The frame is never written here.
    let frame = unsafe { &*frame };
    // M2A fault containment: a fault whose saved CS is ring 3 kills only the
    // current user process. The handler prints the fault, returns to the saved
    // kernel continuation, and the kernel tears down that process. Ring-0
    // faults keep the existing diagnostic halt path below.
    if frame.cs & 3 == 3 {
        crate::process::handle_user_fault(frame, cr2_capture);
    }
    let vector = frame.vector;
    let name = vector_name(vector);
    let is_page_fault = vector == 14;
    let is_double_fault = vector == 8;

    kprintln!();
    kprintln!(
        "FORGEFRAME: EXCEPTION! name={} vector={} error=0x{:016x}",
        name,
        vector,
        frame.error_code
    );

    let frame_address = frame as *const ExceptionFrame as u64;
    kprintln!(
        "FORGEFRAME: EXCEPTION rip=0x{:016x} cs=0x{:04x} rflags=0x{:016x}",
        frame.rip,
        frame.cs & 0xffff,
        frame.rflags
    );
    kprintln!(
        "FORGEFRAME: EXCEPTION frame=0x{:016x} saved-ss=0x{:04x} label=exception-frame (uniform 56-byte frame on the handler stack)",
        frame_address,
        frame.ss & 0xffff
    );

    // Handler stack, captured by the stub before it pushed the vector. Distinct
    // from the interrupted stack.
    let in_df_ist = gdt::ist_contains(handler_stack);
    let in_nmi_ist = gdt::nmi_contains(handler_stack);
    let in_ist = in_df_ist || in_nmi_ist;
    kprintln!(
        "FORGEFRAME: EXCEPTION handler_stack=0x{:016x} label=handler-entry-stack region={}",
        handler_stack,
        if in_ist { "ist-stack" } else { "other-stack" }
    );
    kprintln!(
        "FORGEFRAME: EXCEPTION ist=0x{:016x}..0x{:016x} contains_handler_stack={}",
        gdt::ist_base(),
        gdt::ist_top(),
        yes_no(in_df_ist)
    );
    kprintln!(
        "FORGEFRAME: EXCEPTION nmi-ist=0x{:016x}..0x{:016x} contains_handler_stack={}",
        gdt::nmi_base(),
        gdt::nmi_top(),
        yes_no(in_nmi_ist)
    );
    kprintln!(
        "FORGEFRAME: EXCEPTION kernel-stack=0x{:016x}..0x{:016x} guard=0x{:016x}..0x{:016x} contains_handler_stack={}",
        stack::KERNEL_STACK_BASE,
        stack::KERNEL_STACK_TOP,
        stack::KERNEL_STACK_GUARD_START,
        stack::KERNEL_STACK_GUARD_END,
        yes_no(stack::contains(handler_stack))
    );

    // The CPU pushes SS:RSP unconditionally in 64-bit mode, and aligns the push
    // base down to 16 bytes. `frame + 56` is that aligned base, so a
    // same-privilege frame must satisfy `frame + 56 == saved RSP & !15`.
    let saved_rsp = frame.rsp;
    let same_privilege = frame.cs & 3 == 0;
    let frame_check_ok = frame_address + 56 == (saved_rsp & !0xf);

    let interrupted_rsp = if is_double_fault || in_ist {
        None
    } else if same_privilege && !frame_check_ok {
        None
    } else {
        Some(saved_rsp)
    };

    match interrupted_rsp {
        Some(value) if same_privilege => kprintln!(
            "FORGEFRAME: EXCEPTION interrupted_rsp=0x{:016x} source=saved-rsp-slot (64-bit mode pushes SS:RSP unconditionally) frame-check=consistent",
            value
        ),
        Some(value) => kprintln!(
            "FORGEFRAME: EXCEPTION interrupted_rsp=0x{:016x} source=saved-rsp-slot (privilege change saved the interrupted stack pointer)",
            value
        ),
        None if is_double_fault || in_ist => kprintln!(
            "FORGEFRAME: EXCEPTION interrupted_rsp=unavailable reason=stack-switch (frame+40 holds the saved RSP 0x{:016x}, but a double fault frame is not trusted)",
            saved_rsp
        ),
        None => kprintln!(
            "FORGEFRAME: EXCEPTION interrupted_rsp=unavailable reason=frame-inconsistent (frame+56=0x{:016x} but saved RSP 0x{:016x} aligns to 0x{:016x})",
            frame_address + 56,
            saved_rsp,
            saved_rsp & !0xf
        ),
    };

    // Test-only: compare the value read from the saved slot with the RSP the
    // fault site recorded in memory immediately before its deliberate fault.
    #[cfg(feature = "m1a-rsp-test")]
    if let Some(reported) = interrupted_rsp {
        crate::exception_tests::check_recorded_rsp(reported);
    }

    if is_double_fault {
        kprintln!(
            "FORGEFRAME: EXCEPTION ist-switch={} (vector 8 must run on the dedicated stack)",
            if in_ist { "observed" } else { "NOT-OBSERVED" }
        );
        kprintln!(
            "FORGEFRAME: EXCEPTION df-frame=saved-cpu-frame-untrusted (a double fault may not name the original fault)"
        );
    }

    if is_page_fault {
        if cr2_capture == CR2_NOT_CAPTURED {
            kprintln!("FORGEFRAME: EXCEPTION cr2=unavailable reason=stub-did-not-capture");
        } else {
            kprintln!(
                "FORGEFRAME: EXCEPTION cr2=0x{:016x} meaning=faulting-virtual-address captured=at-stub-entry",
                cr2_capture
            );
        }
        kprintln!(
            "FORGEFRAME: EXCEPTION pf-error present={} write={} user={} reserved={} fetch={} pkey={} shadow-stack={}",
            bit(frame.error_code, 0),
            bit(frame.error_code, 1),
            bit(frame.error_code, 2),
            bit(frame.error_code, 3),
            bit(frame.error_code, 4),
            bit(frame.error_code, 5),
            bit(frame.error_code, 6)
        );
    } else if is_double_fault {
        if cr2_capture == CR2_NOT_CAPTURED {
            kprintln!("FORGEFRAME: EXCEPTION cr2=unavailable reason=stub-did-not-capture");
        } else {
            kprintln!(
                "FORGEFRAME: EXCEPTION cr2=0x{:016x} meaning=last-page-fault captured=at-stub-entry",
                cr2_capture
            );
        }
        // A push into the unmapped kernel-stack guard faults once; delivering
        // that #PF on the same stack faults again and escalates to #DF. CR2
        // then holds the guard address, but CR2 can also be stale from an
        // earlier unrelated #PF, so the label requires both: CR2 inside the
        // guard AND the saved RSP inside guard-base .. stack-base + 64.
        let cr2_in_guard = cr2_capture != CR2_NOT_CAPTURED && stack::guard_contains(cr2_capture);
        let saved_rsp_in_overflow_range = stack::overflow_rsp_contains(saved_rsp);
        let overflow = cr2_in_guard && saved_rsp_in_overflow_range;
        kprintln!(
            "FORGEFRAME: EXCEPTION kernel-stack-overflow={} guard=0x{:016x}..0x{:016x} cr2-in-guard={} saved-rsp-in-overflow-range={} overflow-rsp-range=0x{:016x}..0x{:016x}",
            yes_no(overflow),
            stack::KERNEL_STACK_GUARD_START,
            stack::KERNEL_STACK_GUARD_END,
            yes_no(cr2_in_guard),
            yes_no(saved_rsp_in_overflow_range),
            stack::KERNEL_STACK_GUARD_START,
            stack::OVERFLOW_RSP_END
        );
        if overflow {
            kprintln!(
                "FORGEFRAME: EXCEPTION label=\"kernel stack overflow\" fault-address=0x{:016x} address-in-guard=yes stack=0x{:016x}..0x{:016x}",
                cr2_capture,
                stack::KERNEL_STACK_BASE,
                stack::KERNEL_STACK_TOP
            );
        }
    } else {
        kprintln!(
            "FORGEFRAME: EXCEPTION cr2=not-read reason=vector-{}-has-no-cr2-meaning",
            vector
        );
    }

    kprintln!("FORGEFRAME: EXCEPTION handler-complete");
    finish()
}

/// Leave the fault path. A test image stops the VM on a dedicated status; a
/// hardware image clears `IF` and halts. Interrupt gates already cleared `IF`
/// on entry, so `cli` in `halt_forever` only makes that explicit after M1D.
#[cfg(feature = "qemu-test-exit")]
fn finish() -> ! {
    kprintln!(
        "FORGEFRAME: EXCEPTION exit via port 0x{:x} (test image, code 0x{:x})",
        0xf4,
        QEMU_EXCEPTION_EXIT_CODE
    );
    // SAFETY: this image was built with the QEMU test exit device; it is not a
    // hardware image.
    unsafe { qemu_test_exit(QEMU_EXCEPTION_EXIT_CODE) }
}

#[cfg(not(feature = "qemu-test-exit"))]
fn finish() -> ! {
    kprintln!("FORGEFRAME: EXCEPTION halt (IF cleared, CPU stopped)");
    halt_forever()
}

pub fn vector_name(vector: u64) -> &'static str {
    match vector {
        0 => "divide-error",
        1 => "debug",
        2 => "nmi",
        3 => "breakpoint",
        4 => "overflow",
        5 => "bound-range",
        6 => "invalid-opcode",
        7 => "device-not-available",
        8 => "double-fault",
        10 => "invalid-tss",
        11 => "segment-not-present",
        12 => "stack-segment",
        13 => "general-protection",
        14 => "page-fault",
        16 => "x87-float",
        17 => "alignment-check",
        18 => "machine-check",
        19 => "simd-float",
        20 => "virtualisation",
        21 => "control-protection",
        28 => "hypervisor-injection",
        29 => "vmm-communication",
        30 => "security",
        _ => "reserved",
    }
}

fn bit(value: u64, index: u32) -> u8 {
    ((value >> index) & 1) as u8
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
