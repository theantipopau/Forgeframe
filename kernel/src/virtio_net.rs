//! Milestone 5B: modern virtio 1.x PCI virtio-net driver.
//!
//! Two virtqueues (RX 0, TX 1), each at most 16 entries. All descriptor tables,
//! avail/used rings, receive buffers and transmit buffers are frames owned by
//! this driver; only their physical addresses are written into the device.
//! Completion is interrupt driven: MSI-X (one vector shared by both queues) is
//! preferred, otherwise the legacy PCI INTx line is routed through the IOAPIC.
//! Polling is only a documented fallback when both interrupt paths fail.
//!
//! The interrupt handler is deliberately small: it clears the INTx source when
//! needed, copies completed receive frames into a bounded static queue and
//! reposts their buffers, then increments a generation counter. It allocates
//! nothing, takes no lock, parses nothing and prints nothing. The scheduler
//! drains that queue and processes frames in a scheduler-visible context.
//!
//! The device is untrusted: every used-ring index, descriptor id and used
//! length is bounds-checked with checked arithmetic before any copy or repost.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{cpu, idt, paging};
use crate::arch::x86_64::paging::Permissions;
use crate::ioapic;
use crate::kprintln;
use crate::memory::frames;
use crate::pci::{PciConfig, PciDevice, PCI_BAR_SLOT_BYTES, PCI_NET_MMIO_VIRT_BASE};

pub const MAX_QUEUE_SIZE: u16 = 16;
pub const RX_BUFFERS: usize = 16;
pub const TX_BUFFERS: usize = 8;
pub const RX_BUF_BYTES: usize = 2048;
#[allow(dead_code)]
pub const TX_BUF_BYTES: usize = 2048;
/// Maximum Ethernet frame handed to the driver for transmission (without FCS).
pub const MAX_TX_FRAME: usize = 1514;
/// The modern virtio-net header is 12 bytes with VERSION_1.
pub const VIRTIO_NET_HDR_LEN: usize = 12;
/// Bounded RX queue slot payload: virtio header plus Ethernet frame. Frames
/// larger than this are recorded as oversize and dropped in poll context.
pub const RX_SLOT_BYTES: usize = 1600;
/// Bounded receive queue filled by the interrupt handler.
pub const RX_QUEUE_CAP: usize = 8;

const RX_QUEUE_INDEX: u16 = 0;
const TX_QUEUE_INDEX: u16 = 1;

const RX_BUF_FRAMES: usize = RX_BUFFERS; // one 4 KiB frame per receive buffer
const TX_BUF_FRAMES: usize = TX_BUFFERS; // one 4 KiB frame per transmit buffer
const FRAME_RX_DESC: usize = 0;
const FRAME_RX_AVAIL: usize = 1;
const FRAME_RX_USED: usize = 2;
const FRAME_TX_DESC: usize = 3;
const FRAME_TX_AVAIL: usize = 4;
const FRAME_TX_USED: usize = 5;
const FRAME_RX_BUF: usize = 6;
const FRAME_TX_BUF: usize = FRAME_RX_BUF + RX_BUF_FRAMES;
const DMA_FRAME_COUNT: usize = FRAME_TX_BUF + TX_BUF_FRAMES;

// virtio status bits.
const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;
const STATUS_DEVICE_NEEDS_RESET: u8 = 64;
const STATUS_FAILED: u8 = 128;

// virtio descriptor flags.
const DESC_WRITE: u16 = 2;

// virtio-net feature bits (low word).
const VIRTIO_NET_F_MAC: u32 = 1 << 5;

// virtio PCI capability cfg_type values.
const VIRTIO_PCI_CAP_COMMON_CFG: u8 = 1;
const VIRTIO_PCI_CAP_NOTIFY_CFG: u8 = 2;
const VIRTIO_PCI_CAP_ISR_CFG: u8 = 3;
const VIRTIO_PCI_CAP_DEVICE_CFG: u8 = 4;
const VIRTIO_PCI_CAP_VENDOR: u8 = 0x09;
const PCI_CAP_MSIX: u8 = 0x11;
const PCI_COMMAND_INTERRUPT_DISABLE: u16 = 1 << 10;
const MSIX_CTRL_ENABLE: u16 = 1 << 15;
const MSIX_CTRL_MASKALL: u16 = 1 << 14;
const MSI_ADDR_BASE: u32 = 0xFEE0_0000;
const VIRTIO_MSI_NO_VECTOR: u16 = 0xffff;

/// Fallback MAC used only if the device config has no valid unicast address.
const FALLBACK_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

#[derive(Clone, Copy, PartialEq, Eq)]
enum IrqMode {
    Polled,
    Msix,
    Intx,
}

impl IrqMode {
    fn name(self) -> &'static str {
        match self {
            IrqMode::Polled => "polled",
            IrqMode::Msix => "msix",
            IrqMode::Intx => "intx",
        }
    }
}

#[derive(Clone, Copy)]
struct MsixCap {
    offset: u16,
    bar: u8,
    table_offset: u32,
    entries: u16,
}

#[derive(Clone, Copy)]
struct VirtioCap {
    bar: u8,
    offset: u32,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct VirtqAvail {
    flags: u16,
    idx: u16,
    ring: [u16; MAX_QUEUE_SIZE as usize],
    used_event: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

#[repr(C)]
struct VirtqUsed {
    flags: u16,
    idx: u16,
    ring: [VirtqUsedElem; MAX_QUEUE_SIZE as usize],
    avail_event: u16,
}

struct VirtioNetState {
    probed: bool,
    bus: u8,
    device: u8,
    function: u8,
    hhdm: u64,
    common_virt: u64,
    notify_virt: u64,
    notify_len: u32,
    notify_multiplier: u32,
    notify_addrs: [u64; 2],
    device_virt: u64,
    config: PciConfig,
    irq_mode: IrqMode,
    isr_virt: u64,
    msix_cap: Option<MsixCap>,
    msix_table_virt: u64,
    irq_line: u8,
    irq_pin: u8,
    msix_enabled: bool,
    rx_queue_size: u16,
    tx_queue_size: u16,
    mac: [u8; 6],
    mac_source: &'static str,
    initialized: bool,
    faulted: bool,
    rx_avail_idx: u16,
    rx_last_used: u16,
    tx_avail_idx: u16,
    tx_last_used: u16,
    tx_in_use: u32,
    frames: [u64; DMA_FRAME_COUNT],
    owned_count: usize,
}

impl VirtioNetState {
    const fn new() -> Self {
        Self {
            probed: false,
            bus: 0,
            device: 0,
            function: 0,
            hhdm: 0,
            common_virt: 0,
            notify_virt: 0,
            notify_len: 0,
            notify_multiplier: 0,
            notify_addrs: [0; 2],
            device_virt: 0,
            config: PciConfig::legacy(),
            irq_mode: IrqMode::Polled,
            isr_virt: 0,
            msix_cap: None,
            msix_table_virt: 0,
            irq_line: 0xff,
            irq_pin: 0,
            msix_enabled: false,
            rx_queue_size: 0,
            tx_queue_size: 0,
            mac: FALLBACK_MAC,
            mac_source: "fallback",
            initialized: false,
            faulted: false,
            rx_avail_idx: 0,
            rx_last_used: 0,
            tx_avail_idx: 0,
            tx_last_used: 0,
            tx_in_use: 0,
            frames: [0; DMA_FRAME_COUNT],
            owned_count: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RxKind {
    Frame,
    Oversize,
    TooShort,
}

#[derive(Clone, Copy)]
pub struct RxRecord {
    pub kind: RxKind,
    /// Used-ring length reported by the device (includes the virtio header).
    pub len: usize,
}

#[derive(Clone, Copy)]
struct RxSlot {
    len: u16,
    kind: u8,
    data: [u8; RX_SLOT_BYTES],
}

const SLOT_KIND_FRAME: u8 = 0;
const SLOT_KIND_OVERSIZE: u8 = 1;
const SLOT_KIND_TOO_SHORT: u8 = 2;

static mut STATE: VirtioNetState = VirtioNetState::new();
const PROBE_ABSENT: u64 = 0;
const PROBE_BOUND: u64 = 1;
const PROBE_FAILED: u64 = 2;
static PROBE_STATE: AtomicU64 = AtomicU64::new(PROBE_ABSENT);
static mut PROBE_REASON: &'static str = "no-device";
static IRQ_GENERATION: AtomicU64 = AtomicU64::new(0);
static IRQ_DELIVERED: AtomicU64 = AtomicU64::new(0);
static RX_FRAMES: AtomicU64 = AtomicU64::new(0);
static TX_FRAMES: AtomicU64 = AtomicU64::new(0);
static TX_COMPLETED: AtomicU64 = AtomicU64::new(0);
static RX_QUEUE_DROPS: AtomicU64 = AtomicU64::new(0);

static mut RX_SLOTS: [RxSlot; RX_QUEUE_CAP] = [RxSlot {
    len: 0,
    kind: 0,
    data: [0; RX_SLOT_BYTES],
}; RX_QUEUE_CAP];
static RX_HEAD: AtomicU64 = AtomicU64::new(0);
static RX_TAIL: AtomicU64 = AtomicU64::new(0);

fn state_mut() -> &'static mut VirtioNetState {
    // SAFETY: single core; probe/init/teardown run at boot or in gate context
    // with IF=0, the IRQ handler and poll path run with IF=0 on the same core.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

fn state_ref() -> &'static VirtioNetState {
    // SAFETY: as `state_mut`.
    unsafe { &*core::ptr::addr_of!(STATE) }
}

fn set_probe_state(state: u64, reason: &'static str) {
    // SAFETY: single core, written once during PCI enumeration at boot.
    unsafe {
        *core::ptr::addr_of_mut!(PROBE_REASON) = reason;
    }
    PROBE_STATE.store(state, Ordering::SeqCst);
}

pub fn is_present() -> bool {
    PROBE_STATE.load(Ordering::SeqCst) != PROBE_ABSENT
}

pub fn is_bound() -> bool {
    PROBE_STATE.load(Ordering::SeqCst) == PROBE_BOUND
}

pub fn probe_reason() -> &'static str {
    // SAFETY: written once during probe before PCI enumeration returns.
    unsafe { *core::ptr::addr_of!(PROBE_REASON) }
}

pub fn is_initialized() -> bool {
    let state = state_ref();
    state.initialized && !state.faulted
}

pub fn mac() -> [u8; 6] {
    state_ref().mac
}

#[allow(dead_code)]
pub fn mac_source() -> &'static str {
    state_ref().mac_source
}

pub fn completion_name() -> &'static str {
    state_ref().irq_mode.name()
}

#[allow(dead_code)]
pub fn rx_queue_size() -> u16 {
    state_ref().rx_queue_size
}

#[allow(dead_code)]
pub fn tx_queue_size() -> u16 {
    state_ref().tx_queue_size
}

pub fn rx_frames() -> u64 {
    RX_FRAMES.load(Ordering::Relaxed)
}

pub fn tx_frames() -> u64 {
    TX_FRAMES.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn tx_completed() -> u64 {
    TX_COMPLETED.load(Ordering::Relaxed)
}

pub fn rx_queue_drops() -> u64 {
    RX_QUEUE_DROPS.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn irq_count() -> u64 {
    IRQ_DELIVERED.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn irq_generation() -> u64 {
    IRQ_GENERATION.load(Ordering::SeqCst)
}

#[allow(dead_code)]
pub fn owned_frame_count() -> usize {
    state_ref().owned_count
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn mmio_read8(address: u64) -> u8 {
    // SAFETY: address is inside a mapped, walker-verified uncached MMIO page.
    unsafe { core::ptr::read_volatile(address as *const u8) }
}

fn mmio_read16(address: u64) -> u16 {
    // SAFETY: as `mmio_read8`, 2-byte aligned.
    unsafe { core::ptr::read_volatile(address as *const u16) }
}

fn mmio_read32(address: u64) -> u32 {
    // SAFETY: as `mmio_read8`, 4-byte aligned.
    unsafe { core::ptr::read_volatile(address as *const u32) }
}

fn mmio_write8(address: u64, value: u8) {
    // SAFETY: as `mmio_read8`.
    unsafe { core::ptr::write_volatile(address as *mut u8, value) }
}

fn mmio_write16(address: u64, value: u16) {
    // SAFETY: as `mmio_read8`.
    unsafe { core::ptr::write_volatile(address as *mut u16, value) }
}

fn mmio_write32(address: u64, value: u32) {
    // SAFETY: as `mmio_read8`.
    unsafe { core::ptr::write_volatile(address as *mut u32, value) }
}

fn mmio_write64(address: u64, value: u64) {
    // SAFETY: as `mmio_read8`, 8-byte aligned.
    unsafe { core::ptr::write_volatile(address as *mut u64, value) }
}

fn read_volatile_u64(address: u64) -> u64 {
    // SAFETY: address is in the verified uncached MMIO common config page and
    // is 8-byte aligned.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

/// Parse the modern PCI capabilities and map the referenced BAR pages.
pub fn probe(device: &PciDevice, config: &PciConfig, hhdm: u64) -> Result<(), &'static str> {
    match probe_inner(device, config, hhdm) {
        Ok(()) => {
            set_probe_state(PROBE_BOUND, "ok");
            Ok(())
        }
        Err(reason) => {
            set_probe_state(PROBE_FAILED, reason);
            Err(reason)
        }
    }
}

fn include_region(
    regions: &mut [Option<(u32, u32)>; 6],
    device: &PciDevice,
    bar: u8,
    offset: u32,
    length: u32,
) -> Result<(), &'static str> {
    if bar >= 6 {
        return Err("bad-virtio-cap-bar");
    }
    if device.bar_io[bar as usize] {
        return Err("virtio-cap-on-io-bar");
    }
    if device.bars[bar as usize] == 0 || device.bars[bar as usize] & 0xfff != 0 {
        return Err("bad-virtio-bar-base");
    }
    if length == 0 || offset.checked_add(length).is_none() {
        return Err("bad-virtio-cap-range");
    }
    let page_start = offset & !0xfff;
    let end = offset.checked_add(length).ok_or("bad-virtio-cap-range")?;
    if end.checked_sub(page_start).is_none() || (end - page_start) as u64 > PCI_BAR_SLOT_BYTES {
        return Err("bad-virtio-cap-range");
    }
    regions[bar as usize] = match regions[bar as usize] {
        None => Some((page_start, end)),
        Some((old_start, old_end)) => Some((old_start.min(page_start), old_end.max(end))),
    };
    Ok(())
}

fn probe_inner(device: &PciDevice, config: &PciConfig, hhdm: u64) -> Result<(), &'static str> {
    let status = config.read16(device.bus, device.device, device.function, 0x06);
    if status & 0x10 == 0 {
        return Err("no-pci-capabilities");
    }
    let mut pointer = config.read8(device.bus, device.device, device.function, 0x34) as u16;
    let mut seen = 0u32;
    let mut common: Option<VirtioCap> = None;
    let mut notify: Option<VirtioCap> = None;
    let mut isr: Option<VirtioCap> = None;
    let mut net_cfg: Option<VirtioCap> = None;
    let mut msix: Option<MsixCap> = None;
    let mut multiplier = 0u32;
    while pointer != 0 {
        seen += 1;
        if seen > 48 {
            return Err("capability-loop");
        }
        if pointer < 0x40 || pointer > 0xfc || pointer & 3 != 0 {
            return Err("bad-capability-pointer");
        }
        let Some(end) = pointer.checked_add(16) else {
            return Err("bad-capability-pointer");
        };
        if end > 0x100 {
            return Err("bad-capability-pointer");
        }
        let id = config.read8(device.bus, device.device, device.function, pointer);
        let next = config.read8(device.bus, device.device, device.function, pointer + 1);
        if id == VIRTIO_PCI_CAP_VENDOR {
            let cap_len = config.read8(device.bus, device.device, device.function, pointer + 2);
            let cfg_type = config.read8(device.bus, device.device, device.function, pointer + 3);
            let bar = config.read8(device.bus, device.device, device.function, pointer + 4);
            let offset = config.read32(device.bus, device.device, device.function, pointer + 8);
            let length = config.read32(device.bus, device.device, device.function, pointer + 12);
            match cfg_type {
                VIRTIO_PCI_CAP_COMMON_CFG
                | VIRTIO_PCI_CAP_NOTIFY_CFG
                | VIRTIO_PCI_CAP_ISR_CFG
                | VIRTIO_PCI_CAP_DEVICE_CFG => {
                    let min_cap_len = if cfg_type == VIRTIO_PCI_CAP_NOTIFY_CFG {
                        20
                    } else {
                        16
                    };
                    if cap_len < min_cap_len {
                        return Err("bad-virtio-cap-length");
                    }
                    if bar >= 6 {
                        return Err("bad-virtio-cap-bar");
                    }
                    if length == 0 || offset.checked_add(length).is_none() {
                        return Err("bad-virtio-cap-range");
                    }
                    if cfg_type == VIRTIO_PCI_CAP_DEVICE_CFG && length < 6 {
                        return Err("bad-net-config-length");
                    }
                    let cap = VirtioCap {
                        bar,
                        offset,
                        length,
                    };
                    match cfg_type {
                        VIRTIO_PCI_CAP_COMMON_CFG => {
                            if common.is_some() {
                                return Err("duplicate-virtio-capability");
                            }
                            common = Some(cap);
                        }
                        VIRTIO_PCI_CAP_NOTIFY_CFG => {
                            if notify.is_some() {
                                return Err("duplicate-virtio-capability");
                            }
                            multiplier = config.read32(
                                device.bus,
                                device.device,
                                device.function,
                                pointer + 16,
                            );
                            if multiplier == 0 {
                                return Err("bad-notify-multiplier");
                            }
                            notify = Some(cap);
                        }
                        VIRTIO_PCI_CAP_ISR_CFG => {
                            if isr.is_some() {
                                return Err("duplicate-virtio-capability");
                            }
                            isr = Some(cap);
                        }
                        VIRTIO_PCI_CAP_DEVICE_CFG => {
                            if net_cfg.is_some() {
                                return Err("duplicate-virtio-capability");
                            }
                            net_cfg = Some(cap);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        } else if id == PCI_CAP_MSIX {
            let control = config.read16(device.bus, device.device, device.function, pointer + 2);
            let table = config.read32(device.bus, device.device, device.function, pointer + 4);
            let entries = (control & 0x07ff) as u32 + 1;
            let table_bar = (table & 7) as u8;
            let table_offset = table & !7;
            let table_bytes = entries.saturating_mul(16);
            if entries <= 256
                && table_bar < 6
                && !device.bar_io[table_bar as usize]
                && table_offset.checked_add(table_bytes).is_some()
                && (table_offset as u64 + table_bytes as u64) <= PCI_BAR_SLOT_BYTES
            {
                msix = Some(MsixCap {
                    offset: pointer,
                    bar: table_bar,
                    table_offset,
                    entries: entries as u16,
                });
            }
        }
        pointer = next as u16;
    }
    let common = common.ok_or("missing-common-capability")?;
    let notify = notify.ok_or("missing-notify-capability")?;
    let net_cfg = net_cfg.ok_or("missing-device-capability")?;
    if common.length < 28 {
        return Err("bad-virtio-cap-length");
    }

    let mut regions: [Option<(u32, u32)>; 6] = [None; 6];
    for cap in [common, notify, net_cfg] {
        include_region(&mut regions, device, cap.bar, cap.offset, cap.length)?;
    }
    if let Some(cap) = isr {
        include_region(&mut regions, device, cap.bar, cap.offset, cap.length)?;
    }
    if let Some(info) = msix {
        include_region(
            &mut regions,
            device,
            info.bar,
            info.table_offset,
            (info.entries as u32) * 16,
        )?;
    }

    let mut mapped_virt = [0u64; 6];
    for bar in 0..6 {
        let Some((start, end)) = regions[bar] else {
            continue;
        };
        let bar_base = device.bars[bar];
        let page_start = (start & !0xfff) as u64;
        let mapped_end = ((end as u64) + 0xfff) & !0xfff;
        if mapped_end > page_start + PCI_BAR_SLOT_BYTES {
            return Err("bad-virtio-cap-range");
        }
        if bar_base.checked_add(mapped_end).is_none() {
            return Err("bad-virtio-bar-address");
        }
        let virt_base = PCI_NET_MMIO_VIRT_BASE + bar as u64 * PCI_BAR_SLOT_BYTES;
        let mut page = page_start;
        let mut pages = 0u64;
        while page < mapped_end {
            let phys = bar_base + page;
            let virt = virt_base + page;
            if !paging::map_active_4k(virt, phys, Permissions::io(), hhdm) {
                return Err("mmio-map-failed");
            }
            let mapping = paging::probe(virt, Some(hhdm));
            if !mapping.walked
                || !mapping.mapped
                || mapping.physical != phys
                || !mapping.writable
                || !mapping.no_execute
                || !mapping.uncached
                || !mapping.pcd
                || !mapping.pwt
                || mapping.user
            {
                return Err("mmio-walk-failed");
            }
            page += 4096;
            pages += 1;
        }
        mapped_virt[bar] = virt_base;
        kprintln!(
            "FORGEFRAME: m5b mmio device=virtio-net bar={} phys=0x{:x} virt=0x{:x} pages={} pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes",
            bar,
            bar_base + page_start,
            virt_base + page_start,
            pages
        );
    }

    let common_virt = mapped_virt[common.bar as usize] + common.offset as u64;
    let notify_virt = mapped_virt[notify.bar as usize] + notify.offset as u64;
    let device_virt = mapped_virt[net_cfg.bar as usize] + net_cfg.offset as u64;
    let isr_virt = match isr {
        Some(cap) => mapped_virt[cap.bar as usize] + cap.offset as u64,
        None => 0,
    };
    let msix_table_virt = match msix {
        Some(info) => mapped_virt[info.bar as usize] + info.table_offset as u64,
        None => 0,
    };
    if common_virt & 3 != 0 || device_virt & 3 != 0 || notify_virt & 1 != 0 {
        return Err("virtio-cap-misaligned");
    }

    let command = config.read16(device.bus, device.device, device.function, 0x04);
    let wanted = command | 0x0006;
    if !config.write16(device.bus, device.device, device.function, 0x04, wanted) {
        return Err("pci-config-write-failed");
    }
    let readback = config.read16(device.bus, device.device, device.function, 0x04);
    if readback & 0x0006 != 0x0006 {
        return Err("pci-command-failed");
    }

    let state = state_mut();
    *state = VirtioNetState::new();
    state.probed = true;
    state.bus = device.bus;
    state.device = device.device;
    state.function = device.function;
    state.hhdm = hhdm;
    state.common_virt = common_virt;
    state.notify_virt = notify_virt;
    state.notify_len = notify.length;
    state.notify_multiplier = multiplier;
    state.device_virt = device_virt;
    state.config = *config;
    state.irq_mode = IrqMode::Polled;
    state.isr_virt = isr_virt;
    state.msix_cap = msix;
    state.msix_table_virt = msix_table_virt;
    state.irq_line = config.read8(device.bus, device.device, device.function, 0x3c);
    state.irq_pin = config.read8(device.bus, device.device, device.function, 0x3d);
    state.msix_enabled = false;
    Ok(())
}

fn reset_device(state: &VirtioNetState) -> bool {
    let common = state.common_virt;
    mmio_write8(common + 20, 0);
    let mut spins = 0u32;
    while spins < 100_000 {
        if mmio_read8(common + 20) == 0 {
            return true;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    false
}

fn own_frame(state: &mut VirtioNetState) -> Result<u64, &'static str> {
    if state.owned_count >= DMA_FRAME_COUNT {
        return Err("dma-frame-list-full");
    }
    let Some(physical) = frames::alloc_frame() else {
        return Err("out-of-dma-frames");
    };
    state.frames[state.owned_count] = physical;
    state.owned_count += 1;
    // SAFETY: the frame was just allocated to this driver, is in the direct
    // map, and no other reference exists. Zeroing keeps rings deterministic.
    unsafe {
        core::ptr::write_bytes((state.hhdm + physical) as *mut u8, 0, 4096);
    }
    Ok(physical)
}

fn release_frames(state: &mut VirtioNetState) -> bool {
    let mut ok = true;
    while state.owned_count > 0 {
        state.owned_count -= 1;
        let physical = state.frames[state.owned_count];
        state.frames[state.owned_count] = 0;
        if physical == 0 || frames::free_frame(physical).is_err() {
            ok = false;
        }
    }
    ok
}

fn disable_irq(state: &mut VirtioNetState) {
    let (bus, device, function) = (state.bus, state.device, state.function);
    match state.irq_mode {
        IrqMode::Msix => {
            if state.msix_table_virt != 0 {
                mmio_write32(state.msix_table_virt + 12, 1);
            }
            if let Some(cap) = state.msix_cap {
                let control = state.config.read16(bus, device, function, cap.offset + 2);
                let _ = state.config.write16(
                    bus,
                    device,
                    function,
                    cap.offset + 2,
                    control & !(MSIX_CTRL_ENABLE | MSIX_CTRL_MASKALL),
                );
            }
            if state.common_virt != 0 {
                mmio_write16(state.common_virt + 22, RX_QUEUE_INDEX);
                mmio_write16(state.common_virt + 26, VIRTIO_MSI_NO_VECTOR);
                mmio_write16(state.common_virt + 22, TX_QUEUE_INDEX);
                mmio_write16(state.common_virt + 26, VIRTIO_MSI_NO_VECTOR);
                mmio_write16(state.common_virt + 16, VIRTIO_MSI_NO_VECTOR);
            }
        }
        IrqMode::Intx => {
            if state.irq_line != 0xff {
                let _ = ioapic::mask_irq(state.irq_line);
            }
            let command = state.config.read16(bus, device, function, 0x04);
            let _ = state.config.write16(
                bus,
                device,
                function,
                0x04,
                command | PCI_COMMAND_INTERRUPT_DISABLE,
            );
        }
        IrqMode::Polled => {}
    }
    state.msix_enabled = false;
    state.irq_mode = IrqMode::Polled;
}

fn try_enable_msix(state: &mut VirtioNetState) -> Result<(), &'static str> {
    let Some(cap) = state.msix_cap else {
        return Err("no-msix-capability");
    };
    if cap.entries == 0 || state.msix_table_virt == 0 || state.common_virt == 0 {
        return Err("no-msix-table");
    }
    let bus = state.bus;
    let device = state.device;
    let function = state.function;
    let apic_id = cpu::initial_apic_id();
    let address = MSI_ADDR_BASE | ((apic_id as u32) << 12);
    // Entry 0: APIC ID destination, fixed delivery mode, the net vector, unmasked.
    mmio_write32(state.msix_table_virt, address);
    mmio_write32(state.msix_table_virt + 4, 0);
    mmio_write32(state.msix_table_virt + 8, idt::NET_VECTOR as u32);
    mmio_write32(state.msix_table_virt + 12, 0);
    core::sync::atomic::fence(Ordering::SeqCst);
    let control = state.config.read16(bus, device, function, cap.offset + 2);
    let wanted = (control | MSIX_CTRL_ENABLE) & !MSIX_CTRL_MASKALL;
    if !state
        .config
        .write16(bus, device, function, cap.offset + 2, wanted)
    {
        return Err("msix-config-write");
    }
    let readback = state.config.read16(bus, device, function, cap.offset + 2);
    if readback & MSIX_CTRL_ENABLE == 0 {
        let _ = state.config.write16(
            bus,
            device,
            function,
            cap.offset + 2,
            readback & !MSIX_CTRL_ENABLE,
        );
        return Err("msix-enable-readback");
    }
    for queue in [RX_QUEUE_INDEX, TX_QUEUE_INDEX] {
        mmio_write16(state.common_virt + 22, queue);
        mmio_write16(state.common_virt + 26, 0);
        if mmio_read16(state.common_virt + 26) != 0 {
            let _ = state.config.write16(
                bus,
                device,
                function,
                cap.offset + 2,
                readback & !MSIX_CTRL_ENABLE,
            );
            return Err("msix-queue-vector");
        }
    }
    mmio_write16(state.common_virt + 16, VIRTIO_MSI_NO_VECTOR);
    state.msix_enabled = true;
    state.irq_mode = IrqMode::Msix;
    Ok(())
}

fn try_enable_intx(state: &mut VirtioNetState) -> Result<(), &'static str> {
    if state.isr_virt == 0 {
        return Err("no-isr-capability");
    }
    if state.irq_pin == 0 || state.irq_pin > 4 || state.irq_line == 0xff {
        return Err("no-pci-interrupt-line");
    }
    if !ioapic::program_irq(state.irq_line, idt::NET_VECTOR as u8) {
        return Err("intx-route-failed");
    }
    let bus = state.bus;
    let device = state.device;
    let function = state.function;
    let command = state.config.read16(bus, device, function, 0x04);
    if !state.config.write16(
        bus,
        device,
        function,
        0x04,
        command & !PCI_COMMAND_INTERRUPT_DISABLE,
    ) {
        let _ = ioapic::mask_irq(state.irq_line);
        return Err("intx-command-write");
    }
    let readback = state.config.read16(bus, device, function, 0x04);
    if readback & PCI_COMMAND_INTERRUPT_DISABLE != 0 {
        let _ = ioapic::mask_irq(state.irq_line);
        return Err("intx-command-readback");
    }
    state.irq_mode = IrqMode::Intx;
    Ok(())
}

fn setup_queue(
    state: &VirtioNetState,
    queue_index: u16,
    desc_frame: usize,
    avail_frame: usize,
    used_frame: usize,
) -> Result<(u16, u64), &'static str> {
    let common = state.common_virt;
    mmio_write16(common + 22, queue_index);
    if mmio_read16(common + 22) != queue_index {
        return Err("virtio-queue-select");
    }
    let max_queue = mmio_read16(common + 24);
    let queue_size = if max_queue >= MAX_QUEUE_SIZE {
        MAX_QUEUE_SIZE
    } else if max_queue >= 4 && max_queue.is_power_of_two() {
        max_queue
    } else {
        return Err("virtio-bad-queue-size");
    };
    mmio_write16(common + 24, queue_size);
    if mmio_read16(common + 24) != queue_size {
        return Err("virtio-queue-size-rejected");
    }
    let notify_off = mmio_read16(common + 30);
    let notify_delta = (notify_off as u64)
        .checked_mul(state.notify_multiplier as u64)
        .ok_or("notify-offset-overflow")?;
    if notify_delta
        .checked_add(2)
        .map_or(true, |end| end > state.notify_len as u64)
    {
        return Err("notify-offset-out-of-range");
    }
    let notify_addr = state
        .notify_virt
        .checked_add(notify_delta)
        .ok_or("notify-address-overflow")?;
    let desc_phys = state.frames[desc_frame];
    let avail_phys = state.frames[avail_frame];
    let used_phys = state.frames[used_frame];
    mmio_write64(common + 32, desc_phys);
    mmio_write64(common + 40, avail_phys);
    mmio_write64(common + 48, used_phys);
    if read_volatile_u64(common + 32) != desc_phys
        || read_volatile_u64(common + 40) != avail_phys
        || read_volatile_u64(common + 48) != used_phys
    {
        return Err("virtio-queue-address-readback");
    }
    mmio_write16(common + 28, 1);
    if mmio_read16(common + 28) != 1 {
        return Err("virtio-queue-enable-failed");
    }
    Ok((queue_size, notify_addr))
}

/// Initialise the bound virtio-net device: negotiate VIRTIO_F_VERSION_1 (and
/// VIRTIO_NET_F_MAC when offered), set up the RX and TX queues, own every DMA
/// frame, read the MAC from device config, and enable the device.
pub fn init(hhdm: u64) -> Result<(), &'static str> {
    let state = state_mut();
    if state.initialized {
        return Err("already-initialized");
    }
    if !state.probed {
        return Err("not-probed");
    }
    state.hhdm = hhdm;
    let result = init_device(state, hhdm);
    if result.is_err() {
        disable_irq(state);
        let _ = reset_device(state);
        let _ = release_frames(state);
        state.initialized = false;
    }
    result
}

fn init_device(state: &mut VirtioNetState, hhdm: u64) -> Result<(), &'static str> {
    let common = state.common_virt;
    if !reset_device(state) {
        return Err("reset-timeout");
    }
    mmio_write8(common + 20, STATUS_ACKNOWLEDGE);
    mmio_write8(common + 20, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
    if mmio_read8(common + 20) & (STATUS_ACKNOWLEDGE | STATUS_DRIVER)
        != STATUS_ACKNOWLEDGE | STATUS_DRIVER
    {
        return Err("status-ack-driver-failed");
    }

    mmio_write32(common + 0, 0);
    let features_low = mmio_read32(common + 4);
    mmio_write32(common + 0, 1);
    let features_high = mmio_read32(common + 4);
    if features_high & 1 == 0 {
        return Err("virtio-version-1-not-offered");
    }
    let guest_low = if features_low & VIRTIO_NET_F_MAC != 0 {
        VIRTIO_NET_F_MAC
    } else {
        0
    };
    mmio_write32(common + 8, 0);
    mmio_write32(common + 12, guest_low);
    mmio_write32(common + 8, 1);
    mmio_write32(common + 12, 1);
    mmio_write8(
        common + 20,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
    );
    let status = mmio_read8(common + 20);
    if status & STATUS_FEATURES_OK == 0
        || status & (STATUS_FAILED | STATUS_DEVICE_NEEDS_RESET) != 0
    {
        return Err("virtio-features-not-accepted");
    }
    if mmio_read16(common + 18) < 2 {
        return Err("virtio-needs-two-queues");
    }

    let desc_phys = own_frame(state)?;
    let avail_phys = own_frame(state)?;
    let used_phys = own_frame(state)?;
    let _rx_reserved = (desc_phys, avail_phys, used_phys);
    let _tx_desc = own_frame(state)?;
    let _tx_avail = own_frame(state)?;
    let _tx_used = own_frame(state)?;
    for _ in 0..RX_BUF_FRAMES {
        let _data_phys = own_frame(state)?;
    }
    for _ in 0..TX_BUF_FRAMES {
        let _data_phys = own_frame(state)?;
    }

    let (rx_queue_size, rx_notify) = setup_queue(
        state,
        RX_QUEUE_INDEX,
        FRAME_RX_DESC,
        FRAME_RX_AVAIL,
        FRAME_RX_USED,
    )?;
    if rx_queue_size as usize > RX_BUFFERS {
        return Err("virtio-rx-queue-too-large");
    }
    let (tx_queue_size, tx_notify) = setup_queue(
        state,
        TX_QUEUE_INDEX,
        FRAME_TX_DESC,
        FRAME_TX_AVAIL,
        FRAME_TX_USED,
    )?;
    if tx_queue_size as usize > MAX_QUEUE_SIZE as usize || tx_queue_size < 4 {
        return Err("virtio-bad-tx-queue-size");
    }
    state.notify_addrs[RX_QUEUE_INDEX as usize] = rx_notify;
    state.notify_addrs[TX_QUEUE_INDEX as usize] = tx_notify;

    // Post every RX descriptor with its fixed receive buffer and length.
    let rx_desc = (hhdm + state.frames[FRAME_RX_DESC]) as *mut VirtqDesc;
    let rx_avail = (hhdm + state.frames[FRAME_RX_AVAIL]) as *mut VirtqAvail;
    for index in 0..rx_queue_size as usize {
        let buffer_phys = state.frames[FRAME_RX_BUF + index];
        // SAFETY: rx_desc and rx_avail live in driver-owned frames, and
        // index < rx_queue_size <= MAX_QUEUE_SIZE.
        unsafe {
            core::ptr::write_volatile(
                rx_desc.add(index),
                VirtqDesc {
                    addr: buffer_phys,
                    len: RX_BUF_BYTES as u32,
                    flags: DESC_WRITE,
                    next: 0,
                },
            );
            let ring_pointer = core::ptr::addr_of_mut!((*rx_avail).ring) as *mut u16;
            core::ptr::write_volatile(ring_pointer.add(index), index as u16);
        }
    }
    // SAFETY: rx_avail is a driver-owned frame; the index field is 2-byte aligned.
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*rx_avail).idx), rx_queue_size);
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    // MAC from device config; untrusted bytes, so reject all-zero/all-ones or
    // multicast values and fall back to a documented locally administered MAC.
    let mut mac = [0u8; 6];
    for (index, byte) in mac.iter_mut().enumerate() {
        *byte = mmio_read8(state.device_virt + index as u64);
    }
    let all_zero = mac.iter().all(|&byte| byte == 0);
    let all_ones = mac.iter().all(|&byte| byte == 0xff);
    let multicast = mac[0] & 1 != 0;
    if all_zero || all_ones || multicast {
        state.mac = FALLBACK_MAC;
        state.mac_source = "fallback";
    } else {
        state.mac = mac;
        state.mac_source = "device-config";
    }

    let mut fallback_reason: &'static str = "none";
    match try_enable_msix(state) {
        Ok(()) => {}
        Err(msix_reason) => match try_enable_intx(state) {
            Ok(()) => fallback_reason = msix_reason,
            Err(intx_reason) => {
                fallback_reason = intx_reason;
                kprintln!(
                    "FORGEFRAME: m5b virtio-net no interrupt path, polling fallback reason={}",
                    intx_reason
                );
            }
        },
    }

    state.rx_queue_size = rx_queue_size;
    state.tx_queue_size = tx_queue_size;
    state.rx_avail_idx = rx_queue_size;
    state.rx_last_used = 0;
    state.tx_avail_idx = 0;
    state.tx_last_used = 0;
    state.tx_in_use = 0;

    let driver_ok = STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK;
    mmio_write8(common + 20, driver_ok);
    let final_status = mmio_read8(common + 20);
    if final_status & driver_ok != driver_ok
        || final_status & (STATUS_FAILED | STATUS_DEVICE_NEEDS_RESET) != 0
    {
        return Err("virtio-driver-not-ok");
    }
    state.initialized = true;
    state.faulted = false;
    kprintln!(
        "FORGEFRAME: m5b virtio-net init address={:04x}:{:02x}:{:02x}.{} transport=modern-pci device-features=0x{:08x}{:08x} guest-features=0x{:08x}{:08x} feature-version-1=yes queues=2 rx-queue=0 tx-queue=1 rx-queue-size={} tx-queue-size={} desc=0x{:x} avail=0x{:x} used=0x{:x} tx-desc=0x{:x} tx-avail=0x{:x} tx-used=0x{:x} rx-buffers={} tx-buffers={} dma-frames={} owned=yes mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} mac-source={} irq-vector={} completion={} polled={} irq={} fallback-reason={} msix-entries={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        features_high,
        features_low,
        guest_low,
        1u32,
        rx_queue_size,
        tx_queue_size,
        state.frames[FRAME_RX_DESC],
        state.frames[FRAME_RX_AVAIL],
        state.frames[FRAME_RX_USED],
        state.frames[FRAME_TX_DESC],
        state.frames[FRAME_TX_AVAIL],
        state.frames[FRAME_TX_USED],
        RX_BUFFERS,
        TX_BUFFERS,
        state.owned_count,
        state.mac[0],
        state.mac[1],
        state.mac[2],
        state.mac[3],
        state.mac[4],
        state.mac[5],
        state.mac_source,
        idt::NET_VECTOR,
        state.irq_mode.name(),
        yes_no(state.irq_mode == IrqMode::Polled),
        if state.irq_mode == IrqMode::Intx {
            state.irq_line as u64
        } else if state.irq_mode == IrqMode::Msix {
            state.msix_cap.map(|cap| cap.bar as u64).unwrap_or(0)
        } else {
            0
        },
        fallback_reason,
        state.msix_cap.map(|cap| cap.entries as u64).unwrap_or(0)
    );
    Ok(())
}

#[allow(dead_code)]
fn mark_faulted(state: &mut VirtioNetState, reason: &'static str) {
    if !state.faulted {
        state.faulted = true;
        kprintln!(
            "FORGEFRAME: m5b virtio-net fault reason={} action=refuse-until-reset",
            reason
        );
    }
}

fn notify(state: &VirtioNetState, queue: u16) {
    let address = state.notify_addrs[queue as usize];
    if address == 0 {
        return;
    }
    // SAFETY: notify addresses were bounds-checked against the mapped notify
    // capability region during queue setup.
    unsafe {
        core::ptr::write_volatile(address as *mut u16, queue);
    }
}

fn push_rx_slot(state: &VirtioNetState, id: usize, len: usize) {
    let tail = RX_TAIL.load(Ordering::Acquire);
    let head = RX_HEAD.load(Ordering::Acquire);
    if tail.wrapping_sub(head) >= RX_QUEUE_CAP as u64 {
        RX_QUEUE_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let slot = (tail as usize) % RX_QUEUE_CAP;
    // SAFETY: single producer (IRQ or service with IF=0) owns this slot until
    // the tail is published below.
    let record = unsafe { &mut (*core::ptr::addr_of_mut!(RX_SLOTS))[slot] };
    if len < VIRTIO_NET_HDR_LEN {
        record.kind = SLOT_KIND_TOO_SHORT;
        record.len = len.min(u16::MAX as usize) as u16;
    } else if len > RX_SLOT_BYTES {
        record.kind = SLOT_KIND_OVERSIZE;
        record.len = len.min(u16::MAX as usize) as u16;
    } else {
        let data_phys = state.frames[FRAME_RX_BUF + id];
        // SAFETY: id < rx_queue_size <= RX_BUFFERS, the buffer frame is owned
        // by this driver in the direct map, and len <= RX_SLOT_BYTES < 2048.
        unsafe {
            core::ptr::copy_nonoverlapping(
                (state.hhdm + data_phys) as *const u8,
                record.data.as_mut_ptr(),
                len,
            );
        }
        record.kind = SLOT_KIND_FRAME;
        record.len = len as u16;
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    RX_TAIL.store(tail.wrapping_add(1), Ordering::Release);
}

fn repost_rx(state: &mut VirtioNetState, id: u16) {
    let qsize = state.rx_queue_size as usize;
    if qsize == 0 || qsize > MAX_QUEUE_SIZE as usize || state.hhdm == 0 {
        return;
    }
    let avail = (state.hhdm + state.frames[FRAME_RX_AVAIL]) as *mut VirtqAvail;
    let ring_slot = (state.rx_avail_idx as usize) % qsize;
    // SAFETY: ring_slot < qsize <= MAX_QUEUE_SIZE; the avail ring lives in the
    // driver-owned avail frame.
    unsafe {
        let ring_pointer = core::ptr::addr_of_mut!((*avail).ring) as *mut u16;
        core::ptr::write_volatile(ring_pointer.add(ring_slot), id);
    }
    state.rx_avail_idx = state.rx_avail_idx.wrapping_add(1);
    // SAFETY: avail->idx is a valid 2-byte field in the driver-owned frame.
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*avail).idx), state.rx_avail_idx);
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    notify(state, RX_QUEUE_INDEX);
    core::sync::atomic::fence(Ordering::SeqCst);
}

/// Move every completed RX buffer into the bounded queue and repost it.
/// Runs with IF=0; it parses nothing, allocates nothing and prints nothing.
fn drain_rx_used(state: &mut VirtioNetState) {
    if !state.initialized || state.hhdm == 0 {
        return;
    }
    let qsize = state.rx_queue_size as usize;
    if qsize == 0 || qsize > MAX_QUEUE_SIZE as usize {
        return;
    }
    let used = (state.hhdm + state.frames[FRAME_RX_USED]) as *const VirtqUsed;
    // SAFETY: used->idx is a valid 2-byte field in the driver-owned frame.
    let idx = unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*used).idx)) };
    let raw = idx.wrapping_sub(state.rx_last_used) as usize;
    if raw == 0 {
        return;
    }
    let count = raw.min(qsize);
    let mut cursor = state.rx_last_used;
    for _ in 0..count {
        let slot = (cursor as usize) % qsize;
        // SAFETY: slot < qsize <= MAX_QUEUE_SIZE and the used ring has
        // MAX_QUEUE_SIZE entries inside the driver-owned used frame.
        let element = unsafe {
            let ring_pointer = core::ptr::addr_of!((*used).ring) as *const VirtqUsedElem;
            core::ptr::read_volatile(ring_pointer.add(slot))
        };
        cursor = cursor.wrapping_add(1);
        let id = element.id as usize;
        let len = element.len as usize;
        RX_FRAMES.fetch_add(1, Ordering::Relaxed);
        if id >= qsize || id >= RX_BUFFERS {
            RX_QUEUE_DROPS.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        push_rx_slot(state, id, len);
        repost_rx(state, id as u16);
    }
    state.rx_last_used = if raw > qsize { idx } else { cursor };
    if raw > qsize {
        // A used index that advances by more than the queue size is a device
        // protocol violation: count the excess as dropped and resynchronise.
        RX_QUEUE_DROPS.fetch_add((raw - qsize) as u64, Ordering::Relaxed);
    }
}

/// Reap completed TX buffers from the used ring. Runs with IF=0.
fn reap_tx(state: &mut VirtioNetState) {
    if !state.initialized || state.hhdm == 0 {
        return;
    }
    let qsize = state.tx_queue_size as usize;
    if qsize == 0 || qsize > MAX_QUEUE_SIZE as usize {
        return;
    }
    let used = (state.hhdm + state.frames[FRAME_TX_USED]) as *const VirtqUsed;
    // SAFETY: used->idx is a valid 2-byte field in the driver-owned frame.
    let idx = unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*used).idx)) };
    let raw = idx.wrapping_sub(state.tx_last_used) as usize;
    if raw == 0 {
        return;
    }
    let count = raw.min(qsize);
    let mut cursor = state.tx_last_used;
    for _ in 0..count {
        let slot = (cursor as usize) % qsize;
        // SAFETY: slot < qsize <= MAX_QUEUE_SIZE and the used ring lives in the
        // driver-owned used frame.
        let element = unsafe {
            let ring_pointer = core::ptr::addr_of!((*used).ring) as *const VirtqUsedElem;
            core::ptr::read_volatile(ring_pointer.add(slot))
        };
        cursor = cursor.wrapping_add(1);
        let id = element.id as usize;
        if id < TX_BUFFERS && state.tx_in_use & (1u32 << id) != 0 {
            state.tx_in_use &= !(1u32 << id);
            TX_COMPLETED.fetch_add(1, Ordering::Relaxed);
        } else {
            RX_QUEUE_DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }
    state.tx_last_used = if raw > qsize { idx } else { cursor };
}

/// Interrupt handler for the net vector: move completed receive buffers into
/// the bounded queue and bump the completion generation. No allocation, no
/// lock, no parsing and no printing happen here.
pub fn handle_irq() {
    // SAFETY: single core; the handler runs with IF=0 and all fields are
    // written in init/teardown with IF=0.
    let state = unsafe { &mut *core::ptr::addr_of_mut!(STATE) };
    match state.irq_mode {
        IrqMode::Msix => {}
        IrqMode::Intx => {
            if state.isr_virt != 0 {
                let _ = mmio_read8(state.isr_virt);
            }
        }
        IrqMode::Polled => return,
    }
    IRQ_DELIVERED.fetch_add(1, Ordering::Relaxed);
    if state.initialized {
        drain_rx_used(state);
    }
    IRQ_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Scheduler-visible service point: drain any remaining RX completions into the
/// bounded queue and reap TX completions. Must be called with IF=0.
pub fn service() {
    // SAFETY: single core; the caller holds IF=0 so the IRQ handler cannot run.
    let state = unsafe { &mut *core::ptr::addr_of_mut!(STATE) };
    if !state.initialized {
        return;
    }
    drain_rx_used(state);
    reap_tx(state);
}

/// Pop one record from the bounded RX queue. The caller must hold IF=0.
pub fn pop_rx(out: &mut [u8; RX_SLOT_BYTES]) -> Option<RxRecord> {
    let head = RX_HEAD.load(Ordering::Acquire);
    let tail = RX_TAIL.load(Ordering::Acquire);
    if head == tail {
        return None;
    }
    let slot = (head as usize) % RX_QUEUE_CAP;
    // SAFETY: single consumer with IF=0; the producer cannot touch this slot
    // until the head advances.
    let record = unsafe { &(*core::ptr::addr_of!(RX_SLOTS))[slot] };
    let len = record.len as usize;
    let kind = match record.kind {
        SLOT_KIND_FRAME => RxKind::Frame,
        SLOT_KIND_OVERSIZE => RxKind::Oversize,
        _ => RxKind::TooShort,
    };
    if kind == RxKind::Frame && len <= RX_SLOT_BYTES {
        // SAFETY: out is RX_SLOT_BYTES long and len <= RX_SLOT_BYTES.
        out[..len].copy_from_slice(&record.data[..len]);
    }
    RX_HEAD.store(head.wrapping_add(1), Ordering::Release);
    Some(RxRecord { kind, len })
}

/// Submit one Ethernet frame (without FCS) with the 12-byte zeroed modern
/// virtio-net header. Returns a stable reason when the ring is full or the
/// device is not ready. Completion is interrupt driven and reapable by
/// `service()`.
pub fn transmit(frame: &[u8]) -> Result<(), &'static str> {
    let state = state_mut();
    if !state.initialized || state.faulted {
        return Err("not-ready");
    }
    if frame.is_empty() || frame.len() > MAX_TX_FRAME {
        return Err("bad-frame-length");
    }
    reap_tx(state);
    let qsize = state.tx_queue_size as usize;
    if qsize < 4 || qsize > MAX_QUEUE_SIZE as usize {
        return Err("bad-queue-size");
    }
    let mut chosen: Option<usize> = None;
    for index in 0..TX_BUFFERS.min(qsize) {
        if state.tx_in_use & (1u32 << index) == 0 {
            chosen = Some(index);
            break;
        }
    }
    let Some(id) = chosen else {
        return Err("tx-ring-full");
    };
    let buffer_phys = state.frames[FRAME_TX_BUF + id];
    let buffer = (state.hhdm + buffer_phys) as *mut u8;
    // SAFETY: the TX buffer frame is owned by this driver, and 12 + frame.len()
    // <= 12 + MAX_TX_FRAME < TX_BUF_BYTES.
    unsafe {
        core::ptr::write_bytes(buffer, 0, VIRTIO_NET_HDR_LEN);
        core::ptr::copy_nonoverlapping(
            frame.as_ptr(),
            buffer.add(VIRTIO_NET_HDR_LEN),
            frame.len(),
        );
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    let desc = (state.hhdm + state.frames[FRAME_TX_DESC]) as *mut VirtqDesc;
    let avail = (state.hhdm + state.frames[FRAME_TX_AVAIL]) as *mut VirtqAvail;
    // SAFETY: id < TX_BUFFERS <= MAX_QUEUE_SIZE, and the descriptor/avail
    // tables are driver-owned frames.
    unsafe {
        core::ptr::write_volatile(
            desc.add(id),
            VirtqDesc {
                addr: buffer_phys,
                len: (VIRTIO_NET_HDR_LEN + frame.len()) as u32,
                flags: 0,
                next: 0,
            },
        );
        let ring_slot = (state.tx_avail_idx as usize) % qsize;
        let ring_pointer = core::ptr::addr_of_mut!((*avail).ring) as *mut u16;
        core::ptr::write_volatile(ring_pointer.add(ring_slot), id as u16);
    }
    state.tx_in_use |= 1u32 << id;
    state.tx_avail_idx = state.tx_avail_idx.wrapping_add(1);
    // SAFETY: avail->idx is a valid 2-byte field in the driver-owned frame.
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*avail).idx), state.tx_avail_idx);
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    notify(state, TX_QUEUE_INDEX);
    core::sync::atomic::fence(Ordering::SeqCst);
    TX_FRAMES.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Reset the device, disable its interrupt path and free every DMA frame.
#[allow(dead_code)]
pub fn teardown() -> Result<(), &'static str> {
    let state = state_mut();
    if !state.probed {
        return Err("not-probed");
    }
    if !state.initialized {
        let _ = release_frames(state);
        RX_HEAD.store(0, Ordering::SeqCst);
        RX_TAIL.store(0, Ordering::SeqCst);
        return Ok(());
    }
    let reset_ok = reset_device(state);
    let completion = state.irq_mode.name();
    disable_irq(state);
    let common = state.common_virt;
    for queue in [RX_QUEUE_INDEX, TX_QUEUE_INDEX] {
        mmio_write16(common + 22, queue);
        mmio_write16(common + 28, 0);
    }
    let status = mmio_read8(common + 20);
    let frames_before = state.owned_count;
    let freed = release_frames(state);
    state.initialized = false;
    state.faulted = false;
    state.rx_queue_size = 0;
    state.tx_queue_size = 0;
    state.tx_in_use = 0;
    RX_HEAD.store(0, Ordering::SeqCst);
    RX_TAIL.store(0, Ordering::SeqCst);
    let remaining = state.owned_count;
    let pass = reset_ok && status == 0 && freed && remaining == 0;
    kprintln!(
        "FORGEFRAME: m5b virtio-net teardown address={:04x}:{:02x}:{:02x}.{} reset={} device-status={} frames-freed={} owned-remaining={} rx-frames={} tx-frames={} tx-completed={} queue-drops={} irq-count={} pass={} previous-completion={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        yes_no(reset_ok && status == 0),
        status,
        frames_before,
        remaining,
        RX_FRAMES.load(Ordering::Relaxed),
        TX_FRAMES.load(Ordering::Relaxed),
        TX_COMPLETED.load(Ordering::Relaxed),
        RX_QUEUE_DROPS.load(Ordering::Relaxed),
        IRQ_DELIVERED.load(Ordering::Relaxed),
        yes_no(pass),
        completion
    );
    if pass {
        Ok(())
    } else {
        Err("teardown-failed")
    }
}
