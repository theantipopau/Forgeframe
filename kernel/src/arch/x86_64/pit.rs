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
#[cfg(not(feature = "legacy-pic-timer"))]
use super::inb;

/// The PIT input clock: 14.31818 MHz divided by 12 by the PC/AT.
pub const INPUT_HZ: u32 = 1_193_182;
/// Requested tick rate.
pub const TICK_HZ: u32 = 100;
/// The 16-bit divisor written to channel 0.
#[cfg(feature = "legacy-pic-timer")]
pub const DIVISOR: u16 = (INPUT_HZ / TICK_HZ) as u16;

#[cfg(feature = "legacy-pic-timer")]
const CHANNEL0_DATA: u16 = 0x40;
#[cfg(not(feature = "legacy-pic-timer"))]
const CHANNEL2_DATA: u16 = 0x42;
const COMMAND: u16 = 0x43;
/// Channel 0, access low then high byte, mode 2, binary.
#[cfg(feature = "legacy-pic-timer")]
const MODE2_LOWHIGH: u8 = 0x34;
/// Channel 2, access low then high byte, mode 0 (one-shot), binary.
#[cfg(not(feature = "legacy-pic-timer"))]
const MODE0_LOWHIGH_CHANNEL2: u8 = 0xB0;
/// Port 0x61: bit 0 gates channel 2, bit 1 enables the speaker, bit 5 reports
/// the channel-2 output.
#[cfg(not(feature = "legacy-pic-timer"))]
const PORT_61: u16 = 0x61;
#[cfg(not(feature = "legacy-pic-timer"))]
const PORT_61_CHANNEL2_GATE: u8 = 0x01;
#[cfg(not(feature = "legacy-pic-timer"))]
const PORT_61_SPEAKER_DATA: u8 = 0x02;
#[cfg(not(feature = "legacy-pic-timer"))]
const PORT_61_CHANNEL2_OUT: u8 = 0x20;

/// Divisor of the calibration window: one requested tick period at 100 Hz.
#[cfg(not(feature = "legacy-pic-timer"))]
pub const CALIBRATION_DIVISOR: u16 = (INPUT_HZ / TICK_HZ) as u16;

/// Configured rate in thousandths of a hertz, for an integer-only log line.
#[cfg(feature = "legacy-pic-timer")]
pub const fn nominal_milli_hz() -> u32 {
    // 1_193_182 * 1_000 fits in u32 (1.19e9); the result is 100_006.
    INPUT_HZ * 1_000 / DIVISOR as u32
}

/// Open channel 2's gate and start a one-shot window of
/// [`CALIBRATION_DIVISOR`] ticks. Mode 0 holds the output low until the count
/// reaches zero, then drives it high and keeps it there.
///
/// # Safety
/// Port I/O; the caller owns the PIT and channel 2 and has interrupts disabled.
#[cfg(not(feature = "legacy-pic-timer"))]
pub unsafe fn start_calibration_window() {
    // SAFETY: the fixed PIT and port-0x61 addresses, owned by this kernel.
    unsafe {
        let value = inb(PORT_61);
        // Gate open, speaker data off: channel 2 can count without sound.
        outb(PORT_61, (value & !PORT_61_SPEAKER_DATA) | PORT_61_CHANNEL2_GATE);
        outb(COMMAND, MODE0_LOWHIGH_CHANNEL2);
        outb(CHANNEL2_DATA, CALIBRATION_DIVISOR as u8);
        outb(CHANNEL2_DATA, (CALIBRATION_DIVISOR >> 8) as u8);
    }
}

/// True when the calibration window has ended (channel-2 output high).
#[cfg(not(feature = "legacy-pic-timer"))]
pub fn calibration_window_over() -> bool {
    // SAFETY: reading the fixed port-0x61 status byte.
    unsafe { inb(PORT_61) & PORT_61_CHANNEL2_OUT != 0 }
}

/// Wait for [`calibration_window_over`], with a bounded number of polls.
#[cfg(not(feature = "legacy-pic-timer"))]
pub fn wait_for_calibration_window(spin_limit: u64) -> bool {
    let mut spins = 0u64;
    while !calibration_window_over() {
        spins += 1;
        if spins > spin_limit {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Close channel 2's gate so the speaker cannot be driven.
///
/// # Safety
/// Port I/O; the caller owns channel 2.
#[cfg(not(feature = "legacy-pic-timer"))]
pub unsafe fn stop_calibration_window() {
    // SAFETY: the fixed port-0x61 control byte.
    unsafe {
        let value = inb(PORT_61);
        outb(PORT_61, value & !PORT_61_CHANNEL2_GATE);
    }
}

/// Program channel 0 and let it run. The first tick arrives one period later.
///
/// # Safety
/// Port I/O; the caller must own the PIT and must have disabled interrupts so
/// the first tick cannot arrive before the IDT gate is present.
#[cfg(feature = "legacy-pic-timer")]
pub unsafe fn start() {
    // SAFETY: the three fixed PIT ports, owned by this kernel from boot.
    unsafe {
        outb(COMMAND, MODE2_LOWHIGH);
        outb(CHANNEL0_DATA, DIVISOR as u8);
        outb(CHANNEL0_DATA, (DIVISOR >> 8) as u8);
    }
}
