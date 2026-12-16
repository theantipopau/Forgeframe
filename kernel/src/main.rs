//! Forgeframe OS kernel, Milestone 0: first boot.
//!
//! The bootloader (Limine, UEFI x86_64) loads this ELF, sets up a stack and a
//! higher-half direct map, then jumps to `_start`. This kernel:
//!
//!   1. enables SSE (Limine may leave `CR0.EM`/`CR4.OSFXSR` in a state that
//!      faults on SSE, and LLVM is allowed to use SSE),
//!   2. initialises COM1 and reports every boot fact on serial,
//!   3. confirms the Limine base revision it asked for was honoured,
//!   4. reports the bootloader memory map (entry count and usable total),
//!   5. draws an original boot screen if a supported framebuffer exists,
//!   6. prints `BOOT COMPLETE` and halts.
//!
//! There is no allocator, no interrupt handler, no scheduler, and no user mode.
//! Those are Milestone 1 and later.

#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

mod arch;
mod framebuffer;
mod limine;
mod memory;
mod panic_handler;
mod serial;

use arch::x86_64::halt_forever;

// Entry trampoline. This is the only hand-written assembly in Milestone 0 and
// it stays deliberately small:
//
//   * `cld` makes the string direction flag explicit (the protocol clears it).
//   * CR0.EM (bit 2) and CR0.TS (bit 3) are cleared and CR0.MP (bit 1) is set
//     so SSE instructions cannot fault, then CR4.OSFXSR (bit 9) and
//     CR4.OSXMMEXCPT (bit 10) are set and `fninit` resets the x87/SSE state.
//     Base revision 5 guarantees every other CR0/CR4 bit is clear on entry, so
//     these bits are not already set by the bootloader.
//   * The stack pointer is aligned to 16 bytes, which gives `kernel_main` the
//     8-mod-16 entry alignment the System V x86_64 ABI expects.
//   * `kernel_main` is `-> !`, so control never comes back here. The trailing
//     halt loop is a safety net.
core::arch::global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    cld
    mov rax, cr0
    btr rax, 2
    btr rax, 3
    bts rax, 1
    mov cr0, rax
    mov rax, cr4
    or  rax, 0x600
    mov cr4, rax
    fninit
    and rsp, -16
    xor ebp, ebp
    call kernel_main
1:
    cli
    hlt
    jmp 1b
    "#
);

#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    let serial_ok = serial::init();

    kprintln!();
    kprintln!("FORGEFRAME: BOOT BEGIN");
    kprintln!("FORGEFRAME: kernel entry at limine handoff");
    if serial_ok {
        kprintln!("FORGEFRAME: serial COM1 initialised (loopback self-test ok)");
    } else {
        kprintln!("FORGEFRAME: serial COM1 initialised (loopback self-test FAILED)");
    }

    let (honoured, reported_revision) = limine::base_revision();
    if honoured {
        kprintln!(
            "FORGEFRAME: limine base revision {} requested, honoured",
            limine::BASE_REVISION
        );
    } else {
        // The protocol requires the executable to refuse this case.
        kprintln!(
            "FORGEFRAME: FATAL: limine base revision {} not honoured (bootloader reports {})",
            limine::BASE_REVISION,
            reported_revision
        );
        halt_forever();
    }

    match limine::hhdm_offset() {
        Some(offset) => kprintln!("FORGEFRAME: hhdm offset=0x{:016x}", offset),
        None => kprintln!("FORGEFRAME: hhdm unavailable from bootloader"),
    }

    let usable_bytes = match memory::report() {
        Some(bytes) => bytes,
        None => {
            kprintln!("FORGEFRAME: FATAL: bootloader provided no memory map");
            halt_forever();
        }
    };
    let usable_mib = usable_bytes / (1024 * 1024);

    match limine::framebuffer() {
        Some(fb) => {
            kprintln!(
                "FORGEFRAME: framebuffer {}x{} pitch={} bpp={} memory_model={} r:{}@{} g:{}@{} b:{}@{}",
                fb.width,
                fb.height,
                fb.pitch,
                fb.bpp,
                fb.memory_model,
                fb.red_mask_size,
                fb.red_mask_shift,
                fb.green_mask_size,
                fb.green_mask_shift,
                fb.blue_mask_size,
                fb.blue_mask_shift
            );
            match limine::framebuffer_rotation(fb) {
                Some(rotation) => kprintln!("FORGEFRAME: framebuffer rotation={}", rotation),
                None => kprintln!(
                    "FORGEFRAME: framebuffer rotation=not-reported (response revision below 2)"
                ),
            }
            if framebuffer::draw_boot_screen(fb, usable_mib) {
                kprintln!(
                    "FORGEFRAME: boot screen rendered (serial claim only; visual proof is a screenshot)"
                );
            } else {
                kprintln!(
                    "FORGEFRAME: boot screen skipped: unsupported pixel format, pitch, or address"
                );
            }
        }
        None => {
            kprintln!(
                "FORGEFRAME: no framebuffer from bootloader; continuing on serial only"
            );
        }
    }

    // Milestone 0 has no scheduler and installs no interrupt handlers, so the
    // kernel exits the boot path here. The boot screen stays on screen.
    kprintln!("FORGEFRAME: BOOT COMPLETE");
    finish()
}

/// Leave the boot path. Exactly one of these is compiled in.
#[cfg(feature = "qemu-test-exit")]
fn finish() -> ! {
    kprintln!("FORGEFRAME: test exit via port 0x{:x}", 0xF4);
    // SAFETY: `isa-debug-exit` exists only in the QEMU test command line, and
    // this code is compiled only with the `qemu-test-exit` feature.
    unsafe { arch::x86_64::qemu_test_exit(0x10) }
}

#[cfg(not(feature = "qemu-test-exit"))]
fn finish() -> ! {
    kprintln!("FORGEFRAME: halting (no interrupts or scheduler in Milestone 0)");
    halt_forever()
}
