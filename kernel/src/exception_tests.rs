//! Milestone 1A exception-delivery tests. Compiled only into dedicated test
//! images (features `m1a-pf-test`, `m1a-gp-test`, `m1a-df-test`).
//!
//! Each test runs after the normal boot path has printed `BOOT COMPLETE`, so the
//! same image proves that the M0 boot still works before it faults. Every test
//! prints what it is about to do, then causes a real CPU fault. Nothing here
//! calls a handler directly or uses a software interrupt as a substitute.
//!
//! The QEMU port write at the end of a test is compiled only because these
//! features enable `qemu-test-exit`; the real kernel never writes the port.

#[cfg(feature = "m1a-df-test")]
use core::arch::asm;

#[cfg(any(
    feature = "m1a-pf-test",
    feature = "m1a-gp-test",
    feature = "m1a-df-test"
))]
use crate::arch::x86_64::{qemu_test_exit, QEMU_EXCEPTION_EXIT_CODE};
#[cfg(any(feature = "m1a-pf-test", feature = "m1a-df-test"))]
use crate::arch::x86_64::{gdt, paging};
use crate::kprintln;
#[cfg(any(feature = "m1a-pf-test", feature = "m1a-df-test"))]
use crate::limine;

/// Linear addresses that are canonical, in the lower half, and far above any
/// plausible identity map. They are not assumed unmapped: the page-table walk
/// must report `walked && !mapped` before one is used.
#[cfg(any(feature = "m1a-pf-test", feature = "m1a-df-test"))]
const UNMAPPED_CANDIDATES: [u64; 3] = [
    0x0000_7f00_0000_0000,
    0x0000_7e00_0000_0000,
    0x0000_7d00_0000_0000,
];

/// Selector index 5. The kernel GDT has five entries (bytes 0..39), so this
/// selector is outside the limit and a load of it raises #GP(0x28).
#[cfg(feature = "m1a-gp-test")]
const OUT_OF_RANGE_SELECTOR: u16 = 0x28;

// The two fault sites are real assembly functions so they have real symbols and
// exact addresses. Each contains the faulting instruction and a `ret` that is
// reachable only if the instruction did not fault, which is how the test tells
// "the CPU faulted" from "the premise was wrong".
core::arch::global_asm!(
    r#"
    .section .text._m1a, "ax"

    .global forgeframe_pf_fault_site
forgeframe_pf_fault_site:
    mov al, byte ptr [rdi]
    ret

    .global forgeframe_gp_fault_site
forgeframe_gp_fault_site:
    mov ax, 0x28
    mov ds, ax
    ret
    "#
);

extern "C" {
    /// Reads one byte from `target`. Raises #PF when the address is unmapped.
    #[cfg(feature = "m1a-pf-test")]
    fn forgeframe_pf_fault_site(target: *const u8);
    /// Loads DS with selector 0x28. Raises #GP(0x28) outside the GDT limit.
    #[cfg(feature = "m1a-gp-test")]
    fn forgeframe_gp_fault_site();
    /// Sets RSP, records it, and raises #UD with no stack adjustment between.
    #[cfg(feature = "m1a-rsp-test")]
    fn forgeframe_rsp_fault_site(rsp: u64, record: *mut u64) -> !;
}

// ---------------------------------------------------------------------------
// Saved-RSP regression (feature `m1a-rsp-test`).
//
// The fault runs on a valid static test stack, at an RSP that is deliberately
// 8 mod 16 rather than 16-byte aligned, so a reconstruction that rounds or
// assumes ABI alignment gives a different answer. The stub sets RSP and copies
// it to memory with no call and no stack adjustment in between, then faults
// with `ud2`, which pushes no error code. That exercises the stub's synthetic
// zero and the 16 bytes the stub pushes to reach the 56-byte uniform frame, not
// just the error-code path.
// ---------------------------------------------------------------------------

#[cfg(feature = "m1a-rsp-test")]
#[repr(C, align(16))]
struct TestStack([u8; 16 * 1024]);

#[cfg(feature = "m1a-rsp-test")]
static mut TEST_STACK: TestStack = TestStack([0; 16 * 1024]);

/// Exact RSP the fault site observed, written immediately before the fault.
#[cfg(feature = "m1a-rsp-test")]
static mut RECORDED_RSP: u64 = 0;

#[cfg(feature = "m1a-rsp-test")]
core::arch::global_asm!(
    r#"
    .section .text._m1a, "ax"
    .global forgeframe_rsp_fault_site
forgeframe_rsp_fault_site:
    mov rsp, rdi        /* rdi = chosen test-stack RSP */
    mov [rsi], rsp      /* record the exact pre-fault RSP */
    ud2                 /* fault with no intervening call or adjustment */
1:
    cli
    hlt
    jmp 1b
    "#
);

/// Saved-RSP regression: fault at a known, non-16-byte-aligned RSP.
#[cfg(feature = "m1a-rsp-test")]
#[inline(never)]
pub fn saved_rsp() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1A saved-RSP regression");
    let base = core::ptr::addr_of!(TEST_STACK) as u64;
    let top = base + 16 * 1024;
    // 56 = 48 + 8: the top is 16-byte aligned, so this RSP is 8 mod 16. The
    // CPU will align the push base down to `top - 64` and record this value.
    let expected = top - 56;
    kprintln!(
        "FORGEFRAME: m1a rsp test-stack=0x{:016x}..0x{:016x} expected=0x{:016x} aligned16={}",
        base,
        top,
        expected,
        yes_no(expected % 16 == 0)
    );
    kprintln!(
        "FORGEFRAME: m1a rsp expect vector=6 name=invalid-opcode error=0x0 interrupted_rsp=0x{:016x}",
        expected
    );
    kprintln!(
        "FORGEFRAME: m1a rsp fault-site=0x{:016x}",
        forgeframe_rsp_fault_site as *const () as usize as u64
    );

    // SAFETY: this is a deliberate #UD in a dedicated test image. `expected` is
    // inside the static test stack, and the stub records it before the fault.
    unsafe { forgeframe_rsp_fault_site(expected, core::ptr::addr_of_mut!(RECORDED_RSP)) }
}

/// Compare the handler's computed value with the value recorded at the fault
/// site. Called only from the exception reporter in the `m1a-rsp-test` image.
#[cfg(feature = "m1a-rsp-test")]
pub fn check_recorded_rsp(reported: u64) {
    // SAFETY: the stub wrote this static with a volatile store before the fault;
    // it is only read here.
    let recorded = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RECORDED_RSP)) };
    kprintln!(
        "FORGEFRAME: EXCEPTION rsp-regression recorded=0x{:016x} reported=0x{:016x} match={}",
        recorded,
        reported,
        yes_no(recorded == reported)
    );
}

/// Page-fault test: read a canonical address that the page tables do not map.
#[cfg(feature = "m1a-pf-test")]
#[inline(never)]
pub fn page_fault() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1A page-fault test");
    let target = choose_unmapped("pf");
    let site = forgeframe_pf_fault_site as *const () as usize as u64;
    kprintln!(
        "FORGEFRAME: m1a pf target=0x{:016x} walk=not-present fault-site=0x{:016x}",
        target,
        site
    );
    kprintln!(
        "FORGEFRAME: m1a pf expect name=page-fault vector=14 error=0x0000000000000000 cr2=0x{:016x}",
        target
    );

    // SAFETY: this is a deliberate read of an address the page-table walk
    // reported unmapped, in a dedicated test image. If the read does not fault,
    // the function returns and the test reports NOT VERIFIED.
    unsafe { forgeframe_pf_fault_site(target as *const u8) };
    not_verified("page-fault", "the target read did not fault")
}

/// General-protection test: load DS with a selector outside the GDT limit.
///
/// Intel documents #GP with the selector index as the error code for a segment
/// load that fails the limit check, so the expected values are exact and the
/// test also proves that this kernel's GDT (not the bootloader's) is active.
#[cfg(feature = "m1a-gp-test")]
#[inline(never)]
pub fn general_protection() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1A general-protection test");
    let site = forgeframe_gp_fault_site as *const () as usize as u64;
    kprintln!(
        "FORGEFRAME: m1a gp condition=load-ds-with-selector-outside-gdt-limit selector=0x{:04x} fault-site=0x{:016x}",
        OUT_OF_RANGE_SELECTOR,
        site
    );
    kprintln!(
        "FORGEFRAME: m1a gp expect name=general-protection vector=13 error=0x{:016x}",
        OUT_OF_RANGE_SELECTOR as u64
    );

    // SAFETY: `mov ds` with an out-of-range selector raises #GP(selector)
    // before any memory is written. If it does not fault, the function returns
    // and the test reports NOT VERIFIED.
    unsafe { forgeframe_gp_fault_site() };
    not_verified("general-protection", "the selector load did not fault")
}

/// Double-fault test: move RSP to an address the page tables do not map, then
/// raise #UD.
///
/// The CPU cannot push the #UD frame onto the bad stack, and it cannot push the
/// page-fault frame either, so delivery escalates to #DF, which switches to
/// IST1. This is the classic stack-overflow path; it is controlled because the
/// bad address is verified unmapped first, and it is only compiled into the
/// dedicated test image.
#[cfg(feature = "m1a-df-test")]
#[inline(never)]
pub fn double_fault() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1A double-fault test");
    let bad_stack = choose_unmapped("df");
    kprintln!(
        "FORGEFRAME: m1a df scenario=ud2-with-rsp-on-verified-unmapped-page bad-rsp=0x{:016x} walk=not-present",
        bad_stack
    );
    kprintln!(
        "FORGEFRAME: m1a df expect name=double-fault vector=8 error=0x0000000000000000 region=ist-stack interrupted_rsp=unavailable"
    );

    // SAFETY: RSP is replaced with an address the walk reported unmapped, so the
    // next exception cannot be delivered on it. `noreturn` is honest: delivery
    // cannot come back to this code, and a double fault that is not delivered
    // becomes a triple fault and a VM reset, which the harness rejects.
    unsafe {
        asm!(
            "mov rsp, {bad_stack}",
            "ud2",
            bad_stack = in(reg) bad_stack,
            options(noreturn),
        );
    }
}

/// Pick an address that the active page tables provably do not map.
///
/// The walker is checked against a known-mapped, known-writable object (the IST
/// stack) before any candidate is trusted. If that self-check fails, or the
/// direct map is unavailable, or no candidate is unmapped, the test refuses to
/// run and reports NOT VERIFIED instead of reporting a pass.
#[cfg(any(feature = "m1a-pf-test", feature = "m1a-df-test"))]
fn choose_unmapped(kind: &str) -> u64 {
    let hhdm = limine::hhdm_offset();
    if hhdm.is_none() {
        not_verified(kind, "no direct map, so the page-table walk cannot run");
    }

    let ist_probe = paging::probe(gdt::ist_top() - 1, hhdm);
    if !(ist_probe.walked && ist_probe.mapped && ist_probe.writable) {
        not_verified(
            kind,
            "page-table walker does not see the IST stack as present and writable",
        );
    }
    kprintln!(
        "FORGEFRAME: m1a {} walker-self-check=pass address=0x{:016x} present+writable",
        kind,
        gdt::ist_top() - 1
    );

    for candidate in UNMAPPED_CANDIDATES {
        let mapping = paging::probe(candidate, hhdm);
        kprintln!(
            "FORGEFRAME: m1a {} candidate=0x{:016x} walked={} mapped={}",
            kind,
            candidate,
            yes_no(mapping.walked),
            yes_no(mapping.mapped)
        );
        if mapping.walked && !mapping.mapped {
            return candidate;
        }
    }
    not_verified(kind, "no candidate address was verified unmapped")
}

/// Report that the test could not establish its premise, then stop the image.
///
/// The exit still uses the test port so the harness sees a controlled stop
/// rather than a timeout, but the missing result markers make it a failure.
#[cfg(any(
    feature = "m1a-pf-test",
    feature = "m1a-gp-test",
    feature = "m1a-df-test"
))]
fn not_verified(kind: &str, reason: &str) -> ! {
    kprintln!("FORGEFRAME: M1A {} NOT VERIFIED: {}", kind, reason);
    kprintln!("FORGEFRAME: M1A {} no result markers were produced", kind);
    kprintln!(
        "FORGEFRAME: EXCEPTION exit via port 0x{:x} (test image, code 0x{:x})",
        0xf4,
        QEMU_EXCEPTION_EXIT_CODE
    );
    // SAFETY: these features enable `qemu-test-exit`, so this image is a test
    // image and the device is present.
    unsafe { qemu_test_exit(QEMU_EXCEPTION_EXIT_CODE) }
}

#[cfg(any(
    feature = "m1a-pf-test",
    feature = "m1a-df-test",
    feature = "m1a-rsp-test"
))]
fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}
