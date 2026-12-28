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
#[cfg(not(feature = "legacy-pic-timer"))]
pub mod lapic;
pub mod paging;
pub mod pic;
pub mod pit;
pub mod stack;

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

/// Exit value for a passed M1D timer gate. QEMU turns it into status 39, so a
/// timer pass cannot be confused with a normal boot or an exception report.
/// Compiled only for the timer image: the masked negative control never exits
/// this way, and an unused constant would be a warning in that build.
#[cfg(feature = "m1d-timer-test")]
pub const QEMU_TIMER_EXIT_CODE: u32 = 0x13;

/// Exit values for the M1D x2APIC transition image. QEMU turns them into
/// status 43 (pass) and 45 (the CPU model has no x2APIC, so the path could not
/// be exercised). A dedicated status keeps "not verified" out of the pass
/// bucket.
#[cfg(feature = "m1d-x2apic-test")]
pub const QEMU_X2APIC_PASS: u32 = 0x15;
#[cfg(feature = "m1d-x2apic-test")]
pub const QEMU_X2APIC_UNVERIFIED: u32 = 0x16;

/// Exit value for a passed M1E APIC timer gate. QEMU turns it into status 47.
#[cfg(feature = "m1e-timer-test")]
pub const QEMU_APIC_TIMER_EXIT_CODE: u32 = 0x17;

/// Exit value for a passed M1F deep-stack load gate. QEMU turns it into
/// status 51, so it cannot be confused with a normal boot or a fault report.
#[cfg(feature = "m1f-stack-load-test")]
pub const QEMU_STACK_LOAD_EXIT_CODE: u32 = 0x19;

/// Exit value for a passed M1G heap gate. QEMU turns it into status 53.
#[cfg(feature = "m1g-heap-test")]
pub const QEMU_HEAP_EXIT_CODE: u32 = 0x1A;

/// Exit value for a passed M2A user-mode gate. QEMU turns it into status 55.
#[cfg(feature = "m2a-gate-test")]
pub const QEMU_M2A_EXIT_CODE: u32 = 0x1B;

/// Exit value for a passed M2B ELF-loader gate. QEMU turns it into status 57.
#[cfg(feature = "m2b-gate-test")]
pub const QEMU_M2B_EXIT_CODE: u32 = 0x1C;
/// Exit value for a passed M2C scheduler gate. QEMU turns it into status 59.
#[cfg(feature = "m2c-gate-test")]
pub const QEMU_M2C_EXIT_CODE: u32 = 0x1D;
/// Exit value for a passed M3A RAM-filesystem gate. QEMU turns it into status 61.
#[cfg(feature = "m3a-gate-test")]
pub const QEMU_M3A_EXIT_CODE: u32 = 0x1E;
/// Exit value for a passed M3C PCI/virtio-blk gate. QEMU turns it into status 65.
#[cfg(feature = "m3c-gate-test")]
pub const QEMU_M3C_EXIT_CODE: u32 = 0x20;
/// Exit value for a passed M3D VFS/FAT32 gate. QEMU turns it into status 67.
#[cfg(feature = "m3d-gate-test")]
pub const QEMU_M3D_EXIT_CODE: u32 = 0x21;
/// Exit value for the M3D dirty-volume read-only mount probe.
#[cfg(feature = "m3d-gate-test")]
pub const QEMU_M3D_DIRTY_EXIT_CODE: u32 = 0x22;
/// Exit value for a passed M3E exec-from-disk gate. QEMU turns it into status 71.
#[cfg(feature = "m3e-gate-test")]
pub const QEMU_M3E_EXIT_CODE: u32 = 0x23;
/// Exit value for a passed M4A compositor gate. QEMU turns it into status 73.
#[cfg(feature = "m4a-gate-test")]
pub const QEMU_M4A_EXIT_CODE: u32 = 0x24;
/// Exit value for a passed M4A compositor-crash gate. QEMU turns it into status 75.
#[cfg(feature = "m4a-crash-test")]
pub const QEMU_M4A_CRASH_EXIT_CODE: u32 = 0x25;
/// Exit value for a passed M4B input/focus gate. QEMU turns it into status 77.
#[cfg(feature = "m4b-gate-test")]
pub const QEMU_M4B_EXIT_CODE: u32 = 0x26;
/// Exit value for a passed M4D-core toolkit gate. QEMU turns it into status 79.
#[cfg(feature = "m4d-gate-test")]
pub const QEMU_M4D_EXIT_CODE: u32 = 0x27;
/// Exit value for a passed M4C desktop-shell gate. QEMU turns it into status 81.
#[cfg(feature = "m4c-gate-test")]
pub const QEMU_M4C_EXIT_CODE: u32 = 0x28;
/// Exit value for a passed M4E Files/window-cap gate. QEMU turns it into status 83.
#[cfg(feature = "m4e-gate-test")]
pub const QEMU_M4E_EXIT_CODE: u32 = 0x29;
/// Exit value for a passed M4F tickless/display-scale gate. QEMU turns it into status 85.
#[cfg(feature = "m4f-gate-test")]
pub const QEMU_M4F_EXIT_CODE: u32 = 0x2a;
/// Exit value for a passed M4F stress gate (sleep/wake, input/wake, exact text).
#[cfg(feature = "m4f-stress-test")]
pub const QEMU_M4F_STRESS_EXIT_CODE: u32 = 0x2b;
/// Exit value for a passed M5A gate (FAT32 unlink without a scan, pipes/stdio/kill).
#[cfg(feature = "m5a-gate-test")]
pub const QEMU_M5A_EXIT_CODE: u32 = 0x2c;
/// M5P wait_event gate exit code; QEMU reports (0x2f << 1) | 1 = 95.
#[cfg(feature = "m5p-gate-test")]
pub const QEMU_M5P_EXIT_CODE: u32 = 0x2f;
/// Exit value for a passed M5B gate (virtio-net, ARP, ICMP echo).
#[cfg(feature = "m5b-gate-test")]
pub const QEMU_M5B_EXIT_CODE: u32 = 0x2d;
/// Exit value for the M5B no-device gate path (absent virtio-net logged, boot continues).
#[cfg(feature = "m5b-gate-test")]
pub const QEMU_M5B_ABSENT_EXIT_CODE: u32 = 0x2e;
/// Exit value for a passed M5B-2 gate (DHCP, UDP, DNS, network syscalls).
/// QEMU reports (0x30 << 1) | 1 = 97.
#[cfg(any(feature = "m5b2-gate-test", feature = "e1000-gate-test"))]
pub const QEMU_M5B2_EXIT_CODE: u32 = 0x30;
/// Exit value for a passed M6 USB input gate. QEMU reports (0x31 << 1) | 1 = 99.
#[cfg(feature = "m6-usb-gate-test")]
pub const QEMU_M6_EXIT_CODE: u32 = 0x31;
/// Exit value for the M4V visual-enablers gate (slots 1-3). QEMU reports
/// (0x40 << 1) | 1 = 129.
#[cfg(feature = "m4-enablers-test")]
pub const QEMU_M4V_ENABLERS_EXIT_CODE: u32 = 0x40;
/// Exit value for the NVMe gate (bound device path). QEMU reports 131.
#[cfg(feature = "nvme-gate-test")]
pub const QEMU_NVME_EXIT_CODE: u32 = 0x41;
/// Exit value for the NVMe gate absent-device boot. QEMU reports 133.
#[cfg(feature = "nvme-gate-test")]
pub const QEMU_NVME_ABSENT_EXIT_CODE: u32 = 0x42;
/// Exit value for the AHCI gate (bound device path). QEMU reports 135.
#[cfg(feature = "ahci-gate-test")]
pub const QEMU_AHCI_EXIT_CODE: u32 = 0x43;
/// Exit value for the AHCI gate absent-device boot. QEMU reports 137.
#[cfg(feature = "ahci-gate-test")]
pub const QEMU_AHCI_ABSENT_EXIT_CODE: u32 = 0x44;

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

/// Write one 16-bit value to an I/O port.
///
/// # Safety
/// Same contract as [`outb`]: the caller must own the port.
#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    // SAFETY: `out` writes AX to DX. No memory is accessed, no flags change.
    unsafe {
        asm!(
            "out dx, ax",
            in("dx") port,
            in("ax") value,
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

/// Read one 32-bit value from an I/O port.
///
/// # Safety
/// Same contract as [`inb`].
#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: `in` reads DX into EAX. No memory is accessed, no flags change.
    unsafe {
        asm!(
            "in eax, dx",
            in("dx") port,
            out("eax") value,
            options(nomem, nostack, preserves_flags)
        );
    }
    value
}

/// Stop the CPU forever, with maskable interrupts disabled.
///
/// This is the failure path. `cli` is explicit because after Milestone 1D the
/// boot path may reach a fatal check with `IF` already set; without it a tick
/// would wake the loop. NMI and SMI can still wake the CPU, and the loop halts
/// again.
pub fn halt_forever() -> ! {
    cpu::disable_interrupts();
    loop {
        cpu::hlt();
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
