//! x86_64 primitives: port I/O, serial port, CPU halt, QEMU test exit, and the
//! exception-handling setup introduced in Milestone 1A.
//!
//! This module is deliberately mechanical. It contains no policy and almost no
//! state, so it is easy to audit.

use core::arch::asm;

pub mod cpu;
pub mod exceptions;
pub mod gdt;
pub mod idt;
pub mod paging;

/// COM1 base port (16550-compatible UART).
pub const COM1: u16 = 0x3F8;

/// Port of the QEMU `isa-debug-exit` device (test builds only).
#[cfg(feature = "qemu-test-exit")]
pub const QEMU_TEST_EXIT_PORT: u16 = 0xF4;

/// Exit value for a reported exception. QEMU turns it into status 35, which is
/// different from the normal boot exit (status 33) so a harness cannot mistake
/// one path for the other.
#[cfg(feature = "qemu-test-exit")]
pub const QEMU_EXCEPTION_EXIT_CODE: u32 = 0x11;

/// Write one byte to an I/O port.
///
/// # Safety
/// The caller must have the right to program `port`. This is raw port I/O: it
/// can change device state and can fault if the port does not exist on some
/// hardware (x86 does not signal that, but the device may misbehave).
#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    // SAFETY: `out` writes AL to DX. No memory is accessed, no flags change.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Read one byte from an I/O port.
///
/// # Safety
/// Same contract as [`outb`]: the caller must own the port.
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: `in` reads DX into AL. No memory is accessed, no flags change.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Write one 32-bit value to an I/O port.
///
/// # Safety
/// Same contract as [`outb`].
#[inline]
#[cfg(feature = "qemu-test-exit")]
pub unsafe fn outl(port: u16, value: u32) {
    // SAFETY: `out` writes EAX to DX. No memory is accessed, no flags change.
    unsafe {
        asm!(
            "out dx, eax",
            in("dx") port,
            in("eax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
}

/// Stop the CPU forever.
///
/// Interrupts stay disabled (Limine enters the kernel with `IF` clear and this
/// kernel never sets it), so `hlt` returns only on NMI or SMI; the loop handles
/// that by halting again.
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: `hlt` with interrupts disabled only parks the CPU. It does
        // not touch memory or the stack.
        unsafe {
            asm!("hlt", options(nomem, nostack, preserves_flags));
        }
    }
}

/// Ask the QEMU test harness to stop the VM.
///
/// The `isa-debug-exit` device turns a port write into a QEMU exit status of
/// `(value << 1) | 1`. If the device is absent (a normal run, or real
/// hardware), the write has no effect and the CPU halts instead.
///
/// # Safety
/// Compiled only with the `qemu-test-exit` feature. Must never be reached in an
/// image intended for real hardware.
#[cfg(feature = "qemu-test-exit")]
pub unsafe fn qemu_test_exit(code: u32) -> ! {
    // SAFETY: the port belongs to a device that exists only in the test VM.
    unsafe {
        outl(QEMU_TEST_EXIT_PORT, code);
    }
    halt_forever()
}
