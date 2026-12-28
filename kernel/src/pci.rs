//! Milestone 3C: PCI enumeration through ACPI MCFG ECAM or legacy
//! 0xCF8/0xCFC, plus higher-half uncached NX BAR mapping for the bound
//! virtio-blk device.
//!
//! The MCFG table was already parsed as untrusted input by `acpi::parse_mcfg`.
//! This module treats every PCI header and capability byte as untrusted too:
//! capability pointers are bounded and loop-checked, BAR addresses are
//! validated, and every mapped page is verified through the active page walker.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::acpi::{Mcfg, McfgAllocation};
use crate::arch::x86_64::paging::{self, Permissions};
use crate::arch::x86_64::{inl, outl};
use crate::kprintln;

const CONFIG_ADDRESS: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

/// Higher-half MMIO window for PCI BAR mappings. One 16 MiB slot per BAR.
pub const PCI_MMIO_VIRT_BASE: u64 = 0xffff_ffff_c000_0000;
/// Separate higher-half MMIO window for virtio-net BARs so a system with both
/// virtio-blk and virtio-net never maps two physical BARs at one address.
#[allow(dead_code)]
pub const PCI_NET_MMIO_VIRT_BASE: u64 = 0xffff_ffff_e000_0000;
/// Separate higher-half MMIO window for NVMe BARs so an NVMe controller never
/// shares a virtual mapping with virtio-blk, virtio-net or the ECAM window.
pub const PCI_NVME_MMIO_VIRT_BASE: u64 = 0xffff_ffff_f000_0000;
/// Separate higher-half MMIO window for the AHCI ABAR (BAR5). Avoids the
/// heap (0xffff_ffff_b000_0000), PAT bench, PCI, ECAM, virtio-net and NVMe
/// windows.
pub const PCI_AHCI_MMIO_VIRT_BASE: u64 = 0xffff_ffff_b800_0000;
/// Separate higher-half MMIO window for the Intel e1000/e1000e BAR0.
pub const PCI_E1000_MMIO_VIRT_BASE: u64 = 0xffff_ffff_a400_0000;
pub const PCI_BAR_SLOT_BYTES: u64 = 0x0100_0000;

/// Higher-half window for the 256 MiB ECAM configuration space.
const PCI_ECAM_VIRT_BASE: u64 = 0xffff_ffff_d000_0000;

pub const MAX_DEVICES: usize = 64;

pub const VENDOR_RED_HAT: u16 = 0x1af4;
pub const DEVICE_VIRTIO_BLK_MODERN: u16 = 0x1042;
pub const DEVICE_VIRTIO_NET_MODERN: u16 = 0x1041;

#[derive(Clone, Copy)]
pub struct PciDevice {
    pub segment: u16,
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor: u16,
    pub device_id: u16,
    pub subsystem_vendor: u16,
    pub subsystem_device: u16,
    pub base_class: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub header_type: u8,
    pub bars: [u64; 6],
    pub bar_io: [bool; 6],
}

impl PciDevice {
    const EMPTY: Self = Self {
        segment: 0,
        bus: 0,
        device: 0,
        function: 0,
        vendor: 0,
        device_id: 0,
        subsystem_vendor: 0,
        subsystem_device: 0,
        base_class: 0,
        subclass: 0,
        prog_if: 0,
        header_type: 0,
        bars: [0; 6],
        bar_io: [false; 6],
    };

    pub fn is_modern_virtio_blk(&self) -> bool {
        self.vendor == VENDOR_RED_HAT && self.device_id == DEVICE_VIRTIO_BLK_MODERN
    }

    #[allow(dead_code)]
    pub fn is_modern_virtio_net(&self) -> bool {
        self.vendor == VENDOR_RED_HAT && self.device_id == DEVICE_VIRTIO_NET_MODERN
    }

    /// True for a USB xHCI host controller (class 0C/03/30).
    pub fn is_xhci(&self) -> bool {
        self.base_class == 0x0c && self.subclass == 0x03 && self.prog_if == 0x30
    }

    /// True for an NVMe controller (mass storage 01/08/02).
    pub fn is_nvme(&self) -> bool {
        self.base_class == 0x01 && self.subclass == 0x08 && self.prog_if == 0x02
    }

    /// True for an AHCI (SATA) controller (mass storage 01/06/01).
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "ahci-gate-test"))]
    pub fn is_ahci(&self) -> bool {
        self.base_class == 0x01 && self.subclass == 0x06 && self.prog_if == 0x01
    }

    /// True for an Intel e1000 or e1000e network controller (class 02/00/00).
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "e1000-gate-test"))]
    pub fn is_e1000(&self) -> bool {
        self.vendor == 0x8086
            && self.base_class == 0x02
            && self.subclass == 0x00
            && self.prog_if == 0x00
            && crate::e1000::is_supported(self.device_id)
    }
}

#[derive(Clone, Copy)]
enum Access {
    Legacy,
    Ecam {
        virt_base: u64,
        start_bus: u8,
        end_bus: u8,
    },
}

/// PCI configuration-space access backend.
#[derive(Clone, Copy)]
pub struct PciConfig {
    access: Access,
}

impl PciConfig {
    pub const fn legacy() -> Self {
        Self {
            access: Access::Legacy,
        }
    }

    /// Map the ECAM window from the first MCFG allocation for segment 0.
    ///
    /// The ECAM range is mapped as 2 MiB pages in a fixed higher-half window
    /// with uncached NX permissions. A non-2 MiB-aligned ECAM base is refused
    /// and the caller falls back to legacy config ports.
    pub fn from_mcfg(mcfg: &Mcfg, hhdm: u64) -> Result<Self, &'static str> {
        let mut selected: Option<McfgAllocation> = None;
        for index in 0..mcfg.allocation_count {
            let entry = mcfg.allocations[index];
            if entry.segment == 0 {
                selected = Some(entry);
                break;
            }
        }
        let Some(entry) = selected else {
            return Err("mcfg-no-segment-0");
        };
        if entry.base & 0x1f_ffff != 0 {
            return Err("ecam-window-unaligned");
        }
        let bus_count = (entry.end_bus as u64) - (entry.start_bus as u64) + 1;
        let span = bus_count
            .checked_shl(20)
            .ok_or("ecam-window-overflow")?;
        let pages = span.div_ceil(0x20_0000).max(1);
        let mapped_bytes = pages.checked_mul(0x20_0000).ok_or("ecam-window-overflow")?;
        if entry.base.checked_add(mapped_bytes).is_none() {
            return Err("ecam-window-overflow");
        }
        for page in 0..pages {
            let virt = PCI_ECAM_VIRT_BASE + page * 0x20_0000;
            let phys = entry.base + page * 0x20_0000;
            if !paging::map_active_2m(virt, phys, Permissions::io(), hhdm) {
                return Err("ecam-map-failed");
            }
        }
        let mapping = paging::probe(PCI_ECAM_VIRT_BASE, Some(hhdm));
        if !mapping.walked
            || !mapping.mapped
            || mapping.page_size != 0x20_0000
            || mapping.physical != entry.base
            || !mapping.writable
            || !mapping.pcd
            || !mapping.pwt
            || !mapping.no_execute
            || mapping.user
        {
            return Err("ecam-walk-failed");
        }
        kprintln!(
            "FORGEFRAME: m3c pci ecam map base=0x{:x} virt=0x{:x} bytes={} pages-2m={} segment={} bus-range={}..={} pcd=yes pwt=yes nx=yes user=no walker=verified",
            entry.base,
            PCI_ECAM_VIRT_BASE,
            mapped_bytes,
            pages,
            entry.segment,
            entry.start_bus,
            entry.end_bus
        );
        Ok(Self {
            access: Access::Ecam {
                virt_base: PCI_ECAM_VIRT_BASE,
                start_bus: entry.start_bus,
                end_bus: entry.end_bus,
            },
        })
    }

    pub fn source_name(&self) -> &'static str {
        match self.access {
            Access::Legacy => "legacy",
            Access::Ecam { .. } => "ecam",
        }
    }

    fn ecam_address(
        virt_base: u64,
        start_bus: u8,
        end_bus: u8,
        bus: u8,
        device: u8,
        function: u8,
        offset: u16,
    ) -> Option<u64> {
        if bus < start_bus || bus > end_bus || device >= 32 || function >= 8 || offset >= 4096 {
            return None;
        }
        let relative = ((bus - start_bus) as u64) << 20
            | (device as u64) << 15
            | (function as u64) << 12
            | offset as u64;
        Some(virt_base + relative)
    }

    pub fn read32(&self, bus: u8, device: u8, function: u8, offset: u16) -> u32 {
        if offset & 3 != 0 {
            return 0xffff_ffff;
        }
        if device >= 32 || function >= 8 || offset >= 4096 {
            return 0xffff_ffff;
        }
        match self.access {
            Access::Legacy => {
                let address = 0x8000_0000u32
                    | ((bus as u32) << 16)
                    | ((device as u32) << 11)
                    | ((function as u32) << 8)
                    | (offset as u32 & 0xfc);
                // SAFETY: legacy PCI config mechanism #1 on fixed ports.
                unsafe {
                    outl(CONFIG_ADDRESS, address);
                    inl(CONFIG_DATA)
                }
            }
            Access::Ecam {
                virt_base,
                start_bus,
                end_bus,
                ..
            } => {
                let Some(address) = Self::ecam_address(
                    virt_base, start_bus, end_bus, bus, device, function, offset,
                ) else {
                    return 0xffff_ffff;
                };
                // SAFETY: the ECAM window was mapped and walker-verified by
                // `from_mcfg`; `address` is a 4-byte aligned offset inside it.
                unsafe { core::ptr::read_volatile(address as *const u32) }
            }
        }
    }

    pub fn read16(&self, bus: u8, device: u8, function: u8, offset: u16) -> u16 {
        let aligned = offset & !3;
        let value = self.read32(bus, device, function, aligned);
        let shift = (offset & 3) * 8;
        (value >> shift) as u16
    }

    pub fn read8(&self, bus: u8, device: u8, function: u8, offset: u16) -> u8 {
        let aligned = offset & !3;
        let value = self.read32(bus, device, function, aligned);
        let shift = (offset & 3) * 8;
        (value >> shift) as u8
    }

    pub fn write32(&self, bus: u8, device: u8, function: u8, offset: u16, value: u32) -> bool {
        if offset & 3 != 0 || device >= 32 || function >= 8 || offset >= 4096 {
            return false;
        }
        match self.access {
            Access::Legacy => {
                let address = 0x8000_0000u32
                    | ((bus as u32) << 16)
                    | ((device as u32) << 11)
                    | ((function as u32) << 8)
                    | (offset as u32 & 0xfc);
                // SAFETY: legacy PCI config mechanism #1 on fixed ports.
                unsafe {
                    outl(CONFIG_ADDRESS, address);
                    outl(CONFIG_DATA, value);
                }
                true
            }
            Access::Ecam {
                virt_base,
                start_bus,
                end_bus,
                ..
            } => {
                let Some(address) = Self::ecam_address(
                    virt_base, start_bus, end_bus, bus, device, function, offset,
                ) else {
                    return false;
                };
                // SAFETY: same verified ECAM window as `read32`.
                unsafe { core::ptr::write_volatile(address as *mut u32, value) };
                true
            }
        }
    }

    pub fn write16(&self, bus: u8, device: u8, function: u8, offset: u16, value: u16) -> bool {
        let aligned = offset & !3;
        let shift = (offset & 3) * 8;
        let mask = 0xffffu32 << shift;
        let old = self.read32(bus, device, function, aligned);
        let merged = (old & !mask) | ((value as u32) << shift);
        self.write32(bus, device, function, aligned, merged)
    }
}

fn read_bars(
    config: &PciConfig,
    bus: u8,
    device: u8,
    function: u8,
) -> ([u64; 6], [bool; 6]) {
    let mut bars = [0u64; 6];
    let mut io = [false; 6];
    let mut index = 0usize;
    while index < 6 {
        let raw = config.read32(bus, device, function, (0x10 + index * 4) as u16);
        if raw == 0 || raw == 0xffff_ffff {
            index += 1;
            continue;
        }
        if raw & 1 != 0 {
            bars[index] = (raw & !0x3) as u64;
            io[index] = true;
            index += 1;
            continue;
        }
        let kind = (raw >> 1) & 3;
        let low = (raw & !0xf) as u64;
        if kind == 2 && index + 1 < 6 {
            let high = config.read32(
                bus,
                device,
                function,
                (0x10 + (index + 1) * 4) as u16,
            ) as u64;
            bars[index] = low | (high << 32);
            io[index] = false;
            bars[index + 1] = 0;
            io[index + 1] = false;
            index += 2;
        } else {
            bars[index] = low;
            io[index] = false;
            index += 1;
        }
    }
    (bars, io)
}

static DEVICE_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_SOURCE_ECAM: AtomicU64 = AtomicU64::new(0);
static mut DEVICE_CACHE: [PciDevice; MAX_DEVICES] = [PciDevice::EMPTY; MAX_DEVICES];
static mut DEVICE_CACHE_COUNT: usize = 0;
static mut ACTIVE_CONFIG: PciConfig = PciConfig::legacy();

/// First xHCI controller found by the most recent PCI enumeration.
pub fn find_xhci() -> Option<PciDevice> {
    // SAFETY: single core; the cache is written once during PCI enumeration at
    // boot with interrupts disabled and only read afterwards.
    unsafe {
        let count = *core::ptr::addr_of!(DEVICE_CACHE_COUNT);
        let devices = &*core::ptr::addr_of!(DEVICE_CACHE);
        for index in 0..count.min(MAX_DEVICES) {
            if devices[index].is_xhci() {
                return Some(devices[index]);
            }
        }
    }
    None
}

/// Configuration-space backend used by the most recent PCI enumeration.
pub fn active_config() -> PciConfig {
    // SAFETY: written once at boot before interrupts are enabled.
    unsafe { *core::ptr::addr_of!(ACTIVE_CONFIG) }
}

pub fn device_count() -> usize {
    DEVICE_COUNT.load(Ordering::Relaxed) as usize
}

pub fn source_name() -> &'static str {
    if LAST_SOURCE_ECAM.load(Ordering::Relaxed) != 0 {
        "ecam"
    } else {
        "legacy"
    }
}

/// Enumerate PCI devices, log one record per device, and bind the modern
/// virtio-blk driver when a matching device is present.
///
/// Enumeration never faults on an absent or unexpected device. A failed driver
/// probe is logged as a device reason and leaves the device unbound.
pub fn enumerate(hhdm: u64) {
    let config: PciConfig = match crate::acpi::mcfg() {
        Some(mcfg) => match PciConfig::from_mcfg(&mcfg, hhdm) {
            Ok(config) => config,
            Err(reason) => {
                kprintln!(
                    "FORGEFRAME: m3c pci ecam-unavailable reason={} action=legacy-fallback",
                    reason
                );
                PciConfig::legacy()
            }
        },
        None => PciConfig::legacy(),
    };
    let source = config.source_name();
    LAST_SOURCE_ECAM.store(if source == "ecam" { 1 } else { 0 }, Ordering::Relaxed);
    kprintln!(
        "FORGEFRAME: m3c pci enumerate source={} bus-scan=0..255",
        source
    );

    let mut devices = [PciDevice::EMPTY; MAX_DEVICES];
    let mut count = 0usize;
    let mut skipped = 0usize;
    for bus in 0..=255u16 {
        let bus = bus as u8;
        for device in 0..32u8 {
            let id = config.read32(bus, device, 0, 0);
            if id == 0xffff_ffff {
                continue;
            }
            let header = config.read8(bus, device, 0, 0x0e);
            let functions = if header & 0x80 != 0 { 8u8 } else { 1u8 };
            for function in 0..functions {
                let id = config.read32(bus, device, function, 0);
                let vendor = (id & 0xffff) as u16;
                if vendor == 0xffff {
                    continue;
                }
                let device_id = (id >> 16) as u16;
                let subsystem_word = config.read32(bus, device, function, 0x2c);
                let subsystem_vendor = (subsystem_word & 0xffff) as u16;
                let subsystem_device = (subsystem_word >> 16) as u16;
                let class_word = config.read32(bus, device, function, 0x08);
                let base_class = (class_word >> 24) as u8;
                let subclass = (class_word >> 16) as u8;
                let prog_if = (class_word >> 8) as u8;
                let header_type = config.read8(bus, device, function, 0x0e);
                let (bars, bar_io) = read_bars(&config, bus, device, function);
                if count >= MAX_DEVICES {
                    skipped += 1;
                    continue;
                }
                devices[count] = PciDevice {
                    segment: 0,
                    bus,
                    device,
                    function,
                    vendor,
                    device_id,
                    subsystem_vendor,
                    subsystem_device,
                    base_class,
                    subclass,
                    prog_if,
                    header_type,
                    bars,
                    bar_io,
                };
                count += 1;
            }
        }
    }
    // SAFETY: single core, boot with interrupts disabled; drivers only read the
    // cache after this point.
    unsafe {
        let cache = &mut *core::ptr::addr_of_mut!(DEVICE_CACHE);
        let mut cache_index = 0usize;
        while cache_index < count {
            cache[cache_index] = devices[cache_index];
            cache_index += 1;
        }
        *core::ptr::addr_of_mut!(DEVICE_CACHE_COUNT) = count;
        *core::ptr::addr_of_mut!(ACTIVE_CONFIG) = config;
    }
    if skipped != 0 {
        kprintln!(
            "FORGEFRAME: m3c pci device-table-full skipped={} capacity={}",
            skipped,
            MAX_DEVICES
        );
    }

    // Mutability depends on which drivers this feature configuration compiles.
    #[allow(unused_mut)]
    let mut bound_virtio = false;
    #[allow(unused_mut)]
    let mut saw_virtio_blk = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test"))]
    #[allow(unused_mut)]
    let mut bound_net = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test"))]
    #[allow(unused_mut)]
    let mut saw_virtio_net = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test"))]
    #[allow(unused_mut)]
    let mut bound_nvme = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test"))]
    #[allow(unused_mut)]
    let mut saw_nvme = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "ahci-gate-test"))]
    #[allow(unused_mut)]
    let mut bound_ahci = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "ahci-gate-test"))]
    #[allow(unused_mut)]
    let mut saw_ahci = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "e1000-gate-test"))]
    #[allow(unused_mut)]
    let mut bound_e1000 = false;
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "e1000-gate-test"))]
    #[allow(unused_mut)]
    let mut saw_e1000 = false;
    for index in 0..count {
        let device = devices[index];
        #[allow(unused_mut)]
        let mut state = "unbound";
        #[allow(unused_mut)]
        let mut driver = "none";
        #[allow(unused_mut)]
        let mut reason: &'static str = "no-driver";
        #[allow(unused_mut)]
        let mut handled = false;
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test"))]
        if device.is_modern_virtio_net() {
            handled = true;
            saw_virtio_net = true;
            if bound_net {
                reason = "multiple-devices-unsupported";
            } else {
                match crate::virtio_net::probe(&device, &config, hhdm) {
                    Ok(()) => {
                        bound_net = true;
                        state = "bound";
                        driver = "virtio-net";
                        reason = "ok";
                    }
                    Err(probe_reason) => {
                        state = "failed";
                        reason = probe_reason;
                    }
                }
            }
        }
        let _ = handled;
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test"))]
        if !handled && device.is_modern_virtio_blk() {
            saw_virtio_blk = true;
            if bound_virtio {
                reason = "multiple-devices-unsupported";
            } else {
                match crate::virtio_blk::probe(&device, &config, hhdm) {
                    Ok(()) => {
                        bound_virtio = true;
                        crate::block::note_virtio_blk_bound();
                        state = "bound";
                        driver = "virtio-blk";
                        reason = "ok";
                    }
                    Err(probe_reason) => {
                        state = "failed";
                        reason = probe_reason;
                    }
                }
            }
        }
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test"))]
        if !handled && device.is_nvme() {
            saw_nvme = true;
            if bound_nvme {
                reason = "multiple-devices-unsupported";
            } else {
                match crate::nvme::probe(&device, &config, hhdm) {
                    Ok(()) => {
                        bound_nvme = true;
                        crate::block::note_nvme_bound();
                        state = "bound";
                        driver = "nvme";
                        reason = "ok";
                    }
                    Err(probe_reason) => {
                        state = "failed";
                        reason = probe_reason;
                    }
                }
            }
        }
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "ahci-gate-test"))]
        if !handled && device.is_ahci() {
            saw_ahci = true;
            if bound_ahci {
                reason = "multiple-devices-unsupported";
            } else {
                match crate::ahci::probe(&device, &config, hhdm) {
                    Ok(()) => {
                        bound_ahci = true;
                        crate::block::note_ahci_bound();
                        state = "bound";
                        driver = "ahci";
                        reason = "ok";
                    }
                    Err(probe_reason) => {
                        state = "failed";
                        reason = probe_reason;
                    }
                }
            }
        }
        #[cfg(any(not(feature = "qemu-test-exit"), feature = "e1000-gate-test"))]
        if !handled && device.is_e1000() {
            saw_e1000 = true;
            if bound_e1000 {
                reason = "multiple-devices-unsupported";
            } else {
                match crate::e1000::probe(&device, &config, hhdm) {
                    Ok(()) => {
                        bound_e1000 = true;
                        state = "bound";
                        driver = "e1000";
                        reason = "ok";
                    }
                    Err(probe_reason) => {
                        state = "failed";
                        reason = probe_reason;
                    }
                }
            }
        }
        kprintln!(
            "FORGEFRAME: m3c pci device address={:04x}:{:02x}:{:02x}.{} vendor=0x{:04x} device=0x{:04x} subsystem=0x{:04x}:0x{:04x} class=0x{:02x} subclass=0x{:02x} prog-if=0x{:02x} header=0x{:02x} state={} driver={} reason={}",
            device.segment,
            device.bus,
            device.device,
            device.function,
            device.vendor,
            device.device_id,
            device.subsystem_vendor,
            device.subsystem_device,
            device.base_class,
            device.subclass,
            device.prog_if,
            device.header_type,
            state,
            driver,
            reason
        );
    }
    DEVICE_COUNT.store(count as u64, Ordering::Relaxed);
    if !bound_virtio && saw_virtio_blk {
        kprintln!(
            "FORGEFRAME: m3c virtio-blk probe-failed driver=none source={}",
            source
        );
    } else if !bound_virtio {
        kprintln!(
            "FORGEFRAME: m3c virtio-blk absent reason=no-device driver=none-first-probe source={}",
            source
        );
    }
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3c-gate-test", feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test"))]
    {
        let _ = saw_nvme;
        if !bound_nvme && saw_nvme {
            kprintln!("FORGEFRAME: nvme probe-failed driver=none source={}", source);
        } else if !bound_nvme {
            kprintln!(
                "FORGEFRAME: nvme absent reason=no-device driver=none-first-probe source={}",
                source
            );
        }
    }
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "ahci-gate-test"))]
    {
        let _ = saw_ahci;
        if !bound_ahci && saw_ahci {
            kprintln!("FORGEFRAME: ahci probe-failed driver=none source={}", source);
        } else if !bound_ahci {
            kprintln!(
                "FORGEFRAME: ahci absent reason=no-device driver=none-first-probe source={}",
                source
            );
        }
    }
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "e1000-gate-test"))]
    {
        let _ = saw_e1000;
        if !bound_e1000 && saw_e1000 {
            kprintln!("FORGEFRAME: e1000 probe-failed driver=none source={}", source);
        } else if !bound_e1000 {
            kprintln!(
                "FORGEFRAME: e1000 absent reason=no-device driver=none-first-probe source={}",
                source
            );
        }
    }
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m5b-gate-test", feature = "m5b2-gate-test"))]
    {
        let _ = saw_virtio_net;
        if !bound_net && saw_virtio_net {
            kprintln!(
                "FORGEFRAME: m5b virtio-net probe-failed driver=none source={}",
                source
            );
        } else if !bound_net {
            kprintln!(
                "FORGEFRAME: m5b virtio-net absent reason=no-device driver=none-first-probe source={}",
                source
            );
        }
    }
}
