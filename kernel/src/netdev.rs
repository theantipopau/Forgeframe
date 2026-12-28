//! Network device facade for the net stack.
//!
//! Dispatches to virtio-net when that driver is bound (priority), otherwise to
//! the Intel e1000/e1000e driver. Gate helpers and the stack see one API, so
//! the same DHCP, ARP, ICMP, UDP and DNS code runs on either device.

#![allow(dead_code)]

use crate::e1000;
use crate::virtio_net;
pub use crate::virtio_net::{RxKind, RxRecord, RX_SLOT_BYTES, VIRTIO_NET_HDR_LEN};

pub fn backend_name() -> &'static str {
    if virtio_net::is_bound() {
        "virtio-net"
    } else if e1000::is_bound() {
        "e1000"
    } else {
        "none"
    }
}

pub fn is_present() -> bool {
    virtio_net::is_present() || e1000::is_present()
}

pub fn is_bound() -> bool {
    virtio_net::is_bound() || e1000::is_bound()
}

pub fn probe_reason() -> &'static str {
    if virtio_net::is_bound() {
        virtio_net::probe_reason()
    } else if e1000::is_bound() {
        e1000::probe_reason()
    } else if virtio_net::is_present() {
        virtio_net::probe_reason()
    } else if e1000::is_present() {
        e1000::probe_reason()
    } else {
        "no-device"
    }
}

pub fn init(hhdm: u64) -> Result<(), &'static str> {
    if virtio_net::is_bound() {
        return virtio_net::init(hhdm);
    }
    if e1000::is_bound() {
        return e1000::init(hhdm);
    }
    Err("no-device")
}

pub fn is_initialized() -> bool {
    if virtio_net::is_bound() {
        virtio_net::is_initialized()
    } else if e1000::is_bound() {
        e1000::is_initialized()
    } else {
        false
    }
}

pub fn mac() -> [u8; 6] {
    if virtio_net::is_bound() {
        virtio_net::mac()
    } else if e1000::is_bound() {
        e1000::mac()
    } else {
        virtio_net::mac()
    }
}

pub fn mac_source() -> &'static str {
    if virtio_net::is_bound() {
        virtio_net::mac_source()
    } else if e1000::is_bound() {
        e1000::mac_source()
    } else {
        "none"
    }
}

pub fn completion_name() -> &'static str {
    if virtio_net::is_bound() {
        virtio_net::completion_name()
    } else if e1000::is_bound() {
        e1000::completion_name()
    } else {
        "none"
    }
}

pub fn rx_queue_size() -> u16 {
    if virtio_net::is_bound() {
        virtio_net::rx_queue_size()
    } else if e1000::is_bound() {
        e1000::rx_queue_size()
    } else {
        0
    }
}

pub fn tx_queue_size() -> u16 {
    if virtio_net::is_bound() {
        virtio_net::tx_queue_size()
    } else if e1000::is_bound() {
        e1000::tx_queue_size()
    } else {
        0
    }
}

pub fn rx_frames() -> u64 {
    if virtio_net::is_bound() {
        virtio_net::rx_frames()
    } else {
        e1000::rx_frames()
    }
}

pub fn tx_frames() -> u64 {
    if virtio_net::is_bound() {
        virtio_net::tx_frames()
    } else {
        e1000::tx_frames()
    }
}

pub fn tx_completed() -> u64 {
    if virtio_net::is_bound() {
        virtio_net::tx_completed()
    } else {
        e1000::tx_completed()
    }
}

pub fn rx_queue_drops() -> u64 {
    if virtio_net::is_bound() {
        virtio_net::rx_queue_drops()
    } else {
        e1000::rx_queue_drops()
    }
}

pub fn irq_count() -> u64 {
    if virtio_net::is_bound() {
        virtio_net::irq_count()
    } else {
        e1000::irq_count()
    }
}

pub fn irq_generation() -> u64 {
    if virtio_net::is_bound() {
        virtio_net::irq_generation()
    } else {
        e1000::irq_generation()
    }
}

pub fn owned_frame_count() -> usize {
    if virtio_net::is_initialized() || virtio_net::is_bound() {
        virtio_net::owned_frame_count()
    } else if e1000::is_bound() {
        e1000::owned_frame_count()
    } else {
        0
    }
}

pub fn handle_irq() {
    if virtio_net::is_bound() {
        virtio_net::handle_irq();
    } else if e1000::is_bound() {
        e1000::handle_irq();
    }
}

pub fn service() {
    if virtio_net::is_bound() {
        virtio_net::service();
    } else if e1000::is_bound() {
        e1000::service();
    }
}

pub fn pop_rx(out: &mut [u8; RX_SLOT_BYTES]) -> Option<RxRecord> {
    if virtio_net::is_bound() {
        virtio_net::pop_rx(out)
    } else if e1000::is_bound() {
        e1000::pop_rx(out)
    } else {
        None
    }
}

pub fn transmit(frame: &[u8]) -> Result<(), &'static str> {
    if virtio_net::is_bound() {
        virtio_net::transmit(frame)
    } else if e1000::is_bound() {
        e1000::transmit(frame)
    } else {
        Err("no-device")
    }
}

pub fn teardown() -> Result<(), &'static str> {
    if virtio_net::is_bound() {
        virtio_net::teardown()
    } else if e1000::is_bound() {
        e1000::teardown()
    } else {
        Ok(())
    }
}
