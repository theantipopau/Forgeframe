//! Block backend dispatch: modern virtio-blk is preferred when present, then
//! NVMe, then AHCI (SATA). The layer owns the physical-disk write protection
//! window for the protected backends (NVMe and AHCI): writes are accepted only
//! inside the mounted partition (or whole disk) reported by the filesystem
//! mount, and only while the mount is writable. Reads never change protection
//! state.
//!
//! All errors use the shared `virtio_blk::BlkError` values so existing
//! filesystem and gate code keeps one error vocabulary.

#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use crate::virtio_blk::BlkError;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    None,
    VirtioBlk,
    Nvme,
    Ahci,
}

static VIRTIO_BOUND: AtomicBool = AtomicBool::new(false);
static NVME_BOUND: AtomicBool = AtomicBool::new(false);
static AHCI_BOUND: AtomicBool = AtomicBool::new(false);
static WINDOW_SET: AtomicBool = AtomicBool::new(false);
static WINDOW_START: AtomicU64 = AtomicU64::new(0);
static WINDOW_END: AtomicU64 = AtomicU64::new(0);
static READ_ONLY: AtomicBool = AtomicBool::new(true);

pub fn note_virtio_blk_bound() {
    VIRTIO_BOUND.store(true, Ordering::SeqCst);
}

pub fn note_nvme_bound() {
    NVME_BOUND.store(true, Ordering::SeqCst);
}

pub fn note_ahci_bound() {
    AHCI_BOUND.store(true, Ordering::SeqCst);
}

pub fn backend() -> Backend {
    if VIRTIO_BOUND.load(Ordering::SeqCst) {
        Backend::VirtioBlk
    } else if NVME_BOUND.load(Ordering::SeqCst) {
        Backend::Nvme
    } else if AHCI_BOUND.load(Ordering::SeqCst) {
        Backend::Ahci
    } else {
        Backend::None
    }
}

/// True for a physical disk that is mounted read-only by default (NVMe, AHCI).
pub fn is_protected_backend() -> bool {
    matches!(backend(), Backend::Nvme | Backend::Ahci)
}

/// True only when the NVMe controller serial matches the
/// `forgeframe.nvme_write=<serial>` boot option byte for byte.
pub fn nvme_write_selected() -> bool {
    if backend() != Backend::Nvme {
        return false;
    }
    let Some(selected) = crate::limine::nvme_write_serial() else {
        return false;
    };
    !selected.is_empty() && selected == crate::nvme::serial().as_bytes()
}

/// True only when the active protected backend's disk serial matches the
/// `forgeframe.nvme_write=<serial>` boot option byte for byte.
pub fn write_selected() -> bool {
    match backend() {
        Backend::Nvme => nvme_write_selected(),
        Backend::Ahci => {
            let Some(selected) = crate::limine::nvme_write_serial() else {
                return false;
            };
            !selected.is_empty() && selected == crate::ahci::serial().as_bytes()
        }
        _ => false,
    }
}

/// Serial of the active protected backend, or an empty string.
pub fn serial() -> &'static str {
    match backend() {
        Backend::Nvme => crate::nvme::serial(),
        Backend::Ahci => crate::ahci::serial(),
        _ => "",
    }
}

pub fn backend_name() -> &'static str {
    match backend() {
        Backend::VirtioBlk => "virtio-blk",
        Backend::Nvme => "nvme",
        Backend::Ahci => "ahci",
        Backend::None => "none",
    }
}

pub fn is_bound() -> bool {
    backend() != Backend::None
}

pub fn is_initialized() -> bool {
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::is_initialized(),
        Backend::Nvme => crate::nvme::is_initialized(),
        Backend::Ahci => crate::ahci::is_initialized(),
        Backend::None => false,
    }
}

pub fn init(hhdm: u64) -> Result<(), &'static str> {
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::init(hhdm),
        Backend::Nvme => crate::nvme::init(hhdm),
        Backend::Ahci => crate::ahci::init(hhdm),
        Backend::None => Err("no-device"),
    }
}

pub fn teardown() -> Result<(), &'static str> {
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::teardown(),
        Backend::Nvme => crate::nvme::teardown(),
        Backend::Ahci => crate::ahci::teardown(),
        Backend::None => Err("no-device"),
    }
}

pub fn capacity_sectors() -> u64 {
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::capacity_sectors(),
        Backend::Nvme => crate::nvme::capacity_sectors(),
        Backend::Ahci => crate::ahci::capacity_sectors(),
        Backend::None => 0,
    }
}

/// Protected backends only: accept writes only in `[start, end)` logical
/// blocks. The filesystem mount calls this after probing the partition table
/// and before any metadata write. Whole-disk mounts pass `[0, capacity)`.
pub fn set_write_window(start: u64, end: u64) {
    WINDOW_START.store(start, Ordering::SeqCst);
    WINDOW_END.store(end, Ordering::SeqCst);
    WINDOW_SET.store(true, Ordering::SeqCst);
}

pub fn clear_write_window() {
    WINDOW_SET.store(false, Ordering::SeqCst);
}

/// Protected backends only: a read-only mount (dirty volume, read-only GPT
/// attribute, non-Forgeframe partition, missing option or mismatched serial)
/// refuses every write through the block layer.
pub fn set_read_only(read_only: bool) {
    READ_ONLY.store(read_only, Ordering::SeqCst);
}

pub fn write_protected() -> bool {
    READ_ONLY.load(Ordering::SeqCst)
}

fn write_allowed(lba: u64, sectors: u64) -> bool {
    if READ_ONLY.load(Ordering::SeqCst) {
        return false;
    }
    if !WINDOW_SET.load(Ordering::SeqCst) {
        return false;
    }
    let start = WINDOW_START.load(Ordering::SeqCst);
    let end = WINDOW_END.load(Ordering::SeqCst);
    let Some(finish) = lba.checked_add(sectors) else {
        return false;
    };
    lba >= start && finish <= end
}

/// Read `buffer.len()` bytes (a positive multiple of 512) from `lba`.
pub fn read_sectors(lba: u64, buffer: &mut [u8]) -> Result<(), BlkError> {
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::read_sectors(lba, buffer),
        Backend::Nvme => crate::nvme::read_sectors(lba, buffer),
        Backend::Ahci => crate::ahci::read_sectors(lba, buffer),
        Backend::None => Err(BlkError::NotReady),
    }
}

/// Write `buffer.len()` bytes (a positive multiple of 512) to `lba`. On a
/// protected backend (NVMe, AHCI) every write must fall inside the active
/// write window and the mount must be writable; otherwise the request fails
/// with `WriteProtected` and no device command is issued.
pub fn write_sectors(lba: u64, buffer: &[u8]) -> Result<(), BlkError> {
    if !buffer.is_empty() && buffer.len() % 512 == 0 {
        let sectors = (buffer.len() / 512) as u64;
        if is_protected_backend() && !write_allowed(lba, sectors) {
            return Err(BlkError::WriteProtected);
        }
    }
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::write_sectors(lba, buffer),
        Backend::Nvme => crate::nvme::write_sectors(lba, buffer),
        Backend::Ahci => crate::ahci::write_sectors(lba, buffer),
        Backend::None => Err(BlkError::NotReady),
    }
}

/// Persist all completed writes. NVMe and AHCI issue a flush command;
/// virtio-blk has no flush request in this driver and returns Ok once the queue
/// is idle.
pub fn flush() -> Result<(), BlkError> {
    match backend() {
        Backend::VirtioBlk => {
            if crate::virtio_blk::is_initialized() {
                Ok(())
            } else {
                Err(BlkError::NotReady)
            }
        }
        Backend::Nvme => crate::nvme::flush(),
        Backend::Ahci => crate::ahci::flush(),
        Backend::None => Err(BlkError::NotReady),
    }
}

pub fn handle_irq() {
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::handle_irq(),
        Backend::Nvme => crate::nvme::handle_irq(),
        Backend::Ahci => crate::ahci::handle_irq(),
        Backend::None => {}
    }
}

pub fn irq_generation() -> u64 {
    match backend() {
        Backend::VirtioBlk => crate::virtio_blk::irq_generation(),
        Backend::Nvme => crate::nvme::irq_generation(),
        Backend::Ahci => crate::ahci::irq_generation(),
        Backend::None => 0,
    }
}
