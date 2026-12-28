//! Milestone 5D: NVMe controller driver (PCI class 01/08/02).
//!
//! The driver resets the controller, brings up one 16-entry admin queue pair
//! and one 16-entry I/O queue pair from five driver-owned DMA frames (admin
//! SQ, admin CQ, I/O SQ, I/O CQ, one 4 KiB data frame), identifies namespace 1
//! (512-byte LBA, no metadata) and issues bounded synchronous Read, Write and
//! Flush commands (one 4 KiB data frame, so at most eight 512-byte sectors per
//! command). Completions are accepted through MSI-X on the shared disk vector,
//! then the legacy INTx line through the IOAPIC, then polling. A process
//! waiting on I/O blocks in the scheduler on the completion generation; boot
//! and IRQ contexts use the bounded polled wait.
//!
//! The device is untrusted: queue sizes, doorbell stride, namespace format,
//! CQE phase/CID/status and controller status are checked. Every timeout or
//! protocol violation marks the driver faulted and refuses further requests
//! until teardown resets the controller and frees every owned frame.

#![allow(dead_code)]

use core::sync::atomic::{AtomicU64, Ordering};

#[cfg(feature = "nvme-gate-test")]
use core::sync::atomic::AtomicBool;

use crate::arch::x86_64::paging::Permissions;
use crate::arch::x86_64::{cpu, idt, paging};
use crate::ioapic;
use crate::kprintln;
use crate::memory::frames;
use crate::pci::{PciConfig, PciDevice, PCI_BAR_SLOT_BYTES, PCI_NVME_MMIO_VIRT_BASE};
use crate::virtio_blk::BlkError;

const QUEUE_SIZE: u16 = 16;
const OWNED_FRAMES: usize = 5;
const FRAME_ADMIN_SQ: usize = 0;
const FRAME_ADMIN_CQ: usize = 1;
const FRAME_IO_SQ: usize = 2;
const FRAME_IO_CQ: usize = 3;
const FRAME_DATA: usize = 4;
const SECTOR_BYTES: usize = 512;
pub const MAX_REQUEST_BYTES: usize = 4096;
const PAGE_BYTES: u64 = 4096;
const BAR0_PAGES: u64 = 4;
const POLL_LIMIT: u32 = 5_000_000;
const READY_LIMIT: u32 = 20_000_000;
const TEST_POLL_LIMIT: u32 = 4096;

const REG_CAP: u64 = 0x00;
const REG_VS: u64 = 0x08;
const REG_INTMS: u64 = 0x0c;
const REG_INTMC: u64 = 0x10;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1c;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ACQ: u64 = 0x30;
const DOORBELL_BASE: u64 = 0x1000;

const CC_ENABLE: u32 = 1;
const CC_IOSQES_64: u32 = 6 << 16;
const CC_IOCQES_16: u32 = 4 << 20;
const CSTS_RDY: u32 = 1;
const CSTS_CFS: u32 = 2;

const ADMIN_OP_CREATE_SQ: u8 = 0x01;
const ADMIN_OP_CREATE_CQ: u8 = 0x05;
const ADMIN_OP_IDENTIFY: u8 = 0x06;
const ADMIN_OP_SET_FEATURES: u8 = 0x09;
const IO_OP_FLUSH: u8 = 0x00;
const IO_OP_WRITE: u8 = 0x01;
const IO_OP_READ: u8 = 0x02;
const FID_NUMBER_OF_QUEUES: u32 = 0x07;
const CNS_IDENTIFY_NAMESPACE: u32 = 0x00;
const CNS_IDENTIFY_CONTROLLER: u32 = 0x01;

const PCI_CAP_MSIX: u8 = 0x11;
const PCI_COMMAND_INTERRUPT_DISABLE: u16 = 1 << 10;
const MSIX_CTRL_ENABLE: u16 = 1 << 15;
const MSIX_CTRL_MASKALL: u16 = 1 << 14;
const MSI_ADDR_BASE: u32 = 0xFEE0_0000;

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
    bir: u8,
    table_offset: u32,
    entries: u16,
}

#[derive(Clone, Copy)]
struct QueueCursor {
    size: u16,
    sq_tail: u16,
    cq_head: u16,
    cq_phase: bool,
}

impl QueueCursor {
    const fn new(size: u16) -> Self {
        Self {
            size,
            sq_tail: 0,
            cq_head: 0,
            cq_phase: true,
        }
    }
}

struct NvmeState {
    probed: bool,
    initialized: bool,
    initializing: bool,
    faulted: bool,
    bus: u8,
    device: u8,
    function: u8,
    config: PciConfig,
    bar0_virt: u64,
    msix_cap: Option<MsixCap>,
    msix_table_virt: u64,
    irq_line: u8,
    irq_pin: u8,
    irq_mode: IrqMode,
    doorbell_stride: u32,
    version: u32,
    capacity: u64,
    serial: [u8; 20],
    serial_len: usize,
    frames: [u64; OWNED_FRAMES],
    owned_count: usize,
    admin: QueueCursor,
    io: QueueCursor,
    next_cid: u16,
}

impl NvmeState {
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
            bar0_virt: 0,
            msix_cap: None,
            msix_table_virt: 0,
            irq_line: 0xff,
            irq_pin: 0,
            irq_mode: IrqMode::Polled,
            doorbell_stride: 4,
            version: 0,
            capacity: 0,
            serial: [0u8; 20],
            serial_len: 0,
            frames: [0; OWNED_FRAMES],
            owned_count: 0,
            admin: QueueCursor::new(QUEUE_SIZE),
            io: QueueCursor::new(QUEUE_SIZE),
            next_cid: 0,
        }
    }
}

static mut STATE: NvmeState = NvmeState::new();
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

#[cfg(feature = "nvme-gate-test")]
static TEST_TIMEOUT_NEXT: AtomicBool = AtomicBool::new(false);

/// Gate-only fault injection: the next command is not doorbell-ringed and uses
/// a short poll limit, so the bounded timeout and fail-closed path run for
/// real against the hardware.
#[cfg(feature = "nvme-gate-test")]
pub fn test_timeout_next_command() {
    TEST_TIMEOUT_NEXT.store(true, Ordering::SeqCst);
}

fn state_mut() -> &'static mut NvmeState {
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

fn mmio_read64(address: u64) -> u64 {
    // SAFETY: as mmio_read32, 8-byte aligned.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

fn mmio_write32(address: u64, value: u32) {
    // SAFETY: as mmio_read32.
    unsafe { core::ptr::write_volatile(address as *mut u32, value) }
}

fn mmio_write64(address: u64, value: u64) {
    // SAFETY: as mmio_read32, 8-byte aligned.
    unsafe { core::ptr::write_volatile(address as *mut u64, value) }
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

fn log_mmio(device: &PciDevice, bar: usize, phys_start: u64, virt_start: u64, pages: u64) {
    kprintln!(
        "FORGEFRAME: nvme mmio address={:04x}:{:02x}:{:02x}.{} bar={} phys=0x{:x} virt=0x{:x} pages={} pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes",
        0u16,
        device.bus,
        device.device,
        device.function,
        bar,
        phys_start,
        virt_start,
        pages
    );
}

/// Probe the NVMe function: validate BAR0, map 16 KiB of registers uncached
/// NX, parse and map the MSI-X table when present, and enable PCI memory space
/// plus bus mastering. No DMA frame is allocated and no controller register is
/// changed here.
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
    let bar0 = device.bars[0];
    if device.bar_io[0] || bar0 == 0 || bar0 & 0xfff != 0 {
        return Err("bad-bar0");
    }
    if bar0.checked_add(BAR0_PAGES * PAGE_BYTES).is_none() {
        return Err("bad-bar0-range");
    }

    let mut msix: Option<MsixCap> = None;
    let status = config.read16(device.bus, device.device, device.function, 0x06);
    if status & 0x10 != 0 {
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
            if id == PCI_CAP_MSIX {
                if pointer > 0xf0 || next & 3 != 0 {
                    return Err("bad-msix-capability");
                }
                let control = config.read16(device.bus, device.device, device.function, pointer + 2);
                let entries = (control & 0x07ff) + 1;
                let table = config.read32(device.bus, device.device, device.function, pointer + 4);
                let bir = (table & 7) as u8;
                let table_offset = table & !7;
                if bir >= 6 || entries == 0 {
                    return Err("bad-msix-capability");
                }
                msix = Some(MsixCap {
                    offset: pointer,
                    bir,
                    table_offset,
                    entries,
                });
            }
            pointer = (next & !3) as u16;
        }
    }

    let bar0_virt = PCI_NVME_MMIO_VIRT_BASE;
    let mut page = 0u64;
    while page < BAR0_PAGES {
        if !map_and_verify(
            bar0_virt + page * PAGE_BYTES,
            bar0 + page * PAGE_BYTES,
            hhdm,
        ) {
            return Err("mmio-map-failed");
        }
        page += 1;
    }
    log_mmio(device, 0, bar0, bar0_virt, BAR0_PAGES);

    let mut msix_table_virt = 0u64;
    if let Some(cap) = msix {
        let bar = cap.bir as usize;
        let base = device.bars[bar];
        if device.bar_io[bar] || base == 0 || base & 0xfff != 0 {
            return Err("bad-msix-bar");
        }
        if bar == 0 && cap.table_offset >= (BAR0_PAGES * PAGE_BYTES) as u32 {
            return Err("bad-msix-table-range");
        }
        let page_start = (cap.table_offset & !0xfff) as u64;
        let entry_end = cap.table_offset as u64 + 16;
        let page_end = (entry_end + 0xfff) & !0xfff;
        if page_end - page_start > 2 * PAGE_BYTES || page_end > PCI_BAR_SLOT_BYTES {
            return Err("bad-msix-table-range");
        }
        let slot_base = PCI_NVME_MMIO_VIRT_BASE + bar as u64 * PCI_BAR_SLOT_BYTES;
        let mut p = page_start;
        while p < page_end {
            if !(bar == 0 && p < BAR0_PAGES * PAGE_BYTES) {
                if !map_and_verify(slot_base + p, base + p, hhdm) {
                    return Err("msix-map-failed");
                }
            }
            p += PAGE_BYTES;
        }
        msix_table_virt = slot_base + cap.table_offset as u64;
        log_mmio(
            device,
            bar,
            base + page_start,
            slot_base + page_start,
            (page_end - page_start) / PAGE_BYTES,
        );
    }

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
        "FORGEFRAME: nvme pci command address={:04x}:{:02x}:{:02x}.{} memory=yes bus-master=yes readback=yes",
        0u16,
        device.bus,
        device.device,
        device.function
    );

    let state = state_mut();
    *state = NvmeState::new();
    state.probed = true;
    state.bus = device.bus;
    state.device = device.device;
    state.function = device.function;
    state.config = *config;
    state.bar0_virt = bar0_virt;
    state.msix_cap = msix;
    state.msix_table_virt = msix_table_virt;
    state.irq_line = config.read8(device.bus, device.device, device.function, 0x3c);
    state.irq_pin = config.read8(device.bus, device.device, device.function, 0x3d);
    Ok(())
}

fn reset_controller(state: &NvmeState) -> bool {
    mmio_write32(state.bar0_virt + REG_CC, 0);
    let mut spins = 0u32;
    while spins < READY_LIMIT {
        if mmio_read32(state.bar0_virt + REG_CSTS) & CSTS_RDY == 0 {
            return true;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    false
}

fn own_frame(state: &mut NvmeState, hhdm: u64) -> Result<u64, &'static str> {
    if state.owned_count >= OWNED_FRAMES {
        return Err("dma-frame-list-full");
    }
    let Some(physical) = frames::alloc_frame() else {
        return Err("out-of-dma-frames");
    };
    state.frames[state.owned_count] = physical;
    state.owned_count += 1;
    // SAFETY: the frame was just allocated to this driver, is in the direct
    // map and no other reference exists. Zeroing keeps queues deterministic.
    unsafe {
        core::ptr::write_bytes((hhdm + physical) as *mut u8, 0, PAGE_BYTES as usize);
    }
    Ok(physical)
}

fn release_frames(state: &mut NvmeState) -> bool {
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

fn disable_irq(state: &mut NvmeState) {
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
            mmio_write32(state.bar0_virt + REG_INTMS, 0xffff_ffff);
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
            mmio_write32(state.bar0_virt + REG_INTMS, 0xffff_ffff);
        }
        IrqMode::Polled => {
            if state.bar0_virt != 0 {
                mmio_write32(state.bar0_virt + REG_INTMS, 0xffff_ffff);
            }
        }
    }
    state.irq_mode = IrqMode::Polled;
}

fn try_enable_msix(state: &mut NvmeState) -> Result<(), &'static str> {
    let Some(cap) = state.msix_cap else {
        return Err("no-msix-capability");
    };
    if cap.entries == 0 || state.msix_table_virt == 0 {
        return Err("no-msix-table");
    }
    let bus = state.bus;
    let device = state.device;
    let function = state.function;
    let apic_id = cpu::initial_apic_id();
    let address = MSI_ADDR_BASE | ((apic_id as u32) << 12);
    mmio_write32(state.msix_table_virt, address);
    mmio_write32(state.msix_table_virt + 4, 0);
    mmio_write32(state.msix_table_virt + 8, idt::DISK_VECTOR as u32);
    mmio_write32(state.msix_table_virt + 12, 0);
    core::sync::atomic::fence(Ordering::SeqCst);
    let control = state.config.read16(bus, device, function, cap.offset + 2);
    let wanted = (control | MSIX_CTRL_ENABLE) & !MSIX_CTRL_MASKALL;
    if !state.config.write16(bus, device, function, cap.offset + 2, wanted) {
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
    mmio_write32(state.bar0_virt + REG_INTMC, 0xffff_ffff);
    state.irq_mode = IrqMode::Msix;
    Ok(())
}

fn try_enable_intx(state: &mut NvmeState) -> Result<(), &'static str> {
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
    mmio_write32(state.bar0_virt + REG_INTMC, 0xffff_ffff);
    state.irq_mode = IrqMode::Intx;
    Ok(())
}

/// Interrupt handler for the shared disk vector. Runs with IF=0 in interrupt
/// context: no allocation, lock or printing. It only advances the completion
/// generation so the scheduler wakes a blocked disk waiter.
pub fn handle_irq() {
    // SAFETY: single core; fields are written during init/teardown with
    // interrupts disabled and read here.
    let state = unsafe { &*core::ptr::addr_of!(STATE) };
    if !state.initialized || state.irq_mode == IrqMode::Polled {
        return;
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

/// Identify Controller serial number, trimmed and validated as printable
/// ASCII during init. An invalid serial is reported as an empty string so it
/// can never match a boot option or inject log bytes.
pub fn serial() -> &'static str {
    // SAFETY: single core; the serial fields are written once during init and
    // only read after that. The bytes are printable ASCII.
    let state = unsafe { &*core::ptr::addr_of!(STATE) };
    core::str::from_utf8(&state.serial[..state.serial_len]).unwrap_or("")
}

pub fn queue_size() -> u16 {
    state_mut().admin.size
}

/// Mark the driver faulted and log once. No further request is accepted until
/// teardown resets the controller and releases its frames.
fn mark_faulted(state: &mut NvmeState, reason: &'static str) {
    if !state.faulted {
        state.faulted = true;
        kprintln!(
            "FORGEFRAME: nvme fault reason={} action=refuse-until-reset",
            reason
        );
    }
}

/// Validate one CQE (DW0 result, DW3 CID/status) against the expected CID and
/// phase. Kept separate so malformed-completion fixtures test the exact code
/// the hardware path uses.
/// Plan the two PRP entries for one DMA buffer. A buffer that ends inside
/// its first page uses PRP1 only (PRP2 = 0); a buffer that crosses exactly one
/// page boundary puts the next page in PRP2; anything longer needs a PRP list
/// and is refused because the driver owns one 4 KiB data frame and the block
/// layer caps requests at 4 KiB.
pub fn plan_prp(prp1: u64, bytes: u32) -> Result<(u64, u64), &'static str> {
    if bytes == 0 {
        return Err("invalid-length");
    }
    if bytes > 1024 * 1024 {
        return Err("too-large");
    }
    if prp1 % 4 != 0 {
        return Err("misaligned-prp1");
    }
    let page = prp1 & !(PAGE_BYTES - 1);
    let offset = prp1 - page;
    let end = offset + bytes as u64;
    if end <= PAGE_BYTES {
        Ok((prp1, 0))
    } else if end <= 2 * PAGE_BYTES {
        Ok((prp1, page + PAGE_BYTES))
    } else {
        Err("prp-list-required")
    }
}

pub fn decode_cqe(
    dw0: u32,
    dw3: u32,
    expected_cid: u16,
    expected_phase: bool,
) -> Result<u32, &'static str> {
    let status_field = (dw3 >> 16) & 0xffff;
    let phase = status_field & 1 != 0;
    if phase != expected_phase {
        return Err("completion-phase");
    }
    if (dw3 & 0xffff) as u16 != expected_cid {
        return Err("completion-cid");
    }
    if status_field & 0xfffe != 0 {
        return Err("completion-status");
    }
    Ok(dw0)
}

/// Initialise the bound NVMe controller. On failure every partial resource is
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
    state.doorbell_stride = 4;
    state.frames = [0; OWNED_FRAMES];
    state.owned_count = 0;
    state.admin = QueueCursor::new(QUEUE_SIZE);
    state.io = QueueCursor::new(QUEUE_SIZE);
    state.next_cid = 0;
    state.initializing = true;
    let result = init_device(state, hhdm);
    state.initializing = false;
    if result.is_err() {
        let _ = reset_controller(state);
        disable_irq(state);
        let _ = release_frames(state);
        state.initialized = false;
        state.faulted = false;
        state.capacity = 0;
    }
    result
}

fn init_device(state: &mut NvmeState, hhdm: u64) -> Result<(), &'static str> {
    let bar0 = state.bar0_virt;
    let cap = mmio_read64(bar0 + REG_CAP);
    let version = mmio_read32(bar0 + REG_VS);
    let mqes = (cap & 0xffff) as u16;
    if (mqes as u32) + 1 < QUEUE_SIZE as u32 {
        return Err("queue-too-small");
    }
    let dstrd = ((cap >> 32) & 0xf) as u32;
    let stride = 4u32 << dstrd;
    if stride == 0 || stride > 64 {
        return Err("bad-doorbell-stride");
    }
    if (cap >> 37) & 1 == 0 {
        return Err("nvm-command-set-not-supported");
    }
    if (cap >> 48) & 0xf != 0 {
        return Err("unsupported-min-page-size");
    }
    let doorbell_end = DOORBELL_BASE + 3 * stride as u64 + 4;
    if doorbell_end > BAR0_PAGES * PAGE_BYTES {
        return Err("doorbell-out-of-range");
    }

    if !reset_controller(state) {
        return Err("reset-timeout");
    }
    mmio_write32(bar0 + REG_INTMS, 0xffff_ffff);
    let aqa = (QUEUE_SIZE as u32 - 1) | ((QUEUE_SIZE as u32 - 1) << 16);
    mmio_write32(bar0 + REG_AQA, aqa);

    own_frame(state, hhdm)?;
    own_frame(state, hhdm)?;
    own_frame(state, hhdm)?;
    own_frame(state, hhdm)?;
    own_frame(state, hhdm)?;
    let admin_sq = state.frames[FRAME_ADMIN_SQ];
    let admin_cq = state.frames[FRAME_ADMIN_CQ];
    let io_sq = state.frames[FRAME_IO_SQ];
    let io_cq = state.frames[FRAME_IO_CQ];
    let data_phys = state.frames[FRAME_DATA];
    mmio_write64(bar0 + REG_ASQ, admin_sq);
    mmio_write64(bar0 + REG_ACQ, admin_cq);
    if mmio_read64(bar0 + REG_ASQ) != admin_sq || mmio_read64(bar0 + REG_ACQ) != admin_cq {
        return Err("queue-address-readback");
    }
    mmio_write32(bar0 + REG_CC, CC_ENABLE | CC_IOSQES_64 | CC_IOCQES_16);
    let mut spins = 0u32;
    loop {
        let csts = mmio_read32(bar0 + REG_CSTS);
        if csts & CSTS_CFS != 0 {
            return Err("controller-fatal");
        }
        if csts & CSTS_RDY != 0 {
            break;
        }
        spins += 1;
        if spins >= READY_LIMIT {
            return Err("ready-timeout");
        }
        core::hint::spin_loop();
    }

    state.doorbell_stride = stride;
    state.version = version;
    state.admin = QueueCursor::new(QUEUE_SIZE);
    state.io = QueueCursor::new(QUEUE_SIZE);
    state.next_cid = 0;

    // Identify Controller (CNS 1): read the 20-byte serial number as
    // untrusted ASCII. Non-printable bytes clear it so it cannot match the
    // write option or inject bytes into the log.
    admin_command(
        state,
        hhdm,
        ADMIN_OP_IDENTIFY,
        0,
        CNS_IDENTIFY_CONTROLLER,
        0,
        data_phys,
    )
    .map_err(|_| "identify-controller-failed")?;
    let controller = (hhdm + data_phys) as *const u8;
    // SAFETY: controller points at the driver-owned 4096-byte data frame,
    // filled by the Identify Controller command; the serial is bytes 4..24.
    let mut serial = [0u8; 20];
    let mut serial_len = 0usize;
    while serial_len < 20 {
        let byte = unsafe { core::ptr::read_volatile(controller.add(4 + serial_len)) };
        if byte == 0 {
            break;
        }
        serial[serial_len] = byte;
        serial_len += 1;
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
        state.serial = serial;
        state.serial_len = serial_len;
    }

    // Identify namespace 1 and require 512-byte LBAs with no metadata.
    admin_command(
        state,
        hhdm,
        ADMIN_OP_IDENTIFY,
        1,
        CNS_IDENTIFY_NAMESPACE,
        0,
        data_phys,
    )
    .map_err(|_| "identify-failed")?;
    let identify = (hhdm + data_phys) as *const u8;
    // SAFETY: identify points at the driver-owned data frame, which the
    // Identify command filled with the 4096-byte namespace structure.
    let (nsze, flbas, metadata_bytes, lbads) = unsafe {
        let nsze = core::ptr::read_volatile(identify as *const u64);
        let flbas = core::ptr::read_volatile(identify.add(26));
        let index = (flbas & 0x0f) as usize;
        let lbaf = 128 + index * 16;
        let ms = core::ptr::read_volatile(identify.add(lbaf) as *const u16);
        let lbads = core::ptr::read_volatile(identify.add(lbaf + 2));
        (nsze, flbas, ms, lbads)
    };
    if metadata_bytes != 0 || lbads != 9 {
        return Err("unsupported-lba-format");
    }
    if nsze == 0 {
        return Err("zero-namespace");
    }

    // Request one I/O submission queue and one completion queue (IDs 1; 0 is admin).
    let queues = admin_command(
        state,
        hhdm,
        ADMIN_OP_SET_FEATURES,
        0,
        FID_NUMBER_OF_QUEUES,
        0,
        0,
    )
    .map_err(|_| "set-features-failed")?;
    let sq_count = ((queues >> 16) & 0xffff) as u32 + 1;
    let cq_count = (queues & 0xffff) as u32 + 1;
    if sq_count < 1 || cq_count < 1 {
        return Err("no-io-queues");
    }

    let mut fallback_reason: &'static str = "none";
    if crate::limine::blk_poll_requested() {
        fallback_reason = "option-poll";
    } else {
        match try_enable_msix(state) {
            Ok(()) => {}
            Err(msix_reason) => match try_enable_intx(state) {
                Ok(()) => fallback_reason = msix_reason,
                Err(intx_reason) => fallback_reason = intx_reason,
            },
        }
    }

    let ien = if state.irq_mode == IrqMode::Polled { 0 } else { 1 };
    admin_command(
        state,
        hhdm,
        ADMIN_OP_CREATE_CQ,
        0,
        1 | (((QUEUE_SIZE - 1) as u32) << 16),
        1 | (ien << 1),
        io_cq,
    )
    .map_err(|_| "create-cq-failed")?;
    admin_command(
        state,
        hhdm,
        ADMIN_OP_CREATE_SQ,
        0,
        1 | (((QUEUE_SIZE - 1) as u32) << 16),
        1 | (1 << 16),
        io_sq,
    )
    .map_err(|_| "create-sq-failed")?;

    state.capacity = nsze;
    state.initialized = true;
    state.faulted = false;
    let serial_buf = state.serial;
    let serial_text = core::str::from_utf8(&serial_buf[..state.serial_len]).unwrap_or("");
    kprintln!(
        "FORGEFRAME: nvme init address={:04x}:{:02x}:{:02x}.{} class=01/08/02 bar0=0x{:x} virt=0x{:x} pages={} controller-version=0x{:08x} queue-depth={} admin-sq=0x{:x} admin-cq=0x{:x} io-sq=0x{:x} io-cq=0x{:x} data=0x{:x} capacity-sectors={} serial={} lba-bytes=512 metadata-bytes=0 flbas=0x{:02x} completion={} polled={} dma-frames={} owned=yes irq={} irq-vector={} fallback-reason={} msix-entries={} io-sq-count={} io-cq-count={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        0u64,
        state.bar0_virt,
        BAR0_PAGES,
        state.version,
        state.admin.size,
        admin_sq,
        admin_cq,
        io_sq,
        io_cq,
        data_phys,
        state.capacity,
        serial_text,
        flbas,
        state.irq_mode.name(),
        yes_no(state.irq_mode == IrqMode::Polled),
        state.owned_count,
        if state.irq_mode == IrqMode::Intx {
            state.irq_line as u64
        } else if state.irq_mode == IrqMode::Msix {
            state.msix_cap.map(|cap| cap.bir as u64).unwrap_or(0)
        } else {
            0
        },
        idt::DISK_VECTOR,
        fallback_reason,
        state.msix_cap.map(|cap| cap.entries as u64).unwrap_or(0),
        sq_count,
        cq_count
    );
    Ok(())
}

fn admin_command(
    state: &mut NvmeState,
    hhdm: u64,
    opcode: u8,
    nsid: u32,
    cdw10: u32,
    cdw11: u32,
    data_phys: u64,
) -> Result<u32, BlkError> {
    let mut sqe = [0u32; 16];
    sqe[0] = opcode as u32;
    sqe[1] = nsid;
    sqe[6] = data_phys as u32;
    sqe[7] = (data_phys >> 32) as u32;
    sqe[10] = cdw10;
    sqe[11] = cdw11;
    submit(state, hhdm, 0, &mut sqe)
}

fn io_command(
    state: &mut NvmeState,
    hhdm: u64,
    opcode: u8,
    lba: u64,
    sectors: u16,
    data_phys: u64,
    prp2: u64,
) -> Result<u32, BlkError> {
    let mut sqe = [0u32; 16];
    sqe[0] = opcode as u32;
    sqe[1] = 1;
    sqe[6] = data_phys as u32;
    sqe[7] = (data_phys >> 32) as u32;
    sqe[8] = prp2 as u32;
    sqe[9] = (prp2 >> 32) as u32;
    sqe[10] = lba as u32;
    sqe[11] = (lba >> 32) as u32;
    if sectors > 0 {
        sqe[12] = (sectors - 1) as u32;
    }
    submit(state, hhdm, 1, &mut sqe)
}

fn submit(
    state: &mut NvmeState,
    hhdm: u64,
    qid: u16,
    sqe: &mut [u32; 16],
) -> Result<u32, BlkError> {
    if state.faulted || (!state.initialized && !(state.initializing && qid == 0)) {
        return Err(BlkError::NotReady);
    }
    let csts = mmio_read32(state.bar0_virt + REG_CSTS);
    if csts & CSTS_CFS != 0 || csts & CSTS_RDY == 0 {
        mark_faulted(state, "controller-fatal");
        return Err(BlkError::DeviceError);
    }
    let (sq_frame, cq_frame) = if qid == 0 {
        (FRAME_ADMIN_SQ, FRAME_ADMIN_CQ)
    } else {
        (FRAME_IO_SQ, FRAME_IO_CQ)
    };
    let (size, sq_tail, cq_head, cq_phase) = if qid == 0 {
        (
            state.admin.size,
            state.admin.sq_tail,
            state.admin.cq_head,
            state.admin.cq_phase,
        )
    } else {
        let io = state.io;
        (io.size, io.sq_tail, io.cq_head, io.cq_phase)
    };
    if size < 2 || sq_tail >= size || cq_head >= size {
        mark_faulted(state, "queue-cursor");
        return Err(BlkError::BadDeviceResponse);
    }
    let sq_phys = state.frames[sq_frame];
    let cq_phys = state.frames[cq_frame];
    if sq_phys == 0 || cq_phys == 0 {
        mark_faulted(state, "queue-frames");
        return Err(BlkError::NotReady);
    }

    let next_cid = state.next_cid.wrapping_add(1);
    let cid = if next_cid == 0 { 1 } else { next_cid };
    state.next_cid = cid;
    sqe[0] = (sqe[0] & 0xffff) | ((cid as u32) << 16);

    // SAFETY: the SQ frame is driver-owned, in the direct map, and holds
    // QUEUE_SIZE 64-byte entries; sq_tail was bounds-checked above.
    unsafe {
        let slot = (hhdm + sq_phys + sq_tail as u64 * 64) as *mut u32;
        let mut index = 0usize;
        while index < 16 {
            core::ptr::write_volatile(slot.add(index), sqe[index]);
            index += 1;
        }
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    #[cfg(feature = "nvme-gate-test")]
    let injected_timeout = TEST_TIMEOUT_NEXT.swap(false, Ordering::SeqCst);
    #[cfg(not(feature = "nvme-gate-test"))]
    let injected_timeout = false;

    if !injected_timeout {
        let new_tail = (sq_tail + 1) % size;
        let doorbell = state.bar0_virt
            + DOORBELL_BASE
            + (2 * qid as u64) * state.doorbell_stride as u64;
        // SAFETY: doorbell address is inside the verified 16 KiB register
        // window (validated at init); the register is 32-bit.
        unsafe {
            core::ptr::write_volatile(doorbell as *mut u32, new_tail as u32);
        }
        if qid == 0 {
            state.admin.sq_tail = new_tail;
        } else {
            state.io.sq_tail = new_tail;
        }
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    let entry_addr = (hhdm + cq_phys + cq_head as u64 * 16) as *const u32;
    let limit = if injected_timeout {
        TEST_POLL_LIMIT
    } else {
        POLL_LIMIT
    };
    let mut poll_only = state.irq_mode == IrqMode::Polled || injected_timeout;
    if poll_only {
        POLLED_OPS.fetch_add(1, Ordering::Relaxed);
    }
    let mut spins = 0u32;
    loop {
        core::sync::atomic::fence(Ordering::SeqCst);
        // SAFETY: cq_head < size and the CQ frame is driver-owned; DW3 is the
        // CID/status dword at offset 12 of the 16-byte completion entry.
        let dw3 = unsafe { core::ptr::read_volatile(entry_addr.add(3)) };
        let ready = (((dw3 >> 16) & 1) != 0) == cq_phase;
        if ready {
            // SAFETY: as above; DW0 is the command-specific result.
            let dw0 = unsafe { core::ptr::read_volatile(entry_addr) };
            match decode_cqe(dw0, dw3, cid, cq_phase) {
                Ok(result) => {
                    let next_head = (cq_head + 1) % size;
                    let next_phase = if next_head == 0 { !cq_phase } else { cq_phase };
                    let doorbell = state.bar0_virt
                        + DOORBELL_BASE
                        + (2 * qid as u64 + 1) * state.doorbell_stride as u64;
                    // SAFETY: same verified doorbell window as the SQ ring.
                    unsafe {
                        core::ptr::write_volatile(doorbell as *mut u32, next_head as u32);
                    }
                    if qid == 0 {
                        state.admin.cq_head = next_head;
                        state.admin.cq_phase = next_phase;
                    } else {
                        state.io.cq_head = next_head;
                        state.io.cq_phase = next_phase;
                    }
                    COMPLETED_REQUESTS.fetch_add(1, Ordering::Relaxed);
                    return Ok(result);
                }
                Err(reason) => {
                    kprintln!(
                        "FORGEFRAME: nvme cqe-error qid={} dw0=0x{:08x} dw3=0x{:08x} reason={}",
                        qid, dw0, dw3, reason
                    );
                    mark_faulted(state, reason);
                    return Err(BlkError::BadDeviceResponse);
                }
            }
        }
        spins = spins.wrapping_add(1);
        if spins & 0x3fff == 0 {
            let status = mmio_read32(state.bar0_virt + REG_CSTS);
            if status & CSTS_CFS != 0 || status & CSTS_RDY == 0 {
                mark_faulted(state, "controller-fatal");
                return Err(BlkError::DeviceError);
            }
        }
        if !poll_only && crate::sched::can_block_on_disk() {
            let generation = IRQ_GENERATION.load(Ordering::SeqCst);
            core::sync::atomic::fence(Ordering::SeqCst);
            // SAFETY: same CQ entry DW3 read before blocking.
            let again = unsafe { core::ptr::read_volatile(entry_addr.add(3)) };
            let ready_now = (((again >> 16) & 1) != 0) == cq_phase;
            if ready_now {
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
    state: &NvmeState,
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
    // Clear the data frame so a short or dishonest completion cannot expose
    // bytes from a previous request.
    // SAFETY: the data frame is driver-owned, in the direct map, 4096 bytes.
    unsafe {
        core::ptr::write_bytes((hhdm + data_phys) as *mut u8, 0, PAGE_BYTES as usize);
    }
    let (prp1, prp2) =
        plan_prp(data_phys, buffer.len() as u32).map_err(|_| BlkError::MisalignedBuffer)?;
    io_command(state, hhdm, IO_OP_READ, lba, sectors as u16, prp1, prp2)?;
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
    COMPLETED_SECTORS.fetch_add(sectors as u64, Ordering::Relaxed);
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
    let (prp1, prp2) =
        plan_prp(data_phys, buffer.len() as u32).map_err(|_| BlkError::MisalignedBuffer)?;
    io_command(state, hhdm, IO_OP_WRITE, lba, sectors as u16, prp1, prp2)?;
    COMPLETED_SECTORS.fetch_add(sectors as u64, Ordering::Relaxed);
    Ok(())
}

/// Issue an NVMe Flush for namespace 1 and wait for its completion.
pub fn flush() -> Result<(), BlkError> {
    let state = state_mut();
    if !state.initialized || state.faulted {
        return Err(BlkError::NotReady);
    }
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        return Err(BlkError::NotReady);
    };
    let _ = io_command(state, hhdm, IO_OP_FLUSH, 0, 0, 0, 0)?;
    Ok(())
}

/// Reset the controller, disable interrupts and free every driver-owned frame.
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
        return Ok(());
    }
    let previous = state.irq_mode.name();
    let reset_ok = reset_controller(state);
    disable_irq(state);
    let frames_before = state.owned_count;
    let freed = release_frames(state);
    state.initialized = false;
    state.faulted = false;
    state.capacity = 0;
    let remaining = state.owned_count;
    let csts = mmio_read32(state.bar0_virt + REG_CSTS);
    let ready_clear = csts & CSTS_RDY == 0;
    let pass = reset_ok && ready_clear && freed && remaining == 0;
    kprintln!(
        "FORGEFRAME: nvme teardown address={:04x}:{:02x}:{:02x}.{} reset={} ready-clear={} device-status=0x{:x} frames-freed={} owned-remaining={} pass={} previous-completion={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        yes_no(reset_ok && ready_clear),
        yes_no(ready_clear),
        csts,
        frames_before,
        remaining,
        yes_no(pass),
        previous
    );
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
        "FORGEFRAME: nvme stats label={} completion={} polled={} irq-count={} irq-generation={} polled-ops={} completed-requests={} completed-sectors={} faulted={} initialized={}",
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

/// PRP planning fixtures: single page, partial page, exact two-page crossing,
/// PRP-list refusal and misaligned PRP1. The hardware path uses the same
/// `plan_prp` with its page-aligned 4 KiB data frame.
pub fn log_prp_fixtures() -> (u32, u32) {
    let cases: [(&str, u64, u32, &str); 5] = [
        ("single-page", 0x1000, 4096, "single"),
        ("partial-page", 0x1080, 512, "single"),
        ("two-page", 0x1800, 4096, "two-page"),
        ("prp-list-required", 0x1000, 12288, "prp-list-required"),
        ("misaligned-prp1", 0x1002, 512, "misaligned-prp1"),
    ];
    let mut passed = 0u32;
    for (name, prp1, bytes, expected) in cases {
        let actual = match plan_prp(prp1, bytes) {
            Ok((_, 0)) => "single",
            Ok((_, second)) => {
                let page = prp1 & !(PAGE_BYTES - 1);
                if second == page + PAGE_BYTES {
                    "two-page"
                } else {
                    "bad-prp2"
                }
            }
            Err(reason) => reason,
        };
        let pass = actual == expected;
        if pass {
            passed += 1;
        }
        kprintln!(
            "FORGEFRAME: nvme prp fixture name={} expected={} actual={} pass={}",
            name,
            expected,
            actual,
            yes_no(pass)
        );
    }
    let total = cases.len() as u32;
    kprintln!(
        "FORGEFRAME: nvme prp fixtures passed={} total={} all-safe={}",
        passed,
        total,
        yes_no(passed == total)
    );
    (passed, total)
}

/// Malformed-completion fixtures: the same `decode_cqe` used on hardware is
/// fed synthetic success, phase, CID and status faults.
pub fn log_cqe_fixtures() -> (u32, u32) {
    let cases: [(&str, u32, u32, u16, bool, bool); 5] = [
        ("success", 0x1234_5678, 0x0001_0007, 7, true, true),
        ("phase-mismatch", 0x0000_0001, 0x0000_0007, 7, true, false),
        ("cid-mismatch", 0x0000_0002, 0x0001_0007, 8, true, false),
        ("status-error", 0x0000_0003, 0x0003_0007, 7, true, false),
        ("status-nonzero-high", 0x0000_0004, 0x4001_0007, 7, true, false),
    ];
    let mut passed = 0u32;
    for (name, dw0, dw3, cid, phase, expect_ok) in cases {
        let actual = match decode_cqe(dw0, dw3, cid, phase) {
            Ok(_) => "ok",
            Err(reason) => reason,
        };
        let expected = if expect_ok { "ok" } else { "error" };
        let pass = if expect_ok {
            actual == "ok"
        } else {
            actual != "ok"
        };
        if pass {
            passed += 1;
        }
        kprintln!(
            "FORGEFRAME: nvme cqe fixture name={} expected={} actual={} pass={}",
            name,
            expected,
            actual,
            yes_no(pass)
        );
    }
    let total = cases.len() as u32;
    kprintln!(
        "FORGEFRAME: nvme cqe fixtures passed={} total={} all-safe={}",
        passed,
        total,
        yes_no(passed == total)
    );
    (passed, total)
}
