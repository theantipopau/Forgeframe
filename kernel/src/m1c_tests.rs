//! Milestone 1C fault tests. One dedicated image per case.
//!
//! Each test runs after a complete boot, which now ends on kernel page tables,
//! and causes a real CPU access:
//!
//! * `m1c-rodata-test` — write to a `.rodata` object: `#PF` with present=1,
//!   write=1. This only faults when `CR0.WP` is set.
//! * `m1c-exec-test` — call a function placed in `.data`: `#PF` with present=1,
//!   fetch=1. This only faults when `NX` is enabled and honoured.
//! * `m1c-guard-test` — write to the page below the IST stack: `#PF` with
//!   present=0, write=1, and `CR2` inside the guard page.
//! * `m1c-hhdm-test` — write to the direct-map alias of a `.rodata` page:
//!   `#PF` present=0, write=1. M1C leaves the kernel image out of the direct
//!   map so the alias cannot bypass the section permissions.
//!
//! A test whose access does not fault prints `NOT VERIFIED` and exits without
//! the result markers, so the harness fails instead of crediting a mapping that
//! was not enforced.

#[cfg(feature = "m1c-guard-test")]
use crate::arch::x86_64::gdt;
use crate::arch::x86_64::{paging, qemu_test_exit, QEMU_EXCEPTION_EXIT_CODE};
use crate::kprintln;
use crate::limine;

/// A real object in `.rodata`. Taking its address forces the compiler to keep
/// it, and the write site makes the access.
#[cfg(any(feature = "m1c-rodata-test", feature = "m1c-hhdm-test"))]
#[used]
static RODATA_TARGET: u8 = 0x42;

#[cfg(any(
    feature = "m1c-rodata-test",
    feature = "m1c-guard-test",
    feature = "m1c-hhdm-test"
))]
core::arch::global_asm!(
    r#"
    .section .text._m1c, "ax"

    /* Writes one byte to the address in RDI. The call faults unless the page is
     * writable, which is the point of the .rodata and guard tests. */
    .global forgeframe_m1c_write_site
forgeframe_m1c_write_site:
    mov byte ptr [rdi], 1
    ret
    "#
);

// Lives in .data, which M1C maps read-write and NX. Calling it is an
// instruction fetch from a non-executable page.
#[cfg(feature = "m1c-exec-test")]
core::arch::global_asm!(
    r#"
    .section .data._m1c, "aw"
    .global forgeframe_m1c_exec_site
forgeframe_m1c_exec_site:
    ret
    "#
);

#[cfg(any(
    feature = "m1c-rodata-test",
    feature = "m1c-guard-test",
    feature = "m1c-hhdm-test"
))]
extern "C" {
    fn forgeframe_m1c_write_site(target: *mut u8);
}

#[cfg(feature = "m1c-exec-test")]
extern "C" {
    fn forgeframe_m1c_exec_site();
}

/// Write to a `.rodata` object.
#[cfg(feature = "m1c-rodata-test")]
#[inline(never)]
pub fn rodata_write() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1C rodata test");
    let target = core::ptr::addr_of!(RODATA_TARGET) as u64;
    let site = forgeframe_m1c_write_site as *const () as usize as u64;
    let mapping = paging::probe(target, limine::hhdm_offset());
    kprintln!(
        "FORGEFRAME: m1c rodata target=0x{:016x} walk={} mapped={} writable={} nx={} fault-site=0x{:016x}",
        target,
        if mapping.walked { "present" } else { "not-walked" },
        if mapping.mapped { "present" } else { "not-present" },
        if mapping.writable { "yes" } else { "no" },
        if mapping.no_execute { "yes" } else { "no" },
        site
    );
    kprintln!(
        "FORGEFRAME: m1c rodata expect name=page-fault vector=14 error=0x0000000000000003 cr2=0x{:016x} present=1 write=1 fetch=0",
        target
    );

    // SAFETY: this is a deliberate write to a read-only page in a dedicated
    // test image. The page is mapped; only the write permission is missing.
    unsafe { forgeframe_m1c_write_site(target as *mut u8) };
    not_verified("rodata", "the write to .rodata did not fault")
}

/// Fetch instructions from a `.data` object.
#[cfg(feature = "m1c-exec-test")]
#[inline(never)]
pub fn data_execute() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1C exec test");
    let site = forgeframe_m1c_exec_site as *const () as usize as u64;
    let mapping = paging::probe(site, limine::hhdm_offset());
    kprintln!(
        "FORGEFRAME: m1c exec target=0x{:016x} walk={} mapped={} writable={} nx={} fault-site=0x{:016x}",
        site,
        if mapping.walked { "present" } else { "not-walked" },
        if mapping.mapped { "present" } else { "not-present" },
        if mapping.writable { "yes" } else { "no" },
        if mapping.no_execute { "yes" } else { "no" },
        site
    );
    kprintln!(
        "FORGEFRAME: m1c exec expect name=page-fault vector=14 error=0x0000000000000011 cr2=0x{:016x} present=1 write=0 fetch=1",
        site
    );

    // SAFETY: this is a deliberate call into a non-executable data page in a
    // dedicated test image. The page is mapped; only execute permission is
    // missing.
    unsafe { forgeframe_m1c_exec_site() };
    not_verified("exec", "the call into .data did not fault")
}

/// Write to the unmapped page directly below the IST stack.
#[cfg(feature = "m1c-guard-test")]
#[inline(never)]
pub fn ist_guard() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1C IST guard test");
    let guard = gdt::ist_guard_start();
    let site = forgeframe_m1c_write_site as *const () as usize as u64;
    let mapping = paging::probe(guard, limine::hhdm_offset());
    kprintln!(
        "FORGEFRAME: m1c guard target=0x{:016x} range=0x{:016x}..0x{:016x} walk={} mapped={} fault-site=0x{:016x}",
        guard,
        guard,
        guard + 4096,
        if mapping.walked { "present" } else { "not-walked" },
        if mapping.mapped { "present" } else { "not-present" },
        site
    );
    kprintln!(
        "FORGEFRAME: m1c guard expect name=page-fault vector=14 error=0x0000000000000002 cr2=0x{:016x} present=0 write=1",
        guard
    );

    // SAFETY: this is a deliberate write to the linker-reserved guard page in a
    // dedicated test image. M1C left it unmapped, so the access must fault.
    unsafe { forgeframe_m1c_write_site(guard as *mut u8) };
    not_verified("guard", "the write to the guard page did not fault")
}

/// Write through the direct-map alias of a `.rodata` page.
#[cfg(feature = "m1c-hhdm-test")]
#[inline(never)]
pub fn hhdm_alias() -> ! {
    kprintln!();
    kprintln!("FORGEFRAME: M1C HHDM alias test");
    let target = core::ptr::addr_of!(RODATA_TARGET) as u64;
    let Some(hhdm) = limine::hhdm_offset() else {
        not_verified("hhdm", "the direct map offset is missing")
    };
    let mapping = paging::probe(target, Some(hhdm));
    if !mapping.walked || !mapping.mapped {
        not_verified("hhdm", "the .rodata target is not mapped")
    }
    let phys = mapping.physical;
    let alias = hhdm + phys;
    let alias_map = paging::probe(alias, Some(hhdm));
    let site = forgeframe_m1c_write_site as *const () as usize as u64;
    kprintln!(
        "FORGEFRAME: m1c hhdm target=0x{:016x} phys=0x{:x} hhdm=0x{:016x} alias=0x{:016x} walk={} mapped={} fault-site=0x{:016x}",
        target,
        phys,
        hhdm,
        alias,
        if alias_map.walked { "present" } else { "not-walked" },
        if alias_map.mapped { "present" } else { "not-present" },
        site
    );
    kprintln!(
        "FORGEFRAME: m1c hhdm expect name=page-fault vector=14 error=0x0000000000000002 cr2=0x{:016x} present=0 write=1",
        alias
    );

    // SAFETY: this is a deliberate write through the direct-map alias in a
    // dedicated test image. M1C left the kernel image physical range unmapped
    // in the direct map, so the access must fault instead of bypassing .rodata.
    unsafe { forgeframe_m1c_write_site(alias as *mut u8) };
    not_verified("hhdm", "the write through the direct-map alias did not fault")
}

fn not_verified(kind: &str, reason: &str) -> ! {
    kprintln!("FORGEFRAME: M1C {} NOT VERIFIED: {}", kind, reason);
    kprintln!("FORGEFRAME: M1C {} no result markers were produced", kind);
    kprintln!(
        "FORGEFRAME: EXCEPTION exit via port 0x{:x} (test image, code 0x{:x})",
        0xf4,
        QEMU_EXCEPTION_EXIT_CODE
    );
    // SAFETY: every M1C test feature implies `qemu-test-exit`, so the device
    // exists in this image.
    unsafe { qemu_test_exit(QEMU_EXCEPTION_EXIT_CODE) }
}
