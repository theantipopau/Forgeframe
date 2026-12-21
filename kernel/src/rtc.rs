//! Milestone 5A: CMOS RTC wall clock.
//!
//! The RTC is treated as untrusted input. Registers are read twice (with the
//! update-in-progress flag clear) until two snapshots match, BCD and binary
//! modes plus 12-hour and 24-hour modes are decoded, and impossible calendar
//! dates are rejected. On any failure the clock falls back to the documented
//! fixed start time and logs the reason; it never invents a time.
//!
//! Wall time is the RTC epoch captured at boot plus elapsed timer ticks, split
//! into whole seconds and fractional ticks. The time zone is a fixed offset
//! from the `forgeframe.tz=` boot option (default +10:00, Sydney) because no
//! settings store exists yet.

use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

use crate::arch::x86_64::{inb, outb};
use crate::kprintln;
use crate::limine::TimezoneOption;

const CMOS_INDEX: u16 = 0x70;
const CMOS_DATA: u16 = 0x71;

const REG_SECONDS: u8 = 0x00;
const REG_MINUTES: u8 = 0x02;
const REG_HOURS: u8 = 0x04;
const REG_DAY: u8 = 0x07;
const REG_MONTH: u8 = 0x08;
const REG_YEAR: u8 = 0x09;
const REG_CENTURY: u8 = 0x32;
const REG_STATUS_A: u8 = 0x0A;
const REG_STATUS_B: u8 = 0x0B;

const STATUS_A_UIP: u8 = 0x80;
const STATUS_B_BINARY: u8 = 0x04;
const STATUS_B_24HOUR: u8 = 0x02;
const STATUS_B_PM: u8 = 0x80;

/// Fixed fallback start time: 2026-12-17 00:00:00 UTC.
pub const FIXED_EPOCH_SECONDS: u64 = 20804 * 86400;
/// Default fixed time zone offset: +10:00 (Sydney).
pub const DEFAULT_TIMEZONE_MINUTES: i64 = 600;
const UIP_WAIT_LIMIT: u32 = 1_000_000;
const READ_ATTEMPTS: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RawRtc {
    pub seconds: u8,
    pub minutes: u8,
    pub hours: u8,
    pub day: u8,
    pub month: u8,
    pub year: u8,
    pub century: u8,
    pub status_b: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RtcTime {
    pub epoch_seconds: u64,
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

static BOOT_EPOCH_SECONDS: AtomicU64 = AtomicU64::new(FIXED_EPOCH_SECONDS);
static BOOT_TICK: AtomicU64 = AtomicU64::new(0);
static TIMEZONE_MINUTES: AtomicI64 = AtomicI64::new(DEFAULT_TIMEZONE_MINUTES);
static RTC_VALID: AtomicBool = AtomicBool::new(false);

fn read_cmos(register: u8) -> u8 {
    // SAFETY: CPL0 boot/syscall code owns the CMOS index/data ports. Bit 7
    // masks NMI while the index is selected, matching the standard sequence.
    unsafe {
        outb(CMOS_INDEX, register | 0x80);
        inb(CMOS_DATA)
    }
}

fn wait_uip_clear() -> bool {
    let mut spins = 0u32;
    while spins < UIP_WAIT_LIMIT {
        if read_cmos(REG_STATUS_A) & STATUS_A_UIP == 0 {
            return true;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    false
}

fn read_raw() -> RawRtc {
    RawRtc {
        seconds: read_cmos(REG_SECONDS),
        minutes: read_cmos(REG_MINUTES),
        hours: read_cmos(REG_HOURS),
        day: read_cmos(REG_DAY),
        month: read_cmos(REG_MONTH),
        year: read_cmos(REG_YEAR),
        century: read_cmos(REG_CENTURY),
        status_b: read_cmos(REG_STATUS_B),
    }
}

/// Read two matching snapshots with the update-in-progress flag clear.
fn read_stable_raw() -> Result<RawRtc, &'static str> {
    let mut previous: Option<RawRtc> = None;
    let mut attempt = 0u32;
    while attempt < READ_ATTEMPTS {
        if !wait_uip_clear() {
            return Err("uip-timeout");
        }
        let raw = read_raw();
        if read_cmos(REG_STATUS_A) & STATUS_A_UIP != 0 {
            previous = None;
            attempt += 1;
            continue;
        }
        if previous == Some(raw) {
            return Ok(raw);
        }
        previous = Some(raw);
        attempt += 1;
    }
    Err("unstable-reads")
}

fn decode_field(raw: u8, binary: bool) -> Result<u8, &'static str> {
    if binary {
        return Ok(raw);
    }
    let high = raw >> 4;
    let low = raw & 0x0f;
    if high > 9 || low > 9 {
        return Err("bad-bcd");
    }
    Ok(high * 10 + low)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

const fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn decode_hour(raw: u8, binary: bool, is_24h: bool) -> Result<u8, &'static str> {
    if is_24h {
        let value = decode_field(raw & 0x3f, binary)?;
        if value > 23 {
            return Err("bad-hour");
        }
        return Ok(value);
    }
    let pm = raw & STATUS_B_PM != 0;
    let value = decode_field(raw & 0x7f, binary)?;
    if value == 0 || value > 12 {
        return Err("bad-hour");
    }
    Ok(if value == 12 {
        if pm { 12 } else { 0 }
    } else if pm {
        value + 12
    } else {
        value
    })
}

/// Decode one captured RTC snapshot as untrusted input.
pub fn decode_raw(raw: &RawRtc) -> Result<RtcTime, &'static str> {
    let binary = raw.status_b & STATUS_B_BINARY != 0;
    let is_24h = raw.status_b & STATUS_B_24HOUR != 0;
    let second = decode_field(raw.seconds, binary)?;
    let minute = decode_field(raw.minutes, binary)?;
    let hour = decode_hour(raw.hours, binary, is_24h)?;
    let day = decode_field(raw.day, binary)?;
    let month = decode_field(raw.month, binary)?;
    let year2 = decode_field(raw.year, binary)?;
    let century = if raw.century == 0 {
        20u16
    } else {
        decode_field(raw.century, binary)? as u16
    };
    if second > 59 {
        return Err("bad-second");
    }
    if minute > 59 {
        return Err("bad-minute");
    }
    if !(1..=12).contains(&month) {
        return Err("bad-month");
    }
    if !(19..=99).contains(&century) {
        return Err("bad-century");
    }
    let year = century * 100 + year2 as u16;
    if !(1970..=2199).contains(&year) {
        return Err("bad-year");
    }
    let max_day = days_in_month(year as i64, month);
    if day == 0 || day > max_day {
        return Err("bad-day");
    }
    let days = days_from_civil(year as i64, month as i64, day as i64);
    if days < 0 {
        return Err("bad-date");
    }
    let epoch_seconds = (days as u64)
        .checked_mul(86400)
        .and_then(|base| base.checked_add(hour as u64 * 3600 + minute as u64 * 60 + second as u64))
        .ok_or("date-overflow")?;
    Ok(RtcTime {
        epoch_seconds,
        year,
        month,
        day,
        hour,
        minute,
        second,
    })
}

fn read_rtc_time() -> Result<RtcTime, &'static str> {
    let raw = read_stable_raw()?;
    decode_raw(&raw)
}

/// Initialise the boot wall clock and log the chosen source. Must run after
/// the timer tick source is ready so tick accounting can be anchored.
pub fn init() {
    let boot_tick = crate::timer::ticks();
    let timezone = match crate::limine::timezone_option() {
        TimezoneOption::Absent => {
            TIMEZONE_MINUTES.store(DEFAULT_TIMEZONE_MINUTES, Ordering::SeqCst);
            "default"
        }
        TimezoneOption::Valid(minutes) => {
            TIMEZONE_MINUTES.store(minutes as i64, Ordering::SeqCst);
            "cmdline"
        }
        TimezoneOption::Invalid => {
            TIMEZONE_MINUTES.store(DEFAULT_TIMEZONE_MINUTES, Ordering::SeqCst);
            "invalid-cmdline-ignored"
        }
    };
    let offset = TIMEZONE_MINUTES.load(Ordering::SeqCst);
    match read_rtc_time() {
        Ok(time) => {
            BOOT_EPOCH_SECONDS.store(time.epoch_seconds, Ordering::SeqCst);
            BOOT_TICK.store(boot_tick, Ordering::SeqCst);
            RTC_VALID.store(true, Ordering::SeqCst);
            kprintln!(
                "FORGEFRAME: m5a clock source=rtc valid=yes time={:02}:{:02}:{:02} date={:04}-{:02}-{:02} epoch={} boot-tick={} timezone-minutes={} timezone-source={} ticks-hz={}",
                time.hour,
                time.minute,
                time.second,
                time.year,
                time.month,
                time.day,
                time.epoch_seconds,
                boot_tick,
                offset,
                timezone,
                crate::timer::TICK_HZ
            );
        }
        Err(reason) => {
            BOOT_EPOCH_SECONDS.store(FIXED_EPOCH_SECONDS, Ordering::SeqCst);
            BOOT_TICK.store(boot_tick, Ordering::SeqCst);
            RTC_VALID.store(false, Ordering::SeqCst);
            kprintln!(
                "FORGEFRAME: m5a clock source=fixed valid=no reason={} epoch={} boot-tick={} timezone-minutes={} timezone-source={} action=fallback-fixed-start",
                reason,
                FIXED_EPOCH_SECONDS,
                boot_tick,
                offset,
                timezone
            );
        }
    }
}

/// Current UTC wall time split into whole seconds and fractional ticks.
pub fn wall_time() -> (u64, u64, i64, bool) {
    let elapsed = crate::timer::ticks().saturating_sub(BOOT_TICK.load(Ordering::SeqCst));
    let hz = crate::timer::TICK_HZ.max(1);
    let boot = BOOT_EPOCH_SECONDS.load(Ordering::SeqCst);
    let seconds = boot.saturating_add(elapsed / hz);
    let fraction = elapsed % hz;
    (
        seconds,
        fraction,
        TIMEZONE_MINUTES.load(Ordering::SeqCst),
        RTC_VALID.load(Ordering::SeqCst),
    )
}

/// Gate-only: pin the wall clock to an exact tick anchor so the M4F gate can
/// check minute deadlines and timezone conversion deterministically.
#[cfg(feature = "m4f-gate-test")]
pub fn set_baseline_for_gate(epoch_seconds: u64) {
    BOOT_EPOCH_SECONDS.store(epoch_seconds, Ordering::SeqCst);
    BOOT_TICK.store(0, Ordering::SeqCst);
    // Preserve the boot-configured time zone offset so the gate also covers
    // local-time conversion through the boot option.
    RTC_VALID.store(true, Ordering::SeqCst);
}

/// Decode and timezone parser fixtures for the M4E/M5A gate image.
#[cfg(feature = "m4e-gate-test")]
pub fn selfcheck() -> bool {
    use crate::limine::parse_timezone_bytes;
    let bcd_24h = RawRtc {
        seconds: 0x59,
        minutes: 0x59,
        hours: 0x23,
        day: 0x31,
        month: 0x12,
        year: 0x26,
        century: 0x20,
        status_b: STATUS_B_24HOUR,
    };
    // 2026-12-31T23:59:59Z is 14 days plus 86399 seconds after the fixed
    // 2026-12-17T00:00:00Z start epoch.
    let ok_bcd = decode_raw(&bcd_24h)
        .map(|t| {
            t.epoch_seconds == FIXED_EPOCH_SECONDS + 14 * 86400 + 86399
                && t.year == 2026
        })
        .unwrap_or(false);
    let binary_12h_pm = RawRtc {
        seconds: 30,
        minutes: 4,
        hours: 0x80 | 12,
        day: 17,
        month: 12,
        year: 26,
        century: 20,
        status_b: STATUS_B_BINARY,
    };
    let ok_binary = decode_raw(&binary_12h_pm)
        .map(|t| t.hour == 12 && t.minute == 4 && t.second == 30)
        .unwrap_or(false);
    let binary_12h_am = RawRtc {
        hours: 12,
        ..binary_12h_pm
    };
    let ok_midnight = decode_raw(&binary_12h_am)
        .map(|t| t.hour == 0)
        .unwrap_or(false);
    let bad_day = RawRtc {
        day: 0x31,
        month: 0x02,
        ..bcd_24h
    };
    let bad_bcd = RawRtc {
        seconds: 0x6a,
        ..bcd_24h
    };
    let bad_hour = RawRtc {
        hours: 0x24,
        ..bcd_24h
    };
    let ok_rejects = decode_raw(&bad_day).is_err()
        && decode_raw(&bad_bcd).is_err()
        && decode_raw(&bad_hour).is_err();
    let ok_tz = parse_timezone_bytes(b"UTC") == Ok(0)
        && parse_timezone_bytes(b"+02:30") == Ok(150)
        && parse_timezone_bytes(b"-12:00") == Ok(-720)
        && parse_timezone_bytes(b"+14:00") == Ok(840)
        && parse_timezone_bytes(b"+14:01").is_err()
        && parse_timezone_bytes(b"-12:01").is_err()
        && parse_timezone_bytes(b"+2:00").is_err()
        && parse_timezone_bytes(b"+02:60").is_err();
    ok_bcd && ok_binary && ok_midnight && ok_rejects && ok_tz
}
