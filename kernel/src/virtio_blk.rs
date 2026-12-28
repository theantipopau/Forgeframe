//! Milestone 3C: modern virtio 1.x PCI virtio-blk driver.
//!
//! One virtqueue (index 0), queue size at most 16, interrupt completion via
//! MSI-X when the device and platform support it, otherwise the legacy PCI INTx
//! line routed through the IOAPIC, and bounded sector requests (at most 8
//! sectors / 4096 bytes per request). A process waiting on a request blocks in
//! the scheduler with the CPU halted until the completion interrupt or a bounded
//! timeout; polling stays as the documented fallback (`forgeframe.blk=poll`,
//! boot/contexts without a blocking process, or interrupt failure/timeout).
//! All rings, request headers and data buffers are allocated from frames owned
//! by this driver; only their physical addresses are written into the virtqueue.
//! The device is untrusted: every used-ring index, descriptor id and used length
//! is bounds-checked before use, and the driver owns the frame list so teardown
//! returns every frame to the allocator.

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{cpu, idt, paging};
use crate::arch::x86_64::paging::Permissions;
use crate::ioapic;
use crate::kprintln;
use crate::memory::frames;
use crate::pci::{PciConfig, PciDevice, PCI_BAR_SLOT_BYTES, PCI_MMIO_VIRT_BASE};

pub const MAX_QUEUE_SIZE: u16 = 16;
pub const DATA_FRAMES: usize = 8;
pub const MAX_REQUEST_SECTORS: usize = DATA_FRAMES * 8;
pub const MAX_REQUEST_BYTES: usize = MAX_REQUEST_SECTORS * 512;
const _: () = assert!(MAX_REQUEST_BYTES == 32 * 1024); // fat32::MAX_BATCH_BYTES mirror
const SECTOR_BYTES: usize = 512;
const DMA_FRAME_COUNT: usize = 4 + DATA_FRAMES;
const FRAME_DESC: usize = 0;
const FRAME_AVAIL: usize = 1;
const FRAME_USED: usize = 2;
const FRAME_CONTROL: usize = 3;
const FRAME_DATA: usize = 4;
const POLL_LIMIT: u32 = 5_000_000;

// virtio status bits.
const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;
const STATUS_DEVICE_NEEDS_RESET: u8 = 64;
const STATUS_FAILED: u8 = 128;

// virtio descriptor flags.
const DESC_NEXT: u16 = 1;
const DESC_WRITE: u16 = 2;

// virtio-blk request types.
const BLK_T_IN: u32 = 0;
const BLK_T_OUT: u32 = 1;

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BlkError {
    NotReady,
    ZeroLength,
    PastEnd,
    MisalignedBuffer,
    TooLarge,
    DeviceError,
    Timeout,
    BadDeviceResponse,
    /// Physical-disk write protection (block layer only; never returned by
    /// the virtio-blk driver itself).
    WriteProtected,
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

struct VirtioBlkState {
    probed: bool,
    bus: u8,
    device: u8,
    function: u8,
    common_virt: u64,
    notify_virt: u64,
    notify_len: u32,
    notify_multiplier: u32,
    notify_addr: u64,
    device_virt: u64,
    config: PciConfig,
    irq_mode: IrqMode,
    isr_virt: u64,
    msix_cap: Option<MsixCap>,
    msix_table_virt: u64,
    irq_line: u8,
    irq_pin: u8,
    msix_enabled: bool,
    queue_size: u16,
    capacity: u64,
    initialized: bool,
    faulted: bool,
    avail_idx: u16,
    last_used: u16,
    frames: [u64; DMA_FRAME_COUNT],
    owned_count: usize,
}

impl VirtioBlkState {
    const fn new() -> Self {
        Self {
            probed: false,
            bus: 0,
            device: 0,
            function: 0,
            common_virt: 0,
            notify_virt: 0,
            notify_len: 0,
            notify_multiplier: 0,
            notify_addr: 0,
            device_virt: 0,
            config: PciConfig::legacy(),
            irq_mode: IrqMode::Polled,
            isr_virt: 0,
            msix_cap: None,
            msix_table_virt: 0,
            irq_line: 0xff,
            irq_pin: 0,
            msix_enabled: false,
            queue_size: 0,
            capacity: 0,
            initialized: false,
            faulted: false,
            avail_idx: 0,
            last_used: 0,
            frames: [0; DMA_FRAME_COUNT],
            owned_count: 0,
        }
    }
}

static mut STATE: VirtioBlkState = VirtioBlkState::new();
const PROBE_ABSENT: u64 = 0;
const PROBE_BOUND: u64 = 1;
const PROBE_FAILED: u64 = 2;
static PROBE_STATE: AtomicU64 = AtomicU64::new(PROBE_ABSENT);
static mut PROBE_REASON: &'static str = "no-device";
static IRQ_GENERATION: AtomicU64 = AtomicU64::new(0);
static IRQ_DELIVERED: AtomicU64 = AtomicU64::new(0);
static POLLED_OPS: AtomicU64 = AtomicU64::new(0);
static IRQ_FALLBACK_POLLS: AtomicU64 = AtomicU64::new(0);
static COMPLETED_REQUESTS: AtomicU64 = AtomicU64::new(0);
static COMPLETED_SECTORS: AtomicU64 = AtomicU64::new(0);

fn state_mut() -> &'static mut VirtioBlkState {
    // SAFETY: single core; driver probe runs during boot before interrupts,
    // and requests/teardown run under syscall or gate context with IF=0.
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

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Parse the modern PCI capabilities and map the referenced BAR pages.
///
/// This does not allocate DMA frames or touch the device after enabling
/// memory space and bus mastering; the gate calls [`init`] after recording its
/// baseline so every DMA frame is owned and freed by the driver lifecycle.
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
    if end.checked_sub(page_start).is_none()
        || (end - page_start) as u64 > PCI_BAR_SLOT_BYTES
    {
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
    let mut blk_cfg: Option<VirtioCap> = None;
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
                            if blk_cfg.is_some() {
                                return Err("duplicate-virtio-capability");
                            }
                            blk_cfg = Some(cap);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        } else if id == PCI_CAP_MSIX {
            // Parse MSI-X as untrusted input. A malformed table simply disables
            // MSI-X and leaves the legacy INTx / polling fallback in control.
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
    let blk_cfg = blk_cfg.ok_or("missing-device-capability")?;
    if common.length < 28 {
        return Err("bad-virtio-cap-length");
    }

    let mut regions: [Option<(u32, u32)>; 6] = [None; 6];
    for cap in [common, notify, blk_cfg] {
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
        let virt_base = PCI_MMIO_VIRT_BASE + bar as u64 * PCI_BAR_SLOT_BYTES;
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
            "FORGEFRAME: m3c mmio device={:04x}:{:02x}:{:02x}.{} bar={} phys=0x{:x} virt=0x{:x} pages={} pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes",
            0u16,
            device.bus,
            device.device,
            device.function,
            bar,
            bar_base + page_start,
            virt_base + page_start,
            pages
        );
    }

    let common_virt = mapped_virt[common.bar as usize] + common.offset as u64;
    let notify_virt = mapped_virt[notify.bar as usize] + notify.offset as u64;
    let device_virt = mapped_virt[blk_cfg.bar as usize] + blk_cfg.offset as u64;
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
    kprintln!(
        "FORGEFRAME: m3c pci command address={:04x}:{:02x}:{:02x}.{} memory=yes bus-master=yes readback=yes",
        0u16,
        device.bus,
        device.device,
        device.function
    );

    let state = state_mut();
    *state = VirtioBlkState::new();
    state.probed = true;
    state.bus = device.bus;
    state.device = device.device;
    state.function = device.function;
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

fn reset_device(state: &VirtioBlkState) -> bool {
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

fn own_frame(state: &mut VirtioBlkState, hhdm: u64) -> Result<u64, &'static str> {
    if state.owned_count >= DMA_FRAME_COUNT {
        return Err("dma-frame-list-full");
    }
    let Some(physical) = frames::alloc_frame() else {
        return Err("out-of-dma-frames");
    };
    // Record ownership before the frame is touched. Only these recorded frames
    // are ever used as virtqueue rings, headers or data buffers.
    state.frames[state.owned_count] = physical;
    state.owned_count += 1;
    // SAFETY: the frame was just allocated to this driver, is in the direct
    // map, and no other reference exists. Zeroing keeps rings deterministic.
    unsafe {
        core::ptr::write_bytes((hhdm + physical) as *mut u8, 0, 4096);
    }
    Ok(physical)
}

fn release_frames(state: &mut VirtioBlkState) -> bool {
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

/// Disable whichever interrupt path was enabled and return to polling mode.
fn disable_irq(state: &mut VirtioBlkState) {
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

fn try_enable_msix(state: &mut VirtioBlkState) -> Result<(), &'static str> {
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
    // Entry 0: APIC ID destination, fixed delivery mode, vector 68, unmasked.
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
    mmio_write16(state.common_virt + 16, VIRTIO_MSI_NO_VECTOR);
    state.msix_enabled = true;
    state.irq_mode = IrqMode::Msix;
    Ok(())
}

fn try_enable_intx(state: &mut VirtioBlkState) -> Result<(), &'static str> {
    if state.isr_virt == 0 {
        return Err("no-isr-capability");
    }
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
    state.irq_mode = IrqMode::Intx;
    Ok(())
}

/// Interrupt handler for vector 68. Runs with IF=0 in interrupt context: no
/// allocation, locking or printing is allowed. It clears the INTx ISR source
/// when needed and advances the completion generation that wakes disk waiters.
pub fn handle_irq() {
    // SAFETY: single core, handler runs between requests; fields are written
    // during init/teardown with interrupts disabled.
    let state = unsafe { &*core::ptr::addr_of!(STATE) };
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
    IRQ_GENERATION.fetch_add(1, Ordering::SeqCst);
}

pub fn irq_generation() -> u64 {
    IRQ_GENERATION.load(Ordering::SeqCst)
}

#[allow(dead_code)]
pub fn irq_count() -> u64 {
    IRQ_DELIVERED.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn completion_name() -> &'static str {
    state_mut().irq_mode.name()
}

#[allow(dead_code)]
pub fn polled_mode() -> bool {
    state_mut().irq_mode == IrqMode::Polled
}

/// Initialise the bound virtio-blk device: negotiate VIRTIO_F_VERSION_1, set
/// up one queue, allocate the five driver-owned DMA frames, and enable the
/// device. Returns a stable reason on failure and frees any partial ownership.
pub fn init(hhdm: u64) -> Result<(), &'static str> {
    let state = state_mut();
    if state.initialized {
        return Err("already-initialized");
    }
    if !state.probed {
        return Err("not-probed");
    }
    let result = init_device(state, hhdm);
    if result.is_err() {
        disable_irq(state);
        let _ = reset_device(state);
        let _ = release_frames(state);
        state.initialized = false;
    }
    result
}

fn init_device(state: &mut VirtioBlkState, hhdm: u64) -> Result<(), &'static str> {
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
    mmio_write32(common + 8, 0);
    mmio_write32(common + 12, 0);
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

    if mmio_read16(common + 18) < 1 {
        return Err("virtio-no-queues");
    }
    mmio_write16(common + 22, 0);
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

    let desc_phys = own_frame(state, hhdm)?;
    let avail_phys = own_frame(state, hhdm)?;
    let used_phys = own_frame(state, hhdm)?;
    let _control_phys = own_frame(state, hhdm)?;
    for _ in 0..DATA_FRAMES {
        let _data_phys = own_frame(state, hhdm)?;
    }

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

    let capacity_low = mmio_read32(state.device_virt) as u64;
    let capacity_high = mmio_read32(state.device_virt + 4) as u64;
    let capacity = (capacity_high << 32) | capacity_low;
    if capacity == 0 {
        return Err("virtio-zero-capacity");
    }

    // M5A: prefer MSI-X, then the legacy INTx line through the IOAPIC, then
    // polling. `forgeframe.blk=poll` forces the documented polling fallback.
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

    let driver_ok = STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK;
    mmio_write8(common + 20, driver_ok);
    let final_status = mmio_read8(common + 20);
    if final_status & driver_ok != driver_ok
        || final_status & (STATUS_FAILED | STATUS_DEVICE_NEEDS_RESET) != 0
    {
        return Err("virtio-driver-not-ok");
    }

    state.queue_size = queue_size;
    state.notify_addr = notify_addr;
    state.capacity = capacity;
    state.avail_idx = 0;
    state.last_used = 0;
    state.initialized = true;
    state.faulted = false;
    kprintln!(
        "FORGEFRAME: m3c virtio-blk init address={:04x}:{:02x}:{:02x}.{} transport=modern-pci device-features=0x{:08x}{:08x} guest-features=0x0000000100000000 feature-version-1=yes queue=0 queue-size={} desc=0x{:x} avail=0x{:x} used=0x{:x} control=0x{:x} data=0x{:x} capacity-sectors={} completion={} polled={} dma-frames={} owned=yes irq={} irq-vector={} fallback-reason={} msix-entries={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        features_high,
        features_low,
        queue_size,
        state.frames[FRAME_DESC],
        state.frames[FRAME_AVAIL],
        state.frames[FRAME_USED],
        state.frames[FRAME_CONTROL],
        state.frames[FRAME_DATA],
        capacity,
        state.irq_mode.name(),
        yes_no(state.irq_mode == IrqMode::Polled),
        state.owned_count,
        if state.irq_mode == IrqMode::Intx { state.irq_line as u64 } else if state.irq_mode == IrqMode::Msix { state.msix_cap.map(|cap| cap.bar as u64).unwrap_or(0) } else { 0 },
        idt::DISK_VECTOR,
        fallback_reason,
        state.msix_cap.map(|cap| cap.entries as u64).unwrap_or(0)
    );
    Ok(())
}

fn read_volatile_u64(address: u64) -> u64 {
    // SAFETY: address is in the verified uncached MMIO common config page and
    // is 8-byte aligned.
    unsafe { core::ptr::read_volatile(address as *const u64) }
}

/// Fail closed after a timeout or protocol violation. No further request is
/// accepted until teardown resets the device and frees its frames.
fn mark_faulted(state: &mut VirtioBlkState, reason: &'static str) {
    if !state.faulted {
        state.faulted = true;
        kprintln!(
            "FORGEFRAME: m3c virtio-blk fault reason={} action=refuse-until-reset",
            reason
        );
    }
}

/// Reset the device and free every driver-owned DMA frame.
pub fn teardown() -> Result<(), &'static str> {
    let state = state_mut();
    if !state.probed {
        return Err("not-probed");
    }
    if !state.initialized {
        let _ = release_frames(state);
        state.faulted = false;
        return Ok(());
    }
    let reset_ok = reset_device(state);
    let completion = state.irq_mode.name();
    disable_irq(state);
    let common = state.common_virt;
    mmio_write16(common + 28, 0);
    let status = mmio_read8(common + 20);
    let frames_before = state.owned_count;
    let freed = release_frames(state);
    state.initialized = false;
    state.faulted = false;
    let remaining = state.owned_count;
    let pass = reset_ok && status == 0 && freed && remaining == 0;
    kprintln!(
        "FORGEFRAME: m3c virtio-blk teardown address={:04x}:{:02x}:{:02x}.{} reset={} device-status={} frames-freed={} owned-remaining={} pass={} previous-completion={}",
        0u16,
        state.bus,
        state.device,
        state.function,
        yes_no(reset_ok && status == 0),
        status,
        frames_before,
        remaining,
        yes_no(pass),
        completion
    );
    if pass {
        Ok(())
    } else {
        Err("teardown-failed")
    }
}

pub fn is_initialized() -> bool {
    let state = state_mut();
    state.initialized && !state.faulted
}

pub fn capacity_sectors() -> u64 {
    state_mut().capacity
}

pub fn queue_size() -> u16 {
    state_mut().queue_size
}

fn validate_request(
    state: &VirtioBlkState,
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
    let end = lba.checked_add(sectors).ok_or(BlkError::PastEnd)?;
    if end > state.capacity {
        return Err(BlkError::PastEnd);
    }
    Ok(sectors as u32)
}

fn read_used_index(used: *const VirtqUsed) -> u16 {
    // SAFETY: used->idx is a valid 2-byte field in the driver-owned frame.
    unsafe { core::ptr::read_volatile(core::ptr::addr_of!((*used).idx)) }
}

/// Documented polling fallback. Stops as soon as the device advances the used
/// index; a stalled device faults and is refused until teardown/reset.
fn wait_polled(
    state: &mut VirtioBlkState,
    common: u64,
    used: *const VirtqUsed,
) -> Result<(), BlkError> {
    let mut spins = 0u32;
    loop {
        if read_used_index(used) != state.last_used {
            return Ok(());
        }
        spins = spins.wrapping_add(1);
        if spins >= POLL_LIMIT {
            mark_faulted(state, "timeout");
            return Err(BlkError::Timeout);
        }
        if spins & 0x3fff == 0 {
            let current = mmio_read8(common + 20);
            if current & (STATUS_FAILED | STATUS_DEVICE_NEEDS_RESET) != 0 {
                mark_faulted(state, "device-status-failed");
                return Err(BlkError::DeviceError);
            }
        }
        core::hint::spin_loop();
    }
}

fn submit(
    state: &mut VirtioBlkState,
    hhdm: u64,
    request_type: u32,
    lba: u64,
    data_len: usize,
) -> Result<(), BlkError> {
    if !state.initialized || state.faulted {
        return Err(BlkError::NotReady);
    }
    let common = state.common_virt;
    let status = mmio_read8(common + 20);
    if status & (STATUS_FAILED | STATUS_DEVICE_NEEDS_RESET) != 0 {
        mark_faulted(state, "device-status");
        return Err(BlkError::DeviceError);
    }
    if state.queue_size < 4
        || state.queue_size > MAX_QUEUE_SIZE
        || !state.queue_size.is_power_of_two()
    {
        mark_faulted(state, "queue-size");
        return Err(BlkError::BadDeviceResponse);
    }
    let queue_size = state.queue_size as usize;
    let desc_phys = state.frames[FRAME_DESC];
    let avail_phys = state.frames[FRAME_AVAIL];
    let used_phys = state.frames[FRAME_USED];
    let control_phys = state.frames[FRAME_CONTROL];
    let data_frames = (data_len + 4095) / 4096;
    if data_frames == 0 || data_frames > DATA_FRAMES || data_frames + 2 > queue_size {
        mark_faulted(state, "request-frames");
        return Err(BlkError::TooLarge);
    }
    let desc = (hhdm + desc_phys) as *mut VirtqDesc;
    let avail = (hhdm + avail_phys) as *mut VirtqAvail;
    let used = (hhdm + used_phys) as *const VirtqUsed;
    let control = (hhdm + control_phys) as *mut u8;

    if request_type == BLK_T_IN {
        // Clear every data frame before a read so a short or dishonest device
        // completion cannot expose bytes from a previous request.
        // SAFETY: each data frame is driver-owned, in the direct map, and
        // 4096 bytes long; data_frames is bounded by validate_request.
        for frame in 0..data_frames {
            let data_phys = state.frames[FRAME_DATA + frame];
            unsafe {
                core::ptr::write_bytes((hhdm + data_phys) as *mut u8, 0, 4096);
            }
        }
    }

    // SAFETY: all writes stay inside the driver-owned frames: control is one
    // 4096-byte frame, desc has MAX_QUEUE_SIZE entries, avail/used are one
    // frame each, and the data frames hold data_len bytes with at most
    // DATA_FRAMES descriptors. The chain has 1 + data_frames + 1 <= queue_size.
    unsafe {
        core::ptr::write_volatile(control as *mut u32, request_type);
        core::ptr::write_volatile(control.add(4) as *mut u32, 0);
        core::ptr::write_volatile(control.add(8) as *mut u64, lba);
        core::ptr::write_volatile(control.add(16), 0xff);

        let status_index = 1 + data_frames;
        core::ptr::write_volatile(
            desc.add(0),
            VirtqDesc {
                addr: control_phys,
                len: 16,
                flags: DESC_NEXT,
                next: 1,
            },
        );
        let mut remaining = data_len;
        for frame in 0..data_frames {
            let chunk_len = remaining.min(4096);
            remaining -= chunk_len;
            let data_phys = state.frames[FRAME_DATA + frame];
            let next = if frame + 1 < data_frames {
                (2 + frame) as u16
            } else {
                status_index as u16
            };
            let flags = if request_type == BLK_T_IN {
                DESC_NEXT | DESC_WRITE
            } else {
                DESC_NEXT
            };
            core::ptr::write_volatile(
                desc.add(1 + frame),
                VirtqDesc {
                    addr: data_phys,
                    len: chunk_len as u32,
                    flags,
                    next,
                },
            );
        }
        core::ptr::write_volatile(
            desc.add(status_index),
            VirtqDesc {
                addr: control_phys + 16,
                len: 1,
                flags: DESC_WRITE,
                next: 0,
            },
        );
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    let ring_slot = (state.avail_idx as usize) % queue_size;
    // SAFETY: ring_slot < queue_size <= MAX_QUEUE_SIZE; the avail ring has
    // MAX_QUEUE_SIZE entries and lives in the driver-owned avail frame.
    unsafe {
        let ring_pointer = core::ptr::addr_of_mut!((*avail).ring) as *mut u16;
        core::ptr::write_volatile(ring_pointer.add(ring_slot), 0);
    }
    state.avail_idx = state.avail_idx.wrapping_add(1);
    // SAFETY: avail->idx is a valid 2-byte field in the driver-owned frame.
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!((*avail).idx), state.avail_idx);
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    // SAFETY: notify_addr was bounds-checked against the mapped notify region.
    unsafe {
        core::ptr::write_volatile(state.notify_addr as *mut u16, 0);
    }
    core::sync::atomic::fence(Ordering::SeqCst);

    let target = state.last_used.wrapping_add(1);
    if state.irq_mode == IrqMode::Polled {
        POLLED_OPS.fetch_add(1, Ordering::Relaxed);
        wait_polled(state, common, used)?;
    } else {
        // Record the generation after notification, before the used-ring check.
        // If a completion interrupt is delivered while this process blocks,
        // the scheduler wakes it; a stale generation causes one more harmless
        // block. On timeout or in a context that cannot block, fall back to
        // the documented polled wait.
        let mut wait_generation = IRQ_GENERATION.load(Ordering::SeqCst);
        loop {
            if read_used_index(used) != state.last_used {
                break;
            }
            if !crate::sched::can_block_on_disk() {
                POLLED_OPS.fetch_add(1, Ordering::Relaxed);
                wait_polled(state, common, used)?;
                break;
            }
            if crate::sched::block_current_on_disk(wait_generation) {
                IRQ_FALLBACK_POLLS.fetch_add(1, Ordering::Relaxed);
                POLLED_OPS.fetch_add(1, Ordering::Relaxed);
                wait_polled(state, common, used)?;
                break;
            }
            if read_used_index(used) != state.last_used {
                break;
            }
            wait_generation = IRQ_GENERATION.load(Ordering::SeqCst);
        }
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    // SAFETY: same used->idx field; read after the completion fence.
    let seen = read_used_index(used);
    if seen != target {
        mark_faulted(state, "used-index");
        return Err(BlkError::BadDeviceResponse);
    }
    let used_slot = (state.last_used as usize) % queue_size;
    // SAFETY: used_slot < queue_size <= MAX_QUEUE_SIZE, and the used ring has
    // MAX_QUEUE_SIZE entries inside the driver-owned used frame.
    let element = unsafe {
        let ring_pointer = core::ptr::addr_of!((*used).ring) as *const VirtqUsedElem;
        core::ptr::read_volatile(ring_pointer.add(used_slot))
    };
    if element.id != 0 {
        mark_faulted(state, "descriptor-id");
        return Err(BlkError::BadDeviceResponse);
    }
    let expected_len = if request_type == BLK_T_IN {
        data_len as u32 + 1
    } else {
        1
    };
    if element.len != expected_len {
        mark_faulted(state, "used-length");
        return Err(BlkError::BadDeviceResponse);
    }
    // SAFETY: control + 16 is the status byte inside the driver-owned control
    // frame; the device was allowed to write exactly this byte.
    let block_status = unsafe { core::ptr::read_volatile(control.add(16)) };
    state.last_used = state.last_used.wrapping_add(1);
    COMPLETED_REQUESTS.fetch_add(1, Ordering::Relaxed);
    if block_status != 0 {
        return Err(BlkError::DeviceError);
    }
    COMPLETED_SECTORS.fetch_add((data_len / SECTOR_BYTES) as u64, Ordering::Relaxed);
    Ok(())
}

/// Read `buffer.len()` bytes (a positive multiple of 512, 512-byte aligned,
/// at most 32768 bytes) from `lba` sectors.
pub fn read_sectors(lba: u64, buffer: &mut [u8]) -> Result<(), BlkError> {
    let state = state_mut();
    let _ = validate_request(state, lba, buffer.as_ptr() as u64, buffer.len())?;
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        return Err(BlkError::NotReady);
    };
    submit(state, hhdm, BLK_T_IN, lba, buffer.len())?;
    let mut copied = 0usize;
    for frame in 0..((buffer.len() + 4095) / 4096) {
        let data_phys = state.frames[FRAME_DATA + frame];
        let chunk_len = (buffer.len() - copied).min(4096);
        // SAFETY: submit succeeded for this request length, which
        // validate_request bounded to MAX_REQUEST_BYTES, and each data frame
        // is driver-owned and in the direct map. The caller's slice is valid
        // for the full buffer length.
        unsafe {
            core::ptr::copy_nonoverlapping(
                (hhdm + data_phys) as *const u8,
                buffer.as_mut_ptr().add(copied),
                chunk_len,
            );
        }
        copied += chunk_len;
    }
    Ok(())
}

/// Write `buffer.len()` bytes (a positive multiple of 512, 512-byte aligned,
/// at most 32768 bytes) to `lba` sectors.
pub fn write_sectors(lba: u64, buffer: &[u8]) -> Result<(), BlkError> {
    let state = state_mut();
    let _ = validate_request(state, lba, buffer.as_ptr() as u64, buffer.len())?;
    let Some(hhdm) = crate::limine::hhdm_offset() else {
        return Err(BlkError::NotReady);
    };
    let mut copied = 0usize;
    for frame in 0..((buffer.len() + 4095) / 4096) {
        let data_phys = state.frames[FRAME_DATA + frame];
        let chunk_len = (buffer.len() - copied).min(4096);
        // SAFETY: same bounds as `read_sectors`; the caller's slice is
        // readable for the full buffer length and the data frames are owned.
        unsafe {
            core::ptr::copy_nonoverlapping(
                buffer.as_ptr().add(copied),
                (hhdm + data_phys) as *mut u8,
                chunk_len,
            );
        }
        copied += chunk_len;
    }
    submit(state, hhdm, BLK_T_OUT, lba, buffer.len())
}

/// M5A gate summary: completion mode, interrupt/blocking counters and fallback
/// counts from this boot. Printed outside interrupt context at gate exit.
#[cfg(feature = "m4e-gate-test")]
pub fn log_stats(label: &str) {
    let state = state_mut();
    kprintln!(
        "FORGEFRAME: m5a blk stats label={} completion={} polled={} irq-count={} irq-generation={} blocked-waits={} irq-wakeups={} timeout-wakeups={} idle-wait-halts={} polled-ops={} fallback-polls={} completed-requests={} completed-sectors={} msix-entries={} intx-line={}",
        label,
        state.irq_mode.name(),
        yes_no(state.irq_mode == IrqMode::Polled),
        IRQ_DELIVERED.load(Ordering::Relaxed),
        IRQ_GENERATION.load(Ordering::SeqCst),
        crate::sched::disk_block_count(),
        crate::sched::disk_irq_wakeup_count(),
        crate::sched::disk_timeout_wakeup_count(),
        crate::sched::disk_idle_halt_count(),
        POLLED_OPS.load(Ordering::Relaxed),
        IRQ_FALLBACK_POLLS.load(Ordering::Relaxed),
        COMPLETED_REQUESTS.load(Ordering::Relaxed),
        COMPLETED_SECTORS.load(Ordering::Relaxed),
        state.msix_cap.map(|cap| cap.entries as u64).unwrap_or(0),
        state.irq_line as u64
    );
}
