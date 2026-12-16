//! The 8254 programmable interval timer, channel 0, as the M1D tick source.
//!
//! Channel 0 runs in mode 2 (rate generator) with a 16-bit divisor of the
//! 1.193182 MHz input. At the requested 100 Hz the divisor is 11931, so the
//! configured period is 10.0006 ms rather than exactly 10 ms:
//!
//! ```text
//! divisor = round(1_193_182 / 100) = 11931
//! rate    = 1_193_182 / 11931    = 100.0069 Hz
//! ```
//!
//! That is the configured rate. It is not a measured rate and not a real-time
//! guarantee: QEMU's TCG back end advances the PIT by instruction count, so the
//! guest sees a rate close to, but not equal to, wall-clock time.

use super::outb;

/// The PIT input clock: 14.31818 MHz divided by 12 by the PC/AT.
pub const INPUT_HZ: u32 = 1_193_182;
/// Requested tick rate.
pub const TICK_HZ: u32 = 100;
/// The 16-bit divisor written to channel 0.
pub const DIVISOR: u16 = (INPUT_HZ / TICK_HZ) as u16;

const CHANNEL0_DATA: u16 = 0x40;
const COMMAND: u16 = 0x43;
/// Channel 0, access low then high byte, mode 2, binary.
const MODE2_LOWHIGH: u8 = 0x34;

/// Configured rate in thousandths of a hertz, for an integer-only log line.
pub const fn nominal_milli_hz() -> u32 {
    // 1_193_182 * 1_000 fits in u32 (1.19e9); the result is 100_006.
    INPUT_HZ * 1_000 / DIVISOR as u32
}

/// Program channel 0 and let it run. The first tick arrives one period later.
///
/// # Safety
/// Port I/O; the caller must own the PIT and must have disabled interrupts so
/// the first tick cannot arrive before the IDT gate is present.
pub unsafe fn start() {
    // SAFETY: the three fixed PIT ports, owned by this kernel from boot.
    unsafe {
        outb(COMMAND, MODE2_LOWHIGH);
        outb(CHANNEL0_DATA, DIVISOR as u8);
        outb(CHANNEL0_DATA, (DIVISOR >> 8) as u8);
    }
}
