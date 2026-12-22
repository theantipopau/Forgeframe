//! USB descriptor parsing for xHCI enumeration.
//!
//! Every byte read from a device is untrusted. Descriptor lengths are checked
//! against both the enclosing `wTotalLength` and the buffer that was actually
//! read, zero-length descriptors are rejected, `wTotalLength` is bounded, and
//! endpoint addresses are validated before any endpoint context is built.

#![allow(dead_code)]

/// Largest configuration descriptor accepted from a device.
pub const MAX_CONFIG_LEN: usize = 1024;

pub const DRIVER_NONE: u8 = 0;
pub const DRIVER_KEYBOARD: u8 = 1;
pub const DRIVER_MOUSE: u8 = 2;

/// Parsed device descriptor fields used by enumeration.
#[derive(Clone, Copy)]
pub struct DeviceInfo {
    pub vendor: u16,
    pub product: u16,
    pub ep0_mps: u8,
}

/// Result of parsing a configuration descriptor. When `driver` is
/// [`DRIVER_NONE`], `reason` explains why no driver was bound.
#[derive(Clone, Copy)]
pub struct ConfigInfo {
    pub total: u16,
    pub config_value: u8,
    pub driver: u8,
    pub interface: u8,
    pub ep_addr: u8,
    pub ep_mps: u16,
    /// xHCI Interval field value derived from `bInterval`.
    pub ep_interval: u8,
    pub reason: &'static str,
}

impl ConfigInfo {
    const NONE: Self = Self {
        total: 0,
        config_value: 0,
        driver: DRIVER_NONE,
        interface: 0,
        ep_addr: 0,
        ep_mps: 0,
        ep_interval: 0,
        reason: "no-driver",
    };
}

/// Parse a standard device descriptor (18 bytes expected).
pub fn parse_device_descriptor(buf: &[u8]) -> Result<DeviceInfo, &'static str> {
    if buf.len() < 18 {
        return Err("device-descriptor-truncated");
    }
    let b_length = buf[0] as usize;
    if buf[1] != 1 {
        return Err("device-descriptor-type");
    }
    if b_length < 18 || b_length > buf.len() {
        return Err("device-descriptor-length");
    }
    let ep0_mps = buf[7];
    if !matches!(ep0_mps, 8 | 16 | 32 | 64) {
        return Err("device-ep0-mps");
    }
    Ok(DeviceInfo {
        vendor: u16::from_le_bytes([buf[8], buf[9]]),
        product: u16::from_le_bytes([buf[10], buf[11]]),
        ep0_mps,
    })
}

/// Convert a full/low-speed interrupt `bInterval` (frames, 1 ms units) into
/// the xHCI Endpoint Context Interval exponent (microframes, 125 us units):
/// floor(log2(bInterval * 8)), clamped to 3..=10 as xHCI requires.
fn interval_exponent(b_interval: u8) -> u8 {
    let microframes = (b_interval as u32).saturating_mul(8);
    let mut exponent = 0u8;
    let mut value = 1u32;
    while exponent < 15 && value.saturating_mul(2) <= microframes {
        value *= 2;
        exponent += 1;
    }
    if exponent < 3 {
        3
    } else if exponent > 10 {
        10
    } else {
        exponent
    }
}

#[allow(clippy::too_many_arguments)]
fn finalize_interface(
    selected: &mut Option<ConfigInfo>,
    none_reason: &mut &'static str,
    hid: Option<(u8, u8, u8, u8)>,
    interface: u8,
    endpoint: Option<(u8, u16, u8)>,
    had_endpoint_desc: bool,
    bad_endpoint: &'static str,
    total: u16,
    config_value: u8,
) {
    let Some((class, subclass, protocol, alternate)) = hid else {
        return;
    };
    if alternate != 0 {
        return;
    }
    if class == 9 {
        if *none_reason == "no-driver" {
            *none_reason = "hub-out-of-scope";
        }
        return;
    }
    if class != 3 || subclass != 1 {
        return;
    }
    let driver = match protocol {
        1 => DRIVER_KEYBOARD,
        2 => DRIVER_MOUSE,
        _ => {
            if *none_reason == "no-driver" {
                *none_reason = "unsupported-hid-protocol";
            }
            return;
        }
    };
    let Some((ep_addr, ep_mps, ep_interval)) = endpoint else {
        let reason = if !bad_endpoint.is_empty() {
            bad_endpoint
        } else if !had_endpoint_desc {
            "no-interrupt-in-endpoint"
        } else {
            "no-usable-endpoint"
        };
        if *none_reason == "no-driver" {
            *none_reason = reason;
        }
        return;
    };
    if selected.is_none() {
        *selected = Some(ConfigInfo {
            total,
            config_value,
            driver,
            interface,
            ep_addr,
            ep_mps,
            ep_interval,
            reason: "ok",
        });
    }
}

/// Parse a configuration descriptor buffer as untrusted input.
///
/// Structural errors return `Err`; a well-formed configuration that has no
/// supported interface returns `Ok` with `driver == DRIVER_NONE` and a reason.
pub fn parse_config_descriptor(buf: &[u8]) -> Result<ConfigInfo, &'static str> {
    if buf.len() < 9 {
        return Err("config-truncated");
    }
    if buf[0] < 9 || buf[1] != 2 {
        return Err("config-header");
    }
    let total = u16::from_le_bytes([buf[2], buf[3]]) as usize;
    if total < 9 {
        return Err("config-total-length");
    }
    if total > MAX_CONFIG_LEN {
        return Err("config-total-too-large");
    }
    if total > buf.len() {
        return Err("config-truncated");
    }
    if buf[4] == 0 {
        return Err("config-no-interfaces");
    }
    let config_value = buf[5];
    if config_value == 0 {
        return Err("config-value-zero");
    }
    let mut selected: Option<ConfigInfo> = None;
    let mut none_reason: &'static str = "no-driver";
    let mut current_hid: Option<(u8, u8, u8, u8)> = None;
    let mut current_interface = 0u8;
    let mut current_endpoint: Option<(u8, u16, u8)> = None;
    let mut current_had_endpoint_desc = false;
    let mut current_bad_endpoint: &'static str = "";
    let mut saw_config = false;
    let mut pos = 0usize;
    while pos < total {
        if pos + 2 > total {
            return Err("descriptor-truncated");
        }
        let b_length = buf[pos] as usize;
        if b_length == 0 {
            return Err("descriptor-zero-length");
        }
        if b_length < 2 {
            return Err("descriptor-bad-length");
        }
        if pos + b_length > total {
            return Err("descriptor-length-past-end");
        }
        let descriptor_type = buf[pos + 1];
        match descriptor_type {
            2 => {
                if pos != 0 || b_length < 9 {
                    return Err("config-header");
                }
                if u16::from_le_bytes([buf[pos + 2], buf[pos + 3]]) as usize != total {
                    return Err("config-total-mismatch");
                }
                saw_config = true;
            }
            4 => {
                if b_length < 9 {
                    return Err("interface-short");
                }
                finalize_interface(
                    &mut selected,
                    &mut none_reason,
                    current_hid.take(),
                    current_interface,
                    current_endpoint.take(),
                    current_had_endpoint_desc,
                    current_bad_endpoint,
                    total as u16,
                    config_value,
                );
                current_interface = buf[pos + 2];
                let alternate = buf[pos + 3];
                let class = buf[pos + 5];
                let subclass = buf[pos + 6];
                let protocol = buf[pos + 7];
                current_hid = Some((class, subclass, protocol, alternate));
                current_endpoint = None;
                current_had_endpoint_desc = false;
                current_bad_endpoint = "";
            }
            5 => {
                if b_length < 7 {
                    return Err("endpoint-short");
                }
                if current_hid.is_some() {
                    let address = buf[pos + 2];
                    let attributes = buf[pos + 3];
                    let raw_mps = u16::from_le_bytes([buf[pos + 4], buf[pos + 5]]) & 0x07ff;
                    let b_interval = buf[pos + 6];
                    let ep_number = address & 0x0f;
                    let is_in = address & 0x80 != 0;
                    let is_interrupt = attributes & 0x03 == 3;
                    current_had_endpoint_desc = true;
                    if !is_in || !is_interrupt || ep_number == 0 || ep_number > 15 {
                        if current_bad_endpoint.is_empty() {
                            current_bad_endpoint = if ep_number == 0 || ep_number > 15 {
                                "endpoint-address-invalid"
                            } else if !is_in {
                                "endpoint-not-in"
                            } else {
                                "endpoint-not-interrupt"
                            };
                        }
                    } else if current_endpoint.is_none() {
                        if raw_mps == 0 || raw_mps > 1024 {
                            if current_bad_endpoint.is_empty() {
                                current_bad_endpoint = "endpoint-mps";
                            }
                        } else {
                            let interval = interval_exponent(if b_interval == 0 { 1 } else { b_interval });
                            current_endpoint = Some((address, raw_mps, interval));
                        }
                    }
                }
            }
            _ => {}
        }
        pos += b_length;
    }
    if !saw_config {
        return Err("config-header");
    }
    finalize_interface(
        &mut selected,
        &mut none_reason,
        current_hid.take(),
        current_interface,
        current_endpoint.take(),
        current_had_endpoint_desc,
        current_bad_endpoint,
        total as u16,
        config_value,
    );
    if let Some(info) = selected {
        Ok(info)
    } else {
        let mut info = ConfigInfo::NONE;
        info.total = total as u16;
        info.config_value = config_value;
        info.reason = none_reason;
        Ok(info)
    }
}
