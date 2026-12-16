//! COM1 serial output. This is the primary test channel for the kernel.
//!
//! The writer is stateless, so any module can print without sharing a lock.
//! Milestone 0 runs on one CPU with interrupts disabled, so interleaving is not
//! possible yet.

use core::fmt;

use crate::arch::x86_64::{inb, outb, COM1};
use crate::kprintln;

const REG_DATA: u16 = 0;
const REG_IER: u16 = 1;
const REG_FIFO: u16 = 2;
const REG_LCR: u16 = 3;
const REG_MCR: u16 = 4;
const REG_LSR: u16 = 5;

const LSR_DATA_READY: u8 = 1 << 0;
const LSR_THR_EMPTY: u8 = 1 << 5;

const LOOPBACK_TEST_BYTE: u8 = 0xAE;

/// Initialise COM1 at 115200 8N1 and run a loopback self-test.
///
/// Returns `true` when the UART echoed the test byte, which proves the port is
/// present and writable. The kernel continues either way: a missing UART is a
/// diagnostic finding, not a reason to stop booting.
pub fn init() -> bool {
    // SAFETY: COM1 is a fixed legacy port. This is the only code that programs
    // it, and it runs once, before any output.
    unsafe {
        outb(COM1 + REG_IER, 0x00); // interrupts off
        outb(COM1 + REG_LCR, 0x80); // DLAB on
        outb(COM1 + REG_DATA, 0x01); // divisor low: 115200
        outb(COM1 + REG_IER, 0x00); // divisor high
        outb(COM1 + REG_LCR, 0x03); // 8 data bits, no parity, 1 stop bit
        outb(COM1 + REG_FIFO, 0xC7); // enable + clear FIFOs, 14-byte trigger
        outb(COM1 + REG_MCR, 0x03); // DTR + RTS

        // Drain anything the firmware left behind.
        for _ in 0..32 {
            if inb(COM1 + REG_LSR) & LSR_DATA_READY == 0 {
                break;
            }
            let _ = inb(COM1 + REG_DATA);
        }

        // Loopback self-test: disconnect the pins, send a byte, read it back.
        outb(COM1 + REG_MCR, 0x1F);
        outb(COM1 + REG_DATA, LOOPBACK_TEST_BYTE);
        let mut echoed = None;
        for _ in 0..10_000 {
            if inb(COM1 + REG_LSR) & LSR_DATA_READY != 0 {
                echoed = Some(inb(COM1 + REG_DATA));
                break;
            }
            core::hint::spin_loop();
        }
        outb(COM1 + REG_MCR, 0x03);

        echoed == Some(LOOPBACK_TEST_BYTE)
    }
}

/// Send one byte, waiting a bounded time for the transmit buffer.
pub fn write_byte(byte: u8) {
    // SAFETY: same single-owner contract as `init`.
    unsafe {
        let mut spins = 0u32;
        while inb(COM1 + REG_LSR) & LSR_THR_EMPTY == 0 {
            spins += 1;
            if spins > 1_000_000 {
                return; // UART wedged: drop the byte instead of hanging the boot.
            }
            core::hint::spin_loop();
        }
        outb(COM1 + REG_DATA, byte);
    }
}

/// Enable COM1 receive interrupts (IRQ4) with a 1-byte FIFO trigger and OUT2
/// asserted so the UART interrupt reaches the IOAPIC. Called once by M3B init.
pub fn enable_receive_interrupt() {
    // SAFETY: COM1 is the kernel's serial port and interrupts are disabled
    // during M3B init.
    unsafe {
        outb(COM1 + REG_FIFO, 0x07); // enable FIFO, clear, 1-byte trigger
        outb(COM1 + REG_MCR, 0x0B); // DTR + RTS + OUT2 (IRQ gate)
        outb(COM1 + REG_IER, 0x01); // received-data-available interrupt
    }
    kprintln!(
        "FORGEFRAME: m3b serial com1 rx-irq=4 enabled=yes fifo-trigger=1 mcr-out2=yes ier=0x01"
    );
}

/// IRQ4 receive path: drain the UART FIFO into the console ring. Bounded so a
/// continuous sender cannot keep the handler in a loop. No allocation, no
/// printing, no EOI (the dispatcher sends the LAPIC EOI after this returns).
#[cfg_attr(feature = "legacy-pic-timer", allow(dead_code))]
pub fn drain_receive_interrupt() {
    for _ in 0..32 {
        // SAFETY: fixed legacy COM1 ports; IF=0 in the IRQ handler.
        let status = unsafe { inb(COM1 + REG_LSR) };
        if status & LSR_DATA_READY == 0 {
            break;
        }
        // SAFETY: the line status reported a received byte.
        let byte = unsafe { inb(COM1 + REG_DATA) };
        crate::console::push_byte(byte);
    }
}

/// Formatting sink for serial output.
pub struct SerialWriter;

impl fmt::Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                write_byte(b'\r');
            }
            write_byte(byte);
        }
        Ok(())
    }
}

/// Print to COM1. Internal helper for the `kprint!` macro.
#[doc(hidden)]
pub fn _print(args: fmt::Arguments<'_>) {
    use fmt::Write as _;
    let mut writer = SerialWriter;
    let _ = writer.write_fmt(args);
}

/// Print to the serial console.
#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {{
        use core::fmt::Write as _;
        let mut writer = $crate::serial::SerialWriter;
        let _ = ::core::write!(&mut writer, $($arg)*);
    }};
}

/// Print to the serial console, followed by a newline.
#[macro_export]
macro_rules! kprintln {
    () => {
        $crate::kprint!("\n")
    };
    ($($arg:tt)*) => {{
        $crate::kprint!($($arg)*);
        $crate::kprint!("\n");
    }};
}
