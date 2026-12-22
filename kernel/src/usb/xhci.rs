//! xHCI host controller driver: PCI binding, BAR mapping, ownership handoff,
//! controller reset, DMA rings, interrupt routing and root-port reset.
//!
//! The IRQ entry point only acknowledges the controller and notes a wake; all
//! event decoding, enumeration, control transfers and input processing happen
//! in the worker called from the scheduler loop.

#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::x86_64::cpu;
use crate::arch::x86_64::idt;
use crate::arch::x86_64::paging::{self, Permissions};
use crate::kprintln;
use crate::memory::frames;
use crate::pci::{PciConfig, PciDevice};

pub const USB_VECTOR: usize = idt::USB_VECTOR;

const PCI_CAP_MSI: u8 = 0x05;
const PCI_CAP_MSIX: u8 = 0x11;
const PCI_CONFIG_STATUS: u16 = 0x06;
const PCI_CONFIG_COMMAND: u16 = 0x04;
const PCI_CONFIG_CAP_PTR: u16 = 0x34;
const PCI_CONFIG_INTERRUPT_LINE: u16 = 0x3c;
const PCI_CONFIG_INTERRUPT_PIN: u16 = 0x3d;
const PCI_STATUS_CAP_LIST: u16 = 0x10;
const PCI_COMMAND_MEMORY: u16 = 0x0002;
const PCI_COMMAND_BUS_MASTER: u16 = 0x0004;
const PCI_COMMAND_INT_DISABLE: u16 = 0x0400;

const MSI_ADDR_BASE: u32 = 0xFEE0_0000;
const MSIX_CTRL_ENABLE: u16 = 1 << 15;
const MSIX_CTRL_MASKALL: u16 = 1 << 14;

const CAP_CAPLENGTH: u64 = 0x00;
const CAP_HCIVERSION: u64 = 0x02;
const CAP_HCSPARAMS1: u64 = 0x04;
const CAP_HCSPARAMS2: u64 = 0x08;
const CAP_HCCPARAMS1: u64 = 0x10;
const CAP_DBOFF: u64 = 0x14;
const CAP_RTSOFF: u64 = 0x18;

const OP_USBCMD: u64 = 0x00;
const OP_USBSTS: u64 = 0x04;
const OP_PAGESIZE: u64 = 0x08;
const OP_CRCR: u64 = 0x18;
const OP_DCBAAP: u64 = 0x30;
const OP_CONFIG: u64 = 0x38;
const OP_PORTSC_BASE: u64 = 0x400;

const USBCMD_RS: u32 = 1 << 0;
const USBCMD_HCRST: u32 = 1 << 1;
const USBCMD_INTE: u32 = 1 << 2;
const USBSTS_HCH: u32 = 1 << 0;
const USBSTS_EINT: u32 = 1 << 3;
const USBSTS_CNR: u32 = 1 << 11;

const IMAN_IP: u32 = 1 << 0;
const IMAN_IE: u32 = 1 << 1;
const ERDP_EHB: u64 = 1 << 3;

pub const PORTSC_CCS: u32 = 1 << 0;
const PORTSC_PED: u32 = 1 << 1;
const PORTSC_PR: u32 = 1 << 4;
const PORTSC_PP: u32 = 1 << 9;
pub const PORTSC_SPEED_SHIFT: u32 = 10;
const PORTSC_LWS: u32 = 1 << 16;
pub const PORTSC_CHANGE_BITS: u32 = 0x00FE_0000;
const PORTSC_WPR: u32 = 1 << 31;
const PORTSC_RSVDZ: u32 = 0x3000_0004;
const PORTSC_PRESERVE_MASK: u32 =
    !(PORTSC_PED | PORTSC_PR | PORTSC_WPR | PORTSC_LWS | PORTSC_CHANGE_BITS | PORTSC_RSVDZ);

/// A ring segment has 64 TRBs: entries 0..62 are usable, entry 63 is the
/// permanent Link TRB written by the producer when it wraps.
pub const RING_TRBS: usize = 64;
const EVENT_TRBS: usize = 64;
const MAX_BARS: usize = 6;
const BAR_MAP_PAGES: u64 = 16; // 64 KiB per BAR window
const BAR_WINDOW_BYTES: u64 = BAR_MAP_PAGES * 4096;
pub const USB_MMIO_VIRT_BASE: u64 = 0xffff_ffff_f000_0000;
const MAX_CTRL_FRAMES: usize = 80;
const MAX_SCRATCHPAD: u32 = 64;
const RESET_WAIT_SPINS: u32 = 50_000_000;
const LEGACY_WAIT_SPINS: u32 = 5_000_000;
const SHORT_WAIT_SPINS: u32 = 2_000_000;

pub const IRQ_MSIX: u8 = 1;
pub const IRQ_MSI: u8 = 2;
pub const IRQ_INTX: u8 = 3;

#[derive(Clone, Copy)]
pub struct CommandResult {
    pub code: u8,
    pub slot: u8,
}

#[derive(Clone, Copy)]
pub struct CtrlInfo {
    pub bar0_phys: u64,
    pub mmio_virt: u64,
    pub version: u16,
    pub max_slots: u8,
    pub ports: u8,
    pub hcsparams1: u32,
    pub scratchpad: u32,
    pub legacy: &'static str,
    pub irq_mode: u8,
    pub irq_detail: u32,
    pub dma_frames: usize,
}

struct Controller {
    valid: bool,
    hhdm: u64,
    mmio: u64,
    op: u64,
    rt: u64,
    db: u64,
    ports: u32,
    max_slots: u32,
    dcbaa_phys: u64,
    cmd_phys: u64,
    cmd_index: u32,
    cmd_cycle: u8,
    event_phys: u64,
    event_index: u32,
    event_cycle: u8,
    frames: [u64; MAX_CTRL_FRAMES],
    frame_count: usize,
}

impl Controller {
    const fn empty() -> Self {
        Self {
            valid: false,
            hhdm: 0,
            mmio: 0,
            op: 0,
            rt: 0,
            db: 0,
            ports: 0,
            max_slots: 0,
            dcbaa_phys: 0,
            cmd_phys: 0,
            cmd_index: 0,
            cmd_cycle: 1,
            event_phys: 0,
            event_index: 0,
            event_cycle: 1,
            frames: [0; MAX_CTRL_FRAMES],
            frame_count: 0,
        }
    }
}

static mut CTRL: Controller = Controller::empty();
static RINGS_UP: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static OP_ATOMIC: AtomicU64 = AtomicU64::new(0);
static IMAN_ATOMIC: AtomicU64 = AtomicU64::new(0);
static IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static PORT_CHANGE_PENDING: AtomicBool = AtomicBool::new(false);
static IRQ_MODE: AtomicU64 = AtomicU64::new(0);
static PORTS_A32: AtomicU64 = AtomicU64::new(0);
static SLOTS_A32: AtomicU64 = AtomicU64::new(0);

fn ctrl() -> &'static Controller {
    // SAFETY: single core; the controller state is written once during boot
    // with interrupts disabled and only read afterwards.
    unsafe { &*core::ptr::addr_of!(CTRL) }
}

fn ctrl_mut() -> &'static mut Controller {
    // SAFETY: single core; callers run with interrupts disabled in boot or
    // scheduler context and never re-enter concurrently.
    unsafe { &mut *core::ptr::addr_of_mut!(CTRL) }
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

fn mmio_write32(address: u64, value: u32) {
    // SAFETY: as `mmio_read8`, 4-byte aligned.
    unsafe { core::ptr::write_volatile(address as *mut u32, value) }
}

/// 64-bit xHCI register writes are issued as two 32-bit writes, low dword
/// first, which is the sequence real controllers and QEMU both decode.
fn mmio_write64(address: u64, value: u64) {
    mmio_write32(address, value as u32);
    mmio_write32(address + 4, (value >> 32) as u32);
}

fn mmio_read64(address: u64) -> u64 {
    let low = mmio_read32(address) as u64;
    let high = mmio_read32(address + 4) as u64;
    low | (high << 32)
}

fn hhdm_write32(phys: u64, offset: u64, value: u32) {
    let virt = ctrl().hhdm + phys + offset;
    // SAFETY: phys is a DMA frame owned by the driver and mapped in the HHDM.
    unsafe { core::ptr::write_volatile(virt as *mut u32, value) }
}

fn hhdm_write64(phys: u64, offset: u64, value: u64) {
    hhdm_write32(phys, offset, value as u32);
    hhdm_write32(phys, offset + 4, (value >> 32) as u32);
}

fn zero_frame(hhdm: u64, phys: u64) {
    let virt = (hhdm + phys) as *mut u8;
    // SAFETY: phys is a freshly allocated 4 KiB frame; the HHDM maps it.
    unsafe { core::ptr::write_bytes(virt, 0, 4096) };
}

fn alloc_zeroed_frame(hhdm: u64) -> Option<u64> {
    let phys = frames::alloc_frame()?;
    zero_frame(hhdm, phys);
    Some(phys)
}

struct FrameList {
    frames: [u64; MAX_CTRL_FRAMES],
    count: usize,
}

impl FrameList {
    const fn new() -> Self {
        Self {
            frames: [0; MAX_CTRL_FRAMES],
            count: 0,
        }
    }

    fn alloc(&mut self, hhdm: u64) -> Option<u64> {
        if self.count >= MAX_CTRL_FRAMES {
            return None;
        }
        let phys = alloc_zeroed_frame(hhdm)?;
        self.frames[self.count] = phys;
        self.count += 1;
        Some(phys)
    }

    fn release(&mut self) {
        while self.count > 0 {
            self.count -= 1;
            let _ = frames::free_frame(self.frames[self.count]);
        }
    }
}

fn wait_until<F: FnMut() -> bool>(limit: u32, mut predicate: F) -> bool {
    let mut spins = 0u32;
    while spins < limit {
        if predicate() {
            return true;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    predicate()
}

/// Find the MSI-X and MSI capability pointers in the PCI capability list.
/// Every pointer step is bounded and capped at 48 capabilities.
fn find_caps(config: &PciConfig, device: &PciDevice) -> (Option<MsixCap>, Option<MsiCap>) {
    let mut msix = None;
    let mut msi = None;
    let status = config.read16(device.bus, device.device, device.function, PCI_CONFIG_STATUS);
    if status & PCI_STATUS_CAP_LIST == 0 {
        return (None, None);
    }
    let mut pointer = config.read8(
        device.bus,
        device.device,
        device.function,
        PCI_CONFIG_CAP_PTR,
    ) & !3;
    let mut steps = 0;
    while pointer >= 0x40 && steps < 48 {
        steps += 1;
        let id = config.read8(device.bus, device.device, device.function, pointer as u16);
        match id {
            PCI_CAP_MSIX => {
                if msix.is_none() && pointer <= 0xf0 {
                    let control = config.read16(
                        device.bus,
                        device.device,
                        device.function,
                        pointer as u16 + 2,
                    );
                    let entries = (control & 0x07ff).saturating_add(1);
                    let table = config.read32(
                        device.bus,
                        device.device,
                        device.function,
                        pointer as u16 + 4,
                    );
                    let bar = (table & 0x7) as usize;
                    let table_offset = table & !0x7;
                    if entries >= 1 && entries <= 64 && bar < MAX_BARS {
                        msix = Some(MsixCap {
                            cap_offset: pointer as u16,
                            entries,
                            bar,
                            table_offset,
                        });
                    }
                }
            }
            PCI_CAP_MSI => {
                if msi.is_none() && pointer <= 0xf0 {
                    let control = config.read16(
                        device.bus,
                        device.device,
                        device.function,
                        pointer as u16 + 2,
                    );
                    msi = Some(MsiCap {
                        cap_offset: pointer as u16,
                        is_64: control & 0x0080 != 0,
                    });
                }
            }
            _ => {}
        }
        let next = config.read8(
            device.bus,
            device.device,
            device.function,
            pointer as u16 + 1,
        ) & !3;
        if next == 0 || next == pointer {
            break;
        }
        pointer = next;
    }
    (msix, msi)
}

#[derive(Clone, Copy)]
struct MsixCap {
    cap_offset: u16,
    entries: u16,
    bar: usize,
    table_offset: u32,
}

#[derive(Clone, Copy)]
struct MsiCap {
    cap_offset: u16,
    is_64: bool,
}

fn map_bars(device: &PciDevice, hhdm: u64) -> Result<[u64; MAX_BARS], &'static str> {
    let mut bar_virt = [0u64; MAX_BARS];
    for bar in 0..MAX_BARS {
        if device.bar_io[bar] || device.bars[bar] == 0 {
            continue;
        }
        let phys_base = device.bars[bar] & !0xfff;
        let virt_base = USB_MMIO_VIRT_BASE + (bar as u64) * BAR_WINDOW_BYTES;
        let mut page = 0u64;
        while page < BAR_MAP_PAGES {
            let phys = phys_base + page * 4096;
            let virt = virt_base + page * 4096;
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
        bar_virt[bar] = virt_base;
    }
    if bar_virt[0] == 0 {
        return Err("bar0-missing");
    }
    kprintln!(
        "FORGEFRAME: m6 usb mmio bar=0 phys=0x{:x} virt=0x{:x} pages={} pcd=yes pwt=yes nx=yes user=no uncached=yes walk=verified",
        device.bars[0] & !0xfff,
        bar_virt[0],
        BAR_MAP_PAGES
    );
    Ok(bar_virt)
}

/// Take ownership from firmware through the USB Legacy Support extended
/// capability. Returns (state name, released). A timeout proceeds with a
/// warning because some firmware never clears the BIOS semaphore.
fn take_legacy(mmio: u64, xecp: u32) -> (&'static str, bool) {
    if xecp == 0 {
        return ("absent", true);
    }
    let mut offset = xecp << 2;
    let mut steps = 0u32;
    while offset != 0 && steps < 64 {
        if (offset as u64) + 8 > BAR_WINDOW_BYTES {
            return ("malformed", true);
        }
        let dword = mmio_read32(mmio + offset as u64);
        let id = (dword & 0xff) as u8;
        let next = (dword >> 8) & 0xff;
        if id == 1 {
            let cap = mmio + offset as u64;
            mmio_write32(cap, dword | (1 << 24));
            let released = wait_until(LEGACY_WAIT_SPINS, || mmio_read32(cap) & (1 << 16) == 0);
            let control = mmio_read32(cap + 4);
            // Clear SMI enables, write 1 to the RW1C status bits and keep the
            // reserved-preserved fields as read.
            mmio_write32(cap + 4, (control & 0x000e_1fee) | 0xe000_0000);
            return (if released { "os-owned" } else { "bios-timeout" }, released);
        }
        if next == 0 {
            break;
        }
        offset += next << 2;
        steps += 1;
    }
    ("absent", true)
}

fn enable_msix(
    cap: &MsixCap,
    bars: &[u64; MAX_BARS],
    config: &PciConfig,
    device: &PciDevice,
) -> Result<u32, &'static str> {
    if cap.bar >= MAX_BARS || bars[cap.bar] == 0 {
        return Err("msix-no-bar");
    }
    if (cap.table_offset as u64) + 16 > BAR_WINDOW_BYTES {
        return Err("msix-table-range");
    }
    let table = bars[cap.bar] + cap.table_offset as u64;
    let apic_id = cpu::initial_apic_id();
    let address = MSI_ADDR_BASE | ((apic_id as u32) << 12);
    mmio_write32(table, address);
    mmio_write32(table + 4, 0);
    mmio_write32(table + 8, USB_VECTOR as u32);
    mmio_write32(table + 12, 0);
    core::sync::atomic::fence(Ordering::SeqCst);
    if mmio_read32(table) != address
        || mmio_read32(table + 8) != USB_VECTOR as u32
        || mmio_read32(table + 12) & 1 != 0
    {
        return Err("msix-table-readback");
    }
    let control = config.read16(device.bus, device.device, device.function, cap.cap_offset + 2);
    let wanted = (control | MSIX_CTRL_ENABLE) & !MSIX_CTRL_MASKALL;
    if !config.write16(device.bus, device.device, device.function, cap.cap_offset + 2, wanted) {
        return Err("msix-config-write");
    }
    let readback = config.read16(device.bus, device.device, device.function, cap.cap_offset + 2);
    if readback & MSIX_CTRL_ENABLE == 0 {
        let _ = config.write16(
            device.bus,
            device.device,
            device.function,
            cap.cap_offset + 2,
            readback & !MSIX_CTRL_ENABLE,
        );
        return Err("msix-enable-readback");
    }
    Ok(cap.entries as u32)
}

fn enable_msi(cap: &MsiCap, config: &PciConfig, device: &PciDevice) -> Result<(), &'static str> {
    let address = MSI_ADDR_BASE | ((cpu::initial_apic_id() as u32) << 12);
    let cap_addr_lo = cap.cap_offset + 4;
    if cap.is_64 {
        if !config.write32(device.bus, device.device, device.function, cap_addr_lo, address) {
            return Err("msi-addr-write");
        }
        if !config.write32(device.bus, device.device, device.function, cap_addr_lo + 4, 0) {
            return Err("msi-addr-hi-write");
        }
        if !config.write16(
            device.bus,
            device.device,
            device.function,
            cap_addr_lo + 8,
            USB_VECTOR as u16,
        ) {
            return Err("msi-data-write");
        }
    } else {
        if !config.write32(device.bus, device.device, device.function, cap_addr_lo, address) {
            return Err("msi-addr-write");
        }
        if !config.write16(
            device.bus,
            device.device,
            device.function,
            cap_addr_lo + 4,
            USB_VECTOR as u16,
        ) {
            return Err("msi-data-write");
        }
    }
    let control = config.read16(device.bus, device.device, device.function, cap.cap_offset + 2);
    let wanted = control | 1;
    if !config.write16(device.bus, device.device, device.function, cap.cap_offset + 2, wanted) {
        return Err("msi-config-write");
    }
    let readback = config.read16(device.bus, device.device, device.function, cap.cap_offset + 2);
    if readback & 1 == 0 {
        let _ = config.write16(
            device.bus,
            device.device,
            device.function,
            cap.cap_offset + 2,
            readback & !1,
        );
        return Err("msi-enable-readback");
    }
    Ok(())
}

fn enable_intx(config: &PciConfig, device: &PciDevice) -> Result<u32, &'static str> {
    let line = config.read8(device.bus, device.device, device.function, PCI_CONFIG_INTERRUPT_LINE);
    let pin = config.read8(device.bus, device.device, device.function, PCI_CONFIG_INTERRUPT_PIN);
    if pin == 0 || pin > 4 || line == 0xff {
        return Err("no-intx-route");
    }
    if !crate::ioapic::program_irq(line, USB_VECTOR as u8) {
        return Err("intx-route-failed");
    }
    let command = config.read16(device.bus, device.device, device.function, PCI_CONFIG_COMMAND);
    let wanted = (command | PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER) & !PCI_COMMAND_INT_DISABLE;
    if !config.write16(device.bus, device.device, device.function, PCI_CONFIG_COMMAND, wanted) {
        return Err("pci-command-write");
    }
    let readback = config.read16(device.bus, device.device, device.function, PCI_CONFIG_COMMAND);
    if readback & (PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER) != PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER {
        return Err("pci-command-readback");
    }
    Ok(line as u32)
}

/// Bring up the xHCI controller described by `device`.
pub fn bringup(
    hhdm: u64,
    device: &PciDevice,
    config: &PciConfig,
) -> Result<CtrlInfo, &'static str> {
    // Memory space and bus mastering are required before any MMIO or DMA.
    let command = config.read16(device.bus, device.device, device.function, PCI_CONFIG_COMMAND);
    let wanted_command = (command | PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER) & !PCI_COMMAND_INT_DISABLE;
    if command & (PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER) != PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER {
        if !config.write16(device.bus, device.device, device.function, PCI_CONFIG_COMMAND, wanted_command) {
            return Err("pci-command-write");
        }
    }
    let command_readback = config.read16(device.bus, device.device, device.function, PCI_CONFIG_COMMAND);
    if command_readback & (PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER) != PCI_COMMAND_MEMORY | PCI_COMMAND_BUS_MASTER {
        return Err("pci-command-readback");
    }

    let bars = map_bars(device, hhdm)?;
    let mmio = bars[0];
    let cap_dword = mmio_read32(mmio + CAP_CAPLENGTH);
    let cap_length = (cap_dword & 0xff) as u64;
    let version = (cap_dword >> 16) as u16;
    if cap_length < 0x20 || cap_length >= 0x4000 {
        return Err("bad-caplength");
    }
    if version == 0xffff || version < 0x0090 || version > 0x0200 {
        return Err("bad-version");
    }
    let op = mmio + cap_length;
    let hcsparams1 = mmio_read32(mmio + CAP_HCSPARAMS1);
    let max_slots_raw = hcsparams1 & 0xff;
    let max_ports_raw = (hcsparams1 >> 24) & 0xff;
    if max_slots_raw < 1 || max_ports_raw < 1 {
        return Err("bad-topology");
    }
    let max_slots = max_slots_raw.min(64);
    let ports = max_ports_raw.min(32);
    let hcsparams2 = mmio_read32(mmio + CAP_HCSPARAMS2);
    let scratchpad = (((hcsparams2 >> 21) & 0x1f) << 5) | ((hcsparams2 >> 27) & 0x1f);
    let hccparams1 = mmio_read32(mmio + CAP_HCCPARAMS1);
    if (hccparams1 >> 2) & 1 != 0 {
        return Err("context-size-64-unsupported");
    }
    let xecp = (hccparams1 >> 16) & 0xffff;
    let dboff = mmio_read32(mmio + CAP_DBOFF) & !3;
    let rtsoff = mmio_read32(mmio + CAP_RTSOFF) & !0x1f;
    if dboff < 0x400 || rtsoff < 0x20 {
        return Err("bad-offsets");
    }
    if (rtsoff as u64) + 0x40 > BAR_WINDOW_BYTES
        || (dboff as u64) + 4 * (max_slots_raw as u64 + 1) > BAR_WINDOW_BYTES
    {
        return Err("bad-offsets");
    }
    if scratchpad > MAX_SCRATCHPAD {
        return Err("scratchpad-too-many");
    }
    let db = mmio + dboff as u64;
    let rt = mmio + rtsoff as u64;

    let (legacy, _released) = take_legacy(mmio, xecp);

    // Stop the controller if firmware left it running, then reset it.
    let usbcmd = mmio_read32(op + OP_USBCMD);
    if usbcmd & USBCMD_RS != 0 {
        mmio_write32(op + OP_USBCMD, usbcmd & !USBCMD_RS);
        if !wait_until(RESET_WAIT_SPINS, || mmio_read32(op + OP_USBSTS) & USBSTS_HCH != 0) {
            return Err("halt-timeout");
        }
    }
    mmio_write32(op + OP_USBCMD, USBCMD_HCRST);
    let reset_ok = wait_until(RESET_WAIT_SPINS, || {
        mmio_read32(op + OP_USBCMD) & USBCMD_HCRST == 0
            && mmio_read32(op + OP_USBSTS) & USBSTS_CNR == 0
    });
    if !reset_ok {
        return Err("reset-timeout");
    }
    if mmio_read32(op + OP_PAGESIZE) & 1 == 0 {
        return Err("page-size-unsupported");
    }

    let mut fl = FrameList::new();
    let result: Result<CtrlInfo, &'static str> = (|| {
        let dcbaa_phys = fl.alloc(hhdm).ok_or("dma-out-of-frames")?;
        if scratchpad > 0 {
            let array = fl.alloc(hhdm).ok_or("dma-out-of-frames")?;
            // The array frame is mapped after CTRL.hhdm is set; write through a
            // local helper that does not depend on CTRL state.
            let mut index = 0u32;
            while index < scratchpad {
                let page = fl.alloc(hhdm).ok_or("dma-out-of-frames")?;
                let virt = hhdm + array + index as u64 * 8;
                // SAFETY: array is a driver-owned zeroed DMA frame in the HHDM.
                unsafe { core::ptr::write_volatile(virt as *mut u64, page) };
                index += 1;
            }
            let virt = hhdm + dcbaa_phys;
            // SAFETY: DCBAA slot 0 holds the scratchpad buffer array pointer.
            unsafe { core::ptr::write_volatile(virt as *mut u64, array) };
        }
        let cmd_phys = fl.alloc(hhdm).ok_or("dma-out-of-frames")?;
        let erst_phys = fl.alloc(hhdm).ok_or("dma-out-of-frames")?;
        let event_phys = fl.alloc(hhdm).ok_or("dma-out-of-frames")?;

        // Command ring Link TRB is written by the producer on wrap; leave the
        // ring zeroed so every TRB starts with cycle 0 (invalid) until posted.

        // Event Ring Segment Table: one segment of EVENT_TRBS entries.
        let erst = hhdm + erst_phys;
        // SAFETY: erst_phys is a driver-owned DMA frame in the HHDM.
        unsafe {
            core::ptr::write_volatile(erst as *mut u64, event_phys);
            core::ptr::write_volatile((erst + 8) as *mut u16, EVENT_TRBS as u16);
            core::ptr::write_volatile((erst + 10) as *mut u16, 0);
            core::ptr::write_volatile((erst + 12) as *mut u32, 0);
        }

        let max_slots_en = max_slots_raw.min(64);
        mmio_write32(op + OP_CONFIG, max_slots_en as u32);
        mmio_write64(op + OP_DCBAAP, dcbaa_phys);
        mmio_write64(op + OP_CRCR, cmd_phys | 1);
        mmio_write32(rt + 0x24, 0); // IMOD: no moderation
        mmio_write32(rt + 0x28, 1); // ERSTSZ: one segment
        mmio_write64(rt + 0x38, event_phys); // ERDP: DESI 0, EHB 0
        mmio_write64(rt + 0x30, erst_phys); // ERSTBA enables the event ring

        let (msix_cap, msi_cap) = find_caps(config, device);
        let mut irq_mode: Option<u8> = None;
        let mut irq_detail: u32 = 0;
        let mut fallback: &'static str = "";
        if let Some(cap) = msix_cap {
            match enable_msix(&cap, &bars, config, device) {
                Ok(entries) => {
                    irq_mode = Some(IRQ_MSIX);
                    irq_detail = entries;
                }
                Err(reason) => fallback = reason,
            }
        }
        if irq_mode.is_none() {
            if let Some(cap) = msi_cap {
                match enable_msi(&cap, config, device) {
                    Ok(()) => irq_mode = Some(IRQ_MSI),
                    Err(reason) => {
                        if fallback.is_empty() {
                            fallback = reason;
                        }
                    }
                }
            }
        }
        if irq_mode.is_none() {
            match enable_intx(config, device) {
                Ok(line) => {
                    irq_mode = Some(IRQ_INTX);
                    irq_detail = line;
                }
                Err(reason) => return Err(reason),
            }
        }
        let _ = fallback;

        // Publish controller state before starting so the interrupt path can
        // read it; interrupts are still disabled at boot here.
        let ctrl = ctrl_mut();
        ctrl.hhdm = hhdm;
        ctrl.mmio = mmio;
        ctrl.op = op;
        ctrl.rt = rt;
        ctrl.db = db;
        ctrl.ports = ports;
        ctrl.max_slots = max_slots;
        ctrl.dcbaa_phys = dcbaa_phys;
        ctrl.cmd_phys = cmd_phys;
        ctrl.cmd_index = 0;
        ctrl.cmd_cycle = 1;
        ctrl.event_phys = event_phys;
        ctrl.event_index = 0;
        ctrl.event_cycle = 1;
        let mut index = 0usize;
        while index < fl.count {
            ctrl.frames[index] = fl.frames[index];
            index += 1;
        }
        ctrl.frame_count = fl.count;
        ctrl.valid = true;
        fl.count = 0;

        // Enable the interrupter and run the controller.
        let iman_address = rt + 0x20;
        let iman = mmio_read32(iman_address);
        mmio_write32(iman_address, (iman & !IMAN_IP) | IMAN_IE);
        mmio_write32(op + OP_USBCMD, USBCMD_RS);
        if !wait_until(RESET_WAIT_SPINS, || mmio_read32(op + OP_USBSTS) & USBSTS_HCH == 0) {
            return Err("start-timeout");
        }
        // Release Event Handler Busy before INTE unmasks the held event.
        mmio_write64(rt + 0x38, event_phys | ERDP_EHB);
        let running = mmio_read32(op + OP_USBCMD);
        mmio_write32(op + OP_USBCMD, running | USBCMD_RS | USBCMD_INTE);
        let _ = wait_until(SHORT_WAIT_SPINS, || mmio_read32(op + OP_USBSTS) & USBSTS_HCH == 0);

        OP_ATOMIC.store(op, Ordering::SeqCst);
        IMAN_ATOMIC.store(iman_address, Ordering::SeqCst);
        IRQ_MODE.store(irq_mode.unwrap_or(IRQ_INTX) as u64, Ordering::SeqCst);
        PORTS_A32.store(ports as u64, Ordering::SeqCst);
        SLOTS_A32.store(max_slots as u64, Ordering::SeqCst);
        RINGS_UP.store(true, Ordering::SeqCst);
        READY.store(true, Ordering::SeqCst);

        Ok(CtrlInfo {
            bar0_phys: device.bars[0] & !0xfff,
            mmio_virt: mmio,
            version,
            max_slots: max_slots as u8,
            ports: ports as u8,
            hcsparams1,
            scratchpad,
            legacy,
            irq_mode: irq_mode.unwrap_or(IRQ_INTX),
            irq_detail,
            dma_frames: ctrl.frame_count,
        })
    })();

    if result.is_err() {
        fl.release();
        let ctrl = ctrl_mut();
        ctrl.valid = false;
        RINGS_UP.store(false, Ordering::SeqCst);
        READY.store(false, Ordering::SeqCst);
    }
    result
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn max_ports() -> u8 {
    PORTS_A32.load(Ordering::Relaxed) as u8
}

pub fn max_slots() -> u8 {
    SLOTS_A32.load(Ordering::Relaxed) as u8
}

pub fn irq_mode() -> u8 {
    IRQ_MODE.load(Ordering::Relaxed) as u8
}

pub fn irq_count() -> u64 {
    IRQ_COUNT.load(Ordering::Relaxed)
}

pub fn owned_frames() -> usize {
    if ctrl().valid {
        ctrl().frame_count
    } else {
        0
    }
}

pub fn note_port_change() {
    PORT_CHANGE_PENDING.store(true, Ordering::Release);
}

pub fn take_port_change() -> bool {
    PORT_CHANGE_PENDING.swap(false, Ordering::AcqRel)
}

pub fn dcbaa_write(slot: u8, physical: u64) {
    let ctrl = ctrl();
    if !ctrl.valid || slot == 0 || slot as u32 > ctrl.max_slots {
        return;
    }
    let virt = ctrl.hhdm + ctrl.dcbaa_phys + slot as u64 * 8;
    // SAFETY: DCBAA is a driver-owned DMA frame in the HHDM; slot bound checked.
    unsafe { core::ptr::write_volatile(virt as *mut u64, physical) };
}

pub fn ring_doorbell(slot: u8, target: u32) {
    let ctrl = ctrl();
    if !ctrl.valid || slot as u32 > ctrl.max_slots {
        return;
    }
    mmio_write32(ctrl.db + 4 * slot as u64, target);
}

fn pop_event_internal() -> Option<[u32; 4]> {
    if !RINGS_UP.load(Ordering::Acquire) {
        return None;
    }
    let ctrl = ctrl_mut();
    if !ctrl.valid {
        return None;
    }
    let offset = (ctrl.event_index as u64) * 16;
    let virt = ctrl.hhdm + ctrl.event_phys + offset;
    // SAFETY: event ring is a driver-owned DMA frame; index bounded.
    let control = unsafe { core::ptr::read_volatile((virt + 12) as *const u32) };
    if control & 1 != ctrl.event_cycle as u32 {
        return None;
    }
    // SAFETY: the event TRB is inside the mapped event ring frame.
    let event = unsafe {
        [
            core::ptr::read_volatile(virt as *const u32),
            core::ptr::read_volatile((virt + 4) as *const u32),
            core::ptr::read_volatile((virt + 8) as *const u32),
            control,
        ]
    };
    ctrl.event_index += 1;
    if ctrl.event_index as usize >= EVENT_TRBS {
        ctrl.event_index = 0;
        ctrl.event_cycle ^= 1;
    }
    let next = ctrl.event_phys + (ctrl.event_index as u64) * 16;
    mmio_write64(ctrl.rt + 0x38, next | ERDP_EHB);
    Some(event)
}

/// Pop one event TRB if its cycle bit is owned by software.
pub fn pop_event() -> Option<[u32; 4]> {
    pop_event_internal()
}

/// Post one command TRB and wait (bounded) for its Command Completion Event.
/// Non-command events seen while waiting are forwarded to `usb::on_async_event`.
pub fn command(cmd_type: u32, param: u64, slot: u8, extra: u32) -> Result<CommandResult, &'static str> {
    if !RINGS_UP.load(Ordering::Acquire) {
        return Err("rings-not-ready");
    }
    let ctrl = ctrl_mut();
    if !ctrl.valid {
        return Err("controller-not-ready");
    }
    if ctrl.cmd_index as usize >= RING_TRBS - 1 {
        let link_phys = ctrl.cmd_phys + (RING_TRBS as u64 - 1) * 16;
        let control = (6 << 10) | (1 << 1) | ctrl.cmd_cycle as u32;
        hhdm_write64(link_phys, 0, ctrl.cmd_phys);
        hhdm_write32(link_phys, 8, 0);
        hhdm_write32(link_phys, 12, control);
        ctrl.cmd_index = 0;
        ctrl.cmd_cycle ^= 1;
    }
    let trb_phys = ctrl.cmd_phys + ctrl.cmd_index as u64 * 16;
    let control = (cmd_type << 10) | extra | ((slot as u32) << 24) | ctrl.cmd_cycle as u32;
    hhdm_write64(trb_phys, 0, param);
    hhdm_write32(trb_phys, 8, 0);
    hhdm_write32(trb_phys, 12, control);
    ctrl.cmd_index += 1;
    let db = ctrl.db;
    mmio_write32(db, 0);

    let mut spins = 0u32;
    loop {
        while let Some(event) = pop_event_internal() {
            let event_type = (event[3] >> 10) & 0x3f;
            if event_type == 33 {
                let event_phys = event[0] as u64 | ((event[1] as u64) << 32);
                if event_phys == trb_phys {
                    return Ok(CommandResult {
                        code: ((event[2] >> 24) & 0xff) as u8,
                        slot: ((event[3] >> 24) & 0xff) as u8,
                    });
                }
            } else {
                super::on_async_event(event);
            }
        }
        spins += 1;
        if spins >= RESET_WAIT_SPINS {
            return Err("command-timeout");
        }
        core::hint::spin_loop();
    }
}

fn portsc_addr(port: u8) -> Option<u64> {
    let ctrl = ctrl();
    if !ctrl.valid || port == 0 || port as u32 > ctrl.ports {
        return None;
    }
    Some(ctrl.op + OP_PORTSC_BASE + 0x10 * (port as u64 - 1))
}

pub fn read_portsc(port: u8) -> u32 {
    match portsc_addr(port) {
        Some(address) => mmio_read32(address),
        None => 0,
    }
}

fn write_portsc(port: u8, value: u32) {
    if let Some(address) = portsc_addr(port) {
        mmio_write32(address, value);
    }
}

pub fn clear_port_changes(port: u8) {
    let portsc = read_portsc(port);
    let neutral = (portsc & PORTSC_PRESERVE_MASK) | PORTSC_PP;
    write_portsc(port, neutral | (portsc & PORTSC_CHANGE_BITS));
}

/// Reset a connected root port with bounded waits and leave its change bits
/// cleared. Returns the PORTSC value when the port is enabled.
pub fn port_reset(port: u8) -> Result<u32, &'static str> {
    if portsc_addr(port).is_none() {
        return Err("port-range");
    }
    let mut portsc = read_portsc(port);
    if portsc & PORTSC_CCS == 0 {
        return Err("port-disconnected");
    }
    if portsc & PORTSC_PP == 0 {
        write_portsc(port, (portsc & PORTSC_PRESERVE_MASK) | PORTSC_PP);
        let _ = wait_until(SHORT_WAIT_SPINS, || read_portsc(port) & PORTSC_PP != 0);
        portsc = read_portsc(port);
    }
    let neutral = (portsc & PORTSC_PRESERVE_MASK) | PORTSC_PP;
    write_portsc(port, neutral | PORTSC_PR);
    let mut spins = 0u32;
    loop {
        portsc = read_portsc(port);
        if portsc & PORTSC_PR == 0
            && (portsc & PORTSC_PED != 0 || portsc & PORTSC_CHANGE_BITS != 0 || portsc & PORTSC_CCS == 0)
        {
            break;
        }
        spins += 1;
        if spins >= RESET_WAIT_SPINS {
            return Err("port-reset-timeout");
        }
        core::hint::spin_loop();
    }
    if portsc & PORTSC_CCS == 0 {
        return Err("port-disconnected");
    }
    if portsc & PORTSC_PED == 0 {
        return Err("port-not-enabled");
    }
    write_portsc(
        port,
        (portsc & PORTSC_PRESERVE_MASK) | PORTSC_PP | (portsc & PORTSC_CHANGE_BITS),
    );
    let _ = wait_until(100_000, || true);
    let final_portsc = read_portsc(port);
    if final_portsc & PORTSC_CCS == 0 {
        return Err("port-disconnected");
    }
    Ok(final_portsc)
}

/// IRQ entry point: acknowledge EINT and IP, then wake the scheduler worker.
/// No allocation, lock or printing is permitted here.
pub fn handle_irq() {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    let op = OP_ATOMIC.load(Ordering::Relaxed);
    let iman_address = IMAN_ATOMIC.load(Ordering::Relaxed);
    if op == 0 || iman_address == 0 {
        return;
    }
    let status = mmio_read32(op + OP_USBSTS);
    if status & USBSTS_EINT != 0 {
        mmio_write32(op + OP_USBSTS, USBSTS_EINT);
    }
    let iman = mmio_read32(iman_address);
    if iman & IMAN_IP != 0 {
        mmio_write32(iman_address, iman | IMAN_IP);
    }
    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    crate::sched::note_irq_wake();
}

pub fn controller_register_snapshot() -> (u64, u64, u64) {
    let ctrl = ctrl();
    (ctrl.dcbaa_phys, ctrl.cmd_phys, ctrl.event_phys)
}

pub fn read_iman() -> u32 {
    if !is_ready() {
        return 0;
    }
    mmio_read32(IMAN_ATOMIC.load(Ordering::Relaxed))
}

pub fn read_usbsts() -> u32 {
    let op = OP_ATOMIC.load(Ordering::Relaxed);
    if op == 0 {
        return 0;
    }
    mmio_read32(op + OP_USBSTS)
}
