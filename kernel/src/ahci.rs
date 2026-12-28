//! AHCI (SATA) driver for PCI class 01/06/01 behind the block layer.
//!
//! The driver takes ownership from firmware through the BIOS/OS handoff
//! register when the HBA offers it, resets the HBA, resets the selected port
//! with COMRESET, and brings one port online with a 32-entry command list,
//! one receive FIS frame, one command table and one 4 KiB data frame. It
//! identifies the attached ATA disk (LBA48, 512-byte sectors), then issues
//! bounded synchronous IDENTIFY DEVICE, READ DMA EXT, WRITE DMA EXT and
//! FLUSH CACHE EXT commands. Completions are accepted through PCI MSI on the
//! shared disk vector, then the legacy INTx line through the IOAPIC, then
//! polling (`forgeframe.blk=poll` forces the polling fallback).
//!
//! The device is untrusted: port status, signature, task file, interrupt
//! status, PRD byte count, D2H FIS type/status/error and the Identify Device
//! data are all checked with fixed rules before use. Every timeout or
//! protocol violation marks the driver faulted and refuses further requests
//! until teardown stops the engine and frees every owned frame.

#![allow(dead_code)]

use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "ahci-gate-test")]
use core::sync::atomic::AtomicBool;

use crate::arch::x86_64::paging::Permissions;
use crate::arch::x86_64::{cpu, idt, paging};
use crate::ioapic;
use crate::kprintln;
use crate::memory::frames;
use crate::pci::{PciConfig, PciDevice, PCI_AHCI_MMIO_VIRT_BASE};
use crate::virtio_blk::BlkError;

const MAX_PORTS: u32 = 32;
const PORT_BASE: u64 = 0x100;
const PORT_STRIDE: u64 = 0x80;
const OWNED_FRAMES: usize = 4;
const FRAME_CMD_LIST: usize = 0;
const FRAME_FIS: usize = 1;
const FRAME_CMD_TABLE: usize = 2;
const FRAME_DATA: usize = 3;
const SECTOR_BYTES: usize = 512;
pub const MAX_REQUEST_BYTES: usize = 4096;
const PAGE_BYTES: u64 = 4096;
const POLL_LIMIT: u32 = 5_000_000;
const RESET_LIMIT: u32 = 10_000_000;
const HBA_RESET_LIMIT: u32 = 10_000_000;
const HANDOFF_LIMIT: u32 = 5_000_000;
const COMRESET_HOLD_SPINS: u32 = 50_000;
const TEST_POLL_LIMIT: u32 = 4096;

const REG_CAP: u64 = 0x00;
const REG_GHC: u64 = 0x04;
const REG_IS: u64 = 0x08;
const REG_PI: u64 = 0x0c;
const REG_VS: u64 = 0x10;
const REG_CAP2: u64 = 0x24;
const REG_BOHC: u64 = 0x28;

const CAP_NP_MASK: u32 = 0x1f;
const CAP_NCS_SHIFT: u32 = 8;
const CAP_NCS_MASK: u32 = 0x1f;
const CAP_SSS: u32 = 1 << 27;
const CAP_S64A: u32 = 1 << 31;

const GHC_HR: u32 = 1 << 0;
const GHC_IE: u32 = 1 << 1;
const GHC_AE: u32 = 1 << 31;

const CAP2_BOH: u32 = 1 << 0;
const BOHC_BOS: u32 = 1 << 0;
const BOHC_OOS: u32 = 1 << 1;
const BOHC_BB: u32 = 1 << 4;

const PX_CLB: u64 = 0x00;
const PX_CLBU: u64 = 0x04;
const PX_FB: u64 = 0x08;
const PX_FBU: u64 = 0x0c;
const PX_IS: u64 = 0x10;
const PX_IE: u64 = 0x14;
const PX_CMD: u64 = 0x18;
const PX_TFD: u64 = 0x20;
const PX_SIG: u64 = 0x24;
const PX_SSTS: u64 = 0x28;
const PX_SCTL: u64 = 0x2c;
const PX_SERR: u64 = 0x30;
const PX_SACT: u64 = 0x34;
const PX_CI: u64 = 0x38;

const CMD_ST: u32 = 1 << 0;
const CMD_SUD: u32 = 1 << 1;
const CMD_POD: u32 = 1 << 2;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;

const IS_DHRS: u32 = 1 << 0;
const IS_PSS: u32 = 1 << 1;
const IS_TFES: u32 = 1 << 30;

const TFD_ERR: u32 = 1 << 0;
const TFD_DRQ: u32 = 1 << 3;
const TFD_DF: u32 = 1 << 5;
const TFD_BSY: u32 = 1 << 7;

const SSTS_DET_MASK: u32 = 0x0f;
const SSTS_DET_PRESENT: u32 = 0x03;
const SSTS_IPM_MASK: u32 = 0x0f00;
const SSTS_IPM_ACTIVE: u32 = 0x0100;

const SCTL_DET_COMRESET: u32 = 0x01;

const SIG_ATA_DISK: u32 = 0x0000_0101;

const FIS_H2D: u8 = 0x27;
const FIS_D2H: u8 = 0x34;
const FIS_H2D_BYTES: usize = 20;

const ATA_IDENTIFY_DEVICE: u8 = 0xec;
const ATA_READ_DMA_EXT: u8 = 0x25;
const ATA_WRITE_DMA_EXT: u8 = 0x35;
const ATA_FLUSH_CACHE_EXT: u8 = 0xea;

const PCI_CAP_MSI: u8 = 0x05;
const PCI_COMMAND_INTERRUPT_DISABLE: u16 = 1 << 10;
const MSI_CTRL_ENABLE: u16 = 1 << 0;
const MSI_CTRL_MME_MASK: u16 = 0x0070;
const MSI_CTRL_64BIT: u16 = 1 << 7;
const MSI_ADDR_BASE: u32 = 0xfee0_0000;

const CMD_LIST_ENTRIES: usize = 32;
const CMD_HDR_BYTES: usize = 32;
const CMD_TABLE_OFFSET: usize = 0x80;
const FIS_OFFSET_D2H: usize = 0x40;
const D2H_FIS_BYTES: usize = 20;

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

struct AhciState {
    probed: bool,
    initialized: bool,
    initializing: bool,
    faulted: bool,
    bus: u8,
    device: u8,
    function: u8,
    config: PciConfig,
    abar_virt: u64,
    abar_pages: u64,
    version: u32,
    cap: u32,
    pi: u32,
    port: u8,
    msi_cap: Option<MsiCap>,
    irq_line: u8,
    irq_pin: u8,
    irq_mode: IrqMode,
    handoff: &'static str,
    capacity: u64,
    serial: [u8; 20],
    serial_len: usize,
    frames: [u64; OWNED_FRAMES],
    owned_count: usize,
}

impl AhciState {
    const fn new() -> Self {
        Self {
            probed: false,
            initialized: false,
            initializing: false,
            faulted: false,
            bus: 0,
            device: 0,
            function: 0,
            config: PciConfig::legacy(),
            abar_virt: 0,
            abar_pages: 0,
            version: 0,
            cap: 0,
            pi: 0,
            port: 0xff,
            msi_cap: None,
            irq_line: 0xff,
            irq_pin: 0,
            irq_mode: IrqMode::Polled,
            handoff: "none",
            capacity: 0,
            serial: [0u8; 20],
            serial_len: 0,
            frames: [0; OWNED_FRAMES],
            owned_count: 0,
        }
    }
}

static mut STATE: AhciState = AhciState::new();
const PROBE_ABSENT: u64 = 0;
const PROBE_BOUND: u64 = 1;
const PROBE_FAILED: u64 = 2;
static PROBE_STATE: AtomicU64 = AtomicU64::new(PROBE_ABSENT);
static mut PROBE_REASON: &'static str = "no-device";
static IRQ_GENERATION: AtomicU64 = AtomicU64::new(0);
static IRQ_DELIVERED: AtomicU64 = AtomicU64::new(0);
static POLLED_OPS: AtomicU64 = AtomicU64::new(0);
static COMPLETED_REQUESTS: AtomicU64 = AtomicU64::new(0);
static COMPLETED_SECTORS: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "ahci-gate-test")]
static TEST_TIMEOUT_NEXT: AtomicBool = AtomicBool::new(false);

/// Gate-only fault injection: the next command is not issued to the HBA and
/// uses a short poll limit, so the bounded timeout and fail-closed path run
/// for real against the hardware.
#[cfg(feature = "ahci-gate-test")]
pub fn test_timeout_next_command() {
    TEST_TIMEOUT_NEXT.store(true, Ordering::SeqCst);
}

fn state_mut() -> &'static mut AhciState {
    // SAFETY: single core; probe runs before interrupts, requests/teardown run
    // in syscall, gate or boot context with IF=0.
    unsafe { &mut *core::ptr::addr_of_mut!(STATE) }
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

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

fn mmio_read32(address: u64) -> u32 {
    // SAFETY: address is inside a mapped, walker-verified uncached MMIO page.
    unsafe { core::ptr::read_volatile(address as *const u32) }
}

fn mmio_write32(address: u64, value: u32) {
    // SAFETY: as mmio_read32.
    unsafe { core::ptr::write_volatile(address as *mut u32, value) }
}

fn map_and_verify(virt: u64, phys: u64, hhdm: u64) -> bool {
    if !paging::map_active_4k(virt, phys, Permissions::io(), hhdm) {
        return false;
    }
    let mapping = paging::probe(virt, Some(hhdm));
    mapping.walked
        && mapping.mapped
        && mapping.physical == phys
        && mapping.writable
        && mapping.no_execute
        && mapping.uncached
        && mapping.pcd
        && mapping.pwt
        && !mapping.user
}

fn log_mmio(device: &PciDevice, phys_start: u64, virt_start: u64, pages: u64) {
    kprintln!(
        "FORGEFRAME: ahci mmio address={:04x}:{:02x}:{:02x}.{} bar=5 phys=0x{:x} virt=0x{:x} pages={} pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes",
        0u16,
        device.bus,
        device.device,
        device.function,
        phys_start,
        virt_start,
        pages
    );
}

fn abar_register_pages(cap: u32) -> u64 {
    let ports = (cap & CAP_NP_MASK) + 1;
    let bytes = PORT_BASE + ports as u64 * PORT_STRIDE;
    bytes.div_ceil(PAGE_BYTES).clamp(1, 2)
}

/// Probe the AHCI function: validate BAR5 (ABAR), parse the MSI capability,
/// map the register pages uncached/NX and verify each through the walker, then
/// enable PCI memory space and bus mastering. No DMA frame is allocated and no
/// HBA register is changed here.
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
    if device.header_type & 0x7f != 0 {
        return Err("unsupported-header-type");
    }
    let abar = device.bars[5];
    if device.bar_io[5] || abar == 0 || abar & 0xfff != 0 {
        return Err("bad-bar5");
    }
    if abar.checked_add(2 * PAGE_BYTES).is_none() {
        return Err("bad-bar5-range");
    }

    let mut msi: Option<MsiCap> = None;
    let status = config.read16(device.bus, device.device, device.function, 0x06);
    if status & 0x10 != 0 {
        let mut pointer = config.read8(device.bus, device.device, device.function, 0x34) as u16;
        let mut seen = 0u32;
        while pointer != 0 {
            seen += 1;
            if seen > 48 {
                return Err("capability-loop");
            }
            if pointer < 0x40 || pointer > 0xf0 || pointer & 3 != 0 {
                return Err("bad-capability-pointer");
            }
            let id = config.read8(device.bus, device.device, device.function, pointer);
            let next = config.read8(device.bus, device.device, device.function, pointer + 1);
            if id == PCI_CAP_MSI {
                if msi.is_some() {
                    return Err("duplicate-msi-capability");
                }
                let control = config.read16(device.bus, device.device, device.function, pointer + 2);
                let is_64bit = control & MSI_CTRL_64BIT != 0;
                // Message data is at cap+0xC for a 64-bit capability (after
                // control, address low and address high) and cap+0x8 otherwise.
                let data_offset = pointer + if is_64bit { 12 } else { 8 };
                if data_offset + 2 > 0x100 {
                    return Err("bad-msi-capability");
                }
                msi = Some(MsiCap {
                    offset: pointer,
                    data_offset,
                    is_64bit,
                });
            }
            pointer = (next & !3) as u16;
        }
    }

    let abar_virt = PCI_AHCI_MMIO_VIRT_BASE;
    if !map_and_verify(abar_virt, abar, hhdm) {
        return Err("mmio-map-failed");
    }
    let cap = mmio_read32(abar_virt + REG_CAP);
    let pages = abar_register_pages(cap);
    let mut page = 1u64;
    while page < pages {
        if !map_and_verify(abar_virt + page * PAGE_BYTES, abar + page * PAGE_BYTES, hhdm) {
            return Err("mmio-map-failed");
        }
        page += 1;
    }
    log_mmio(device, abar, abar_virt, pages);

    let command = config.read16(device.bus, device.device, device.function, 0x04);
    if !config.write16(
        device.bus,
        device.device,
        device.function,
        0x04,
        command | 0x0006,
    ) {
        return Err("pci-config-write-failed");
    }
    let readback = config.read16(device.bus, device.device, device.function, 0x04);
    if readback & 0x0006 != 0x0006 {
        return Err("pci-command-failed");
    }
    kprintln!(
        "FORGEFRAME: ahci pci command address={:04x}:{:02x}:{:02x}.{} memory=yes bus-master=yes readback=yes",
        0u16,
        device.bus,
        device.device,
        device.function
    );

    let state = state_mut();
    *state = AhciState::new();
    state.probed = true;
    state.bus = device.bus;
    state.device = device.device;
    state.function = device.function;
    state.config = *config;
    state.abar_virt = abar_virt;
    state.abar_pages = pages;
    state.msi_cap = msi;
    state.irq_line = config.read8(device.bus, device.device, device.function, 0x3c);
    state.irq_pin = config.read8(device.bus, device.device, device.function, 0x3d);
    Ok(())
}

fn port_base(state: &AhciState, port: u8) -> u64 {
    state.abar_virt + PORT_BASE + port as u64 * PORT_STRIDE
}

fn reset_hba(state: &AhciState) -> bool {
    let ghc = mmio_read32(state.abar_virt + REG_GHC);
    mmio_write32(state.abar_virt + REG_GHC, ghc | GHC_HR);
    let mut spins = 0u32;
    loop {
        if mmio_read32(state.abar_virt + REG_GHC) & GHC_HR == 0 {
            break;
        }
        spins += 1;
        if spins >= HBA_RESET_LIMIT {
            return false;
        }
        core::hint::spin_loop();
    }
    mmio_write32(state.abar_virt + REG_GHC, GHC_AE);
    mmio_read32(state.abar_virt + REG_GHC) & GHC_AE != 0
}

/// Stop the port command engine and FIS receive engine with a bounded wait.
/// Returns (command-list-stopped, fis-receive-stopped).
fn stop_engine(state: &AhciState) -> (bool, bool) {
    if state.port == 0xff {
        return (true, true);
    }
    let port = port_base(state, state.port);
    let cmd = mmio_read32(port + PX_CMD);
    mmio_write32(port + PX_CMD, cmd & !(CMD_ST | CMD_FRE));
    let mut spins = 0u32;
    let mut cr_clear;
    let mut fr_clear;
    loop {
        let now = mmio_read32(port + PX_CMD);
        cr_clear = now & CMD_CR == 0;
        fr_clear = now & CMD_FR == 0;
        if cr_clear && fr_clear {
            break;
        }
        spins += 1;
        if spins >= RESET_LIMIT {
            break;
        }
        core::hint::spin_loop();
    }
    (cr_clear, fr_clear)
}

fn own_frame(state: &mut AhciState, hhdm: u64) -> Result<u64, &'static str> {
    if state.owned_count >= OWNED_FRAMES {
        return Err("dma-frame-list-full");
    }
    let Some(physical) = frames::alloc_frame() else {
        return Err("out-of-dma-frames");
    };
    state.frames[state.owned_count] = physical;
    state.owned_count += 1;
    // SAFETY: the frame was just allocated to this driver, is in the direct
    // map and no other reference exists. Zeroing keeps structures deterministic.
    unsafe {
        core::ptr::write_bytes((hhdm + physical) as *mut u8, 0, PAGE_BYTES as usize);
    }
    Ok(physical)
}

fn release_frames(state: &mut AhciState) -> bool {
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

fn disable_irq(state: &mut AhciState) {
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
    if state.abar_virt != 0 {
        let ghc = mmio_read32(state.abar_virt + REG_GHC);
        mmio_write32(state.abar_virt + REG_GHC, ghc & !GHC_IE);
    }
    state.irq_mode = IrqMode::Polled;
}

fn try_enable_msi(state: &mut AhciState) -> Result<(), &'static str> {
    let Some(cap) = state.msi_cap else {
        return Err("no-msi-capability");
    };
    let bus = state.bus;
    let device = state.device;
    let function = state.function;
    let apic_id = cpu::initial_apic_id();
    let address = MSI_ADDR_BASE | ((apic_id as u32) << 12);
    if !state.config.write32(bus, device, function, cap.offset + 4, address) {
        return Err("msi-address-write");
    }
    if cap.is_64bit {
        if !state.config.write32(bus, device, function, cap.offset + 8, 0) {
            return Err("msi-address-write");
        }
    }
    let data = idt::DISK_VECTOR as u16;
    if !state.config.write16(bus, device, function, cap.data_offset, data) {
        return Err("msi-data-write");
    }
    let control = state.config.read16(bus, device, function, cap.offset + 2);
    let wanted = (control & !MSI_CTRL_MME_MASK) | MSI_CTRL_ENABLE;
    if !state.config.write16(bus, device, function, cap.offset + 2, wanted) {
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
    let ghc = mmio_read32(state.abar_virt + REG_GHC);
    mmio_write32(state.abar_virt + REG_GHC, ghc | GHC_IE);
    state.irq_mode = IrqMode::Msi;
    Ok(())
}

fn try_enable_intx(state: &mut AhciState) -> Result<(), &'static str> {
    if state.irq_pin == 0 || state.irq_pin > 4 || state.irq_line == 0xff {
        return Err("no-pci-interrupt-line");
    }
    if !ioapic::program_irq(state.irq_line, idt::DISK_VECTOR as u8) {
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
    let ghc = mmio_read32(state.abar_virt + REG_GHC);
    mmio_write32(state.abar_virt + REG_GHC, ghc | GHC_IE);
    state.irq_mode = IrqMode::Intx;
    Ok(())
}

/// Interrupt handler for the shared disk vector. Runs with IF=0 in interrupt
/// context: no allocation, lock or printing. It acknowledges the HBA port and
/// global interrupt status, then advances the completion generation so the
/// scheduler wakes a blocked disk waiter.
pub fn handle_irq() {
    // SAFETY: single core; fields are written during init/teardown with
    // interrupts disabled and read here.
    let state = unsafe { &*core::ptr::addr_of!(STATE) };
    if !state.initialized || state.irq_mode == IrqMode::Polled || state.port == 0xff {
        return;
    }
    let port = port_base(state, state.port);
    let port_is = mmio_read32(port + PX_IS);
    if port_is != 0 {
        mmio_write32(port + PX_IS, port_is);
    }
    let global_is = mmio_read32(state.abar_virt + REG_IS);
    if global_is != 0 {
        mmio_write32(state.abar_virt + REG_IS, global_is);
    }
    IRQ_DELIVERED.fetch_add(1, Ordering::Relaxed);
    IRQ_GENERATION.fetch_add(1, Ordering::SeqCst);
}

pub fn irq_generation() -> u64 {
    IRQ_GENERATION.load(Ordering::SeqCst)
}

/// Number of DMA frames currently owned by the driver.
pub fn owned_frame_count() -> u64 {
    state_mut().owned_count as u64
}

pub fn irq_count() -> u64 {
    IRQ_DELIVERED.load(Ordering::Relaxed)
}

pub fn completion_name() -> &'static str {
    state_mut().irq_mode.name()
}

pub fn polled_mode() -> bool {
    state_mut().irq_mode == IrqMode::Polled
}

pub fn is_initialized() -> bool {
    let state = state_mut();
    state.initialized && !state.faulted
}

pub fn capacity_sectors() -> u64 {
    state_mut().capacity
}

/// Identify Device serial number, trimmed and validated as printable ASCII
/// during init. An invalid serial is reported as an empty string so it can
/// never match a boot option or inject log bytes.
pub fn serial() -> &'static str {
    // SAFETY: single core; the serial fields are written once during init and
    // only read after that. The bytes are printable ASCII.
    let state = unsafe { &*core::ptr::addr_of!(STATE) };
    core::str::from_utf8(&state.serial[..state.serial_len]).unwrap_or("")
}

pub fn port_number() -> u8 {
    state_mut().port
}

/// Mark the driver faulted and log once. No further request is accepted until
/// teardown stops the port engine and releases its frames.
fn mark_faulted(state: &mut AhciState, reason: &'static str) {
    if !state.faulted {
        state.faulted = true;
        kprintln!(
            "FORGEFRAME: ahci fault reason={} action=refuse-until-reset",
            reason
        );
    }
}

/// BIOS/OS handoff decision from the CAP2 and BOHC registers. Kept separate so
/// the handoff fixtures test the exact code the probe path uses.
pub fn handoff_action(cap2: u32, bohc: u32) -> &'static str {
    if cap2 & CAP2_BOH == 0 || bohc == u32::MAX {
        return "unsupported";
    }
    if bohc & BOHC_BOS == 0 {
        if bohc & BOHC_OOS != 0 {
            "already-owned"
        } else {
            "not-owned"
        }
    } else {
        "request"
    }
}

fn bios_handoff(state: &AhciState) -> &'static str {
    let cap2 = mmio_read32(state.abar_virt + REG_CAP2);
    let bohc = mmio_read32(state.abar_virt + REG_BOHC);
    match handoff_action(cap2, bohc) {
        "request" => {
            mmio_write32(state.abar_virt + REG_BOHC, bohc | BOHC_OOS);
            let mut spins = 0u32;
            loop {
                let now = mmio_read32(state.abar_virt + REG_BOHC);
                if now & (BOHC_BOS | BOHC_BB) == 0 {
                    return "complete";
                }
                spins += 1;
                if spins >= HANDOFF_LIMIT {
                    return "timeout";
                }
                core::hint::spin_loop();
            }
        }
        other => other,
    }
}

/// Plan the 20-byte Register Host-to-Device FIS for one ATA command. The
/// hardware path and the fixtures use this same function.
pub fn build_h2d_fis(command: u8, lba: u64, sectors: u16) -> Result<[u8; FIS_H2D_BYTES], &'static str> {
    if lba >= (1u64 << 48) {
        return Err("lba-out-of-range");
    }
    match command {
        ATA_READ_DMA_EXT | ATA_WRITE_DMA_EXT => {
            if sectors == 0 {
                return Err("zero-sectors");
            }
            if lba.checked_add(sectors as u64).is_none() || lba + sectors as u64 > (1u64 << 48) {
                return Err("lba-out-of-range");
            }
        }
        ATA_IDENTIFY_DEVICE => {
            if sectors != 1 {
                return Err("bad-identify-count");
            }
            if lba != 0 {
                return Err("identify-lba-nonzero");
            }
        }
        ATA_FLUSH_CACHE_EXT => {
            if sectors != 0 {
                return Err("flush-count-nonzero");
            }
            if lba != 0 {
                return Err("flush-lba-nonzero");
            }
        }
        _ => return Err("unsupported-command"),
    }
    let mut fis = [0u8; FIS_H2D_BYTES];
    fis[0] = FIS_H2D;
    fis[1] = 0x80;
    fis[2] = command;
    fis[3] = 0;
    fis[4] = (lba & 0xff) as u8;
    fis[5] = ((lba >> 8) & 0xff) as u8;
    fis[6] = ((lba >> 16) & 0xff) as u8;
    fis[7] = 0x40;
    fis[8] = ((lba >> 24) & 0xff) as u8;
    fis[9] = ((lba >> 32) & 0xff) as u8;
    fis[10] = ((lba >> 40) & 0xff) as u8;
    fis[11] = 0;
    fis[12] = (sectors & 0xff) as u8;
    fis[13] = (sectors >> 8) as u8;
    fis[14] = 0;
    fis[15] = 0;
    Ok(fis)
}

/// Validate one completion from the HBA and device against the expected slot
/// and byte count. `fis` is the D2H Register FIS when `expect_fis` is true.
/// Both the hardware path and the malformed-completion fixtures call this.
pub fn validate_completion(
    slot: u32,
    ci: u32,
    is: u32,
    tfd: u32,
    prdbc: u32,
    fis: &[u8],
    expect_bytes: u32,
    expect_fis: bool,
) -> Result<(), &'static str> {
    if slot >= MAX_PORTS {
        return Err("bad-slot");
    }
    if ci & (1u32 << slot) != 0 {
        return Err("command-still-busy");
    }
    if tfd & TFD_ERR != 0 {
        return Err("task-file-error");
    }
    if tfd & TFD_DF != 0 {
        return Err("task-file-df");
    }
    if tfd & (TFD_BSY | TFD_DRQ) != 0 {
        return Err("task-file-busy");
    }
    if is & IS_TFES != 0 {
        return Err("interface-error");
    }
    if expect_fis {
        if fis.len() < D2H_FIS_BYTES {
            return Err("fis-short");
        }
        if fis[0] != FIS_D2H {
            return Err("fis-type");
        }
        let status = fis[2];
        if status & 0x89 != 0 {
            return Err("fis-status");
        }
        if fis[3] != 0 {
            return Err("fis-error");
        }
    }
    if prdbc != expect_bytes {
        return Err("prdbc-mismatch");
    }
    Ok(())
}

/// Parsed Identify Device data: 48-bit LBA capacity and printable serial.
pub struct Identify {
    pub capacity_sectors: u64,
    pub serial: [u8; 20],
    pub serial_len: usize,
}

/// Parse the 512-byte Identify Device block as untrusted input. Requires an
/// ATA device with LBA48 support, 512-byte logical sectors and nonzero
/// capacity within the 48-bit LBA range.
pub fn parse_identify(data: &[u8; 512]) -> Result<Identify, &'static str> {
    let word = |index: usize| -> u16 {
        u16::from_le_bytes([data[index * 2], data[index * 2 + 1]])
    };
    let word0 = word(0);
    if word0 == 0xffff || word0 == 0 || word0 & 0x8000 != 0 {
        return Err("identify-signature");
    }
    if word(83) & 0x0400 == 0 {
        return Err("no-lba48");
    }
    let word106 = word(106);
    if word106 & 0x1000 != 0 && word(117) != 256 {
        return Err("unsupported-sector-size");
    }
    let capacity = word(100) as u64
        | ((word(101) as u64) << 16)
        | ((word(102) as u64) << 32)
        | ((word(103) as u64) << 48);
    if capacity == 0 {
        return Err("zero-capacity");
    }
    if capacity > (1u64 << 48) {
        return Err("bad-capacity");
    }
    // ATA strings are stored one character pair per 16-bit word with the
    // first character in the high byte, so swap the bytes of words 10..19.
    let mut serial = [0u8; 20];
    let mut serial_len = 0usize;
    let mut word_index = 0usize;
    'serial: while word_index < 10 {
        let hi = data[20 + word_index * 2 + 1];
        let lo = data[20 + word_index * 2];
        let pair = [hi, lo];
        let mut pair_index = 0usize;
        while pair_index < 2 {
            let byte = pair[pair_index];
            if byte == 0 {
                break 'serial;
            }
            serial[serial_len] = byte;
            serial_len += 1;
            pair_index += 1;
        }
        word_index += 1;
    }
    let mut printable = true;
    let mut index = 0usize;
    while index < serial_len {
        if !(0x20..=0x7e).contains(&serial[index]) {
            printable = false;
        }
        index += 1;
    }
    if printable {
        while serial_len > 0 && serial[serial_len - 1] == b' ' {
            serial_len -= 1;
        }
    } else {
        serial_len = 0;
    }
    Ok(Identify {
        capacity_sectors: capacity,
        serial,
        serial_len,
    })
}

/// Initialise the bound AHCI controller. On failure every partial resource is
/// reset and freed before the error is returned.
pub fn init(hhdm: u64) -> Result<(), &'static str> {
    let state = state_mut();
    if state.initialized {
        return Err("already-initialized");
    }
    if !state.probed {
        return Err("not-probed");
    }
    state.faulted = false;
    state.irq_mode = IrqMode::Polled;
    state.capacity = 0;
    state.serial = [0u8; 20];
    state.serial_len = 0;
    state.handoff = "none";
    state.port = 0xff;
    state.frames = [0; OWNED_FRAMES];
    state.owned_count = 0;
    state.initializing = true;
    let result = init_device(state, hhdm);
    state.initializing = false;
    if result.is_err() {
        disable_irq(state);
        let _ = stop_engine(state);
        let _ = reset_hba(state);
        let _ = release_frames(state);
        state.initialized = false;
        state.faulted = false;
        state.capacity = 0;
        state.port = 0xff;
    }
    result
}

fn init_device(state: &mut AhciState, hhdm: u64) -> Result<(), &'static str> {
    let cap = mmio_read32(state.abar_virt + REG_CAP);
    if cap & CAP_S64A == 0 {
        return Err("no-64bit-dma");
    }
    if abar_register_pages(cap) > state.abar_pages {
        return Err("bad-port-table-range");
    }
    state.cap = cap;
    let ncs = (cap >> CAP_NCS_SHIFT) & CAP_NCS_MASK;
    let version = mmio_read32(state.abar_virt + REG_VS);
    state.version = version;
    let port_count = (cap & CAP_NP_MASK) + 1;
    let pi_mask = if port_count >= MAX_PORTS {
        u32::MAX
    } else {
        (1u32 << port_count) - 1
    };
    let implemented = mmio_read32(state.abar_virt + REG_PI) & pi_mask;
    state.pi = implemented;
    if implemented == 0 {
        return Err("no-ports");
    }

    // BIOS/OS handoff (AHCI 1.3.1 section 10.6) with a bounded wait.
    state.handoff = bios_handoff(state);

    // Select the first implemented port with an established link and an ATA
    // disk signature. ATAPI devices and empty ports are skipped.
    let mut selected = 0xffu8;
    let mut present_ports = 0u32;
    let mut port = 0u8;
    while port < MAX_PORTS as u8 {
        if implemented & (1u32 << port) != 0 {
            let base = port_base(state, port);
            let ssts = mmio_read32(base + PX_SSTS);
            if ssts & SSTS_DET_MASK == SSTS_DET_PRESENT {
                present_ports |= 1u32 << port;
                if selected == 0xff && mmio_read32(base + PX_SIG) == SIG_ATA_DISK {
                    selected = port;
                }
            }
        }
        port += 1;
    }
    if selected == 0xff {
        kprintln!(
            "FORGEFRAME: ahci port-select address={:04x}:{:02x}:{:02x}.{} ports=0x{:08x} present-ports=0x{:08x} selected=none reason=no-ata-disk",
            0u16,
            state.bus,
            state.device,
            state.function,
            implemented,
            present_ports
        );
        return Err("no-ata-disk");
    }
    state.port = selected;
    kprintln!(
        "FORGEFRAME: ahci port-select address={:04x}:{:02x}:{:02x}.{} ports=0x{:08x} present-ports=0x{:08x} selected={} reason=ata-disk",
        0u16,
        state.bus,
        state.device,
        state.function,
        implemented,
        present_ports,
        selected
    );

    if !reset_hba(state) {
        return Err("hba-reset-timeout");
    }
    port_reset(state)?;
    let base = port_base(state, state.port);
    // PxSIG can read all-ones until the FIS receive engine runs and the device
    // sends a D2H Register FIS, so re-read it only after starting the engines.
    // IDENTIFY DEVICE below confirms the device is an ATA disk.
    // PxSIG and PxTFD are only refreshed by a D2H Register FIS, and no FIS is
    // received until the receive engine runs. Start the engines below and let
    // IDENTIFY DEVICE confirm the ATA device signature and capacity.
    for _ in 0..OWNED_FRAMES {
        own_frame(state, hhdm)?;
    }
    let cmd_list = state.frames[FRAME_CMD_LIST];
    let fis = state.frames[FRAME_FIS];
    let table = state.frames[FRAME_CMD_TABLE];
    let data_phys = state.frames[FRAME_DATA];
    mmio_write32(base + PX_CLB, cmd_list as u32);
    mmio_write32(base + PX_CLBU, (cmd_list >> 32) as u32);
    mmio_write32(base + PX_FB, fis as u32);
    mmio_write32(base + PX_FBU, (fis >> 32) as u32);
    if mmio_read32(base + PX_CLB) != cmd_list as u32
        || mmio_read32(base + PX_CLBU) != (cmd_list >> 32) as u32
        || mmio_read32(base + PX_FB) != fis as u32
        || mmio_read32(base + PX_FBU) != (fis >> 32) as u32
    {
        return Err("port-address-readback");
    }

    let mut cmd = mmio_read32(base + PX_CMD);
    if cap & CAP_SSS != 0 {
        cmd |= CMD_SUD | CMD_POD;
        mmio_write32(base + PX_CMD, cmd);
        let mut spin = 0u32;
        loop {
            let tfd = mmio_read32(base + PX_TFD);
            if tfd & TFD_BSY == 0 {
                break;
            }
            spin += 1;
            if spin >= RESET_LIMIT {
                return Err("spin-up-timeout");
            }
            core::hint::spin_loop();
        }
        cmd = mmio_read32(base + PX_CMD);
    }
    mmio_write32(base + PX_IE, IS_DHRS | IS_PSS | IS_TFES);

    mmio_write32(base + PX_CMD, cmd | CMD_FRE);
    let mut spin = 0u32;
    loop {
        if mmio_read32(base + PX_CMD) & CMD_FR != 0 {
            break;
        }
        spin += 1;
        if spin >= RESET_LIMIT {
            return Err("fis-receive-start-timeout");
        }
        core::hint::spin_loop();
    }
    mmio_write32(base + PX_CMD, mmio_read32(base + PX_CMD) | CMD_ST);
    let mut spin = 0u32;
    loop {
        if mmio_read32(base + PX_CMD) & CMD_CR != 0 {
            break;
        }
        spin += 1;
        if spin >= RESET_LIMIT {
            return Err("command-list-start-timeout");
        }
        core::hint::spin_loop();
    }

    let mut fallback_reason: &'static str = "none";
    if crate::limine::blk_poll_requested() {
        fallback_reason = "option-poll";
    } else {
        match try_enable_msi(state) {
            Ok(()) => {}
            Err(msi_reason) => match try_enable_intx(state) {
                Ok(()) => fallback_reason = msi_reason,
                Err(intx_reason) => fallback_reason = intx_reason,
            },
        }
    }

    // IDENTIFY DEVICE is a PIO data-in command: its 512-byte result lands in
    // the data frame through the command table PRD entry.
    submit(
        state,
        hhdm,
        ATA_IDENTIFY_DEVICE,
        0,
        1,
        Some((data_phys, SECTOR_BYTES as u32)),
        SECTOR_BYTES as u32,
    )
    .map_err(|_| "identify-failed")?;
    let identify_ptr = (hhdm + data_phys) as *const u8;
    // SAFETY: data_phys is the driver-owned 4 KiB data frame, filled by the
    // Identify Device command; the first 512 bytes are the identify block.
    let mut identify_block = [0u8; 512];
    let mut index = 0usize;
    while index < 512 {
        identify_block[index] = unsafe { core::ptr::read_volatile(identify_ptr.add(index)) };
        index += 1;
    }
    let parsed = parse_identify(&identify_block)?;
    state.capacity = parsed.capacity_sectors;
    state.serial = parsed.serial;
    state.serial_len = parsed.serial_len;
    state.initialized = true;
    state.faulted = false;
    let serial_buf = state.serial;
    let serial_text = core::str::from_utf8(&serial_buf[..state.serial_len]).unwrap_or("");
    kprintln!(
        "FORGEFRAME: ahci init address={:04x}:{:02x}:{:02x}.{} class=01/06/01 bar5=0x{:x} virt=0x{:x} pages={} version=0x{:08x} ports=0x{:08x} port={} cap=0x{:08x} slots={} cmd-list=0x{:x} fis=0x{:x} cmd-table=0x{:x} data=0x{:x} capacity-sectors={} serial={} lba-bytes=512 handoff={} hba-reset=yes port-reset=yes completion={} polled={} dma-frames={} owned=yes irq={} irq-vector={} fallback-reason={} msi={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        PCI_AHCI_MMIO_VIRT_BASE,
        state.abar_virt,
        state.abar_pages,
        state.version,
        state.pi,
        state.port,
        state.cap,
        ncs + 1,
        cmd_list,
        fis,
        table,
        data_phys,
        state.capacity,
        serial_text,
        state.handoff,
        state.irq_mode.name(),
        yes_no(state.irq_mode == IrqMode::Polled),
        state.owned_count,
        if state.irq_mode == IrqMode::Intx {
            state.irq_line as u64
        } else if state.irq_mode == IrqMode::Msi {
            state.msi_cap.map(|cap| cap.offset as u64).unwrap_or(0)
        } else {
            0
        },
        idt::DISK_VECTOR,
        fallback_reason,
        if state.msi_cap.is_some() { "present" } else { "absent" }
    );
    Ok(())
}

fn port_reset(state: &mut AhciState) -> Result<(), &'static str> {
    if state.port == 0xff {
        return Err("no-port");
    }
    let (cr_clear, fr_clear) = stop_engine(state);
    if !cr_clear || !fr_clear {
        return Err("port-stop-timeout");
    }
    let base = port_base(state, state.port);
    mmio_write32(base + PX_SCTL, SCTL_DET_COMRESET);
    let mut hold = 0u32;
    while hold < COMRESET_HOLD_SPINS {
        hold += 1;
        core::hint::spin_loop();
    }
    mmio_write32(base + PX_SCTL, 0);
    let mut spins = 0u32;
    loop {
        let ssts = mmio_read32(base + PX_SSTS);
        if ssts & SSTS_DET_MASK == SSTS_DET_PRESENT && ssts & SSTS_IPM_MASK == SSTS_IPM_ACTIVE {
            break;
        }
        spins += 1;
        if spins >= RESET_LIMIT {
            return Err("port-reset-timeout");
        }
        core::hint::spin_loop();
    }
    mmio_write32(base + PX_SERR, 0xffff_ffff);
    mmio_write32(base + PX_IS, 0xffff_ffff);
    mmio_write32(base + PX_IE, 0);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn submit(
    state: &mut AhciState,
    hhdm: u64,
    command: u8,
    lba: u64,
    sectors: u16,
    data: Option<(u64, u32)>,
    expect_bytes: u32,
) -> Result<(), BlkError> {
    if state.faulted || (!state.initialized && !state.initializing) {
        return Err(BlkError::NotReady);
    }
    if state.port == 0xff {
        mark_faulted(state, "no-port");
        return Err(BlkError::NotReady);
    }
    let fis = build_h2d_fis(command, lba, sectors).map_err(|_| BlkError::BadDeviceResponse)?;
    let base = port_base(state, state.port);
    let cmd_list_phys = state.frames[FRAME_CMD_LIST];
    let fis_phys = state.frames[FRAME_FIS];
    let table_phys = state.frames[FRAME_CMD_TABLE];
    if cmd_list_phys == 0 || fis_phys == 0 || table_phys == 0 {
        mark_faulted(state, "dma-frames");
        return Err(BlkError::NotReady);
    }
    let ci_before = mmio_read32(base + PX_CI);
    let sact_before = mmio_read32(base + PX_SACT);
    if ci_before & 1 != 0 || sact_before & 1 != 0 {
        mark_faulted(state, "slot-busy");
        return Err(BlkError::BadDeviceResponse);
    }

    let write = command == ATA_WRITE_DMA_EXT;
    let prdtl: u32 = if data.is_some() { 1 } else { 0 };
    let cfl: u32 = 5;

    // SAFETY: the command table frame is driver-owned, in the direct map and
    // 4096 bytes; the FIS fits at offset 0 and one PRDT entry at offset 0x80.
    unsafe {
        let tbl = (hhdm + table_phys) as *mut u8;
        core::ptr::write_bytes(tbl, 0, CMD_TABLE_OFFSET);
        let mut index = 0usize;
        while index < FIS_H2D_BYTES {
            core::ptr::write_volatile(tbl.add(index), fis[index]);
            index += 1;
        }
        if let Some((data_phys, data_len)) = data {
            let prd = tbl.add(CMD_TABLE_OFFSET) as *mut u32;
            core::ptr::write_volatile(prd, data_phys as u32);
            core::ptr::write_volatile(prd.add(1), (data_phys >> 32) as u32);
            core::ptr::write_volatile(prd.add(2), 0);
            let dbc = (data_len - 1) & 0x003f_ffff | (1 << 31);
            core::ptr::write_volatile(prd.add(3), dbc);
        }
        let header = (hhdm + cmd_list_phys) as *mut u32;
        core::ptr::write_bytes(header as *mut u8, 0, CMD_LIST_ENTRIES * CMD_HDR_BYTES);
        core::ptr::write_volatile(header, (prdtl << 16) | ((write as u32) << 6) | cfl);
        core::ptr::write_volatile(header.add(1), 0);
        core::ptr::write_volatile(header.add(2), table_phys as u32);
        core::ptr::write_volatile(header.add(3), (table_phys >> 32) as u32);
        // Clear stale interrupt status before the command is issued.
        let is = mmio_read32(base + PX_IS);
        if is != 0 {
            mmio_write32(base + PX_IS, is);
        }
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    #[cfg(feature = "ahci-gate-test")]
    let injected_timeout = TEST_TIMEOUT_NEXT.swap(false, Ordering::SeqCst);
    #[cfg(not(feature = "ahci-gate-test"))]
    let injected_timeout = false;

    if !injected_timeout {
        mmio_write32(base + PX_CI, 1);
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    let limit = if injected_timeout {
        TEST_POLL_LIMIT
    } else {
        POLL_LIMIT
    };
    let mut poll_only = state.irq_mode == IrqMode::Polled || injected_timeout;
    if poll_only {
        POLLED_OPS.fetch_add(1, Ordering::Relaxed);
    }
    let header = (hhdm + cmd_list_phys) as *const u32;
    let d2h = (hhdm + fis_phys + FIS_OFFSET_D2H as u64) as *const u8;
    let mut spins = 0u32;
    loop {
        core::sync::atomic::fence(Ordering::SeqCst);
        let ci = mmio_read32(base + PX_CI);
        if ci & 1 == 0 && !injected_timeout {
            core::sync::atomic::fence(Ordering::SeqCst);
            let is = mmio_read32(base + PX_IS);
            let tfd = mmio_read32(base + PX_TFD);
            // SAFETY: header points at the driver-owned command list frame and
            // DW1 is the PRD byte count written by the HBA.
            let prdbc = unsafe { core::ptr::read_volatile(header.add(1)) };
            // SAFETY: d2h points at the 20-byte D2H FIS inside the
            // driver-owned FIS receive frame.
            let mut fis_bytes = [0u8; D2H_FIS_BYTES];
            let mut index = 0usize;
            while index < D2H_FIS_BYTES {
                fis_bytes[index] = unsafe { core::ptr::read_volatile(d2h.add(index)) };
                index += 1;
            }
            match validate_completion(0, ci, is, tfd, prdbc, &fis_bytes, expect_bytes, true) {
                Ok(()) => {
                    let clear = mmio_read32(base + PX_IS);
                    if clear != 0 {
                        mmio_write32(base + PX_IS, clear);
                    }
                    COMPLETED_REQUESTS.fetch_add(1, Ordering::Relaxed);
                    if expect_bytes > 0 {
                        COMPLETED_SECTORS
                            .fetch_add((expect_bytes / SECTOR_BYTES as u32) as u64, Ordering::Relaxed);
                    }
                    return Ok(());
                }
                Err(reason) => {
                    kprintln!(
                        "FORGEFRAME: ahci completion-error command=0x{:02x} ci=0x{:08x} is=0x{:08x} tfd=0x{:08x} prdbc=0x{:08x} fis-type=0x{:02x} reason={}",
                        command,
                        ci,
                        is,
                        tfd,
                        prdbc,
                        fis_bytes[0],
                        reason
                    );
                    mark_faulted(state, reason);
                    return Err(BlkError::BadDeviceResponse);
                }
            }
        }
        spins = spins.wrapping_add(1);
        if spins & 0x3fff == 0 {
            let ssts = mmio_read32(base + PX_SSTS);
            if ssts & SSTS_DET_MASK != SSTS_DET_PRESENT {
                mark_faulted(state, "device-gone");
                return Err(BlkError::DeviceError);
            }
        }
        if !poll_only && crate::sched::can_block_on_disk() {
            let generation = IRQ_GENERATION.load(Ordering::SeqCst);
            core::sync::atomic::fence(Ordering::SeqCst);
            let ci_now = mmio_read32(base + PX_CI);
            if ci_now & 1 == 0 {
                continue;
            }
            if crate::sched::block_current_on_disk(generation) {
                poll_only = true;
            }
            continue;
        }
        if spins >= limit {
            mark_faulted(state, "timeout");
            return Err(BlkError::Timeout);
        }
        core::hint::spin_loop();
    }
}

fn validate_request(
    state: &AhciState,
    lba: u64,
    pointer: u64,
    length: usize,
) -> Result<u32, BlkError> {
    if !state.initialized || state.faulted {
        return Err(BlkError::NotReady);
    }
    if length == 0 {
        return Err(BlkError::ZeroLength);
    }
    if pointer % SECTOR_BYTES as u64 != 0 || length % SECTOR_BYTES != 0 {
        return Err(BlkError::MisalignedBuffer);
    }
    if length > MAX_REQUEST_BYTES {
        return Err(BlkError::TooLarge);
    }
    let sectors = (length / SECTOR_BYTES) as u64;
    let Some(end) = lba.checked_add(sectors) else {
        return Err(BlkError::PastEnd);
    };
    if end > state.capacity {
        return Err(BlkError::PastEnd);
    }
    Ok(sectors as u32)
}

/// Read `buffer.len()` bytes (a positive multiple of 512, at most 4096).
pub fn read_sectors(lba: u64, buffer: &mut [u8]) -> Result<(), BlkError> {
    let state = state_mut();
    let sectors = validate_request(state, lba, buffer.as_ptr() as u64, buffer.len())?;
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        return Err(BlkError::NotReady);
    };
    let data_phys = state.frames[FRAME_DATA];
    // SAFETY: the data frame is driver-owned, in the direct map, 4096 bytes.
    unsafe {
        core::ptr::write_bytes((hhdm + data_phys) as *mut u8, 0, PAGE_BYTES as usize);
    }
    submit(
        state,
        hhdm,
        ATA_READ_DMA_EXT,
        lba,
        sectors as u16,
        Some((data_phys, buffer.len() as u32)),
        buffer.len() as u32,
    )?;
    let length = buffer.len().min(MAX_REQUEST_BYTES);
    // SAFETY: length is bounded by the validated slice and the 4096-byte
    // driver-owned data frame.
    unsafe {
        core::ptr::copy_nonoverlapping(
            (hhdm + data_phys) as *const u8,
            buffer.as_mut_ptr(),
            length,
        );
    }
    Ok(())
}

/// Write `buffer.len()` bytes (a positive multiple of 512, at most 4096).
pub fn write_sectors(lba: u64, buffer: &[u8]) -> Result<(), BlkError> {
    let state = state_mut();
    let sectors = validate_request(state, lba, buffer.as_ptr() as u64, buffer.len())?;
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        return Err(BlkError::NotReady);
    };
    let data_phys = state.frames[FRAME_DATA];
    let length = buffer.len().min(MAX_REQUEST_BYTES);
    // SAFETY: length is bounded by the validated slice and the 4096-byte
    // driver-owned data frame.
    unsafe {
        core::ptr::copy_nonoverlapping(
            buffer.as_ptr(),
            (hhdm + data_phys) as *mut u8,
            length,
        );
    }
    submit(
        state,
        hhdm,
        ATA_WRITE_DMA_EXT,
        lba,
        sectors as u16,
        Some((data_phys, buffer.len() as u32)),
        buffer.len() as u32,
    )
}

/// Issue FLUSH CACHE EXT and wait for its completion.
pub fn flush() -> Result<(), BlkError> {
    let state = state_mut();
    if !state.initialized || state.faulted {
        return Err(BlkError::NotReady);
    }
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        return Err(BlkError::NotReady);
    };
    submit(state, hhdm, ATA_FLUSH_CACHE_EXT, 0, 0, None, 0)
}

/// Stop the port engine, disable interrupts and free every driver-owned frame.
pub fn teardown() -> Result<(), &'static str> {
    let state = state_mut();
    if !state.probed {
        return Err("not-probed");
    }
    if !state.initialized {
        let _ = release_frames(state);
        state.faulted = false;
        state.initializing = false;
        state.irq_mode = IrqMode::Polled;
        state.capacity = 0;
        state.port = 0xff;
        return Ok(());
    }
    let previous = state.irq_mode.name();
    let (cr_clear, fr_clear) = stop_engine(state);
    let base = port_base(state, state.port);
    mmio_write32(base + PX_IE, 0);
    let port_is = mmio_read32(base + PX_IS);
    if port_is != 0 {
        mmio_write32(base + PX_IS, port_is);
    }
    disable_irq(state);
    mmio_write32(base + PX_CLB, 0);
    mmio_write32(base + PX_CLBU, 0);
    mmio_write32(base + PX_FB, 0);
    mmio_write32(base + PX_FBU, 0);
    let frames_before = state.owned_count;
    let freed = release_frames(state);
    state.initialized = false;
    state.faulted = false;
    state.capacity = 0;
    state.serial = [0u8; 20];
    state.serial_len = 0;
    let remaining = state.owned_count;
    let engine_stopped = cr_clear && fr_clear;
    let pass = engine_stopped && freed && remaining == 0;
    kprintln!(
        "FORGEFRAME: ahci teardown address={:04x}:{:02x}:{:02x}.{} engine-stopped={} port={} frames-freed={} owned-remaining={} pass={} previous-completion={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        yes_no(engine_stopped),
        state.port,
        frames_before,
        remaining,
        yes_no(pass),
        previous
    );
    state.port = 0xff;
    if pass {
        Ok(())
    } else {
        Err("teardown-failed")
    }
}

/// Gate summary of completion mode, IRQ delivery and operation counters.
pub fn log_stats(label: &str) {
    let state = state_mut();
    kprintln!(
        "FORGEFRAME: ahci stats label={} completion={} polled={} irq-count={} irq-generation={} polled-ops={} completed-requests={} completed-sectors={} faulted={} initialized={}",
        label,
        state.irq_mode.name(),
        yes_no(state.irq_mode == IrqMode::Polled),
        IRQ_DELIVERED.load(Ordering::Relaxed),
        IRQ_GENERATION.load(Ordering::SeqCst),
        POLLED_OPS.load(Ordering::Relaxed),
        COMPLETED_REQUESTS.load(Ordering::Relaxed),
        COMPLETED_SECTORS.load(Ordering::Relaxed),
        yes_no(state.faulted),
        yes_no(state.initialized)
    );
}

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
        "FORGEFRAME: ahci fixture group={} name={} expected={} actual={} pass={}",
        group,
        name,
        expected,
        actual,
        yes_no(pass)
    );
}

fn fis_name(fis: &[u8; FIS_H2D_BYTES]) -> &'static str {
    let command = fis[2];
    let lba = fis[4] as u64
        | (fis[5] as u64) << 8
        | (fis[6] as u64) << 16
        | (fis[8] as u64) << 24
        | (fis[9] as u64) << 32
        | (fis[10] as u64) << 40;
    let sectors = fis[12] as u16 | (fis[13] as u16) << 8;
    if fis[0] != FIS_H2D || fis[1] != 0x80 || fis[7] != 0x40 {
        return "bad-header";
    }
    match command {
        ATA_READ_DMA_EXT => {
            if sectors == 1 && lba == 0x1234 {
                "read-dma-ext"
            } else {
                "read-dma-ext-other"
            }
        }
        ATA_WRITE_DMA_EXT => {
            if sectors == 8 && lba == 0x100 {
                "write-dma-ext"
            } else {
                "write-dma-ext-other"
            }
        }
        ATA_FLUSH_CACHE_EXT => {
            if sectors == 0 && lba == 0 {
                "flush-cache-ext"
            } else {
                "flush-other"
            }
        }
        ATA_IDENTIFY_DEVICE => {
            if sectors == 1 && lba == 0 {
                "identify-device"
            } else {
                "identify-other"
            }
        }
        _ => "unknown",
    }
}

/// AHCI fixtures: H2D FIS builder, completion validator, Identify Device
/// parser and BIOS/OS handoff decision. The hardware paths call the same
/// functions, so these fixtures test the exact decoding code.
pub fn log_fixtures() -> (u32, u32) {
    let mut passed = 0u32;
    let mut total = 0u32;

    // H2D FIS builder fixtures.
    let fis_cases: [(&str, u8, u64, u16, &str); 11] = [
        ("read-dma-ext", ATA_READ_DMA_EXT, 0x1234, 1, "read-dma-ext"),
        ("write-dma-ext", ATA_WRITE_DMA_EXT, 0x100, 8, "write-dma-ext"),
        ("lba48-high", ATA_READ_DMA_EXT, 0x0000_1234_5678_9abc, 1, "read-dma-ext-other"),
        ("flush-cache-ext", ATA_FLUSH_CACHE_EXT, 0, 0, "flush-cache-ext"),
        ("identify-device", ATA_IDENTIFY_DEVICE, 0, 1, "identify-device"),
        ("zero-sectors-refused", ATA_READ_DMA_EXT, 0, 0, "zero-sectors"),
        ("lba-out-of-range-refused", ATA_READ_DMA_EXT, 1u64 << 48, 1, "lba-out-of-range"),
        ("unsupported-command-refused", 0x00, 0, 1, "unsupported-command"),
        ("flush-count-refused", ATA_FLUSH_CACHE_EXT, 0, 1, "flush-count-nonzero"),
        ("identify-count-refused", ATA_IDENTIFY_DEVICE, 0, 2, "bad-identify-count"),
        ("identify-lba-refused", ATA_IDENTIFY_DEVICE, 1, 1, "identify-lba-nonzero"),
    ];
    for (name, command, lba, sectors, expected) in fis_cases {
        let actual = match build_h2d_fis(command, lba, sectors) {
            Ok(fis) => {
                if name == "lba48-high" {
                    let parsed = fis[4] as u64
                        | (fis[5] as u64) << 8
                        | (fis[6] as u64) << 16
                        | (fis[8] as u64) << 24
                        | (fis[9] as u64) << 32
                        | (fis[10] as u64) << 40;
                    if parsed == lba && fis[2] == command {
                        "read-dma-ext-other"
                    } else {
                        "bad-lba48"
                    }
                } else {
                    fis_name(&fis)
                }
            }
            Err(reason) => reason,
        };
        fixture_result("fis", name, expected, actual, &mut passed, &mut total);
    }

    // Completion validator fixtures.
    let mut good_fis = [0u8; 20];
    good_fis[0] = FIS_D2H;
    good_fis[2] = 0x50;
    let cases: [(&str, u32, u32, u32, u32, [u8; 20], &str); 11] = [
        ("success-read", 0, IS_DHRS, 0x50, 512, good_fis, "ok"),
        ("success-flush", 0, IS_DHRS, 0x50, 0, [0u8; 20], "ok"),
        ("command-still-busy", 1, IS_DHRS, 0x50, 512, good_fis, "command-still-busy"),
        ("task-file-error", 0, IS_DHRS, 0x51, 512, good_fis, "task-file-error"),
        ("task-file-df", 0, IS_DHRS, 0x60, 512, good_fis, "task-file-df"),
        ("interface-error", 0, IS_TFES, 0x50, 512, good_fis, "interface-error"),
        (
            "fis-type",
            0,
            IS_DHRS,
            0x50,
            512,
            {
                let mut fis = good_fis;
                fis[0] = 0x00;
                fis
            },
            "fis-type",
        ),
        (
            "fis-status",
            0,
            IS_DHRS,
            0x50,
            512,
            {
                let mut fis = good_fis;
                fis[2] = 0x51;
                fis
            },
            "fis-status",
        ),
        (
            "fis-error",
            0,
            IS_DHRS,
            0x50,
            512,
            {
                let mut fis = good_fis;
                fis[3] = 0x04;
                fis
            },
            "fis-error",
        ),
        ("prdbc-mismatch", 0, IS_DHRS, 0x50, 256, good_fis, "prdbc-mismatch"),
        ("fis-short", 0, IS_DHRS, 0x50, 512, [0u8; 20], "fis-short"),
    ];
    for (name, ci, is, tfd, prdbc, fis, expected) in cases {
        let fis_slice: &[u8] = if name == "fis-short" { &fis[..10] } else if name == "success-flush" { &[] } else { &fis[..] };
        let expect_fis = name != "success-flush";
        let actual = match validate_completion(
            0,
            ci,
            is,
            tfd,
            prdbc,
            fis_slice,
            if name == "success-flush" { 0 } else { 512 },
            expect_fis,
        ) {
            Ok(()) => "ok",
            Err(reason) => reason,
        };
        fixture_result("completion", name, expected, actual, &mut passed, &mut total);
    }

    // Identify Device parser fixtures.
    let block = |capacity: u64, serial: &[u8], lba48: bool, sector_words: u16| -> [u8; 512] {
        let mut data = [0u8; 512];
        let put_word = |data: &mut [u8; 512], index: usize, value: u16| {
            let bytes = value.to_le_bytes();
            data[index * 2] = bytes[0];
            data[index * 2 + 1] = bytes[1];
        };
        put_word(&mut data, 0, 0x0040);
        let mut index = 0usize;
        while index < 10 {
            let hi = if index * 2 < serial.len() { serial[index * 2] } else { b' ' };
            let lo = if index * 2 + 1 < serial.len() { serial[index * 2 + 1] } else { b' ' };
            put_word(&mut data, 10 + index, ((hi as u16) << 8) | lo as u16);
            index += 1;
        }
        put_word(&mut data, 83, if lba48 { 0x0400 } else { 0 });
        put_word(&mut data, 100, (capacity & 0xffff) as u16);
        put_word(&mut data, 101, ((capacity >> 16) & 0xffff) as u16);
        put_word(&mut data, 102, ((capacity >> 32) & 0xffff) as u16);
        put_word(&mut data, 103, ((capacity >> 48) & 0xffff) as u16);
        put_word(&mut data, 106, if sector_words == 256 { 0x4000 } else { 0x5000 });
        put_word(&mut data, 117, sector_words);
        data
    };
    let valid = block(131072, b"FFSATA01", true, 256);
    let cases_ident: [(&str, [u8; 512], &str); 8] = [
        ("valid-512", valid, "ok"),
        ("high-capacity", block(0x0000_1234_5678_9abc, b"FFSATA01", true, 256), "ok"),
        ("no-lba48", block(131072, b"FFSATA01", false, 256), "no-lba48"),
        (
            "bad-signature",
            {
                let mut data = valid;
                data[0] = 0xff;
                data[1] = 0xff;
                data
            },
            "identify-signature",
        ),
        ("zero-capacity", block(0, b"FFSATA01", true, 256), "zero-capacity"),
        ("large-sector", block(131072, b"FFSATA01", true, 2048), "unsupported-sector-size"),
        (
            "non-printable-serial",
            block(131072, &[b'A', 0x01, b'B'], true, 256),
            "ok-empty-serial",
        ),
        ("capacity-too-large", block(0x0001_0000_0000_0001, b"FFSATA01", true, 256), "bad-capacity"),
    ];
    for (name, data, expected) in cases_ident {
        let actual = match parse_identify(&data) {
            Ok(identify) => {
                if name == "valid-512" {
                    if identify.capacity_sectors == 131072
                        && &identify.serial[..identify.serial_len] == b"FFSATA01"
                    {
                        "ok"
                    } else {
                        "bad-parse"
                    }
                } else if name == "high-capacity" {
                    if identify.capacity_sectors == 0x0000_1234_5678_9abc {
                        "ok"
                    } else {
                        "bad-parse"
                    }
                } else if name == "non-printable-serial" && identify.serial_len == 0 {
                    "ok-empty-serial"
                } else {
                    "unexpected-ok"
                }
            }
            Err(reason) => reason,
        };
        fixture_result("identify", name, expected, actual, &mut passed, &mut total);
    }

    // BIOS/OS handoff decision fixtures.
    let handoff_cases: [(&str, u32, u32, &str); 6] = [
        ("unsupported", 0, 0, "unsupported"),
        ("not-owned", CAP2_BOH, 0, "not-owned"),
        ("already-owned", CAP2_BOH, BOHC_OOS, "already-owned"),
        ("bios-owned", CAP2_BOH, BOHC_BOS, "request"),
        ("bios-busy", CAP2_BOH, BOHC_BOS | BOHC_BB, "request"),
        ("all-ones", CAP2_BOH, 0xffff_ffff, "unsupported"),
    ];
    for (name, cap2, bohc, expected) in handoff_cases {
        let actual = handoff_action(cap2, bohc);
        fixture_result("handoff", name, expected, actual, &mut passed, &mut total);
    }

    kprintln!(
        "FORGEFRAME: ahci fixtures passed={} total={} all-safe={}",
        passed,
        total,
        yes_no(passed == total)
    );
    (passed, total)
}
