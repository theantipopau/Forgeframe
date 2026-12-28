//! Intel e1000 / e1000e NIC driver for Forgeframe.
//!
//! One driver covers the QEMU `e1000` (82540EM and relatives) and `e1000e`
//! (82574L and relatives) PCI functions. It uses the legacy 16-byte receive
//! and transmit descriptor rings, with every ring, descriptor table and packet
//! buffer in frames owned by this driver; only physical addresses are written
//! into the device. The MAC address comes from the EEPROM (EERD) or from the
//! RAL0/RAH0 receive address registers, whichever holds a valid unicast
//! address. Completion is MSI when the function has an MSI capability, then
//! legacy INTx through the IOAPIC, then polling.
//!
//! The device is untrusted. Descriptor status, error and length fields are
//! classified before any copy, descriptor addresses must match the driver's
//! own buffer address for that slot, received frames are bounded to the
//! 1514-byte Ethernet limit, and the bounded RX queue counts overflow drops.
//!
//! Like virtio-net, the interrupt handler allocates nothing, prints nothing
//! and parses nothing: it acknowledges ICR, moves completed descriptors into
//! the bounded static queue and bumps a generation counter. The network stack
//! drains the queue and processes frames in a scheduler-visible context.

#![allow(dead_code)]

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::paging::Permissions;
use crate::arch::x86_64::{cpu, idt, paging};
use crate::ioapic;
use crate::kprintln;
use crate::memory::frames;
use crate::pci::{PciConfig, PciDevice, PCI_E1000_MMIO_VIRT_BASE};

pub const RX_DESCRIPTORS: usize = 128;
pub const TX_DESCRIPTORS: usize = 8;
pub const RX_BUFFER_BYTES: usize = 2048;
pub const TX_BUFFER_BYTES: usize = 2048;
pub const MAX_FRAME_BYTES: usize = 1514;
/// The network stack consumes records with the same 12-byte prefix layout as
/// virtio-net; the e1000 driver fills the prefix with zeros.
pub const FRAME_PREFIX_BYTES: usize = crate::virtio_net::VIRTIO_NET_HDR_LEN;
pub const RX_SLOT_BYTES: usize = crate::virtio_net::RX_SLOT_BYTES;
pub const RX_QUEUE_CAP: usize = crate::virtio_net::RX_QUEUE_CAP;

const RX_RING_BYTES: u32 = (RX_DESCRIPTORS * 16) as u32;
const TX_RING_BYTES: u32 = (TX_DESCRIPTORS * 16) as u32;
const RX_BUFFER_FRAMES: usize = RX_DESCRIPTORS / 2;
const TX_BUFFER_FRAMES: usize = TX_DESCRIPTORS / 2;
const DMA_FRAME_COUNT: usize = 2 + RX_BUFFER_FRAMES + TX_BUFFER_FRAMES;
const FRAME_RX_RING: usize = 0;
const FRAME_TX_RING: usize = 1;
const FRAME_RX_BUFFERS: usize = 2;
const FRAME_TX_BUFFERS: usize = FRAME_RX_BUFFERS + RX_BUFFER_FRAMES;

const MMIO_BYTES: u64 = 0x0002_0000; // 128 KiB BAR0

// Register offsets shared by the e1000 and e1000e legacy ring interface.
const REG_CTRL: u64 = 0x0000;
const REG_STATUS: u64 = 0x0008;
const REG_EERD: u64 = 0x0014;
const REG_ICR: u64 = 0x00c0;
const REG_IMS: u64 = 0x00d0;
const REG_IMC: u64 = 0x00d8;
const REG_RCTL: u64 = 0x0100;
const REG_TCTL: u64 = 0x0400;
const REG_TIPG: u64 = 0x0410;
const REG_RDBAL: u64 = 0x2800;
const REG_RDBAH: u64 = 0x2804;
const REG_RDLEN: u64 = 0x2808;
const REG_RDH: u64 = 0x2810;
const REG_RDT: u64 = 0x2818;
const REG_TDBAL: u64 = 0x3800;
const REG_TDBAH: u64 = 0x3804;
const REG_TDLEN: u64 = 0x3808;
const REG_TDH: u64 = 0x3810;
const REG_TDT: u64 = 0x3818;
const REG_RAL: u64 = 0x5400;
const REG_RAH: u64 = 0x5404;
const REG_MTA: u64 = 0x5200;
const REG_RXCSUM: u64 = 0x5000;

// CTRL bits.
const CTRL_SLU: u32 = 1 << 6;
const CTRL_ASDE: u32 = 1 << 5;
const CTRL_RST: u32 = 1 << 26;

// STATUS bits.
const STATUS_LU: u32 = 1 << 1;

// EERD bits (e1000 done is bit 4, e1000e done is bit 1).
const EERD_START: u32 = 1 << 0;
const EERD_DONE_E1000: u32 = 1 << 4;
const EERD_DONE_E1000E: u32 = 1 << 1;

// RCTL / TCTL bits.
const RCTL_EN: u32 = 1 << 1;
const RCTL_UPE: u32 = 1 << 3;
const RCTL_MPE: u32 = 1 << 4;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_SECRC: u32 = 1 << 26;
const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3;
const TCTL_CT_SHIFT: u32 = 4;
const TCTL_CT: u32 = 0x0f;
const TCTL_COLD_SHIFT: u32 = 12;
const TCTL_COLD: u32 = 0x40;
const TIPG_DEFAULT: u32 = 10 | (8 << 10) | (6 << 20);

// RX descriptor status and error bits.
const RX_STATUS_DD: u8 = 1 << 0;
const RX_STATUS_EOP: u8 = 1 << 1;

// TX descriptor command and status bits.
const TX_CMD_EOP: u8 = 1 << 0;
const TX_CMD_IFCS: u8 = 1 << 1;
const TX_CMD_RS: u8 = 1 << 3;
const TX_STATUS_DD: u8 = 1 << 0;

// Interrupt causes masked by the driver.
const ICR_TXDW: u32 = 1 << 0;
const ICR_LSC: u32 = 1 << 2;
const ICR_RXDMT0: u32 = 1 << 4;
const ICR_RXO: u32 = 1 << 6;
const ICR_RXT0: u32 = 1 << 7;
const INTR_MASK: u32 = ICR_TXDW | ICR_LSC | ICR_RXDMT0 | ICR_RXO | ICR_RXT0;

const RESET_LIMIT: u32 = 2_000_000;
const LINK_LIMIT: u32 = 5_000_000;
const EEPROM_LIMIT: u32 = 500_000;

const PCI_CAP_MSI: u8 = 0x05;
const PCI_COMMAND_MEMORY: u16 = 1 << 1;
const PCI_COMMAND_BUS_MASTER: u16 = 1 << 2;
const PCI_COMMAND_INTERRUPT_DISABLE: u16 = 1 << 10;
const MSI_CTRL_ENABLE: u16 = 1 << 0;
const MSI_CTRL_MME_MASK: u16 = 0x0070;
const MSI_CTRL_64BIT: u16 = 1 << 7;
const MSI_ADDR_BASE: u32 = 0xfee0_0000;

const FALLBACK_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

const E1000_IDS: [u16; 29] = [
    0x1004, 0x1008, 0x1009, 0x100c, 0x100d, 0x100e, 0x100f, 0x1010, 0x1011, 0x1012,
    0x1013, 0x1015, 0x1016, 0x1017, 0x1018, 0x1026, 0x1027, 0x1028, 0x1075, 0x1076,
    0x1077, 0x1078, 0x1079, 0x107a, 0x107b, 0x107c, 0x10b5, 0x10b9, 0x1014,
];
const E1000E_IDS: [u16; 15] = [
    0x10d3, 0x10ea, 0x10eb, 0x10ef, 0x10f0, 0x1502, 0x1503, 0x153a, 0x153b, 0x15a0,
    0x15a1, 0x15a2, 0x15a3, 0x15b7, 0x15b8,
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum IrqMode {
    Polled,
    Msi,
    Intx,
}

impl IrqMode {
    fn name(self) -> &'static str {
        match self {
            IrqMode::Polled => "polled",
            IrqMode::Msi => "msi",
            IrqMode::Intx => "intx",
        }
    }
}

#[derive(Clone, Copy)]
struct MsiCap {
    offset: u16,
    data_offset: u16,
    is_64bit: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RxDesc {
    addr: u64,
    length: u16,
    checksum: u16,
    status: u8,
    errors: u8,
    special: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TxDesc {
    addr: u64,
    length: u16,
    cso: u8,
    cmd: u8,
    status: u8,
    css: u8,
    special: u16,
}

struct E1000State {
    probed: bool,
    family_e1000e: bool,
    device_id: u16,
    segment: u16,
    bus: u8,
    device: u8,
    function: u8,
    hhdm: u64,
    mmio_virt: u64,
    mmio_pages: u64,
    config: PciConfig,
    msi_cap: Option<MsiCap>,
    irq_line: u8,
    irq_pin: u8,
    irq_mode: IrqMode,
    mac: [u8; 6],
    mac_source: &'static str,
    initialized: bool,
    faulted: bool,
    rx_next: u16,
    tx_next: u16,
    tx_clean: u16,
    frames: [u64; DMA_FRAME_COUNT],
    owned_count: usize,
}

impl E1000State {
    const fn new() -> Self {
        Self {
            probed: false,
            family_e1000e: false,
            device_id: 0,
            segment: 0,
            bus: 0,
            device: 0,
            function: 0,
            hhdm: 0,
            mmio_virt: 0,
            mmio_pages: 0,
            config: PciConfig::legacy(),
            msi_cap: None,
            irq_line: 0xff,
            irq_pin: 0,
            irq_mode: IrqMode::Polled,
            mac: FALLBACK_MAC,
            mac_source: "fallback",
            initialized: false,
            faulted: false,
            rx_next: 0,
            tx_next: 0,
            tx_clean: 0,
            frames: [0; DMA_FRAME_COUNT],
            owned_count: 0,
        }
    }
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

static mut STATE: E1000State = E1000State::new();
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
static RX_ERROR_DROPS: AtomicU64 = AtomicU64::new(0);

static mut RX_SLOTS: [RxSlot; RX_QUEUE_CAP] = [RxSlot {
    len: 0,
    kind: 0,
    data: [0; RX_SLOT_BYTES],
}; RX_QUEUE_CAP];
static RX_HEAD: AtomicU64 = AtomicU64::new(0);
static RX_TAIL: AtomicU64 = AtomicU64::new(0);

fn state_mut() -> &'static mut E1000State {
    // SAFETY: single core; probe/init/teardown run at boot or in gate context
    // with IF=0, the IRQ handler and poll path run with IF=0 on the same core.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
}

fn state_ref() -> &'static E1000State {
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

/// True when the PCI device ID belongs to a supported e1000 or e1000e part.
pub fn is_supported(device_id: u16) -> bool {
    E1000_IDS.contains(&device_id) || E1000E_IDS.contains(&device_id)
}

/// True for the e1000e family (82574L and later PCIe parts).
pub fn is_e1000e_family(device_id: u16) -> bool {
    E1000E_IDS.contains(&device_id)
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

pub fn mac_source() -> &'static str {
    state_ref().mac_source
}

pub fn family_name() -> &'static str {
    if state_ref().family_e1000e {
        "e1000e"
    } else {
        "e1000"
    }
}

pub fn completion_name() -> &'static str {
    state_ref().irq_mode.name()
}

pub fn rx_queue_size() -> u16 {
    RX_DESCRIPTORS as u16
}

pub fn tx_queue_size() -> u16 {
    TX_DESCRIPTORS as u16
}

pub fn rx_frames() -> u64 {
    RX_FRAMES.load(Ordering::Relaxed)
}

pub fn tx_frames() -> u64 {
    TX_FRAMES.load(Ordering::Relaxed)
}

pub fn tx_completed() -> u64 {
    TX_COMPLETED.load(Ordering::Relaxed)
}

pub fn rx_queue_drops() -> u64 {
    RX_QUEUE_DROPS.load(Ordering::Relaxed)
}

pub fn irq_count() -> u64 {
    IRQ_DELIVERED.load(Ordering::Relaxed)
}

pub fn irq_generation() -> u64 {
    IRQ_GENERATION.load(Ordering::SeqCst)
}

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

fn mmio_read32(address: u64) -> u32 {
    // SAFETY: caller passes a mapped device register inside the BAR0 window.
    unsafe { core::ptr::read_volatile(address as *const u32) }
}

fn mmio_write32(address: u64, value: u32) {
    // SAFETY: caller passes a mapped device register inside the BAR0 window.
    unsafe { core::ptr::write_volatile(address as *mut u32, value) }
}

fn rx_buffer_phys(state: &E1000State, index: usize) -> u64 {
    let frame = FRAME_RX_BUFFERS + (index % RX_DESCRIPTORS) / 2;
    state.frames[frame] + ((index % 2) * RX_BUFFER_BYTES) as u64
}

fn tx_buffer_phys(state: &E1000State, index: usize) -> u64 {
    let frame = FRAME_TX_BUFFERS + (index % TX_DESCRIPTORS) / 2;
    state.frames[frame] + ((index % 2) * TX_BUFFER_BYTES) as u64
}

// ---------------------------------------------------------------------------
// Descriptor classification helpers (pure, also used by the gate fixtures).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RxVerdict {
    Frame,
    Oversize,
    TooShort,
    DropError,
    DropStatus,
    NotReady,
}

impl RxVerdict {
    fn name(self) -> &'static str {
        match self {
            RxVerdict::Frame => "frame",
            RxVerdict::Oversize => "oversize",
            RxVerdict::TooShort => "too-short",
            RxVerdict::DropError => "drop-error",
            RxVerdict::DropStatus => "drop-status",
            RxVerdict::NotReady => "not-ready",
        }
    }
}

/// Classify an untrusted RX descriptor before any buffer copy.
pub fn classify_rx(status: u8, errors: u8, length: u16) -> RxVerdict {
    if status & RX_STATUS_DD == 0 {
        return RxVerdict::NotReady;
    }
    if errors != 0 {
        return RxVerdict::DropError;
    }
    if status & RX_STATUS_EOP == 0 {
        return RxVerdict::DropStatus;
    }
    if (length as usize) < 14 {
        return RxVerdict::TooShort;
    }
    if (length as usize) > MAX_FRAME_BYTES {
        return RxVerdict::Oversize;
    }
    RxVerdict::Frame
}

/// Validate a frame length for transmission and return the TX command byte.
pub fn tx_command(length: usize) -> Result<u8, &'static str> {
    if length == 0 || length > MAX_FRAME_BYTES {
        Err("bad-frame-length")
    } else {
        Ok(TX_CMD_EOP | TX_CMD_IFCS | TX_CMD_RS)
    }
}

/// True when the TX ring has room after `next_after` is produced.
pub fn tx_ring_room(next_after: u16, clean: u16) -> bool {
    next_after != clean
}

/// Assemble a MAC address from EEPROM words 0..2 (little-endian per word).
pub fn mac_from_words(words: [u16; 3]) -> [u8; 6] {
    [
        (words[0] & 0xff) as u8,
        (words[0] >> 8) as u8,
        (words[1] & 0xff) as u8,
        (words[1] >> 8) as u8,
        (words[2] & 0xff) as u8,
        (words[2] >> 8) as u8,
    ]
}

/// Assemble a MAC address from the RAL0/RAH0 receive address registers.
pub fn mac_from_ral_rah(ral: u32, rah: u32) -> [u8; 6] {
    [
        (ral & 0xff) as u8,
        ((ral >> 8) & 0xff) as u8,
        ((ral >> 16) & 0xff) as u8,
        ((ral >> 24) & 0xff) as u8,
        (rah & 0xff) as u8,
        ((rah >> 8) & 0xff) as u8,
    ]
}

/// Classify a MAC address: zero, broadcast, multicast or valid unicast.
pub fn mac_class(mac: [u8; 6]) -> &'static str {
    if mac.iter().all(|&byte| byte == 0) {
        "zero"
    } else if mac.iter().all(|&byte| byte == 0xff) {
        "broadcast"
    } else if mac[0] & 1 != 0 {
        "multicast"
    } else {
        "valid"
    }
}

/// Decide which of EEPROM or RAL/RAH supplies the MAC. EEPROM is preferred
/// when it holds a valid unicast address; otherwise RAL/RAH is used.
pub fn select_mac(eeprom: Option<[u8; 6]>, ral_rah: [u8; 6]) -> Option<([u8; 6], &'static str)> {
    if let Some(mac) = eeprom {
        if mac_class(mac) == "valid" {
            return Some((mac, "eeprom"));
        }
    }
    if mac_class(ral_rah) == "valid" {
        Some((ral_rah, "ral-rah"))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// PCI probe
// ---------------------------------------------------------------------------

fn parse_msi_capability(
    config: &PciConfig,
    device: &PciDevice,
) -> Result<Option<MsiCap>, &'static str> {
    let status = config.read16(device.bus, device.device, device.function, 0x06);
    if status & 0x10 == 0 {
        return Ok(None);
    }
    let mut pointer = config.read8(device.bus, device.device, device.function, 0x34) as u16;
    let mut seen = 0u32;
    while pointer != 0 {
        seen += 1;
        if seen > 48 {
            return Err("capability-loop");
        }
        if pointer < 0x40 || pointer > 0xfc || pointer & 3 != 0 {
            return Err("bad-capability-pointer");
        }
        let id = config.read8(device.bus, device.device, device.function, pointer);
        let next = config.read8(device.bus, device.device, device.function, pointer + 1);
        if id == PCI_CAP_MSI {
            if pointer + 0x0e > 0x100 {
                return Err("bad-msi-capability");
            }
            let control = config.read16(device.bus, device.device, device.function, pointer + 2);
            let is_64bit = control & MSI_CTRL_64BIT != 0;
            let data_offset = pointer + if is_64bit { 12 } else { 8 };
            if data_offset + 2 > 0x100 {
                return Err("bad-msi-capability");
            }
            return Ok(Some(MsiCap {
                offset: pointer,
                data_offset,
                is_64bit,
            }));
        }
        pointer = next as u16;
    }
    Ok(None)
}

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

fn probe_inner(device: &PciDevice, config: &PciConfig, hhdm: u64) -> Result<(), &'static str> {
    if !device_has_bar0(device) {
        return Err("no-mmio-bar0");
    }
    let bar_base = device.bars[0];
    if bar_base & 0xfff != 0 {
        return Err("bad-bar0-alignment");
    }
    let pages = MMIO_BYTES / 4096;
    let mut page = 0u64;
    while page < pages {
        let phys = bar_base + page * 4096;
        let virt = PCI_E1000_MMIO_VIRT_BASE + page * 4096;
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
        page += 1;
    }
    kprintln!(
        "FORGEFRAME: e1000 mmio address={:04x}:{:02x}:{:02x}.{} bar=0 phys=0x{:x} virt=0x{:x} pages={} pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes",
        device.segment,
        device.bus,
        device.device,
        device.function,
        bar_base,
        PCI_E1000_MMIO_VIRT_BASE,
        pages
    );

    let command = config.read16(device.bus, device.device, device.function, 0x04);
    let wanted = command | PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER;
    if !config.write16(device.bus, device.device, device.function, 0x04, wanted) {
        return Err("pci-config-write-failed");
    }
    let readback = config.read16(device.bus, device.device, device.function, 0x04);
    if readback & (PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER)
        != (PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER)
    {
        return Err("pci-command-failed");
    }
    kprintln!(
        "FORGEFRAME: e1000 pci command address={:04x}:{:02x}:{:02x}.{} memory=yes bus-master=yes readback=yes",
        device.segment,
        device.bus,
        device.device,
        device.function
    );

    let msi = parse_msi_capability(config, device)?;
    let state = state_mut();
    *state = E1000State::new();
    state.probed = true;
    state.family_e1000e = is_e1000e_family(device.device_id);
    state.device_id = device.device_id;
    state.segment = device.segment;
    state.bus = device.bus;
    state.device = device.device;
    state.function = device.function;
    state.hhdm = hhdm;
    state.mmio_virt = PCI_E1000_MMIO_VIRT_BASE;
    state.mmio_pages = pages;
    state.config = *config;
    state.msi_cap = msi;
    state.irq_line = config.read8(device.bus, device.device, device.function, 0x3c);
    state.irq_pin = config.read8(device.bus, device.device, device.function, 0x3d);
    Ok(())
}

fn device_has_bar0(device: &PciDevice) -> bool {
    !device.bar_io[0] && device.bars[0] != 0
}

// ---------------------------------------------------------------------------
// MAC read helpers
// ---------------------------------------------------------------------------

fn eeprom_read(state: &E1000State, address: u8) -> Option<u16> {
    let command = ((address as u32) << 8) | EERD_START;
    mmio_write32(state.mmio_virt + REG_EERD, command);
    let mut spins = 0u32;
    loop {
        let value = mmio_read32(state.mmio_virt + REG_EERD);
        if value & (EERD_DONE_E1000 | EERD_DONE_E1000E) != 0 {
            return Some((value >> 16) as u16);
        }
        spins += 1;
        if spins >= EEPROM_LIMIT {
            let _ = mmio_write32(state.mmio_virt + REG_EERD, 0);
            return None;
        }
        core::hint::spin_loop();
    }
}

fn eeprom_mac(state: &E1000State) -> Option<[u8; 6]> {
    let word0 = eeprom_read(state, 0)?;
    let word1 = eeprom_read(state, 1)?;
    let word2 = eeprom_read(state, 2)?;
    if word0 == 0xffff && word1 == 0xffff && word2 == 0xffff {
        return None;
    }
    let mac = mac_from_words([word0, word1, word2]);
    if mac_class(mac) == "valid" {
        Some(mac)
    } else {
        None
    }
}

fn ral_rah_mac(state: &E1000State) -> [u8; 6] {
    let ral = mmio_read32(state.mmio_virt + REG_RAL);
    let rah = mmio_read32(state.mmio_virt + REG_RAH);
    mac_from_ral_rah(ral, rah)
}

fn write_ral_rah(state: &E1000State, mac: [u8; 6]) {
    let ral = (mac[0] as u32)
        | ((mac[1] as u32) << 8)
        | ((mac[2] as u32) << 16)
        | ((mac[3] as u32) << 24);
    let rah = (1u32 << 31) | (mac[4] as u32) | ((mac[5] as u32) << 8);
    mmio_write32(state.mmio_virt + REG_RAL, ral);
    mmio_write32(state.mmio_virt + REG_RAH, rah);
}

// ---------------------------------------------------------------------------
// Reset, interrupt setup and frame ownership
// ---------------------------------------------------------------------------

fn reset_device(state: &E1000State) -> bool {
    let address = state.mmio_virt + REG_CTRL;
    mmio_write32(address, CTRL_RST);
    let mut spins = 0u32;
    while spins < RESET_LIMIT {
        if mmio_read32(address) & CTRL_RST == 0 {
            return true;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    false
}

fn own_frame(state: &mut E1000State) -> Result<u64, &'static str> {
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

fn release_frames(state: &mut E1000State) -> bool {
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

fn disable_irq(state: &mut E1000State) {
    if state.mmio_virt != 0 {
        mmio_write32(state.mmio_virt + REG_IMC, 0xffff_ffff);
        let _ = mmio_read32(state.mmio_virt + REG_ICR);
    }
    let (bus, device, function) = (state.bus, state.device, state.function);
    match state.irq_mode {
        IrqMode::Msi => {
            if let Some(cap) = state.msi_cap {
                let control = state.config.read16(bus, device, function, cap.offset + 2);
                let _ = state.config.write16(
                    bus,
                    device,
                    function,
                    cap.offset + 2,
                    control & !MSI_CTRL_ENABLE,
                );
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
    state.irq_mode = IrqMode::Polled;
}

fn try_enable_msi(state: &mut E1000State) -> Result<(), &'static str> {
    let Some(cap) = state.msi_cap else {
        return Err("no-msi-capability");
    };
    let bus = state.bus;
    let device = state.device;
    let function = state.function;
    let apic_id = cpu::initial_apic_id();
    let address = MSI_ADDR_BASE | ((apic_id as u32) << 12);
    if !state
        .config
        .write32(bus, device, function, cap.offset + 4, address)
    {
        return Err("msi-address-write");
    }
    if cap.is_64bit
        && !state
            .config
            .write32(bus, device, function, cap.offset + 8, 0)
    {
        return Err("msi-address-write");
    }
    let data = idt::NET_VECTOR as u16;
    if !state
        .config
        .write16(bus, device, function, cap.data_offset, data)
    {
        return Err("msi-data-write");
    }
    let control = state.config.read16(bus, device, function, cap.offset + 2);
    let wanted = (control & !MSI_CTRL_MME_MASK) | MSI_CTRL_ENABLE;
    if !state
        .config
        .write16(bus, device, function, cap.offset + 2, wanted)
    {
        return Err("msi-config-write");
    }
    let readback = state.config.read16(bus, device, function, cap.offset + 2);
    if readback & MSI_CTRL_ENABLE == 0 {
        let _ = state.config.write16(
            bus,
            device,
            function,
            cap.offset + 2,
            readback & !MSI_CTRL_ENABLE,
        );
        return Err("msi-enable-readback");
    }
    let command = state.config.read16(bus, device, function, 0x04);
    let _ = state.config.write16(
        bus,
        device,
        function,
        0x04,
        command & !PCI_COMMAND_INTERRUPT_DISABLE,
    );
    state.irq_mode = IrqMode::Msi;
    Ok(())
}

fn try_enable_intx(state: &mut E1000State) -> Result<(), &'static str> {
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

fn mark_faulted(state: &mut E1000State, reason: &'static str) {
    if !state.faulted {
        state.faulted = true;
        kprintln!("FORGEFRAME: e1000 fault reason={} action=refuse-until-reset", reason);
    }
}

// ---------------------------------------------------------------------------
// Initialisation
// ---------------------------------------------------------------------------

pub fn init(hhdm: u64) -> Result<(), &'static str> {
    let state = state_mut();
    if state.initialized {
        return Err("already-initialized");
    }
    if !state.probed {
        return Err("not-probed");
    }
    if state.hhdm == 0 || hhdm != state.hhdm {
        return Err("bad-hhdm");
    }
    state.faulted = false;
    state.irq_mode = IrqMode::Polled;
    state.mac = FALLBACK_MAC;
    state.mac_source = "none";
    state.frames = [0; DMA_FRAME_COUNT];
    state.owned_count = 0;
    state.rx_next = 0;
    state.tx_next = 0;
    state.tx_clean = 0;
    let result = init_device(state, hhdm);
    if result.is_err() {
        disable_irq(state);
        if state.mmio_virt != 0 {
            let rctl = mmio_read32(state.mmio_virt + REG_RCTL);
            mmio_write32(state.mmio_virt + REG_RCTL, rctl & !RCTL_EN);
            let tctl = mmio_read32(state.mmio_virt + REG_TCTL);
            mmio_write32(state.mmio_virt + REG_TCTL, tctl & !TCTL_EN);
        }
        let _ = release_frames(state);
        state.initialized = false;
        state.faulted = false;
        state.irq_mode = IrqMode::Polled;
        RX_HEAD.store(0, Ordering::SeqCst);
        RX_TAIL.store(0, Ordering::SeqCst);
    }
    result
}

fn init_device(state: &mut E1000State, _hhdm: u64) -> Result<(), &'static str> {
    let base = state.mmio_virt;
    if !reset_device(state) {
        return Err("reset-timeout");
    }
    // Disable all interrupts until the rings are ready and clear stale causes.
    mmio_write32(base + REG_IMC, 0xffff_ffff);
    let _ = mmio_read32(base + REG_ICR);
    // Link up, automatic speed detection.
    mmio_write32(base + REG_CTRL, CTRL_SLU | CTRL_ASDE);
    let ctrl = mmio_read32(base + REG_CTRL);

    // MAC from EEPROM or RAL/RAH, whichever has a valid unicast address. The
    // e1000 family reads the EEPROM first; the e1000e family prefers RAL/RAH
    // and falls back to the EEPROM when RAL/RAH holds no valid address.
    let ral_rah = ral_rah_mac(state);
    let (mac, source) = if state.family_e1000e {
        match select_mac(None, ral_rah) {
            Some(found) => found,
            None => select_mac(eeprom_mac(state), ral_rah).ok_or("bad-mac")?,
        }
    } else {
        select_mac(eeprom_mac(state), ral_rah).ok_or("bad-mac")?
    };
    state.mac = mac;
    state.mac_source = source;
    // Program RAL0/RAH0 with the selected MAC (address valid bit 31 of RAH0).
    write_ral_rah(state, mac);
    // Clear the multicast table array.
    let mut entry = 0u64;
    while entry < 128 {
        mmio_write32(base + REG_MTA + entry * 4, 0);
        entry += 1;
    }

    for _ in 0..DMA_FRAME_COUNT {
        own_frame(state)?;
    }
    let rx_ring_phys = state.frames[FRAME_RX_RING];
    let tx_ring_phys = state.frames[FRAME_TX_RING];
    if rx_ring_phys == 0 || tx_ring_phys == 0 {
        return Err("dma-frame-missing");
    }

    // Populate the RX descriptor ring with the driver's own buffers.
    let rx_ring = (state.hhdm + rx_ring_phys) as *mut RxDesc;
    let mut index = 0usize;
    while index < RX_DESCRIPTORS {
        let desc = RxDesc {
            addr: rx_buffer_phys(state, index),
            length: 0,
            checksum: 0,
            status: 0,
            errors: 0,
            special: 0,
        };
        // SAFETY: index < RX_DESCRIPTORS and the ring is a driver-owned 4 KiB
        // frame, so rx_ring.add(index) stays inside it.
        unsafe { core::ptr::write_volatile(rx_ring.add(index), desc) };
        index += 1;
    }
    let tx_ring = (state.hhdm + tx_ring_phys) as *mut TxDesc;
    index = 0;
    while index < TX_DESCRIPTORS {
        let desc = TxDesc {
            addr: 0,
            length: 0,
            cso: 0,
            cmd: 0,
            status: 0,
            css: 0,
            special: 0,
        };
        // SAFETY: index < TX_DESCRIPTORS inside the driver-owned ring frame.
        unsafe { core::ptr::write_volatile(tx_ring.add(index), desc) };
        index += 1;
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    // Program and verify the RX ring registers.
    mmio_write32(base + REG_RDBAL, (rx_ring_phys & 0xffff_ffff) as u32);
    mmio_write32(base + REG_RDBAH, (rx_ring_phys >> 32) as u32);
    mmio_write32(base + REG_RDLEN, RX_RING_BYTES);
    if mmio_read32(base + REG_RDBAL) != (rx_ring_phys & 0xffff_ffff) as u32
        || mmio_read32(base + REG_RDBAH) != (rx_ring_phys >> 32) as u32
        || mmio_read32(base + REG_RDLEN) != RX_RING_BYTES
    {
        return Err("rx-ring-readback");
    }
    mmio_write32(base + REG_RDH, 0);
    mmio_write32(base + REG_RDT, (RX_DESCRIPTORS - 1) as u32);

    // Program and verify the TX ring registers.
    mmio_write32(base + REG_TDBAL, (tx_ring_phys & 0xffff_ffff) as u32);
    mmio_write32(base + REG_TDBAH, (tx_ring_phys >> 32) as u32);
    mmio_write32(base + REG_TDLEN, TX_RING_BYTES);
    if mmio_read32(base + REG_TDBAL) != (tx_ring_phys & 0xffff_ffff) as u32
        || mmio_read32(base + REG_TDBAH) != (tx_ring_phys >> 32) as u32
        || mmio_read32(base + REG_TDLEN) != TX_RING_BYTES
    {
        return Err("tx-ring-readback");
    }
    mmio_write32(base + REG_TDH, 0);
    mmio_write32(base + REG_TDT, 0);

    // Checksum offload stays off: the stack validates IPv4/UDP checksums
    // itself, so the NIC must not set descriptor error bits for bad checksums
    // (e1000e validates in software when RXCSUM offload bits are set).
    mmio_write32(base + REG_RXCSUM, 0);

    // Interframe gap, transmit enable then receive enable (2048-byte buffers,
    // broadcast, unicast/multicast promiscuous, strip CRC).
    mmio_write32(base + REG_TIPG, TIPG_DEFAULT);
    let tctl = TCTL_EN | TCTL_PSP | (TCTL_CT << TCTL_CT_SHIFT) | (TCTL_COLD << TCTL_COLD_SHIFT);
    mmio_write32(base + REG_TCTL, tctl);
    let rctl = RCTL_EN | RCTL_UPE | RCTL_MPE | RCTL_BAM | RCTL_SECRC;
    mmio_write32(base + REG_RCTL, rctl);
    if mmio_read32(base + REG_RCTL) & RCTL_EN == 0 || mmio_read32(base + REG_TCTL) & TCTL_EN == 0 {
        return Err("ring-enable-readback");
    }

    // Bounded link wait: STATUS.LU must be set before the stack starts DHCP.
    let mut link_polls = 0u32;
    let mut link_up = false;
    loop {
        if mmio_read32(base + REG_STATUS) & STATUS_LU != 0 {
            link_up = true;
            break;
        }
        link_polls += 1;
        if link_polls >= LINK_LIMIT {
            break;
        }
        core::hint::spin_loop();
    }
    let status = mmio_read32(base + REG_STATUS);
    if !link_up {
        kprintln!(
            "FORGEFRAME: e1000 link address={:04x}:{:02x}:{:02x}.{} family={} status=0x{:08x} link=down polls={} result=timeout",
            state.segment,
            state.bus,
            state.device,
            state.function,
            family_name(),
            status,
            link_polls
        );
        return Err("link-down");
    }

    // Interrupt path: MSI, then INTx, then polling fallback.
    let mut fallback_reason: &'static str = "none";
    match try_enable_msi(state) {
        Ok(()) => {}
        Err(msi_reason) => match try_enable_intx(state) {
            Ok(()) => fallback_reason = msi_reason,
            Err(intx_reason) => fallback_reason = intx_reason,
        },
    }
    if state.irq_mode == IrqMode::Polled {
        mmio_write32(base + REG_IMS, 0);
    } else {
        mmio_write32(base + REG_IMS, INTR_MASK);
    }
    let _ = mmio_read32(base + REG_ICR);
    state.initialized = true;
    state.faulted = false;
    let msi_present = state.msi_cap.is_some();
    let irq = if state.irq_mode == IrqMode::Intx {
        state.irq_line as u64
    } else if state.irq_mode == IrqMode::Msi {
        state.msi_cap.map(|cap| cap.offset as u64).unwrap_or(0)
    } else {
        0
    };
    kprintln!(
        "FORGEFRAME: e1000 init address={:04x}:{:02x}:{:02x}.{} family={} device-id=0x{:04x} bar0=0x{:x} virt=0x{:x} pages={} ctrl=0x{:08x} status=0x{:08x} link=up link-polls={} mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} mac-source={} rx-ring=0x{:x} tx-ring=0x{:x} rx-count={} tx-count={} rx-buffer-bytes={} tx-buffer-bytes={} dma-frames={} owned=yes irq-vector={} completion={} polled={} irq={} fallback-reason={} msi={}",
        state.segment,
        state.bus,
        state.device,
        state.function,
        family_name(),
        state.device_id,
        base,
        base,
        state.mmio_pages,
        ctrl,
        status,
        link_polls,
        state.mac[0],
        state.mac[1],
        state.mac[2],
        state.mac[3],
        state.mac[4],
        state.mac[5],
        state.mac_source,
        rx_ring_phys,
        tx_ring_phys,
        RX_DESCRIPTORS,
        TX_DESCRIPTORS,
        RX_BUFFER_BYTES,
        TX_BUFFER_BYTES,
        state.owned_count,
        idt::NET_VECTOR,
        state.irq_mode.name(),
        yes_no(state.irq_mode == IrqMode::Polled),
        irq,
        fallback_reason,
        if msi_present { "present" } else { "absent" }
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// RX queue and TX completion
// ---------------------------------------------------------------------------

fn push_rx_record(state: &E1000State, index: usize, verdict: RxVerdict, length: usize) {
    let head = RX_HEAD.load(Ordering::Relaxed);
    let tail = RX_TAIL.load(Ordering::Relaxed);
    let used = tail.wrapping_sub(head) as usize;
    if used >= RX_QUEUE_CAP {
        RX_QUEUE_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let slot = (tail as usize) % RX_QUEUE_CAP;
    // SAFETY: single producer with IF=0; slot < RX_QUEUE_CAP and the queue has
    // RX_QUEUE_CAP entries.
    let record = unsafe { &mut (*core::ptr::addr_of_mut!(RX_SLOTS))[slot] };
    match verdict {
        RxVerdict::Frame => {
            if length > MAX_FRAME_BYTES
                || FRAME_PREFIX_BYTES + length > RX_SLOT_BYTES
                || index >= RX_DESCRIPTORS
            {
                RX_QUEUE_DROPS.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let buffer_phys = rx_buffer_phys(state, index);
            let source = (state.hhdm + buffer_phys) as *const u8;
            let mut prefix = 0usize;
            while prefix < FRAME_PREFIX_BYTES {
                record.data[prefix] = 0;
                prefix += 1;
            }
            // SAFETY: the buffer belongs to this driver's RX frame and
            // length <= MAX_FRAME_BYTES <= RX_BUFFER_BYTES.
            let mut copied = 0usize;
            while copied < length {
                record.data[FRAME_PREFIX_BYTES + copied] =
                    unsafe { core::ptr::read_volatile(source.add(copied)) };
                copied += 1;
            }
            record.kind = SLOT_KIND_FRAME;
            record.len = (FRAME_PREFIX_BYTES + length) as u16;
        }
        RxVerdict::Oversize => {
            record.kind = SLOT_KIND_OVERSIZE;
            record.len = length.min(u16::MAX as usize) as u16;
        }
        RxVerdict::TooShort => {
            record.kind = SLOT_KIND_TOO_SHORT;
            record.len = length.min(u16::MAX as usize) as u16;
        }
        RxVerdict::DropError | RxVerdict::DropStatus => {
            RX_ERROR_DROPS.fetch_add(1, Ordering::Relaxed);
            return;
        }
        RxVerdict::NotReady => return,
    }
    RX_TAIL.store(tail.wrapping_add(1), Ordering::Release);
}

/// Move every completed RX descriptor into the bounded queue and return it to
/// the device. Runs with IF=0; no allocation, printing or parsing happens here.
fn drain_rx(state: &mut E1000State) {
    if !state.initialized || state.hhdm == 0 {
        return;
    }
    let ring_phys = state.frames[FRAME_RX_RING];
    if ring_phys == 0 {
        return;
    }
    let base = state.mmio_virt;
    let rx_ring = (state.hhdm + ring_phys) as *mut RxDesc;
    let mut processed = 0usize;
    let mut last_freed: Option<u16> = None;
    while processed < RX_DESCRIPTORS {
        let index = state.rx_next as usize;
        if index >= RX_DESCRIPTORS {
            break;
        }
        // SAFETY: index < RX_DESCRIPTORS inside the driver-owned ring frame.
        let snapshot = unsafe { core::ptr::read_volatile(rx_ring.add(index)) };
        if snapshot.status & RX_STATUS_DD == 0 {
            break;
        }
        RX_FRAMES.fetch_add(1, Ordering::Relaxed);
        let expected = rx_buffer_phys(state, index);
        let verdict = if snapshot.addr != expected {
            RX_ERROR_DROPS.fetch_add(1, Ordering::Relaxed);
            RxVerdict::DropStatus
        } else {
            classify_rx(snapshot.status, snapshot.errors, snapshot.length)
        };
        if verdict != RxVerdict::DropStatus || snapshot.addr == expected {
            push_rx_record(state, index, verdict, snapshot.length as usize);
        }
        // Clear status/errors/length and re-arm the descriptor for the device.
        let cleared = RxDesc {
            addr: expected,
            length: 0,
            checksum: 0,
            status: 0,
            errors: 0,
            special: 0,
        };
        // SAFETY: index < RX_DESCRIPTORS inside the driver-owned ring frame.
        unsafe { core::ptr::write_volatile(rx_ring.add(index), cleared) };
        state.rx_next = ((index + 1) % RX_DESCRIPTORS) as u16;
        last_freed = Some(index as u16);
        processed += 1;
    }
    // Return the whole drained batch to the device with one tail write. The
    // e1000 tail register names the last descriptor software owns; writing it
    // once after the batch gives the device every freed slot at the same time
    // instead of one slot per write.
    if let Some(last) = last_freed {
        core::sync::atomic::fence(Ordering::SeqCst);
        mmio_write32(base + REG_RDT, last as u32);
    }
}

/// Reap completed TX descriptors so their buffers can be reused.
fn reap_tx(state: &mut E1000State) {
    if !state.initialized || state.hhdm == 0 {
        return;
    }
    let ring_phys = state.frames[FRAME_TX_RING];
    if ring_phys == 0 {
        return;
    }
    let tx_ring = (state.hhdm + ring_phys) as *mut TxDesc;
    let mut reaped = 0usize;
    while state.tx_clean != state.tx_next && reaped < TX_DESCRIPTORS {
        let index = state.tx_clean as usize;
        if index >= TX_DESCRIPTORS {
            break;
        }
        // SAFETY: index < TX_DESCRIPTORS inside the driver-owned ring frame.
        let desc = unsafe { &mut *tx_ring.add(index) };
        // SAFETY: driver-owned descriptor; status is written by the device.
        let status = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(desc.status)) };
        if status & TX_STATUS_DD == 0 {
            break;
        }
        let cleared = TxDesc {
            addr: 0,
            length: 0,
            cso: 0,
            cmd: 0,
            status: 0,
            css: 0,
            special: 0,
        };
        // SAFETY: index < TX_DESCRIPTORS inside the driver-owned ring frame.
        unsafe { core::ptr::write_volatile(tx_ring.add(index), cleared) };
        state.tx_clean = ((index + 1) % TX_DESCRIPTORS) as u16;
        TX_COMPLETED.fetch_add(1, Ordering::Relaxed);
        reaped += 1;
    }
}

// ---------------------------------------------------------------------------
// Interrupt handler and stack hooks
// ---------------------------------------------------------------------------

pub fn handle_irq() {
    // SAFETY: single core; the handler runs with IF=0 and all fields are
    // written in init/teardown with IF=0.
    let state = unsafe { &mut *core::ptr::addr_of_mut!(STATE) };
    if !state.probed || state.mmio_virt == 0 || state.irq_mode == IrqMode::Polled {
        return;
    }
    let cause = mmio_read32(state.mmio_virt + REG_ICR);
    if cause == 0 {
        return;
    }
    if state.initialized {
        drain_rx(state);
        reap_tx(state);
    }
    IRQ_DELIVERED.fetch_add(1, Ordering::Relaxed);
    IRQ_GENERATION.fetch_add(1, Ordering::SeqCst);
}

pub fn service() {
    // SAFETY: single core; the caller holds IF=0 so the IRQ handler cannot run.
    let state = unsafe { &mut *core::ptr::addr_of_mut!(STATE) };
    if !state.initialized {
        return;
    }
    drain_rx(state);
    reap_tx(state);
    if state.irq_mode == IrqMode::Polled {
        let _ = mmio_read32(state.mmio_virt + REG_ICR);
    }
}

pub fn pop_rx(out: &mut [u8; RX_SLOT_BYTES]) -> Option<crate::virtio_net::RxRecord> {
    use crate::virtio_net::{RxKind, RxRecord};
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

pub fn transmit(frame: &[u8]) -> Result<(), &'static str> {
    let state = state_mut();
    if !state.initialized || state.faulted {
        return Err("not-ready");
    }
    let cmd = tx_command(frame.len())?;
    reap_tx(state);
    let next = state.tx_next as usize;
    if next >= TX_DESCRIPTORS {
        return Err("bad-tx-index");
    }
    let next_after = ((next + 1) % TX_DESCRIPTORS) as u16;
    if !tx_ring_room(next_after, state.tx_clean) {
        return Err("tx-ring-full");
    }
    let buffer_phys = tx_buffer_phys(state, next);
    let buffer = (state.hhdm + buffer_phys) as *mut u8;
    // SAFETY: the TX buffer belongs to this driver and frame.len() <= 1514
    // <= TX_BUFFER_BYTES.
    unsafe {
        core::ptr::copy_nonoverlapping(frame.as_ptr(), buffer, frame.len());
    }
    let tx_ring = (state.hhdm + state.frames[FRAME_TX_RING]) as *mut TxDesc;
    let desc = TxDesc {
        addr: buffer_phys,
        length: frame.len() as u16,
        cso: 0,
        cmd,
        status: 0,
        css: 0,
        special: 0,
    };
    // SAFETY: next < TX_DESCRIPTORS inside the driver-owned ring frame.
    unsafe { core::ptr::write_volatile(tx_ring.add(next), desc) };
    core::sync::atomic::fence(Ordering::SeqCst);
    state.tx_next = next_after;
    mmio_write32(state.mmio_virt + REG_TDT, next_after as u32);
    core::sync::atomic::fence(Ordering::SeqCst);
    TX_FRAMES.fetch_add(1, Ordering::Relaxed);
    reap_tx(state);
    Ok(())
}

/// Reset the device, disable interrupts and free every driver-owned DMA frame.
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
    let previous: &'static str = state.irq_mode.name();
    mmio_write32(state.mmio_virt + REG_IMC, 0xffff_ffff);
    let _ = mmio_read32(state.mmio_virt + REG_ICR);
    let rctl = mmio_read32(state.mmio_virt + REG_RCTL);
    mmio_write32(state.mmio_virt + REG_RCTL, rctl & !RCTL_EN);
    let tctl = mmio_read32(state.mmio_virt + REG_TCTL);
    mmio_write32(state.mmio_virt + REG_TCTL, tctl & !TCTL_EN);
    disable_irq(state);
    let reset_ok = reset_device(state);
    let frames_before = state.owned_count;
    let freed = release_frames(state);
    state.initialized = false;
    state.faulted = false;
    state.rx_next = 0;
    state.tx_next = 0;
    state.tx_clean = 0;
    RX_HEAD.store(0, Ordering::SeqCst);
    RX_TAIL.store(0, Ordering::SeqCst);
    let remaining = state.owned_count;
    let pass = reset_ok && freed && remaining == 0;
    kprintln!(
        "FORGEFRAME: e1000 teardown address={:04x}:{:02x}:{:02x}.{} family={} reset={} frames-freed={} owned-remaining={} rx-frames={} tx-frames={} tx-completed={} rx-queue-drops={} rx-error-drops={} irq-count={} pass={} previous-completion={}",
        state.segment,
        state.bus,
        state.device,
        state.function,
        family_name(),
        yes_no(reset_ok),
        frames_before,
        remaining,
        RX_FRAMES.load(Ordering::Relaxed),
        TX_FRAMES.load(Ordering::Relaxed),
        TX_COMPLETED.load(Ordering::Relaxed),
        RX_QUEUE_DROPS.load(Ordering::Relaxed),
        RX_ERROR_DROPS.load(Ordering::Relaxed),
        IRQ_DELIVERED.load(Ordering::Relaxed),
        yes_no(pass),
        previous
    );
    if pass {
        Ok(())
    } else {
        Err("teardown-failed")
    }
}

// ---------------------------------------------------------------------------
// Gate fixtures: descriptor classification, TX validation and MAC parsing.
// ---------------------------------------------------------------------------

fn fixture_result(
    group: &str,
    name: &str,
    expected: &str,
    actual: &str,
    passed: &mut u32,
    total: &mut u32,
) {
    *total += 1;
    let pass = actual == expected;
    if pass {
        *passed += 1;
    }
    kprintln!(
        "FORGEFRAME: e1000 fixture group={} name={} expected={} actual={} pass={}",
        group,
        name,
        expected,
        actual,
        yes_no(pass)
    );
}

/// Log the synthetic descriptor, TX and MAC fixtures. Returns (passed, total).
pub fn log_fixtures() -> (u32, u32) {
    let mut passed = 0u32;
    let mut total = 0u32;

    let rx_cases: [(&str, u8, u8, u16, &str); 13] = [
        ("not-ready", 0x00, 0, 60, "not-ready"),
        ("no-eop", RX_STATUS_DD, 0, 60, "drop-status"),
        ("crc-error", RX_STATUS_DD | RX_STATUS_EOP, 0x01, 60, "drop-error"),
        ("symbol-error", RX_STATUS_DD | RX_STATUS_EOP, 0x08, 60, "drop-error"),
        ("sequence-error", RX_STATUS_DD | RX_STATUS_EOP, 0x10, 60, "drop-error"),
        ("any-error-bit", RX_STATUS_DD | RX_STATUS_EOP, 0x80, 60, "drop-error"),
        ("short-13", RX_STATUS_DD | RX_STATUS_EOP, 0, 13, "too-short"),
        ("zero-length", RX_STATUS_DD | RX_STATUS_EOP, 0, 0, "too-short"),
        ("min-frame", RX_STATUS_DD | RX_STATUS_EOP, 0, 14, "frame"),
        ("typical-arp", RX_STATUS_DD | RX_STATUS_EOP, 0, 60, "frame"),
        ("max-frame", RX_STATUS_DD | RX_STATUS_EOP, 0, 1514, "frame"),
        ("oversize-1515", RX_STATUS_DD | RX_STATUS_EOP, 0, 1515, "oversize"),
        ("huge-length", RX_STATUS_DD | RX_STATUS_EOP, 0, 0xffff, "oversize"),
    ];
    for (name, status, errors, length, expected) in rx_cases {
        let actual = classify_rx(status, errors, length).name();
        fixture_result("rx-descriptor", name, expected, actual, &mut passed, &mut total);
    }

    let tx_len_cases: [(&str, usize, &str); 5] = [
        ("zero-length", 0, "bad-frame-length"),
        ("min-frame", 14, "eop-ifcs-rs"),
        ("max-frame", 1514, "eop-ifcs-rs"),
        ("oversize-1515", 1515, "bad-frame-length"),
        ("huge-length", 65535, "bad-frame-length"),
    ];
    for (name, length, expected) in tx_len_cases {
        let actual = match tx_command(length) {
            Ok(cmd) if cmd == TX_CMD_EOP | TX_CMD_IFCS | TX_CMD_RS => "eop-ifcs-rs",
            Ok(_) => "bad-cmd",
            Err(reason) => reason,
        };
        fixture_result("tx-descriptor", name, expected, actual, &mut passed, &mut total);
    }
    let ring_cases: [(&str, u16, u16, &str); 3] = [
        ("ring-room", 3, 1, "room"),
        ("ring-full-next", 1, 1, "full"),
        ("ring-wrap-room", 0, 7, "room"),
    ];
    for (name, next_after, clean, expected) in ring_cases {
        let actual = if tx_ring_room(next_after, clean) {
            "room"
        } else {
            "full"
        };
        fixture_result("tx-descriptor", name, expected, actual, &mut passed, &mut total);
    }

    let mac_cases: [(&str, [u8; 6], &str); 6] = [
        ("valid-unicast", [0x52, 0x54, 0x00, 0x12, 0x34, 0x56], "valid"),
        ("multicast", [0x01, 0x00, 0x5e, 0x00, 0x00, 0x01], "multicast"),
        ("all-zero", [0, 0, 0, 0, 0, 0], "zero"),
        ("broadcast", [0xff, 0xff, 0xff, 0xff, 0xff, 0xff], "broadcast"),
        ("eeprom-words", mac_from_words([0x5452, 0x1200, 0x5634]), "valid"),
        ("ral-rah-bits", mac_from_ral_rah(0x1200_5452, 0x8000_5634), "valid"),
    ];
    for (name, mac, expected) in mac_cases {
        let actual = mac_class(mac);
        fixture_result("mac", name, expected, actual, &mut passed, &mut total);
    }
    // Selection priority: a valid EEPROM address wins over RAL/RAH; an invalid
    // EEPROM address falls back to RAL/RAH.
    let eeprom_valid = select_mac(
        Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]),
        [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc],
    );
    let (_, source) = eeprom_valid.unwrap_or(([0; 6], "none"));
    fixture_result("mac", "select-eeprom-first", "eeprom", source, &mut passed, &mut total);
    let eeprom_invalid = select_mac(
        Some([0x01, 0x00, 0x5e, 0x00, 0x00, 0x01]),
        [0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc],
    );
    let (_, source) = eeprom_invalid.unwrap_or(([0; 6], "none"));
    fixture_result("mac", "select-ral-rah-fallback", "ral-rah", source, &mut passed, &mut total);
    let none = select_mac(Some([0; 6]), [0xff; 6]);
    fixture_result(
        "mac",
        "select-none-refused",
        "bad-mac",
        if none.is_none() { "bad-mac" } else { "accepted" },
        &mut passed,
        &mut total,
    );

    kprintln!(
        "FORGEFRAME: e1000 fixtures passed={} total={} all-safe={}",
        passed,
        total,
        yes_no(passed == total)
    );
    (passed, total)
}
