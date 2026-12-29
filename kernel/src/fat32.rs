//! Milestone 3D: FAT32 volume driver and untrusted-volume validation.
//!
//! This module treats the scratch disk as untrusted input. Mount validation
//! checks the MBR/whole-disk layout, BPB geometry, FAT32 minimum cluster count,
//! FSInfo signatures, both FAT copies, directory entry bounds, LFN checksums,
//! cluster chain loops, out-of-range chains, cross-linked chains and lost
//! clusters before exposing the volume. Every cluster reference is bounded;
//! no malformed value can index outside the volume or fault the kernel.
//!
//! Write safety: data clusters are written first, then both FAT copies are
//! updated, then the directory entry is written. Deletion reverses it: the
//! directory entry is marked deleted first, then the FAT chain is freed in both
//! copies. All operations are synchronous to the caller: M5A virtio-blk
//! completes by MSI-X/INTx interrupts while the task blocks in the scheduler,
//! with bounded polling fallback; no allocation happens in interrupt context
//! and the filesystem lock is held by the caller (see `vfs.rs` / `sched.rs`),
//! never across a return to user mode.
//!
//! Fixed timestamp for every FAT short entry: 1980-01-01 00:00:00
//! (DOS date 0x0021, time 0x0000). Documented limits: 63 UTF-16 code units per
//! name component (LFN, at most 5 entries), 128-byte path in `vfs.rs`, 64 MiB
//! maximum file size, 64 MiB scratch disk (126,976 clusters of 512 bytes).

#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, Ordering};

use crate::kprintln;

pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_NAME_UNITS: usize = 63;
pub const MAX_NAME_BYTES: usize = 256;
pub const MAX_IO_BYTES: usize = 4096;
const READ_AHEAD_BYTES: usize = 32768;
const WRITE_BACK_BYTES: usize = 65536;
// Mirrors virtio_blk::MAX_REQUEST_BYTES (8 data frames * 8 sectors * 512
// bytes = 32768); duplicated so gate images that compile fat32 without
// virtio_blk (M2B, M3A, M3B, M4A, M4B, M4D) still build. The const assert in
// virtio_blk.rs keeps the two values equal.
const MAX_BATCH_BYTES: usize = 32 * 1024;
pub const MAX_DIR_DEPTH: usize = 16;
pub const MAX_NEW_CLUSTERS: usize = 16;
pub const MAX_LFN_ENTRIES: usize = 5;
pub const FIXED_DATE: u16 = 0x0021; // 1980-01-01
pub const FIXED_TIME: u16 = 0x0000; // 00:00:00
pub const CLEAN_SHUTDOWN_MASK: u32 = 0x0800_0000;
pub const FAT_EOC_MIN: u32 = 0x0FFF_FFF8;
pub const FAT_BAD: u32 = 0x0FFF_FFF7;
pub const FAT32_MIN_CLUSTERS: u64 = 65525;
pub const MAX_SUPPORTED_CLUSTERS: u32 = 524_286;

pub const FIXED_TIMESTAMP_TEXT: &str = "1980-01-01 00:00:00";
static FALLBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// One FAT short-entry timestamp set. FAT stores local time with 2-second
/// resolution; the access field is a date only. Creation also has a tenths
/// field (kept at 0 because the resolution is 2 seconds).
#[derive(Clone, Copy)]
pub struct FatEntryStamp {
    pub create_tenths: u8,
    pub create_time: u16,
    pub create_date: u16,
    pub access_date: u16,
    pub write_time: u16,
    pub write_date: u16,
}

impl FatEntryStamp {
    pub fn now() -> Self {
        let (time, date) = current_dos_datetime();
        Self {
            create_tenths: 0,
            create_time: time,
            create_date: date,
            access_date: date,
            write_time: time,
            write_date: date,
        }
    }

    pub fn renamed_from(entry: &ScannedEntry) -> Self {
        let (time, date) = current_dos_datetime();
        Self {
            create_tenths: entry.create_tenths,
            create_time: entry.create_time,
            create_date: entry.create_date,
            access_date: date,
            write_time: time,
            write_date: date,
        }
    }
}

/// Convert days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

/// Encode a UTC epoch plus the configured fixed offset into DOS date/time.
/// Values outside the FAT range 1980-01-01..2107-12-31 23:59:58 are clamped.
pub fn dos_datetime_for_epoch(epoch_seconds: u64, timezone_minutes: i64) -> (u16, u16) {
    let local = epoch_seconds as i64 + timezone_minutes * 60;
    let local = local.max(0);
    let days = local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    if year < 1980 {
        return (0, 0x0021);
    }
    if year > 2107 || (year == 2107 && (month > 12 || day > 31)) {
        let time = (23u16 << 11) | (59u16 << 5) | 29u16;
        return (time, ((2107 - 1980) as u16) << 9 | (12u16 << 5) | 31u16);
    }
    let hour = (secs / 3600) as u16;
    let minute = ((secs % 3600) / 60) as u16;
    let second = (secs % 60) as u16;
    let date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | day as u16;
    let time = (hour << 11) | (minute << 5) | (second / 2);
    (time, date)
}

/// Current wall-clock DOS time and date. If the RTC was invalid at boot the
/// fixed 1980-01-01 00:00:00 value is used and logged once.
pub fn current_dos_datetime() -> (u16, u16) {
    let (seconds, _, timezone_minutes, rtc_valid) = crate::rtc::wall_time();
    if !rtc_valid {
        if !FALLBACK_LOGGED.swap(true, Ordering::SeqCst) {
            kprintln!(
                "FORGEFRAME: m5c fat timestamp source=fixed reason=rtc-invalid value={} action=clamp-fixed",
                FIXED_TIMESTAMP_TEXT
            );
        }
        return (FIXED_TIME, FIXED_DATE);
    }
    dos_datetime_for_epoch(seconds, timezone_minutes)
}

/// Trait over a 512-byte-sector block device. All buffers are 512-aligned by
/// callers (SectorBuf); runtime uses virtio-blk, fixtures use a sparse map.
pub trait BlockIo {
    fn capacity_sectors(&self) -> u64;
    fn read_sector(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), &'static str>;
    fn write_sector(&mut self, lba: u64, data: &[u8; 512]) -> Result<(), &'static str>;

    fn read_sectors_batch(&mut self, lba: u64, out: &mut [u8]) -> Result<(), &'static str> {
        if out.is_empty() || out.len() % 512 != 0 {
            return Err("invalid-length");
        }
        let mut sector = [0u8; 512];
        for (index, chunk) in out.chunks_mut(512).enumerate() {
            self.read_sector(lba + index as u64, &mut sector)?;
            chunk.copy_from_slice(&sector);
        }
        Ok(())
    }

    fn write_sectors_batch(&mut self, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        if data.is_empty() || data.len() % 512 != 0 {
            return Err("invalid-length");
        }
        for (index, chunk) in data.chunks(512).enumerate() {
            let mut sector = [0u8; 512];
            sector.copy_from_slice(chunk);
            self.write_sector(lba + index as u64, &sector)?;
        }
        Ok(())
    }

    /// Runtime backend only: confine writes to the mounted partition (or whole
    /// disk) before the first metadata write. Fixture I/O ignores it.
    fn set_write_window(&mut self, _start_lba: u64, _end_lba: u64) {}

    /// Runtime backend only: apply or lift physical-disk write protection for
    /// a read-only mount (dirty volume, read-only GPT attribute, etc.).
    fn apply_write_protection(&mut self, _read_only: bool) {}
}

#[repr(align(512))]
pub struct SectorBuf(pub [u8; 512]);

impl SectorBuf {
    pub const fn zero() -> Self {
        Self([0u8; 512])
    }
}

#[derive(Clone, Copy)]
struct FatCache {
    valid: bool,
    dirty: bool,
    lba: u64,
    data: [u8; 512],
}

impl FatCache {
    const EMPTY: Self = Self {
        valid: false,
        dirty: false,
        lba: 0,
        data: [0u8; 512],
    };
}

#[derive(Clone, Copy)]
struct DirCache {
    valid: bool,
    dirty: bool,
    lba: u64,
    data: [u8; 512],
}

impl DirCache {
    const EMPTY: Self = Self {
        valid: false,
        dirty: false,
        lba: 0,
        data: [0u8; 512],
    };
}

#[repr(align(512))]
struct ReadCacheData([u8; READ_AHEAD_BYTES]);

#[repr(align(512))]
struct WriteCacheData([u8; WRITE_BACK_BYTES]);

struct ReadCache {
    valid: bool,
    first_cluster: u32,
    file_size: u32,
    start: u64,
    len: usize,
    data: ReadCacheData,
}

impl ReadCache {
    const fn empty() -> Self {
        Self {
            valid: false,
            first_cluster: 0,
            file_size: 0,
            start: 0,
            len: 0,
            data: ReadCacheData([0u8; READ_AHEAD_BYTES]),
        }
    }
}

struct WriteCache {
    valid: bool,
    dirty: bool,
    dir_cluster: u32,
    short_slot: u32,
    start: u64,
    len: usize,
    cursor: FileCursor,
    data: WriteCacheData,
}

impl WriteCache {
    const fn empty() -> Self {
        Self {
            valid: false,
            dirty: false,
            dir_cluster: 0,
            short_slot: 0,
            start: 0,
            len: 0,
            cursor: FileCursor::EMPTY,
            data: WriteCacheData([0u8; WRITE_BACK_BYTES]),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    WholeDisk,
    Mbr,
    Gpt,
}

#[derive(Clone, Copy)]
pub struct FatVolume {
    pub mounted: bool,
    pub read_only: bool,
    pub dirty_on_mount: bool,
    pub source: SourceKind,
    pub partition_type: u8,
    pub partition_lba: u64,
    pub partition_sectors: u64,
    pub base_lba: u64,
    pub total_sectors: u32,
    pub bytes_per_sector: u16,
    pub sectors_per_cluster: u8,
    pub cluster_bytes: u32,
    pub reserved_sectors: u16,
    pub num_fats: u8,
    pub fat_start_lba: u64,
    pub fat_size_sectors: u32,
    pub data_start_lba: u64,
    pub cluster_count: u32,
    pub root_cluster: u32,
    pub fsinfo_lba: u64,
    pub media: u8,
    pub fsinfo_free_hint: u32,
    pub fsinfo_next_hint: u32,
    pub hints_ignored: bool,
    pub next_free_hint: u32,
    /// True when the mounted GPT partition has the Forgeframe type GUID.
    pub forgeframe_partition: bool,
    /// Why the mount is read-write or read-only (logged for NVMe).
    pub write_rule: &'static str,
    /// Live free-cluster count kept in memory: computed once at mount, then
    /// adjusted arithmetically by every FAT allocation/free transition. Never
    /// recomputed by a FAT scan on unlink, fsync or unmount.
    pub free_clusters: u32,
    cache: [FatCache; 4],
    cache_next: u8,
    dirent_cache: DirCache,
    write_back: bool,
}

impl FatVolume {
    pub const EMPTY: Self = Self {
        mounted: false,
        read_only: true,
        dirty_on_mount: false,
        source: SourceKind::WholeDisk,
        partition_type: 0,
        partition_lba: 0,
        partition_sectors: 0,
        base_lba: 0,
        total_sectors: 0,
        bytes_per_sector: 512,
        sectors_per_cluster: 0,
        cluster_bytes: 0,
        reserved_sectors: 0,
        num_fats: 0,
        fat_start_lba: 0,
        fat_size_sectors: 0,
        data_start_lba: 0,
        cluster_count: 0,
        root_cluster: 0,
        fsinfo_lba: 0,
        media: 0,
        fsinfo_free_hint: u32::MAX,
        fsinfo_next_hint: u32::MAX,
        hints_ignored: false,
        next_free_hint: 2,
        forgeframe_partition: false,
        write_rule: "unmounted",
        free_clusters: 0,
        cache: [FatCache::EMPTY; 4],
        cache_next: 0,
        dirent_cache: DirCache::EMPTY,
        write_back: false,
    };

    pub fn max_cluster(&self) -> u32 {
        self.cluster_count + 1
    }

    fn cache_clear(&mut self) {
        for entry in self.cache.iter_mut() {
            *entry = FatCache::EMPTY;
        }
        self.dirent_cache = DirCache::EMPTY;
    }
}

// ---------------------------------------------------------------------------
// Runtime virtio-blk backend and global mounted volume.
// ---------------------------------------------------------------------------

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
struct VirtioIo;

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
impl BlockIo for VirtioIo {
    fn capacity_sectors(&self) -> u64 {
        crate::block::capacity_sectors()
    }

    fn set_write_window(&mut self, start_lba: u64, end_lba: u64) {
        crate::block::set_write_window(start_lba, end_lba);
    }

    fn apply_write_protection(&mut self, read_only: bool) {
        crate::block::set_read_only(read_only);
    }

    #[inline(never)]
    fn read_sector(&mut self, lba: u64, out: &mut [u8; 512]) -> Result<(), &'static str> {
        // Block requests need a 512-byte-aligned buffer; FAT helpers often pass
        // plain stack arrays, so bounce through an aligned SectorBuf.
        let mut bounce = SectorBuf::zero();
        crate::block::read_sectors(lba, &mut bounce.0[..]).map_err(|_| "io-error")?;
        out.copy_from_slice(&bounce.0);
        Ok(())
    }

    #[inline(never)]
    fn write_sector(&mut self, lba: u64, data: &[u8; 512]) -> Result<(), &'static str> {
        let mut bounce = SectorBuf::zero();
        bounce.0.copy_from_slice(data);
        crate::block::write_sectors(lba, &bounce.0[..]).map_err(|_| "io-error")
    }

    fn read_sectors_batch(&mut self, lba: u64, out: &mut [u8]) -> Result<(), &'static str> {
        if out.is_empty() || out.len() % 512 != 0 || out.len() > MAX_BATCH_BYTES {
            return Err("invalid-length");
        }
        if out.as_ptr() as usize % 512 == 0 && out.len() <= 4096 {
            return crate::block::read_sectors(lba, out).map_err(|_| "io-error");
        }
        let mut sector = [0u8; 512];
        for (index, chunk) in out.chunks_mut(512).enumerate() {
            self.read_sector(lba + index as u64, &mut sector)?;
            chunk.copy_from_slice(&sector);
        }
        Ok(())
    }

    fn write_sectors_batch(&mut self, lba: u64, data: &[u8]) -> Result<(), &'static str> {
        if data.is_empty() || data.len() % 512 != 0 || data.len() > MAX_BATCH_BYTES {
            return Err("invalid-length");
        }
        if data.as_ptr() as usize % 512 == 0 && data.len() <= 4096 {
            return crate::block::write_sectors(lba, data).map_err(|_| "io-error");
        }
        let mut sector = [0u8; 512];
        for (index, chunk) in data.chunks(512).enumerate() {
            sector.copy_from_slice(chunk);
            self.write_sector(lba + index as u64, &sector)?;
        }
        Ok(())
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
static mut RUNTIME_READ_CACHE: ReadCache = ReadCache::empty();
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
static mut RUNTIME_WRITE_CACHE: WriteCache = WriteCache::empty();
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
static WRITE_EPOCH: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);
/// M5A evidence: number of full FAT free-cluster scans performed. The runtime
/// mount seeds it once; unlink/close/fsync/flush/unmount never scan.
static FULL_FAT_SCANS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Number of full FAT free-cluster scans since boot (mount only for M5A).
pub fn full_fat_scan_count() -> u32 {
    FULL_FAT_SCANS.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
static mut RUNTIME_VOLUME: FatVolume = FatVolume::EMPTY;
/// Reason the runtime mount was refused, or an empty string after a mount.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
static mut LAST_MOUNT_REFUSAL: &str = "";

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn runtime_volume_mut() -> Option<&'static mut FatVolume> {
    // SAFETY: single core; every metadata change is serialised by the kernel
    // filesystem lock and reads happen with IF=0 inside a syscall.
    let volume = unsafe { &mut *core::ptr::addr_of_mut!(RUNTIME_VOLUME) };
    if volume.mounted {
        Some(volume)
    } else {
        None
    }
}

/// Reason the last runtime mount was refused, or an empty string.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub fn last_mount_refusal() -> &'static str {
    // SAFETY: single core, written once during boot before the gate runs.
    unsafe { *core::ptr::addr_of!(LAST_MOUNT_REFUSAL) }
}

pub fn is_mounted() -> bool {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        // SAFETY: reading the mounted flag only; single core.
        return unsafe { (*core::ptr::addr_of!(RUNTIME_VOLUME)).mounted };
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        false
    }
}

pub fn is_read_only() -> bool {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        // SAFETY: reading the read-only flag only; single core.
        return unsafe { (*core::ptr::addr_of!(RUNTIME_VOLUME)).read_only };
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        true
    }
}

pub fn runtime_root_cluster() -> Option<u32> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let volume = runtime_volume_mut()?;
        return Some(volume.root_cluster);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        None
    }
}

/// Mount the virtual disk at `/disk`. Writability is decided from the volume
/// state, GPT read-only attribute, partition type GUID and NVMe write option
/// before any write; read-only mounts leave the disk untouched and read-write
/// mounts clear the clean-shutdown bit in both FAT copies.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub fn mount_runtime() -> Result<(), &'static str> {
    let mut io = VirtioIo;
    let capacity = io.capacity_sectors();
    let mut volume = FatVolume::EMPTY;
    volume.cache_clear();
    match validate_and_mount(&mut volume, &mut io, capacity, true) {
        Ok(()) => {
            volume.write_back = true;
            // SAFETY: single core, only called once at boot or in the M3D gate.
            unsafe {
                *core::ptr::addr_of_mut!(RUNTIME_VOLUME) = volume;
                *core::ptr::addr_of_mut!(LAST_MOUNT_REFUSAL) = "";
            }
            runtime_cache_clear();
            let info = runtime_volume_info();
            log_mount_success(&info);
            if crate::block::is_protected_backend() {
                let option = if crate::limine::nvme_write_serial().is_some() {
                    "present"
                } else {
                    "absent"
                };
                let label = match crate::block::backend() {
                    crate::block::Backend::Ahci => "ahci",
                    _ => "nvme",
                };
                kprintln!(
                    "FORGEFRAME: {} mount-rule source={} partition-lba={} partition-sectors={} forgeframe-guid={} serial={} option={} serial-match={} write-protect={} action={} reason={}",
                    label,
                    source_name(info.source),
                    info.partition_lba,
                    info.partition_sectors,
                    if info.forgeframe_partition { "yes" } else { "no" },
                    crate::block::serial(),
                    option,
                    if crate::block::write_selected() { "yes" } else { "no" },
                    if info.read_only { "yes" } else { "no" },
                    if info.read_only { "read-only" } else { "read-write" },
                    info.write_rule
                );
            }
            Ok(())
        }
        Err(reason) => {
            // SAFETY: single core, set before the gate reads it.
            unsafe {
                *core::ptr::addr_of_mut!(LAST_MOUNT_REFUSAL) = reason;
            }
            // Log the cluster count when the volume was refused for having too
            // few FAT32 clusters (the geometry already computed it).
            let attempted = last_attempted_cluster_count();
            let clusters = if attempted != 0 { attempted } else { volume.cluster_count };
            kprintln!(
                "FORGEFRAME: m3d fat mount refused reason={} clusters={} capacity-sectors={} action=unmounted",
                reason,
                clusters,
                capacity
            );
            Err(reason)
        }
    }
}

#[derive(Clone, Copy)]
pub struct MountInfo {
    pub source: SourceKind,
    pub partition_type: u8,
    pub partition_lba: u64,
    pub partition_sectors: u64,
    pub total_sectors: u32,
    pub sectors_per_cluster: u8,
    pub cluster_count: u32,
    pub fat_start_lba: u64,
    pub fat_size_sectors: u32,
    pub data_start_lba: u64,
    pub root_cluster: u32,
    pub fsinfo_free_hint: u32,
    pub fsinfo_next_hint: u32,
    pub hints_ignored: bool,
    pub dirty: bool,
    pub read_only: bool,
    pub clean_bit_set: bool,
    pub forgeframe_partition: bool,
    pub write_rule: &'static str,
}

pub fn runtime_volume_info() -> MountInfo {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        // SAFETY: reading immutable geometry; single core.
        let v = unsafe { &*core::ptr::addr_of!(RUNTIME_VOLUME) };
        return MountInfo {
            source: v.source,
            partition_type: v.partition_type,
            partition_lba: v.partition_lba,
            partition_sectors: v.partition_sectors,
            total_sectors: v.total_sectors,
            sectors_per_cluster: v.sectors_per_cluster,
            cluster_count: v.cluster_count,
            fat_start_lba: v.fat_start_lba,
            fat_size_sectors: v.fat_size_sectors,
            data_start_lba: v.data_start_lba,
            root_cluster: v.root_cluster,
            fsinfo_free_hint: v.fsinfo_free_hint,
            fsinfo_next_hint: v.fsinfo_next_hint,
            hints_ignored: v.hints_ignored,
            dirty: v.dirty_on_mount,
            read_only: v.read_only,
            clean_bit_set: !v.dirty_on_mount,
            forgeframe_partition: v.forgeframe_partition,
            write_rule: v.write_rule,
        };
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        MountInfo {
            source: SourceKind::WholeDisk,
            partition_type: 0,
            partition_lba: 0,
            partition_sectors: 0,
            total_sectors: 0,
            sectors_per_cluster: 0,
            cluster_count: 0,
            fat_start_lba: 0,
            fat_size_sectors: 0,
            data_start_lba: 0,
            root_cluster: 0,
            fsinfo_free_hint: 0,
            fsinfo_next_hint: 0,
            hints_ignored: true,
            dirty: false,
            read_only: true,
            clean_bit_set: false,
            forgeframe_partition: false,
            write_rule: "unmounted",
        }
    }
}

fn source_name(source: SourceKind) -> &'static str {
    match source {
        SourceKind::Mbr => "mbr",
        SourceKind::WholeDisk => "whole-disk",
        SourceKind::Gpt => "gpt",
    }
}

pub fn log_mount_success(info: &MountInfo) {
    let source = source_name(info.source);
    kprintln!(
        "FORGEFRAME: m3d fat mount source={} partition-type=0x{:02x} partition-lba={} partition-sectors={} total-sectors={} bytes-per-sector=512 sectors-per-cluster={} clusters={} fat-lba={} fat-sectors={} data-lba={} root-cluster={} fsinfo-free-hint={} fsinfo-next-hint={} hints=untrusted-hints-only hints-ignored={} dirty={} write-protect={} clean-bit-set={} action={} fixed-timestamp={} max-file-bytes={} max-name-units={}",
        source,
        info.partition_type,
        info.partition_lba,
        info.partition_sectors,
        info.total_sectors,
        info.sectors_per_cluster,
        info.cluster_count,
        info.fat_start_lba,
        info.fat_size_sectors,
        info.data_start_lba,
        info.root_cluster,
        info.fsinfo_free_hint,
        info.fsinfo_next_hint,
        if info.hints_ignored { "yes" } else { "no" },
        if info.dirty { "yes" } else { "no" },
        if info.read_only { "yes" } else { "no" },
        if info.clean_bit_set { "yes" } else { "no" },
        if info.read_only && info.dirty { "read-only" } else if info.read_only { "read-only" } else { "read-write" },
        FIXED_TIMESTAMP_TEXT,
        MAX_FILE_BYTES,
        MAX_NAME_UNITS
    );
}

/// Persist the in-memory free-cluster count and next-free hint to both FSInfo
/// sectors without a FAT scan and without changing the clean-shutdown bit.
fn write_fsinfo(volume: &mut FatVolume, io: &mut dyn BlockIo) -> Result<(), &'static str> {
    let max = volume.max_cluster();
    let free = volume.free_clusters.min(volume.cluster_count);
    let next_free = if free == 0
        || volume.next_free_hint < 2
        || volume.next_free_hint > max
    {
        u32::MAX
    } else {
        volume.next_free_hint
    };
    let mut fsinfo = SectorBuf::zero();
    io.read_sector(volume.fsinfo_lba, &mut fsinfo.0)?;
    write_u32_le(&mut fsinfo.0, 488, free);
    write_u32_le(&mut fsinfo.0, 492, next_free);
    io.write_sector(volume.fsinfo_lba, &fsinfo.0)?;
    let backup_fsi = volume.base_lba + 7;
    if backup_fsi < volume.base_lba + volume.reserved_sectors as u64
        && backup_fsi != volume.fsinfo_lba
    {
        let _ = io.write_sector(backup_fsi, &fsinfo.0);
    }
    volume.fsinfo_free_hint = free;
    volume.fsinfo_next_hint = next_free;
    Ok(())
}

/// Flush runtime filesystem state and persist FSInfo from the in-memory free
/// count and next-free hint, without changing the clean-shutdown bit and
/// without scanning the FAT. Used by `fsync` on a writable disk descriptor.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub fn sync_runtime() -> Result<(), &'static str> {
    let mut io = VirtioIo;
    let Some(volume) = runtime_volume_mut() else {
        return Err("not-mounted");
    };
    if volume.read_only {
        return Err("read-only");
    }
    write_cache_flush(volume)?;
    flush_fs_caches(volume, &mut io)?;
    write_fsinfo(volume, &mut io)
}

#[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
pub fn sync_runtime() -> Result<(), &'static str> {
    Err("not-mounted")
}

/// Flush deferred write-back data, cached FAT/directory metadata and FSInfo
/// (from the in-memory count and hint, no FAT scan). Used when a writable disk
/// descriptor is closed and when a runtime unlink persists its metadata.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub fn flush_runtime() -> Result<(), &'static str> {
    let mut io = VirtioIo;
    let Some(volume) = runtime_volume_mut() else {
        return Err("not-mounted");
    };
    if volume.read_only {
        return Err("read-only");
    }
    write_cache_flush(volume)?;
    flush_fs_caches(volume, &mut io)?;
    write_fsinfo(volume, &mut io)
}

#[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
pub fn flush_runtime() -> Result<(), &'static str> {
    Err("not-mounted")
}

/// Clean unmount: compute the real free cluster count, update FSInfo, set the
/// clean-shutdown bit in both FAT copies, and clear the mounted state. A dirty
/// volume stays read-only and untouched (no fsck, no clean bit change).
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub fn unmount_clean() -> Result<(), &'static str> {
    let mut io = VirtioIo;
    let volume = match runtime_volume_mut() {
        Some(volume) => volume,
        None => return Err("not-mounted"),
    };
    if volume.read_only {
        kprintln!(
            "FORGEFRAME: m3d fat unmount clean-bit=unchanged write-protect=yes reason=dirty-bit-or-read-only action=leave-dirty copies=2"
        );
        volume.mounted = false;
        volume.cache_clear();
        runtime_cache_clear();
        return Ok(());
    }
    write_cache_flush(volume)?;
    flush_fs_caches(volume, &mut io)?;
    write_fsinfo(volume, &mut io)?;
    let free = volume.fsinfo_free_hint;
    let next_free = volume.fsinfo_next_hint;
    set_clean_bit(volume, &mut io, true)?;
    kprintln!(
        "FORGEFRAME: m3d fat unmount clean-bit=set clean-copies=2 fsinfo-free={} fsinfo-next-free={} clusters={} dirty=no write-protect=no action=clean",
        free,
        next_free,
        volume.cluster_count
    );
    volume.mounted = false;
    volume.cache_clear();
    Ok(())
}

#[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
pub fn unmount_clean() -> Result<(), &'static str> {
    Err("not-mounted")
}

// ---------------------------------------------------------------------------
// Endian helpers.
// ---------------------------------------------------------------------------

fn read_u16_le(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn read_u32_le(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn write_u16_le(data: &mut [u8], offset: usize, value: u16) {
    let bytes = value.to_le_bytes();
    data[offset] = bytes[0];
    data[offset + 1] = bytes[1];
}

fn write_u32_le(data: &mut [u8], offset: usize, value: u32) {
    let bytes = value.to_le_bytes();
    data[offset] = bytes[0];
    data[offset + 1] = bytes[1];
    data[offset + 2] = bytes[2];
    data[offset + 3] = bytes[3];
}

// ---------------------------------------------------------------------------
// Geometry and untrusted mount validation.
// ---------------------------------------------------------------------------

struct Bpb {
    source: SourceKind,
    partition_type: u8,
    partition_lba: u64,
    partition_sectors: u64,
    total_sectors: u32,
    reserved: u16,
    num_fats: u8,
    fat_size: u32,
    sectors_per_cluster: u8,
    root_cluster: u32,
    fsinfo_sector: u16,
    media: u8,
    data_start_rel: u32,
    cluster_count: u32,
    read_only_attribute: bool,
    forgeframe_type: bool,
}

fn parse_bpb(
    boot: &[u8; 512],
    capacity: u64,
    source: SourceKind,
    partition_type: u8,
    partition_lba: u64,
    partition_sectors: u64,
) -> Result<Bpb, &'static str> {
    if boot[510] != 0x55 || boot[511] != 0xAA {
        return Err("bad-boot-signature");
    }
    let bytes_per_sector = read_u16_le(boot, 11);
    if bytes_per_sector != 512 {
        return Err("unsupported-sector-size");
    }
    let spc = boot[13];
    if spc == 0 || spc > 128 || (spc & (spc - 1)) != 0 {
        return Err("bad-sectors-per-cluster");
    }
    let reserved = read_u16_le(boot, 14);
    if reserved == 0 {
        return Err("bad-reserved-sectors");
    }
    let num_fats = boot[16];
    if num_fats != 2 {
        return Err("bad-num-fats");
    }
    let root_entries = read_u16_le(boot, 17);
    if root_entries != 0 {
        return Err("bad-root-entries");
    }
    let total16 = read_u16_le(boot, 19);
    if total16 != 0 {
        return Err("bad-total16");
    }
    let media = boot[21];
    let fat16 = read_u16_le(boot, 22);
    if fat16 != 0 {
        return Err("bad-fat16-size");
    }
    let total32 = read_u32_le(boot, 32);
    if total32 == 0 {
        return Err("bad-total-sectors");
    }
    if partition_lba.checked_add(total32 as u64).map_or(true, |end| end > capacity)
        || total32 as u64 > partition_sectors
    {
        return Err("total-exceeds-disk");
    }
    let fat_size = read_u32_le(boot, 36);
    if fat_size == 0 {
        return Err("bad-fat-size");
    }
    let ext_flags = read_u16_le(boot, 40);
    if ext_flags != 0 {
        return Err("unsupported-mirroring-disabled");
    }
    let fs_version = read_u16_le(boot, 42);
    if fs_version != 0 {
        return Err("bad-fs-version");
    }
    let root_cluster = read_u32_le(boot, 44);
    let fsinfo_sector = read_u16_le(boot, 48);
    if fsinfo_sector == 0 || fsinfo_sector >= reserved {
        return Err("bad-fsinfo-sector");
    }
    let fat_total = (num_fats as u64)
        .checked_mul(fat_size as u64)
        .ok_or("bad-fat-size")?;
    let data_start_rel = (reserved as u64)
        .checked_add(fat_total)
        .ok_or("bad-fat-size")?;
    if data_start_rel >= total32 as u64 {
        return Err("bad-fat-size");
    }
    let data_sectors = total32 as u64 - data_start_rel;
    let cluster_count = data_sectors / spc as u64;
    // SAFETY: single-core mount diagnostic; IF=0.
    unsafe { *core::ptr::addr_of_mut!(ATTEMPTED_CLUSTERS) = cluster_count.min(u32::MAX as u64) as u32; }
    if cluster_count < FAT32_MIN_CLUSTERS {
        return Err("not-fat32-clusters");
    }
    if cluster_count > 0x0FFF_FFF5 {
        return Err("cluster-count-too-large");
    }
    if cluster_count > MAX_SUPPORTED_CLUSTERS as u64 {
        return Err("volume-too-large");
    }
    let required_fat_sectors = ((cluster_count + 2) * 4 + 511) / 512;
    if (fat_size as u64) < required_fat_sectors {
        return Err("fat-too-small");
    }
    let max_cluster = cluster_count as u32 + 1;
    if root_cluster < 2 || root_cluster > max_cluster {
        return Err("bad-root-cluster");
    }
    Ok(Bpb {
        source,
        partition_type,
        partition_lba,
        partition_sectors,
        total_sectors: total32,
        reserved,
        num_fats,
        fat_size,
        sectors_per_cluster: spc,
        root_cluster,
        fsinfo_sector,
        media,
        data_start_rel: data_start_rel as u32,
        cluster_count: cluster_count as u32,
        read_only_attribute: false,
        forgeframe_type: false,
    })
}

#[derive(Clone, Copy)]
pub struct GptProbe {
    pub partition_lba: u64,
    pub partition_sectors: u64,
    pub read_only: bool,
    pub forgeframe_type: bool,
}

/// GPT partition type GUID for a Forgeframe data partition:
/// `F08E6A52-4B1D-4C8E-9A37-6D2F1C5B8E40` in GPT mixed-endian byte order.
/// Only a partition with this type is mounted. Every other type (EFI System,
/// Microsoft Reserved, Microsoft basic data/NTFS, recovery, and the rest) is
/// ignored so a real PC disk never mounts a Windows partition by accident.
/// On NVMe and AHCI the partition mounts read-only unless the controller
/// serial also matches `forgeframe.nvme_write=<serial>`.
pub const GPT_FORGEFRAME_DATA_GUID: [u8; 16] = [
    0x52, 0x6a, 0x8e, 0xf0, 0x1d, 0x4b, 0x8e, 0x4c, 0x9a, 0x37, 0x6d, 0x2f, 0x1c, 0x5b,
    0x8e, 0x40,
];
const GPT_MAX_ENTRIES: u32 = 128;
const GPT_MAX_ENTRY_BYTES: u32 = 16384;

fn read_u64_le(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ])
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= byte as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = 0xedb8_8320 ^ (crc >> 1);
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
    }
    crc
}

/// Read-only GPT parse of the primary header at LBA 1. Every field is bounded
/// and both CRCs are checked before the single Forgeframe partition is
/// selected. Other entries, such as an EFI System Partition on the release
/// disk or Windows/system/recovery partitions on a real PC, are ignored. If no
/// entry has the Forgeframe type GUID, nothing is mounted and the reason is
/// returned. The read-only attribute bit (bit 60) makes the mount read-only.
/// No sector is ever written here.
fn parse_gpt(
    io: &mut dyn BlockIo,
    capacity: u64,
    header: &[u8; 512],
) -> Result<GptProbe, &'static str> {
    if &header[0..8] != b"EFI PART" {
        return Err("bad-gpt-signature");
    }
    if read_u32_le(header, 8) != 0x0001_0000 {
        return Err("bad-gpt-revision");
    }
    let header_size = read_u32_le(header, 12) as usize;
    if header_size < 92 || header_size > 512 {
        return Err("bad-gpt-header-size");
    }
    let stored_crc = read_u32_le(header, 16);
    let mut partial = crc32_update(0xffff_ffff, &header[0..16]);
    partial = crc32_update(partial, &[0u8; 4]);
    partial = crc32_update(partial, &header[20..header_size]);
    if !partial != stored_crc {
        return Err("bad-gpt-header-crc");
    }
    if read_u32_le(header, 20) != 0 {
        return Err("bad-gpt-reserved");
    }
    let current_lba = read_u64_le(header, 24);
    let backup_lba = read_u64_le(header, 32);
    let first_usable = read_u64_le(header, 40);
    let last_usable = read_u64_le(header, 48);
    let entries_lba = read_u64_le(header, 72);
    let entry_count = read_u32_le(header, 80);
    let entry_size = read_u32_le(header, 84);
    let entries_crc = read_u32_le(header, 88);
    if current_lba != 1 {
        return Err("bad-gpt-current-lba");
    }
    if backup_lba < 2 || backup_lba >= capacity || backup_lba == current_lba {
        return Err("bad-gpt-backup-lba");
    }
    if first_usable < 2
        || last_usable < first_usable
        || last_usable >= backup_lba
        || last_usable >= capacity
    {
        return Err("bad-gpt-usable-range");
    }
    if entry_count == 0 || entry_count > GPT_MAX_ENTRIES {
        return Err("bad-gpt-entry-count");
    }
    if entry_size != 128 && entry_size != 256 && entry_size != 512 {
        return Err("bad-gpt-entry-size");
    }
    let Some(entries_bytes) = entry_count.checked_mul(entry_size) else {
        return Err("bad-gpt-entry-count");
    };
    if entries_bytes > GPT_MAX_ENTRY_BYTES {
        return Err("bad-gpt-entry-count");
    }
    let entries_sectors = ((entries_bytes as u64) + 511) / 512;
    if entries_lba < 2 {
        return Err("bad-gpt-entry-lba");
    }
    let Some(entries_end) = entries_lba.checked_add(entries_sectors) else {
        return Err("bad-gpt-entry-lba");
    };
    if entries_end > backup_lba {
        return Err("bad-gpt-entry-lba");
    }

    let mut crc = 0xffff_ffffu32;
    let mut used_count = 0u32;
    let mut forgeframe_count = 0u32;
    let mut chosen_first = 0u64;
    let mut chosen_last = 0u64;
    let mut chosen_attrs = 0u64;
    let entries_per_sector = 512u32 / entry_size;
    let total_sectors = entries_sectors as usize;
    let mut sector_index = 0usize;
    while sector_index < total_sectors {
        let mut sector = SectorBuf::zero();
        io.read_sector(entries_lba + sector_index as u64, &mut sector.0)?;
        let remaining = entries_bytes as usize - sector_index * 512;
        let crc_len = remaining.min(512);
        crc = crc32_update(crc, &sector.0[..crc_len]);
        let mut slot = 0u32;
        while slot < entries_per_sector {
            let entry_index = sector_index as u32 * entries_per_sector + slot;
            if entry_index >= entry_count {
                break;
            }
            let offset = (slot * entry_size) as usize;
            let entry = &sector.0[offset..offset + entry_size as usize];
            let unused = entry[0..16].iter().all(|&byte| byte == 0);
            if !unused {
                used_count += 1;
                if entry[0..16] == GPT_FORGEFRAME_DATA_GUID {
                    forgeframe_count += 1;
                    if forgeframe_count == 1 {
                        chosen_first = read_u64_le(entry, 32);
                        chosen_last = read_u64_le(entry, 40);
                        chosen_attrs = read_u64_le(entry, 48);
                    }
                }
            }
            slot += 1;
        }
        sector_index += 1;
    }
    if !crc != entries_crc {
        return Err("bad-gpt-entries-crc");
    }
    if used_count == 0 {
        return Err("gpt-no-partition");
    }
    if forgeframe_count == 0 {
        return Err("gpt-no-forgeframe-partition");
    }
    if forgeframe_count > 1 {
        return Err("gpt-multiple-partitions");
    }
    if chosen_first < first_usable
        || chosen_last > last_usable
        || chosen_first > chosen_last
        || chosen_first < 2
        || chosen_last >= capacity
    {
        return Err("gpt-partition-out-of-range");
    }
    let Some(partition_sectors) = chosen_last
        .checked_sub(chosen_first)
        .and_then(|delta| delta.checked_add(1))
    else {
        return Err("gpt-partition-out-of-range");
    };
    Ok(GptProbe {
        partition_lba: chosen_first,
        partition_sectors,
        read_only: (chosen_attrs >> 60) & 1 != 0,
        forgeframe_type: true,
    })
}

/// Gate helper: run only the read-only GPT parser against a synthetic or host
/// image (the FAT boot sector is not validated here).
pub fn probe_gpt_fixture(io: &mut dyn BlockIo, capacity: u64) -> Result<GptProbe, &'static str> {
    if capacity < 4 {
        return Err("disk-too-small");
    }
    let mut header = SectorBuf::zero();
    io.read_sector(1, &mut header.0)?;
    parse_gpt(io, capacity, &header.0)
}

fn probe_geometry(
    io: &mut dyn BlockIo,
    capacity: u64,
) -> Result<(Bpb, [u8; 512]), &'static str> {
    if capacity < 4 {
        return Err("disk-too-small");
    }
    let mut first = SectorBuf::zero();
    io.read_sector(0, &mut first.0)?;
    if first.0[510] != 0x55 || first.0[511] != 0xAA {
        return Err("bad-boot-signature");
    }
    // GPT protective MBR partition or GPT header signature at LBA 1.
    let mut protective = false;
    for i in 0..4 {
        if first.0[446 + i * 16 + 4] == 0xEE {
            protective = true;
        }
    }
    let mut second = SectorBuf::zero();
    if capacity > 1 {
        io.read_sector(1, &mut second.0)?;
    }
    if protective || &second.0[0..8] == b"EFI PART" {
        let gpt = parse_gpt(io, capacity, &second.0)?;
        let mut boot = SectorBuf::zero();
        io.read_sector(gpt.partition_lba, &mut boot.0)?;
        let mut bpb = parse_bpb(
            &boot.0,
            capacity,
            SourceKind::Gpt,
            0xEE,
            gpt.partition_lba,
            gpt.partition_sectors,
        )?;
        bpb.read_only_attribute = gpt.read_only;
        bpb.forgeframe_type = gpt.forgeframe_type;
        return Ok((bpb, boot.0));
    }
    let mut partitions = 0usize;
    let mut chosen_type = 0u8;
    let mut chosen_lba = 0u32;
    let mut chosen_sectors = 0u32;
    for i in 0..4 {
        let base = 446 + i * 16;
        let ptype = first.0[base + 4];
        let lba = read_u32_le(&first.0, base + 8);
        let count = read_u32_le(&first.0, base + 12);
        if ptype != 0 || lba != 0 || count != 0 {
            partitions += 1;
            chosen_type = ptype;
            chosen_lba = lba;
            chosen_sectors = count;
        }
    }
    if partitions > 1 {
        return Err("mbr-multiple-partitions");
    }
    if partitions == 1 {
        if chosen_type != 0x0B && chosen_type != 0x0C {
            return Err("unsupported-partition-type");
        }
        if chosen_lba < 1 || chosen_sectors == 0 {
            return Err("partition-out-of-range");
        }
        let end = (chosen_lba as u64)
            .checked_add(chosen_sectors as u64)
            .ok_or("partition-out-of-range")?;
        if end > capacity {
            return Err("partition-out-of-range");
        }
        let mut boot = SectorBuf::zero();
        io.read_sector(chosen_lba as u64, &mut boot.0)?;
        let bpb = parse_bpb(
            &boot.0,
            capacity,
            SourceKind::Mbr,
            chosen_type,
            chosen_lba as u64,
            chosen_sectors as u64,
        )?;
        return Ok((bpb, boot.0));
    }
    // Superfloppy: the FAT32 boot sector is at LBA 0.
    let bpb = parse_bpb(
        &first.0,
        capacity,
        SourceKind::WholeDisk,
        0,
        0,
        capacity,
    )?;
    Ok((bpb, first.0))
}

// Cluster ownership bitmap: one bit per cluster, supporting up to 524,286
// clusters (the maximum supported volume). Cleared before every validation.
static mut OWNED_BITS: [u8; 65536] = [0u8; 65536];
static mut ATTEMPTED_CLUSTERS: u32 = 0;

pub fn last_attempted_cluster_count() -> u32 {
    // SAFETY: single-core diagnostic read after a refused mount.
    unsafe { *core::ptr::addr_of!(ATTEMPTED_CLUSTERS) }
}

fn owned_clear() {
    // SAFETY: single core; mount validation runs with IF=0 before use.
    unsafe {
        let bits = &mut *core::ptr::addr_of_mut!(OWNED_BITS);
        for byte in bits.iter_mut() {
            *byte = 0;
        }
    }
}

fn owned_is_set(cluster: u32) -> bool {
    let index = cluster as usize;
    let byte = index / 8;
    let bit = index % 8;
    // SAFETY: cluster bounds are checked by callers or callers only pass
    // clusters <= MAX_SUPPORTED_CLUSTERS+1; index/8 < OWNED_BITS.len().
    let bits = unsafe { &*core::ptr::addr_of!(OWNED_BITS) };
    if byte >= bits.len() {
        return true;
    }
    (bits[byte] & (1 << bit)) != 0
}

fn owned_set(cluster: u32) {
    let index = cluster as usize;
    let byte = index / 8;
    let bit = index % 8;
    // SAFETY: as owned_is_set; single core with IF=0.
    unsafe {
        let bits = &mut *core::ptr::addr_of_mut!(OWNED_BITS);
        if byte < bits.len() {
            bits[byte] |= 1 << bit;
        }
    }
}

/// Read FAT entry `cluster` from FAT copy 0 through the small sector cache.
fn fat_read_entry(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    cluster: u32,
) -> Result<u32, &'static str> {
    if cluster > volume.max_cluster() {
        return Err("cluster-out-of-range");
    }
    let sector_index = cluster / 128;
    let lba = volume
        .fat_start_lba
        .checked_add(sector_index as u64)
        .ok_or("io-error")?;
    let byte_offset = ((cluster % 128) * 4) as usize;
    for entry in volume.cache.iter() {
        if entry.valid && entry.lba == lba {
            return Ok(read_u32_le(&entry.data, byte_offset) & 0x0FFF_FFFF);
        }
    }
    let mut sector = SectorBuf::zero();
    if lba >= volume.base_lba + volume.reserved_sectors as u64 + volume.num_fats as u64 * volume.fat_size_sectors as u64 {
        return Err("io-error");
    }
    io.read_sector(lba, &mut sector.0)?;
    let slot = fat_cache_victim(volume, io)?;
    volume.cache[slot] = FatCache {
        valid: true,
        dirty: false,
        lba,
        data: sector.0,
    };
    Ok(read_u32_le(&volume.cache[slot].data, byte_offset) & 0x0FFF_FFFF)
}

/// Static batch buffer for full FAT scans. Full scans used to issue one
/// blocking 512-byte request per sector; a 64 MiB volume has 993 FAT sectors,
/// so batching at the driver maximum turns a scan into 16 requests.
#[repr(align(4096))]
struct FatScanBuffer([u8; MAX_BATCH_BYTES]);
static mut FAT_SCAN_BUFFER: FatScanBuffer = FatScanBuffer([0u8; MAX_BATCH_BYTES]);

/// Read up to `want_sectors` consecutive FAT copy 0 sectors into the static
/// scan buffer. The caller must have bounded `start_sector` to the FAT.
fn fat_scan_load(
    volume: &FatVolume,
    io: &mut dyn BlockIo,
    start_sector: u32,
    want_sectors: u32,
) -> Result<u32, &'static str> {
    if start_sector >= volume.fat_size_sectors {
        return Err("io-error");
    }
    let max_batch = (MAX_BATCH_BYTES / 512) as u32;
    let sectors = want_sectors
        .min(volume.fat_size_sectors - start_sector)
        .min(max_batch);
    if sectors == 0 {
        return Err("io-error");
    }
    let lba = volume
        .fat_start_lba
        .checked_add(start_sector as u64)
        .ok_or("io-error")?;
    let fat_end = volume
        .fat_start_lba
        .checked_add(volume.fat_size_sectors as u64)
        .ok_or("io-error")?;
    if lba.checked_add(sectors as u64).ok_or("io-error")? > fat_end {
        return Err("io-error");
    }
    let buffer = unsafe { &mut *core::ptr::addr_of_mut!(FAT_SCAN_BUFFER) };
    io.read_sectors_batch(lba, &mut buffer.0[..sectors as usize * 512])?;
    Ok(sectors)
}

/// Return the bytes for one FAT sector in the loaded batch, preferring a
/// valid cache slot so dirty cached entries are seen by scans.
fn fat_scan_sector<'a>(
    volume: &'a FatVolume,
    raw: &'a [u8],
    batch_start: u32,
    sector_index: u32,
) -> Result<&'a [u8; 512], &'static str> {
    let lba = volume
        .fat_start_lba
        .checked_add(sector_index as u64)
        .ok_or("io-error")?;
    for entry in volume.cache.iter() {
        if entry.valid && entry.lba == lba {
            return Ok(&entry.data);
        }
    }
    if sector_index < batch_start {
        return Err("io-error");
    }
    let offset = (sector_index - batch_start) as usize * 512;
    if offset + 512 > raw.len() {
        return Err("io-error");
    }
    <&[u8; 512]>::try_from(&raw[offset..offset + 512]).map_err(|_| "io-error")
}

fn scan_fat_entry(
    volume: &FatVolume,
    batch_start: u32,
    batch_sectors: u32,
    cluster: u32,
) -> Result<u32, &'static str> {
    let sector_index = cluster / 128;
    if batch_start == u32::MAX || sector_index < batch_start || sector_index >= batch_start + batch_sectors {
        return Err("io-error");
    }
    let raw_len = batch_sectors as usize * 512;
    let buffer = unsafe { &*core::ptr::addr_of!(FAT_SCAN_BUFFER) };
    let raw = &buffer.0[..raw_len];
    let sector = fat_scan_sector(volume, raw, batch_start, sector_index)?;
    let byte_offset = ((cluster % 128) * 4) as usize;
    Ok(read_u32_le(sector, byte_offset) & 0x0FFF_FFFF)
}

/// Adjust the live in-memory free-cluster count and next-free hint for one FAT
/// entry transition. Only data clusters 2..=max_cluster are counted; allocation
/// removes one free cluster and advances a matching hint, freeing adds one and
/// moves the hint down to the newly freed cluster. No FAT scan takes place.
fn account_fat_transition(volume: &mut FatVolume, cluster: u32, old: u32, new: u32) {
    if cluster < 2 || cluster > volume.max_cluster() {
        return;
    }
    let old_free = (old & 0x0FFF_FFFF) == 0;
    let new_free = (new & 0x0FFF_FFFF) == 0;
    if old_free == new_free {
        return;
    }
    let max = volume.max_cluster();
    if old_free && !new_free {
        volume.free_clusters = volume.free_clusters.saturating_sub(1);
        if volume.next_free_hint == cluster {
            volume.next_free_hint = if cluster >= max { 2 } else { cluster + 1 };
        }
    } else {
        volume.free_clusters = volume
            .free_clusters
            .saturating_add(1)
            .min(volume.cluster_count);
        if volume.next_free_hint < 2
            || volume.next_free_hint > max
            || cluster < volume.next_free_hint
        {
            volume.next_free_hint = cluster;
        }
    }
}

/// Count free clusters and the first free cluster with batched FAT reads.
fn count_free_clusters(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
) -> Result<(u32, u32), &'static str> {
    FULL_FAT_SCANS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let max = volume.max_cluster();
    let mut free = 0u32;
    let mut next_free = u32::MAX;
    let mut batch_start = u32::MAX;
    let mut batch_sectors = 0u32;
    let mut cluster = 2u32;
    while cluster <= max {
        let sector_index = cluster / 128;
        if batch_start == u32::MAX
            || sector_index < batch_start
            || sector_index >= batch_start + batch_sectors
        {
            let want = max / 128 - sector_index + 1;
            batch_sectors = fat_scan_load(volume, io, sector_index, want)?;
            batch_start = sector_index;
        }
        let entry = scan_fat_entry(volume, batch_start, batch_sectors, cluster)?;
        if entry == 0 {
            free += 1;
            if next_free == u32::MAX {
                next_free = cluster;
            }
        }
        if cluster == max {
            break;
        }
        cluster += 1;
    }
    Ok((free, next_free))
}

fn flush_fat_slot(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    slot: usize,
) -> Result<(), &'static str> {
    if !volume.cache[slot].valid || !volume.cache[slot].dirty {
        return Ok(());
    }
    let lba = volume.cache[slot].lba;
    let data = volume.cache[slot].data;
    if volume.num_fats < 2
        || lba < volume.fat_start_lba
        || lba >= volume.fat_start_lba.saturating_add(volume.fat_size_sectors as u64)
    {
        return Err("io-error");
    }
    let copy1 = lba
        .checked_add(volume.fat_size_sectors as u64)
        .ok_or("io-error")?;
    io.write_sector(lba, &data)?;
    io.write_sector(copy1, &data)?;
    volume.cache[slot].dirty = false;
    Ok(())
}

fn flush_fat_cache(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
) -> Result<(), &'static str> {
    for slot in 0..volume.cache.len() {
        flush_fat_slot(volume, io, slot)?;
    }
    Ok(())
}

fn flush_dirent_cache(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
) -> Result<(), &'static str> {
    if volume.dirent_cache.valid && volume.dirent_cache.dirty {
        let lba = volume.dirent_cache.lba;
        let data = volume.dirent_cache.data;
        io.write_sector(lba, &data)?;
        volume.dirent_cache.dirty = false;
    }
    Ok(())
}

fn flush_fs_caches(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
) -> Result<(), &'static str> {
    flush_fat_cache(volume, io)?;
    flush_dirent_cache(volume, io)
}

fn fat_cache_victim(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
) -> Result<usize, &'static str> {
    let slot = (volume.cache_next as usize) % volume.cache.len();
    volume.cache_next = ((slot + 1) % volume.cache.len()) as u8;
    flush_fat_slot(volume, io, slot)?;
    Ok(slot)
}

fn fat_cache_store(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    lba: u64,
    data: &[u8; 512],
    dirty: bool,
) -> Result<(), &'static str> {
    for entry in volume.cache.iter_mut() {
        if entry.valid && entry.lba == lba {
            entry.data = *data;
            entry.dirty = dirty;
            return Ok(());
        }
    }
    let slot = fat_cache_victim(volume, io)?;
    volume.cache[slot] = FatCache {
        valid: true,
        dirty,
        lba,
        data: *data,
    };
    Ok(())
}

fn write_fat_entry(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    cluster: u32,
    value: u32,
) -> Result<(), &'static str> {
    if volume.read_only {
        return Err("read-only");
    }
    if cluster > volume.max_cluster() {
        return Err("cluster-out-of-range");
    }
    let sector_index = cluster / 128;
    let byte_offset = ((cluster % 128) * 4) as usize;
    for copy in 0..2u64 {
        let lba = volume.fat_start_lba + copy * volume.fat_size_sectors as u64 + sector_index as u64;
        let mut sector = SectorBuf::zero();
        if copy == 0 {
            let mut hit = false;
            for entry in volume.cache.iter() {
                if entry.valid && entry.lba == lba {
                    sector.0 = entry.data;
                    hit = true;
                    break;
                }
            }
            if !hit {
                io.read_sector(lba, &mut sector.0)?;
            }
        } else {
            io.read_sector(lba, &mut sector.0)?;
        }
        let old = read_u32_le(&sector.0, byte_offset);
        if copy == 0 {
            account_fat_transition(volume, cluster, old, value);
        }
        let new = (old & 0xF000_0000) | (value & 0x0FFF_FFFF);
        write_u32_le(&mut sector.0, byte_offset, new);
        io.write_sector(lba, &sector.0)?;
        if copy == 0 {
            fat_cache_store(volume, io, lba, &sector.0, false)?;
        }
    }
    Ok(())
}

/// Apply several FAT entry updates with one read/write per touched FAT sector
/// and copy. Callers use this for contiguous cluster allocation, freeing and
/// file extension so interrupt-driven disk waits stay batched.
fn write_fat_updates(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    updates: &[(u32, u32)],
) -> Result<(), &'static str> {
    if updates.is_empty() {
        return Ok(());
    }
    if volume.read_only {
        return Err("read-only");
    }
    if updates.len() > 32 {
        return Err("too-many-updates");
    }
    for &(cluster, _) in updates {
        if cluster > volume.max_cluster() {
            return Err("cluster-out-of-range");
        }
    }
    let mut applied: u32 = 0;
    let all: u32 = if updates.len() == 32 {
        u32::MAX
    } else {
        (1u32 << updates.len()) - 1
    };
    while applied != all {
        let first = match (0..updates.len()).find(|&i| applied & (1u32 << i) == 0) {
            Some(i) => i,
            None => break,
        };
        let sector_index = updates[first].0 / 128;
        let mut mask: u32 = 0;
        for (index, &(cluster, _)) in updates.iter().enumerate() {
            if applied & (1u32 << index) == 0 && cluster / 128 == sector_index {
                mask |= 1u32 << index;
            }
        }
        for copy in 0..2u64 {
            if volume.write_back && copy == 1 {
                continue;
            }
            let lba = volume
                .fat_start_lba
                .checked_add(copy * volume.fat_size_sectors as u64 + sector_index as u64)
                .ok_or("io-error")?;
            if lba
                >= volume.base_lba
                    + volume.reserved_sectors as u64
                    + volume.num_fats as u64 * volume.fat_size_sectors as u64
            {
                return Err("io-error");
            }
            let mut sector = SectorBuf::zero();
            let mut hit = false;
            for entry in volume.cache.iter() {
                if entry.valid && entry.lba == lba {
                    sector.0 = entry.data;
                    hit = true;
                    break;
                }
            }
            if !hit {
                io.read_sector(lba, &mut sector.0)?;
            }
            for (index, &(cluster, value)) in updates.iter().enumerate() {
                if mask & (1u32 << index) == 0 {
                    continue;
                }
                let byte_offset = ((cluster % 128) * 4) as usize;
                let old = read_u32_le(&sector.0, byte_offset);
                if copy == 0 {
                    account_fat_transition(volume, cluster, old, value);
                }
                let new = (old & 0xF000_0000) | (value & 0x0FFF_FFFF);
                write_u32_le(&mut sector.0, byte_offset, new);
            }
            if volume.write_back {
                fat_cache_store(volume, io, lba, &sector.0, true)?;
            } else {
                io.write_sector(lba, &sector.0)?;
                fat_cache_store(volume, io, lba, &sector.0, false)?;
            }
        }
        applied |= mask;
    }
    Ok(())
}

fn set_clean_bit(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    clean: bool,
) -> Result<(), &'static str> {
    let current = fat_read_entry(volume, io, 1)?;
    let value = if clean {
        current | CLEAN_SHUTDOWN_MASK
    } else {
        current & !CLEAN_SHUTDOWN_MASK
    };
    write_fat_entry(volume, io, 1, value)
}

fn validate_chain_has_loop(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    start: u32,
) -> Result<bool, &'static str> {
    let max = volume.max_cluster();
    let mut slow = start;
    let mut fast = start;
    for _ in 0..=volume.cluster_count {
        slow = match chain_next(volume, io, slow)? {
            Some(next) => next,
            None => return Ok(false),
        };
        fast = match chain_next(volume, io, fast)? {
            Some(next) => next,
            None => return Ok(false),
        };
        fast = match chain_next(volume, io, fast)? {
            Some(next) => next,
            None => return Ok(false),
        };
        if slow == fast && slow >= 2 && slow <= max {
            return Ok(true);
        }
    }
    Ok(true)
}

fn chain_next(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    cluster: u32,
) -> Result<Option<u32>, &'static str> {
    let max = volume.max_cluster();
    if cluster < 2 || cluster > max {
        return Err("cluster-out-of-range");
    }
    let entry = fat_read_entry(volume, io, cluster)?;
    if entry >= FAT_EOC_MIN {
        return Ok(None);
    }
    if entry == 0 {
        return Err("chain-not-allocated");
    }
    if entry == FAT_BAD {
        return Err("bad-cluster");
    }
    if entry < 2 || entry > max {
        return Err("cluster-out-of-range");
    }
    Ok(Some(entry))
}

fn validate_chain_mark(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    start: u32,
    expected_size: Option<u32>,
) -> Result<(u32, u32), &'static str> {
    if start < 2 || start > volume.max_cluster() {
        return Err("dirent-cluster-out-of-range");
    }
    let mut cursor = start;
    let mut clusters = 0u32;
    let mut last = start;
    loop {
        if cursor < 2 || cursor > volume.max_cluster() {
            return Err("cluster-out-of-range");
        }
        if owned_is_set(cursor) {
            if validate_chain_has_loop(volume, io, start)? {
                return Err("cluster-loop");
            }
            return Err("cross-linked-clusters");
        }
        owned_set(cursor);
        clusters = clusters.wrapping_add(1);
        if clusters as u64 > volume.cluster_count as u64 {
            return Err("cluster-loop");
        }
        match chain_next(volume, io, cursor)? {
            Some(next) => {
                last = cursor;
                cursor = next;
            }
            None => break,
        }
    }
    if let Some(size) = expected_size {
        let capacity = clusters as u64 * volume.cluster_bytes as u64;
        if size as u64 > capacity {
            return Err("chain-shorter-than-size");
        }
    }
    Ok((clusters, last))
}

// ---------------------------------------------------------------------------
// Name handling: UTF-8 <-> UTF-16, case folding, validation, 8.3 aliases.
// ---------------------------------------------------------------------------

const FORBIDDEN_CHARS: &[u8] = b"\\/:*?\"<>|";
const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
    "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

pub fn name_has_forbidden_bytes(bytes: &[u8]) -> bool {
    for byte in bytes {
        if *byte < 0x20 || FORBIDDEN_CHARS.contains(byte) {
            return true;
        }
    }
    false
}

fn is_reserved_base(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or("");
    let trimmed = base.trim_end_matches(' ');
    let mut upper_buf = [0u8; 16];
    if trimmed.len() > upper_buf.len() {
        return false;
    }
    for (index, byte) in trimmed.bytes().enumerate() {
        upper_buf[index] = byte.to_ascii_uppercase();
    }
    let Ok(upper) = core::str::from_utf8(&upper_buf[..trimmed.len()]) else {
        return false;
    };
    RESERVED_NAMES.iter().any(|reserved| *reserved == upper)
}

/// Validate a new FAT name component (UTF-8, no path separators).
pub fn validate_new_name(name: &[u8]) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("invalid-name");
    }
    let Ok(text) = core::str::from_utf8(name) else {
        return Err("invalid-name");
    };
    if text == "." || text == ".." {
        return Err("invalid-name");
    }
    if name_has_forbidden_bytes(name) {
        return Err("invalid-name");
    }
    if text.starts_with(' ') || text.starts_with('.') || text.ends_with(' ') || text.ends_with('.') {
        return Err("invalid-name");
    }
    if is_reserved_base(text) {
        return Err("reserved-name");
    }
    let mut units = 0usize;
    for ch in text.chars() {
        units += ch.len_utf16();
    }
    if units == 0 {
        return Err("invalid-name");
    }
    if units > MAX_NAME_UNITS {
        return Err("name-too-long");
    }
    Ok(())
}

pub fn validate_new_name_str(name: &str) -> Result<(), &'static str> {
    validate_new_name(name.as_bytes())
}

fn to_utf16_units(name: &str, out: &mut [u16; 64]) -> usize {
    let mut count = 0usize;
    for ch in name.chars() {
        let mut pair = [0u16; 2];
        let encoded = ch.encode_utf16(&mut pair);
        for unit in encoded {
            if count < out.len() {
                out[count] = *unit;
                count += 1;
            }
        }
    }
    count
}

fn utf16_to_utf8(units: &[u16], out: &mut [u8; MAX_NAME_BYTES]) -> Result<usize, &'static str> {
    let mut chars = 0usize;
    for &unit in units {
        if unit == 0 {
            break;
        }
        chars += 1;
    }
    if chars > MAX_NAME_UNITS {
        return Err("name-too-long");
    }
    let mut out_len = 0usize;
    let mut index = 0usize;
    while index < units.len() {
        let unit = units[index];
        if unit == 0 {
            break;
        }
        let scalar: u32 = if (0xD800..=0xDBFF).contains(&unit) {
            if index + 1 >= units.len() {
                return Err("bad-lfn-entry");
            }
            let low = units[index + 1];
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err("bad-lfn-entry");
            }
            index += 1;
            0x10000 + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00))
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            return Err("bad-lfn-entry");
        } else {
            unit as u32
        };
        let Some(ch) = char::from_u32(scalar) else {
            return Err("bad-lfn-entry");
        };
        let mut encoded = [0u8; 4];
        let bytes = ch.encode_utf8(&mut encoded).as_bytes();
        if out_len + bytes.len() > out.len() {
            return Err("name-too-long");
        }
        out[out_len..out_len + bytes.len()].copy_from_slice(bytes);
        out_len += bytes.len();
        index += 1;
    }
    Ok(out_len)
}

fn short_name_to_utf8(
    short11: &[u8; 11],
    ntres: u8,
    out: &mut [u8; MAX_NAME_BYTES],
) -> Result<usize, &'static str> {
    let mut base = [0u8; 8];
    let mut ext = [0u8; 3];
    base.copy_from_slice(&short11[0..8]);
    ext.copy_from_slice(&short11[8..11]);
    if base[0] == 0x05 {
        base[0] = 0xE5;
    }
    for byte in base.iter().chain(ext.iter()) {
        if *byte < 0x20 || *byte > 0x7E {
            return Err("bad-lfn-entry");
        }
    }
    let mut base_len = 8usize;
    while base_len > 0 && base[base_len - 1] == b' ' {
        base_len -= 1;
    }
    let mut ext_len = 3usize;
    while ext_len > 0 && ext[ext_len - 1] == b' ' {
        ext_len -= 1;
    }
    if base_len == 0 {
        return Err("bad-lfn-entry");
    }
    let mut out_len = 0usize;
    for i in 0..base_len {
        let mut byte = base[i];
        if ntres & 0x08 != 0 {
            byte = byte.to_ascii_lowercase();
        }
        out[out_len] = byte;
        out_len += 1;
    }
    if ext_len != 0 {
        out[out_len] = b'.';
        out_len += 1;
        for i in 0..ext_len {
            let mut byte = ext[i];
            if ntres & 0x10 != 0 {
                byte = byte.to_ascii_lowercase();
            }
            out[out_len] = byte;
            out_len += 1;
        }
    }
    Ok(out_len)
}

fn fold_name_ascii(src: &[u8], out: &mut [u8; MAX_NAME_BYTES]) -> Option<usize> {
    let text = core::str::from_utf8(src).ok()?;
    let mut out_len = 0usize;
    for ch in text.chars() {
        for lower in ch.to_lowercase() {
            let mut encoded = [0u8; 4];
            let bytes = lower.encode_utf8(&mut encoded).as_bytes();
            if out_len + bytes.len() > out.len() {
                return None;
            }
            out[out_len..out_len + bytes.len()].copy_from_slice(bytes);
            out_len += bytes.len();
        }
    }
    Some(out_len)
}

fn names_equal_ci(left: &[u8], right: &[u8]) -> bool {
    if left == right {
        return true;
    }
    let mut lfold = [0u8; MAX_NAME_BYTES];
    let mut rfold = [0u8; MAX_NAME_BYTES];
    let Some(ll) = fold_name_ascii(left, &mut lfold) else {
        return false;
    };
    let Some(rl) = fold_name_ascii(right, &mut rfold) else {
        return false;
    };
    lfold[..ll] == rfold[..rl]
}

fn short_checksum(short11: &[u8; 11]) -> u8 {
    let mut sum = 0u8;
    for byte in short11 {
        sum = ((sum & 1) << 7).wrapping_add(sum >> 1).wrapping_add(*byte);
    }
    sum
}

fn sanitize_short_part(text: &str, max_len: usize, lost: &mut bool) -> [u8; 8] {
    let mut out = [0u8; 8];
    let mut count = 0usize;
    for ch in text.chars() {
        let upper = ch.to_ascii_uppercase();
        let allowed = (upper >= 'A' && upper <= 'Z')
            || (upper >= '0' && upper <= '9')
            || "$%'-_@~`!(){}^#&".contains(upper);
        let byte = if allowed {
            upper as u8
        } else {
            *lost = true;
            b'_'
        };
        if count < max_len {
            out[count] = byte;
            count += 1;
        } else {
            *lost = true;
        }
    }
    if count == 0 {
        out[0] = b'F';
        out[1] = b'I';
        out[2] = b'L';
        out[3] = b'E';
        count = 4;
    }
    for slot in out.iter_mut().skip(count) {
        *slot = b' ';
    }
    out
}

fn split_long_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => (&name[..index], &name[index + 1..]),
        _ => (name, ""),
    }
}

fn short_name_candidate(name: &str, tail: Option<u32>) -> [u8; 11] {
    let (base_part, ext_part) = split_long_name(name);
    let mut lost = false;
    let base_sanitized = sanitize_short_part(base_part, 8, &mut lost);
    let mut ext_buf = [b' '; 8];
    let ext_storage = sanitize_short_part(ext_part, 3, &mut lost);
    ext_buf[..3].copy_from_slice(&ext_storage[..3]);
    let mut result = [b' '; 11];
    if let Some(number) = tail {
        let mut digits = [0u8; 10];
        let mut digit_count = 0usize;
        let mut value = number;
        if value == 0 {
            digits[0] = b'0';
            digit_count = 1;
        } else {
            while value > 0 {
                digits[digit_count] = b'0' + (value % 10) as u8;
                value /= 10;
                digit_count += 1;
            }
        }
        let tail_len = 1 + digit_count;
        let keep = if tail_len < 8 { 8 - tail_len } else { 1 };
        let mut base = [b' '; 8];
        for i in 0..keep {
            let byte = base_sanitized[i];
            base[i] = if byte == b' ' { b'_' } else { byte };
        }
        base[keep] = b'~';
        let mut position = keep + 1;
        for i in (0..digit_count).rev() {
            if position < 8 {
                base[position] = digits[i];
                position += 1;
            }
        }
        result[..8].copy_from_slice(&base);
    } else {
        result[..8].copy_from_slice(&base_sanitized);
    }
    result[8..11].copy_from_slice(&ext_buf[..3]);
    let _ = lost;
    result
}

fn short_needs_tail(name: &str) -> bool {
    let (base_part, ext_part) = split_long_name(name);
    if base_part.is_empty() || ext_part.len() > 3 {
        return true;
    }
    let mut base_chars = 0usize;
    for ch in base_part.chars() {
        let upper = ch.to_ascii_uppercase();
        let allowed = (upper >= 'A' && upper <= 'Z')
            || (upper >= '0' && upper <= '9')
            || "$%'-_@~`!(){}^#&".contains(upper);
        if !allowed {
            return true;
        }
        base_chars += 1;
        if base_chars > 8 {
            return true;
        }
    }
    for ch in ext_part.chars() {
        let upper = ch.to_ascii_uppercase();
        let allowed = (upper >= 'A' && upper <= 'Z')
            || (upper >= '0' && upper <= '9')
            || "$%'-_@~`!(){}^#&".contains(upper);
        if !allowed {
            return true;
        }
    }
    false
}

fn build_new_entries(
    name: &str,
    short11: &[u8; 11],
    attr: u8,
    first_cluster: u32,
    size: u32,
    stamp: FatEntryStamp,
) -> Result<([ [u8; 32]; 6 ], usize), &'static str> {
    let mut utf16 = [0u16; 64];
    let count_units = to_utf16_units(name, &mut utf16);
    if count_units == 0 || count_units > MAX_NAME_UNITS {
        return Err("name-too-long");
    }
    let lfn_count = (count_units + 12) / 13;
    if lfn_count == 0 || lfn_count > MAX_LFN_ENTRIES {
        return Err("name-too-long");
    }
    let checksum = short_checksum(short11);
    let mut entries = [[0u8; 32]; 6];
    let mut out_index = 0usize;
    for seq in (1..=lfn_count).rev() {
        let mut entry = [0u8; 32];
        entry[0] = seq as u8 | if seq == lfn_count { 0x40 } else { 0 };
        entry[11] = 0x0F;
        entry[12] = 0;
        entry[13] = checksum;
        let positions = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
        for (pos_index, position) in positions.iter().enumerate() {
            let unit_index = (seq - 1) * 13 + pos_index;
            let unit = if unit_index < count_units {
                utf16[unit_index]
            } else if unit_index == count_units {
                0x0000
            } else {
                0xFFFF
            };
            write_u16_le(&mut entry, *position, unit);
        }
        entries[out_index] = entry;
        out_index += 1;
    }
    let mut short = [0u8; 32];
    short[0..11].copy_from_slice(short11);
    short[11] = attr;
    short[12] = 0;
    short[13] = stamp.create_tenths;
    write_u16_le(&mut short, 14, stamp.create_time);
    write_u16_le(&mut short, 16, stamp.create_date);
    write_u16_le(&mut short, 18, stamp.access_date);
    write_u16_le(&mut short, 20, (first_cluster >> 16) as u16);
    write_u16_le(&mut short, 22, stamp.write_time);
    write_u16_le(&mut short, 24, stamp.write_date);
    write_u16_le(&mut short, 26, (first_cluster & 0xFFFF) as u16);
    write_u32_le(&mut short, 28, size);
    entries[out_index] = short;
    out_index += 1;
    Ok((entries, out_index))
}

// ---------------------------------------------------------------------------
// Directory scanner (untrusted entries, LFN checksum validation).
// ---------------------------------------------------------------------------

/// FAT32 directory-entry attribute bits.
pub const ATTR_READ_ONLY: u8 = 0x01;
pub const ATTR_HIDDEN: u8 = 0x02;
pub const ATTR_SYSTEM: u8 = 0x04;
pub const ATTR_DIRECTORY: u8 = 0x10;
pub const ATTR_ARCHIVE: u8 = 0x20;
/// Bits a caller may set through `set_attr`: read-only, hidden and system.
pub const ATTR_SETTABLE: u8 = ATTR_READ_ONLY | ATTR_HIDDEN | ATTR_SYSTEM;

#[derive(Clone, Copy)]
pub struct ScannedEntry {
    pub name_buf: [u8; MAX_NAME_BYTES],
    pub name_len: usize,
    pub attr: u8,
    pub first_cluster: u32,
    pub size: u32,
    pub short_slot: u32,
    pub lfn_slots: [u32; MAX_LFN_ENTRIES],
    pub lfn_count: u8,
    pub short11: [u8; 11],
    pub create_tenths: u8,
    pub create_time: u16,
    pub create_date: u16,
    pub access_date: u16,
    pub write_time: u16,
    pub write_date: u16,
}

impl ScannedEntry {
    const EMPTY: Self = Self {
        name_buf: [0u8; MAX_NAME_BYTES],
        name_len: 0,
        attr: 0,
        first_cluster: 0,
        size: 0,
        short_slot: 0,
        lfn_slots: [0u32; MAX_LFN_ENTRIES],
        lfn_count: 0,
        short11: [0u8; 11],
        create_tenths: 0,
        create_time: 0,
        create_date: 0,
        access_date: 0,
        write_time: 0,
        write_date: 0,
    };

    pub fn name(&self) -> &[u8] {
        &self.name_buf[..self.name_len]
    }

    pub fn is_dir(&self) -> bool {
        self.attr & ATTR_DIRECTORY != 0
    }
}

pub fn validate_scanned_name(name: &[u8]) -> Result<(), &'static str> {
    validate_new_name(name)
}

fn directory_slots_per_cluster(volume: &FatVolume) -> u32 {
    volume.cluster_bytes / 32
}

fn cluster_sector_lba(volume: &FatVolume, cluster: u32, sector_in_cluster: u32) -> u64 {
    volume.data_start_lba
        + (cluster as u64 - 2) * volume.sectors_per_cluster as u64
        + sector_in_cluster as u64
}

fn read_cluster_sector(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    cluster: u32,
    sector_in_cluster: u32,
    out: &mut [u8; 512],
) -> Result<(), &'static str> {
    if cluster < 2 || cluster > volume.max_cluster() {
        return Err("cluster-out-of-range");
    }
    if sector_in_cluster >= volume.sectors_per_cluster as u32 {
        return Err("cluster-out-of-range");
    }
    let lba = cluster_sector_lba(volume, cluster, sector_in_cluster);
    if volume.dirent_cache.valid && volume.dirent_cache.lba == lba {
        *out = volume.dirent_cache.data;
        return Ok(());
    }
    io.read_sector(lba, out)
}

fn write_cluster_sector(
    volume: &FatVolume,
    io: &mut dyn BlockIo,
    cluster: u32,
    sector_in_cluster: u32,
    data: &[u8; 512],
) -> Result<(), &'static str> {
    if cluster < 2 || cluster > volume.max_cluster() {
        return Err("cluster-out-of-range");
    }
    if sector_in_cluster >= volume.sectors_per_cluster as u32 {
        return Err("cluster-out-of-range");
    }
    let lba = cluster_sector_lba(volume, cluster, sector_in_cluster);
    io.write_sector(lba, data)
}

fn scan_directory<F>(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    mut callback: F,
) -> Result<(), &'static str>
where
    F: FnMut(&ScannedEntry) -> Result<bool, &'static str>,
{
    if dir_cluster < 2 || dir_cluster > volume.max_cluster() {
        return Err("dirent-cluster-out-of-range");
    }
    let mut cluster = dir_cluster;
    let mut steps = 0u32;
    let slots_per_cluster = directory_slots_per_cluster(volume);
    let mut global_slot = 0u32;
    let mut lfn_units = [0u16; 13 * MAX_LFN_ENTRIES];
    let mut lfn_max_seq = 0usize;
    let mut lfn_expected = 0usize;
    let mut lfn_active = false;
    let mut lfn_checksum = 0u8;
    let mut lfn_slots = [0u32; MAX_LFN_ENTRIES];
    let mut lfn_count = 0u8;
    let mut done = false;
    let mut cached_cluster = 0u32;
    let mut cached_sector = u32::MAX;
    let mut sector = [0u8; 512];
    while !done {
        steps += 1;
        if steps > volume.cluster_count + 2 {
            return Err("cluster-loop");
        }
        for slot_in_cluster in 0..slots_per_cluster {
            let byte_offset = slot_in_cluster as usize * 32;
            let sector_in_cluster = (byte_offset / 512) as u32;
            let offset_in_sector = byte_offset % 512;
            if cluster != cached_cluster || sector_in_cluster != cached_sector {
                read_cluster_sector(volume, io, cluster, sector_in_cluster, &mut sector)?;
                cached_cluster = cluster;
                cached_sector = sector_in_cluster;
            }
            let raw = &sector[offset_in_sector..offset_in_sector + 32];
            let first = raw[0];
            if first == 0x00 {
                if lfn_active {
                    return Err("bad-lfn-entry");
                }
                done = true;
                break;
            }
            if first == 0xE5 {
                lfn_active = false;
                lfn_count = 0;
                global_slot += 1;
                continue;
            }
            let attr = raw[11];
            if attr == 0x0F {
                let order = raw[0];
                if order & 0x80 != 0 || raw[12] != 0 || read_u16_le(raw, 26) != 0 {
                    return Err("bad-lfn-entry");
                }
                let seq = (order & 0x1F) as usize;
                let last = order & 0x40 != 0;
                if seq == 0 || seq > MAX_LFN_ENTRIES {
                    return Err("name-too-long");
                }
                if !lfn_active {
                    if !last {
                        return Err("bad-lfn-entry");
                    }
                    lfn_active = true;
                    lfn_max_seq = seq;
                    lfn_expected = seq;
                    lfn_checksum = raw[13];
                    lfn_count = 0;
                    lfn_units = [0u16; 13 * MAX_LFN_ENTRIES];
                    lfn_slots = [0u32; MAX_LFN_ENTRIES];
                } else if raw[13] != lfn_checksum {
                    return Err("bad-lfn-checksum");
                }
                if seq != lfn_expected {
                    return Err("bad-lfn-entry");
                }
                let positions = [1usize, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30];
                for (unit_index, position) in positions.iter().enumerate() {
                    let unit = read_u16_le(raw, *position);
                    let index = (seq - 1) * 13 + unit_index;
                    if index < lfn_units.len() {
                        lfn_units[index] = unit;
                    }
                }
                if lfn_count as usize >= MAX_LFN_ENTRIES {
                    return Err("bad-lfn-entry");
                }
                lfn_slots[lfn_count as usize] = global_slot;
                lfn_count += 1;
                lfn_expected -= 1;
                global_slot += 1;
                continue;
            }
            // Normal or volume-label entry.
            if attr & 0xC0 != 0 {
                return Err("bad-dirent-attributes");
            }
            let mut short11 = [0u8; 11];
            short11.copy_from_slice(&raw[0..11]);
            if attr & 0x08 != 0 {
                // Volume label: skip it, no LFN association.
                lfn_active = false;
                lfn_count = 0;
                global_slot += 1;
                continue;
            }
            // FAT32 directory entries store the first cluster as two 16-bit
            // halves: DIR_FstClusHI at offset 20 and DIR_FstClusLO at 26.
            let high_cluster = read_u16_le(raw, 20) as u32;
            let mut entry = ScannedEntry::EMPTY;
            entry.attr = attr;
            entry.first_cluster =
                (high_cluster << 16) | read_u16_le(raw, 26) as u32;
            entry.size = read_u32_le(raw, 28);
            entry.short_slot = global_slot;
            entry.short11 = short11;
            entry.create_tenths = raw[13];
            entry.create_time = read_u16_le(raw, 14);
            entry.create_date = read_u16_le(raw, 16);
            entry.access_date = read_u16_le(raw, 18);
            entry.write_time = read_u16_le(raw, 22);
            entry.write_date = read_u16_le(raw, 24);
            let ntres = raw[12];
            if ntres & !0x18 != 0 {
                return Err("bad-dirent-attributes");
            }
            if lfn_active {
                if lfn_expected != 0 || lfn_max_seq == 0 {
                    return Err("bad-lfn-entry");
                }
                let checksum = short_checksum(&short11);
                if checksum != lfn_checksum {
                    return Err("bad-lfn-checksum");
                }
                let mut trimmed = [0u16; 13 * MAX_LFN_ENTRIES];
                let mut count = 0usize;
                for i in 0..13 * lfn_max_seq {
                    let unit = lfn_units[i];
                    if unit == 0 || unit == 0xFFFF {
                        break;
                    }
                    if count < trimmed.len() {
                        trimmed[count] = unit;
                        count += 1;
                    }
                }
                let out_len = utf16_to_utf8(&trimmed[..count], &mut entry.name_buf)?;
                entry.name_len = out_len;
                entry.lfn_slots = lfn_slots;
                entry.lfn_count = lfn_count;
                lfn_active = false;
                lfn_count = 0;
            } else {
                let out_len = short_name_to_utf8(&short11, ntres, &mut entry.name_buf)?;
                entry.name_len = out_len;
                entry.lfn_count = 0;
            }
            let keep_scanning = callback(&entry)?;
            global_slot += 1;
            if !keep_scanning {
                return Ok(());
            }
        }
        if done {
            break;
        }
        match chain_next(volume, io, cluster)? {
            Some(next) => cluster = next,
            None => break,
        }
    }
    Ok(())
}

/// Separate runtime-independent location helper used by scan_directory's LFN
/// checksum lookup and all writers.
fn directory_entry_at(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    index: u64,
) -> Result<Option<ScannedEntry>, &'static str> {
    let mut seen = 0u64;
    let mut result: Option<ScannedEntry> = None;
    scan_directory(volume, io, dir_cluster, |entry| {
        if seen == index {
            result = Some(*entry);
            return Ok(false);
        }
        seen += 1;
        Ok(true)
    })?;
    Ok(result)
}

fn directory_slot_location_io(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    slot: u32,
) -> Result<(u64, usize), &'static str> {
    let slots_per_cluster = directory_slots_per_cluster(volume);
    let target_cluster_index = slot / slots_per_cluster;
    let slot_in_cluster = (slot % slots_per_cluster) as usize;
    let mut cluster = dir_cluster;
    let mut index = 0u32;
    let mut steps = 0u32;
    while index < target_cluster_index {
        steps += 1;
        if steps > volume.cluster_count + 2 {
            return Err("cluster-loop");
        }
        cluster = match chain_next(volume, io, cluster)? {
            Some(next) => next,
            None => return Err("dirent-slot-out-of-range"),
        };
        index += 1;
    }
    let byte_offset = slot_in_cluster * 32;
    let sector_in_cluster = (byte_offset / 512) as u32;
    let offset_in_sector = byte_offset % 512;
    Ok((
        cluster_sector_lba(volume, cluster, sector_in_cluster),
        offset_in_sector,
    ))
}

fn dir_slot_read(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    slot: u32,
) -> Result<(u64, usize, [u8; 512]), &'static str> {
    let (lba, off) = directory_slot_location_io(volume, io, dir_cluster, slot)?;
    let mut sector = SectorBuf::zero();
    io.read_sector(lba, &mut sector.0)?;
    Ok((lba, off, sector.0))
}

fn dir_slot_write(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    slot: u32,
    entry: &[u8; 32],
) -> Result<(), &'static str> {
    flush_dirent_cache(volume, io)?;
    let (lba, off, mut sector) = dir_slot_read(volume, io, dir_cluster, slot)?;
    sector[off..off + 32].copy_from_slice(entry);
    io.write_sector(lba, &sector)?;
    volume.dirent_cache = DirCache {
        valid: true,
        dirty: false,
        lba,
        data: sector,
    };
    Ok(())
}

fn dir_slot_mark_deleted(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    slot: u32,
) -> Result<(), &'static str> {
    flush_dirent_cache(volume, io)?;
    let (lba, off, mut sector) = dir_slot_read(volume, io, dir_cluster, slot)?;
    sector[off] = 0xE5;
    io.write_sector(lba, &sector)?;
    volume.dirent_cache = DirCache {
        valid: true,
        dirty: false,
        lba,
        data: sector,
    };
    Ok(())
}

// ---------------------------------------------------------------------------
// Public lookup/list/create/delete/rename helpers (generic over io).
// ---------------------------------------------------------------------------

pub fn lookup_entry_generic(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    name: &[u8],
) -> Result<Option<ScannedEntry>, &'static str> {
    let mut found: Option<ScannedEntry> = None;
    scan_directory(volume, io, dir_cluster, |entry| {
        if entry.name() == b"." || entry.name() == b".." {
            return Ok(true);
        }
        if names_equal_ci(entry.name(), name) {
            found = Some(*entry);
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(found)
}

#[allow(unused_assignments)]
fn directory_tail(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
) -> Result<(u32, u32, u32, u32), &'static str> {
    // Returns (end_slot, total_slots, last_cluster, chain_len), where end_slot
    // is the first 0x00 slot or total_slots when the directory has no
    // terminator. Scanning stops at 0x00.
    let slots_per_cluster = directory_slots_per_cluster(volume);
    let mut cluster = dir_cluster;
    let mut chain_len = 0u32;
    let mut total_slots = 0u32;
    let mut end_slot = None;
    let mut last_cluster = dir_cluster;
    let mut steps = 0u32;
    loop {
        chain_len += 1;
        last_cluster = cluster;
        total_slots = total_slots.saturating_add(slots_per_cluster);
        if end_slot.is_none() {
            for slot_in_cluster in 0..slots_per_cluster {
                let byte_offset = slot_in_cluster as usize * 32;
                let sect = (byte_offset / 512) as u32;
                let off = byte_offset % 512;
                let mut sector = SectorBuf::zero();
                read_cluster_sector(volume, io, cluster, sect, &mut sector.0)?;
                if sector.0[off] == 0x00 {
                    end_slot = Some((chain_len - 1) * slots_per_cluster + slot_in_cluster);
                    break;
                }
            }
        }
        steps += 1;
        if steps > volume.cluster_count + 2 {
            return Err("cluster-loop");
        }
        match chain_next(volume, io, cluster)? {
            Some(next) => {
                if end_slot.is_some() {
                    // Continue counting total slots/chain tail.
                    cluster = next;
                } else {
                    cluster = next;
                }
            }
            None => break,
        }
    }
    let end = end_slot.unwrap_or(total_slots);
    Ok((end, total_slots, last_cluster, chain_len))
}

fn short_in_use(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    candidate: &[u8; 11],
) -> Result<bool, &'static str> {
    let mut used = false;
    scan_directory(volume, io, dir_cluster, |entry| {
        if entry.short11 == *candidate {
            used = true;
            return Ok(false);
        }
        Ok(true)
    })?;
    Ok(used)
}

fn generate_short_name(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    name: &str,
) -> Result<[u8; 11], &'static str> {
    let needs_tail = short_needs_tail(name);
    if !needs_tail {
        let candidate = short_name_candidate(name, None);
        let reserved_base = core::str::from_utf8(&candidate[0..8])
            .ok()
            .map(|base| {
                let trimmed = base.trim_end_matches(' ');
                RESERVED_NAMES.iter().any(|reserved| *reserved == trimmed)
            })
            .unwrap_or(false);
        if !reserved_base && !short_in_use(volume, io, dir_cluster, &candidate)? {
            return Ok(candidate);
        }
    }
    for number in 1..=999_999u32 {
        let candidate = short_name_candidate(name, Some(number));
        if !short_in_use(volume, io, dir_cluster, &candidate)? {
            return Ok(candidate);
        }
    }
    Err("name-collision")
}

fn write_dir_slots(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    start_slot: u32,
    entries: &[[u8; 32]],
) -> Result<(), &'static str> {
    for (index, entry) in entries.iter().enumerate() {
        dir_slot_write(volume, io, dir_cluster, start_slot + index as u32, entry)?;
    }
    Ok(())
}

/// Plan free clusters. Does not modify the FAT. Selected clusters can be used
/// in caller-defined order; next_free_hint is updated on success.
#[allow(unused_assignments)]
fn find_free_clusters(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    count: usize,
    out: &mut [u32],
) -> Result<(), &'static str> {
    if count == 0 {
        return Ok(());
    }
    if count > out.len() {
        return Err("too-many-clusters");
    }
    let max = volume.max_cluster();
    let start = if volume.next_free_hint >= 2 && volume.next_free_hint <= max {
        volume.next_free_hint
    } else {
        2
    };
    let mut found = 0usize;
    let mut last = start;
    // Scan start..=max then 2..start with batched FAT sector reads.
    for pass in 0..2 {
        let (lo, hi) = if pass == 0 { (start, max) } else { (2, start.saturating_sub(1)) };
        if lo > hi || lo < 2 {
            continue;
        }
        let mut cluster = lo;
        let mut batch_start = u32::MAX;
        let mut batch_sectors = 0u32;
        while cluster <= hi {
            let sector_index = cluster / 128;
            if batch_start == u32::MAX
                || sector_index < batch_start
                || sector_index >= batch_start + batch_sectors
            {
                let want = hi / 128 - sector_index + 1;
                batch_sectors = fat_scan_load(volume, io, sector_index, want)?;
                batch_start = sector_index;
            }
            let entry = scan_fat_entry(volume, batch_start, batch_sectors, cluster)?;
            if entry == 0 {
                if found < count {
                    out[found] = cluster;
                    found += 1;
                    last = cluster;
                } else {
                    // One extra free cluster keeps the persisted next-free hint
                    // pointing at a genuinely free cluster without a scan.
                    let _ = last;
                    volume.next_free_hint = cluster;
                    return Ok(());
                }
            }
            if cluster == hi {
                break;
            }
            cluster += 1;
        }
    }
    if found == count {
        volume.next_free_hint = u32::MAX;
        return Ok(());
    }
    Err("no-space")
}

fn free_chain(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    start: u32,
) -> Result<(), &'static str> {
    if start == 0 {
        return Ok(());
    }
    if volume.read_only {
        return Err("read-only");
    }
    if start < 2 || start > volume.max_cluster() {
        return Err("dirent-cluster-out-of-range");
    }
    let mut cluster = start;
    let mut steps = 0u32;
    let mut updates = [(0u32, 0u32); 16];
    let mut count = 0usize;
    loop {
        if cluster < 2 || cluster > volume.max_cluster() {
            return Err("cluster-out-of-range");
        }
        steps += 1;
        if steps as u64 > volume.cluster_count as u64 {
            return Err("cluster-loop");
        }
        let next = chain_next(volume, io, cluster)?;
        if volume.next_free_hint < 2 || volume.next_free_hint > volume.max_cluster() {
            volume.next_free_hint = cluster;
        }
        updates[count] = (cluster, 0);
        count += 1;
        match next {
            Some(next_cluster) => {
                if count == updates.len() {
                    write_fat_updates(volume, io, &updates[..count])?;
                    count = 0;
                }
                cluster = next_cluster;
            }
            None => {
                write_fat_updates(volume, io, &updates[..count])?;
                break;
            }
        }
    }
    Ok(())
}

fn extend_directory_for_slots(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    _dir_cluster: u32,
    end_slot: u32,
    total_slots: u32,
    last_cluster: u32,
    needed: usize,
) -> Result<(u32, u32), &'static str> {
    // Returns (new_total_slots, new_last_cluster). Writes zeroed directory
    // clusters first (data), then links them in both FAT copies.
    let slots_per_cluster = directory_slots_per_cluster(volume);
    let available = total_slots.saturating_sub(end_slot) as usize;
    if needed <= available {
        return Ok((total_slots, last_cluster));
    }
    let extra_slots = needed - available;
    let extra_clusters = ((extra_slots as u32) + slots_per_cluster - 1) / slots_per_cluster;
    if extra_clusters as usize > MAX_NEW_CLUSTERS {
        return Err("directory-too-large");
    }
    let mut new_clusters = [0u32; MAX_NEW_CLUSTERS];
    find_free_clusters(volume, io, extra_clusters as usize, &mut new_clusters)?;
    // Data first: zero each new directory cluster.
    let mut zero = SectorBuf::zero();
    for i in 0..extra_clusters as usize {
        for sector in 0..volume.sectors_per_cluster as u32 {
            write_cluster_sector(volume, io, new_clusters[i], sector, &zero.0)?;
        }
    }
    // FAT copies next: link old tail to the first new cluster, chain EOC.
    write_fat_entry(volume, io, last_cluster, new_clusters[0])?;
    for i in 0..extra_clusters as usize {
        let next_value = if i + 1 < extra_clusters as usize {
            new_clusters[i + 1]
        } else {
            0x0FFF_FFFF
        };
        write_fat_entry(volume, io, new_clusters[i], next_value)?;
    }
    // Keep the first sector zero state consistent; nothing else to do.
    let _ = &mut zero;
    Ok((
        total_slots + extra_clusters * slots_per_cluster,
        new_clusters[extra_clusters as usize - 1],
    ))
}

pub fn lookup_entry(
    dir_cluster: u32,
    name: &[u8],
) -> Result<Option<ScannedEntry>, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        return lookup_entry_generic(volume, &mut io, dir_cluster, name);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, name);
        Err("not-mounted")
    }
}

pub fn root_lookup_runtime(name: &[u8]) -> Result<Option<ScannedEntry>, &'static str> {
    let root = runtime_root_cluster().ok_or("not-mounted")?;
    lookup_entry(root, name)
}

pub fn list_dir_index_runtime(
    dir_cluster: u32,
    index: u64,
) -> Result<Option<(usize, [u8; MAX_NAME_BYTES], u8, u32)>, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        let mut seen = 0u64;
        let mut result: Option<(usize, [u8; MAX_NAME_BYTES], u8, u32)> = None;
        scan_directory(volume, &mut io, dir_cluster, |entry| {
            if entry.name() == b"." || entry.name() == b".." {
                return Ok(true);
            }
            if seen == index {
                result = Some((
                    entry.name_len,
                    entry.name_buf,
                    entry.attr,
                    ((entry.write_date as u32) << 16) | entry.write_time as u32,
                ));
                return Ok(false);
            }
            seen += 1;
            Ok(true)
        })?;
        return Ok(result);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, index);
        Err("not-mounted")
    }
}

pub fn create_file(
    dir_cluster: u32,
    name: &[u8],
) -> Result<ScannedEntry, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        runtime_cache_namespace_reset(volume)?;
        create_file_generic(volume, &mut io, dir_cluster, name)
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, name);
        Err("not-mounted")
    }
}

fn create_file_generic(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    name: &[u8],
) -> Result<ScannedEntry, &'static str> {
    if volume.read_only {
        return Err("read-only");
    }
    validate_new_name(name)?;
    let name_str = core::str::from_utf8(name).map_err(|_| "invalid-name")?;
    if lookup_entry_generic(volume, io, dir_cluster, name)?.is_some() {
        return Err("exists");
    }
    let short11 = generate_short_name(volume, io, dir_cluster, name_str)?;
    let (entries, count) = build_new_entries(name_str, &short11, 0x20, 0, 0, FatEntryStamp::now())?;
    let (end_slot, total_slots, last_cluster, _) = directory_tail(volume, io, dir_cluster)?;
    let (new_total, new_last) = extend_directory_for_slots(
        volume,
        io,
        dir_cluster,
        end_slot,
        total_slots,
        last_cluster,
        count,
    )?;
    write_dir_slots(volume, io, dir_cluster, end_slot, &entries[..count])?;
    let _ = (new_total, new_last);
    // Return the freshly scanned entry so callers get the canonical name.
    let mut result: Option<ScannedEntry> = None;
    scan_directory(volume, io, dir_cluster, |entry| {
        if entry.short_slot == end_slot + count as u32 - 1 {
            result = Some(*entry);
            return Ok(false);
        }
        Ok(true)
    })?;
    result.ok_or("io-error")
}

pub fn create_directory(
    dir_cluster: u32,
    name: &[u8],
) -> Result<ScannedEntry, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        runtime_cache_namespace_reset(volume)?;
        create_directory_generic(volume, &mut io, dir_cluster, name)
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, name);
        Err("not-mounted")
    }
}

/// Depth of a directory below the volume root (the root itself is depth 0).
/// The runtime keeps `..` current on directory renames, so the parent chain is
/// authoritative; the bounded walk rejects loops and anything deeper than the
/// mount validator's limit.
fn directory_depth(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
) -> Result<usize, &'static str> {
    let mut current = dir_cluster;
    let mut depth = 0usize;
    while current != volume.root_cluster {
        if depth >= MAX_DIR_DEPTH {
            return Err("directory-too-deep");
        }
        let mut parent = 0u32;
        let mut found = false;
        scan_directory(volume, io, current, |entry| {
            if entry.name() == b".." {
                parent = entry.first_cluster;
                found = true;
                return Ok(false);
            }
            Ok(true)
        })?;
        if !found {
            return Err("invalid-directory-parent");
        }
        // FAT directories directly below the root store 0 in their `..`
        // entry; the on-disk root cluster is 2 on the documented volume.
        if parent == 0 {
            parent = volume.root_cluster;
        }
        if parent < 2 || parent > volume.max_cluster() || parent == current {
            return Err("invalid-directory-parent");
        }
        current = parent;
        depth += 1;
    }
    Ok(depth)
}

/// True when `candidate` is `ancestor` or one of its descendants. The parent
/// chain is authoritative because directory renames keep `..` current.
fn directory_contains(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    ancestor: u32,
    candidate: u32,
) -> Result<bool, &'static str> {
    let mut current = candidate;
    let mut steps = 0usize;
    loop {
        if current == ancestor {
            return Ok(true);
        }
        if current == volume.root_cluster {
            return Ok(false);
        }
        if steps >= MAX_DIR_DEPTH {
            return Err("directory-too-deep");
        }
        let mut parent = 0u32;
        let mut found = false;
        scan_directory(volume, io, current, |entry| {
            if entry.name() == b".." {
                parent = entry.first_cluster;
                found = true;
                return Ok(false);
            }
            Ok(true)
        })?;
        if !found {
            return Err("invalid-directory-parent");
        }
        if parent == 0 {
            parent = volume.root_cluster;
        }
        if parent < 2 || parent > volume.max_cluster() || parent == current {
            return Err("invalid-directory-parent");
        }
        current = parent;
        steps += 1;
    }
}

/// True when a directory subtree below `dir_cluster` contains a directory at a
/// depth greater than `remaining` levels below `dir_cluster`.
fn directory_subtree_exceeds(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    remaining: usize,
) -> Result<bool, &'static str> {
    let mut index = 0u64;
    loop {
        let Some(entry) = directory_entry_at(volume, io, dir_cluster, index)? else {
            break;
        };
        index += 1;
        if entry.is_dir() {
            let name = entry.name();
            if name != b"." && name != b".." {
                if remaining == 0 {
                    return Ok(true);
                }
                if directory_subtree_exceeds(volume, io, entry.first_cluster, remaining - 1)? {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn create_directory_generic(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    name: &[u8],
) -> Result<ScannedEntry, &'static str> {
    if volume.read_only {
        return Err("read-only");
    }
    validate_new_name(name)?;
    let name_str = core::str::from_utf8(name).map_err(|_| "invalid-name")?;
    if lookup_entry_generic(volume, io, dir_cluster, name)?.is_some() {
        return Err("exists");
    }
    if directory_depth(volume, io, dir_cluster)? + 1 > MAX_DIR_DEPTH {
        return Err("directory-too-deep");
    }
    let short11 = generate_short_name(volume, io, dir_cluster, name_str)?;
    let stamp = FatEntryStamp::now();
    let (end_slot, total_slots, last_cluster, _) = directory_tail(volume, io, dir_cluster)?;
    let slots_per_cluster = directory_slots_per_cluster(volume);
    let available = total_slots.saturating_sub(end_slot) as usize;
    // Determine needed parent clusters for LFN slots + short entry.
    let (_, count) = build_new_entries(name_str, &short11, 0x10, 0, 0, stamp)?;
    let parent_extra = if count > available {
        ((count - available) as u32 + slots_per_cluster - 1) / slots_per_cluster
    } else {
        0
    };
    if parent_extra as usize + 1 > MAX_NEW_CLUSTERS {
        return Err("directory-too-large");
    }
    let mut clusters = [0u32; MAX_NEW_CLUSTERS];
    find_free_clusters(volume, io, parent_extra as usize + 1, &mut clusters)?;
    let child_cluster = clusters[0];
    // Data first: initialize the new directory cluster with . and .. entries.
    let zero = SectorBuf::zero();
    for sector in 0..volume.sectors_per_cluster as u32 {
        write_cluster_sector(volume, io, child_cluster, sector, &zero.0)?;
    }
    let mut dot = [0u8; 32];
    dot[0..11].copy_from_slice(b".          ");
    dot[11] = 0x10;
    dot[13] = stamp.create_tenths;
    write_u16_le(&mut dot, 14, stamp.create_time);
    write_u16_le(&mut dot, 16, stamp.create_date);
    write_u16_le(&mut dot, 18, stamp.access_date);
    write_u16_le(&mut dot, 22, stamp.write_time);
    write_u16_le(&mut dot, 24, stamp.write_date);
    write_u16_le(&mut dot, 20, (child_cluster >> 16) as u16);
    write_u16_le(&mut dot, 26, (child_cluster & 0xFFFF) as u16);
    let mut dotdot = dot;
    dotdot[0..11].copy_from_slice(b"..         ");
    let parent_dotdot = if dir_cluster == volume.root_cluster {
        0
    } else {
        dir_cluster
    };
    write_u16_le(&mut dotdot, 20, (parent_dotdot >> 16) as u16);
    write_u16_le(&mut dotdot, 26, (parent_dotdot & 0xFFFF) as u16);
    let mut first_sector = SectorBuf::zero();
    first_sector.0[0..32].copy_from_slice(&dot);
    first_sector.0[32..64].copy_from_slice(&dotdot);
    write_cluster_sector(volume, io, child_cluster, 0, &first_sector.0)?;
    // Data first: zero any parent extension clusters.
    if parent_extra > 0 {
        for i in 0..parent_extra as usize {
            for sector in 0..volume.sectors_per_cluster as u32 {
                write_cluster_sector(volume, io, clusters[1 + i], sector, &zero.0)?;
            }
        }
    }
    // FAT copies: child cluster EOC, and parent extension chain if needed.
    write_fat_entry(volume, io, child_cluster, 0x0FFF_FFFF)?;
    if parent_extra > 0 {
        write_fat_entry(volume, io, last_cluster, clusters[1])?;
        for i in 0..parent_extra as usize {
            let next_value = if i + 1 < parent_extra as usize {
                clusters[2 + i]
            } else {
                0x0FFF_FFFF
            };
            write_fat_entry(volume, io, clusters[1 + i], next_value)?;
        }
    }
    // Directory entries last: fill in the child cluster now that it exists.
    let (entries2, count2) = build_new_entries(name_str, &short11, 0x10, child_cluster, 0, stamp)?;
    write_dir_slots(volume, io, dir_cluster, end_slot, &entries2[..count2])?;
    let mut result: Option<ScannedEntry> = None;
    scan_directory(volume, io, dir_cluster, |entry| {
        if entry.short_slot == end_slot + count2 as u32 - 1 {
            result = Some(*entry);
            return Ok(false);
        }
        Ok(true)
    })?;
    result.ok_or("io-error")
}

pub fn unlink_entry(dir_cluster: u32, name: &[u8]) -> Result<(), &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let result = {
            let mut io = VirtioIo;
            let Some(volume) = runtime_volume_mut() else {
                return Err("not-mounted");
            };
            runtime_cache_namespace_reset(volume)?;
            unlink_entry_generic(volume, &mut io, dir_cluster, name)
        };
        result?;
        // Persist the flushed directory/FAT state and the in-memory FSInfo
        // count/hint. No full FAT scan happens per unlink.
        flush_runtime()
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, name);
        Err("not-mounted")
    }
}

fn remove_dir_entries(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    entry: &ScannedEntry,
) -> Result<(), &'static str> {
    // Deletion order: directory entry first, FAT chain later.
    for index in 0..entry.lfn_count as usize {
        if index < MAX_LFN_ENTRIES {
            dir_slot_mark_deleted(volume, io, dir_cluster, entry.lfn_slots[index])?;
        }
    }
    dir_slot_mark_deleted(volume, io, dir_cluster, entry.short_slot)
}

fn unlink_entry_generic(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    name: &[u8],
) -> Result<(), &'static str> {
    if volume.read_only {
        return Err("read-only");
    }
    let Some(entry) = lookup_entry_generic(volume, io, dir_cluster, name)? else {
        return Err("not-found");
    };
    if entry.is_dir() {
        return Err("is-a-directory");
    }
    remove_dir_entries(volume, io, dir_cluster, &entry)?;
    free_chain(volume, io, entry.first_cluster)
}

pub fn directory_is_empty(
    dir_cluster: u32,
) -> Result<bool, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        return directory_is_empty_generic(volume, &mut io, dir_cluster);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = dir_cluster;
        Err("not-mounted")
    }
}

fn directory_is_empty_generic(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
) -> Result<bool, &'static str> {
    let mut empty = true;
    scan_directory(volume, io, dir_cluster, |entry| {
        if entry.name() == b"." || entry.name() == b".." {
            return Ok(true);
        }
        empty = false;
        Ok(false)
    })?;
    Ok(empty)
}

pub fn remove_directory(dir_cluster: u32, name: &[u8]) -> Result<(), &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        if volume.read_only {
            return Err("read-only");
        }
        let Some(entry) = lookup_entry_generic(volume, &mut io, dir_cluster, name)? else {
            return Err("not-found");
        };
        if !entry.is_dir() {
            return Err("not-a-directory");
        }
        runtime_cache_namespace_reset(volume)?;
        let child_cluster = entry.first_cluster;
        if !directory_is_empty_generic(volume, &mut io, child_cluster)? {
            return Err("not-empty");
        }
        remove_dir_entries(volume, &mut io, dir_cluster, &entry)?;
        return free_chain(volume, &mut io, child_cluster);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, name);
        Err("not-mounted")
    }
}

pub fn rename_entry(
    old_dir: u32,
    old_name: &[u8],
    new_dir: u32,
    new_name: &[u8],
) -> Result<(), &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        if volume.read_only {
            return Err("read-only");
        }
        validate_new_name(new_name)?;
        runtime_cache_namespace_reset(volume)?;
        let Some(entry) = lookup_entry_generic(volume, &mut io, old_dir, old_name)? else {
            return Err("not-found");
        };
        if entry.is_dir() && directory_contains(volume, &mut io, entry.first_cluster, new_dir)? {
            return Err("directory-cycle");
        }
        if lookup_entry_generic(volume, &mut io, new_dir, new_name)?.is_some() {
            return Err("exists");
        }
        if entry.is_dir() && old_dir != new_dir {
            let new_depth = directory_depth(volume, &mut io, new_dir)? + 1;
            if new_depth > MAX_DIR_DEPTH {
                return Err("directory-too-deep");
            }
            if directory_subtree_exceeds(
                volume,
                &mut io,
                entry.first_cluster,
                MAX_DIR_DEPTH - new_depth,
            )? {
                return Err("directory-too-deep");
            }
        }
        let new_name_str = core::str::from_utf8(new_name).map_err(|_| "invalid-name")?;
        let short11 = generate_short_name(volume, &mut io, new_dir, new_name_str)?;
        let attr = entry.attr;
        let (entries, count) = build_new_entries(
            new_name_str,
            &short11,
            attr,
            entry.first_cluster,
            entry.size,
            FatEntryStamp::renamed_from(&entry),
        )?;
        let (end_slot, total_slots, last_cluster, _) = directory_tail(volume, &mut io, new_dir)?;
        let (_, _) = extend_directory_for_slots(
            volume,
            &mut io,
            new_dir,
            end_slot,
            total_slots,
            last_cluster,
            count,
        )?;
        write_dir_slots(volume, &mut io, new_dir, end_slot, &entries[..count])?;
        // If a directory moved to a different parent, update its .. entry.
        if entry.is_dir() && old_dir != new_dir {
            let parent_dotdot = if new_dir == volume.root_cluster { 0 } else { new_dir };
            let mut dotdot_slot: Option<u32> = None;
            scan_directory(volume, &mut io, entry.first_cluster, |dot| {
                if dot.name() == b".." {
                    dotdot_slot = Some(dot.short_slot);
                    return Ok(false);
                }
                Ok(true)
            })?;
            if let Some(slot) = dotdot_slot {
                flush_dirent_cache(volume, &mut io)?;
                let (lba, off, mut sector) =
                    dir_slot_read(volume, &mut io, entry.first_cluster, slot)?;
                write_u16_le(&mut sector, off + 20, (parent_dotdot >> 16) as u16);
                write_u16_le(&mut sector, off + 26, (parent_dotdot & 0xFFFF) as u16);
                io.write_sector(lba, &sector)?;
                volume.dirent_cache = DirCache {
                    valid: true,
                    dirty: false,
                    lba,
                    data: sector,
                };
            }
        }
        remove_dir_entries(volume, &mut io, old_dir, &entry)
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (old_dir, old_name, new_dir, new_name);
        Err("not-mounted")
    }
}

/// Update the size/first-cluster fields of an entry identified by its
/// directory and short slot. Timestamps stay at the fixed value.
fn update_dirent_fields(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    short_slot: u32,
    first_cluster: u32,
    size: u32,
) -> Result<(), &'static str> {
    let (lba, off) = directory_slot_location_io(volume, io, dir_cluster, short_slot)?;
    if volume.dirent_cache.valid && volume.dirent_cache.dirty && volume.dirent_cache.lba != lba {
        flush_dirent_cache(volume, io)?;
    }
    let mut sector = if volume.dirent_cache.valid && volume.dirent_cache.lba == lba {
        volume.dirent_cache.data
    } else {
        let mut fresh = SectorBuf::zero();
        io.read_sector(lba, &mut fresh.0)?;
        fresh.0
    };
    write_u16_le(&mut sector, off + 20, (first_cluster >> 16) as u16);
    write_u16_le(&mut sector, off + 26, (first_cluster & 0xFFFF) as u16);
    write_u32_le(&mut sector, off + 28, size);
    // Write and access use wall time; the created fields at 13..18 stay as
    // recorded when the entry was created (rename preserves them too).
    let (write_time, write_date) = current_dos_datetime();
    write_u16_le(&mut sector, off + 22, write_time);
    write_u16_le(&mut sector, off + 24, write_date);
    write_u16_le(&mut sector, off + 18, write_date);
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    bump_write_epoch();
    if volume.write_back {
        volume.dirent_cache = DirCache {
            valid: true,
            dirty: true,
            lba,
            data: sector,
        };
    } else {
        io.write_sector(lba, &sector)?;
        volume.dirent_cache = DirCache {
            valid: true,
            dirty: false,
            lba,
            data: sector,
        };
    }
    Ok(())
}

pub fn update_entry_field(
    dir_cluster: u32,
    short_slot: u32,
    first_cluster: u32,
    size: u32,
) -> Result<(), &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        return update_dirent_fields(volume, &mut io, dir_cluster, short_slot, first_cluster, size);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, short_slot, first_cluster, size);
        Err("not-mounted")
    }
}

fn set_entry_attr_io(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    name: &[u8],
    attrs: u8,
) -> Result<u8, &'static str> {
    if attrs & !ATTR_SETTABLE != 0 {
        return Err("invalid-attributes");
    }
    let Some(entry) = lookup_entry_generic(volume, io, dir_cluster, name)? else {
        return Err("not-found");
    };
    let new_attr = (entry.attr & !ATTR_SETTABLE) | (attrs & ATTR_SETTABLE);
    let (lba, off) = directory_slot_location_io(volume, io, dir_cluster, entry.short_slot)?;
    if volume.dirent_cache.valid && volume.dirent_cache.dirty && volume.dirent_cache.lba != lba {
        flush_dirent_cache(volume, io)?;
    }
    let mut sector = if volume.dirent_cache.valid && volume.dirent_cache.lba == lba {
        volume.dirent_cache.data
    } else {
        let mut fresh = SectorBuf::zero();
        io.read_sector(lba, &mut fresh.0)?;
        fresh.0
    };
    sector[off + 11] = new_attr;
    if volume.write_back {
        volume.dirent_cache = DirCache {
            valid: true,
            dirty: true,
            lba,
            data: sector,
        };
    } else {
        io.write_sector(lba, &sector)?;
        volume.dirent_cache = DirCache {
            valid: true,
            dirty: false,
            lba,
            data: sector,
        };
    }
    Ok(new_attr)
}

/// Set the read-only, hidden and system bits of `/disk` entry `name` in
/// `dir_cluster`; directory and archive bits are preserved. Returns the new
/// attribute byte. The caller's bits are validated: only `ATTR_SETTABLE`.
pub fn set_entry_attr(dir_cluster: u32, name: &[u8], attrs: u8) -> Result<u8, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        if volume.read_only {
            return Err("read-only");
        }
        runtime_cache_namespace_reset(volume)?;
        set_entry_attr_io(volume, &mut io, dir_cluster, name, attrs)
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, name, attrs);
        Err("not-mounted")
    }
}

/// Truncate on open: deletion order is directory entry first (zero size and
/// cluster), then free the old FAT chain in both copies.
pub fn truncate_entry(
    dir_cluster: u32,
    short_slot: u32,
    old_first_cluster: u32,
) -> Result<(), &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        if volume.read_only {
            return Err("read-only");
        }
        runtime_cache_namespace_reset(volume)?;
        update_dirent_fields(volume, &mut io, dir_cluster, short_slot, 0, 0)?;
        return free_chain(volume, &mut io, old_first_cluster);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, short_slot, old_first_cluster);
        Err("not-mounted")
    }
}

// ---------------------------------------------------------------------------
// File cursors, reading and writing.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FileCursor {
    pub first_cluster: u32,
    pub size: u32,
    pub hint_index: u32,
    pub hint_cluster: u32,
    pub epoch: u32,
}

impl FileCursor {
    pub const EMPTY: Self = Self {
        first_cluster: 0,
        size: 0,
        hint_index: 0,
        hint_cluster: 0,
        epoch: 0,
    };
}

fn chain_clusters_needed(size: u32, cluster_bytes: u32) -> u32 {
    if size == 0 {
        0
    } else {
        (size + cluster_bytes - 1) / cluster_bytes
    }
}

fn cluster_at_index(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    cursor: &mut FileCursor,
    index: u32,
) -> Result<u32, &'static str> {
    if cursor.first_cluster == 0 {
        return Err("chain-shorter-than-size");
    }
    let mut current;
    let mut current_index;
    if index >= cursor.hint_index && cursor.hint_cluster != 0 && cursor.hint_index <= index {
        current = cursor.hint_cluster;
        current_index = cursor.hint_index;
    } else {
        current = cursor.first_cluster;
        current_index = 0;
    }
    let mut steps = 0u32;
    while current_index < index {
        steps += 1;
        if steps as u64 > volume.cluster_count as u64 {
            return Err("cluster-loop");
        }
        current = match chain_next(volume, io, current)? {
            Some(next) => next,
            None => return Err("chain-shorter-than-size"),
        };
        current_index += 1;
    }
    cursor.hint_index = index;
    cursor.hint_cluster = current;
    Ok(current)
}

#[allow(unused_assignments)]
fn chain_stats(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    first_cluster: u32,
) -> Result<(u32, u32), &'static str> {
    if first_cluster == 0 {
        return Ok((0, 0));
    }
    let mut cluster = first_cluster;
    let mut count = 0u32;
    let mut last = first_cluster;
    let mut steps = 0u32;
    loop {
        steps += 1;
        if steps as u64 > volume.cluster_count as u64 {
            return Err("cluster-loop");
        }
        count += 1;
        last = cluster;
        match chain_next(volume, io, cluster)? {
            Some(next) => cluster = next,
            None => break,
        }
    }
    Ok((count, last))
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn read_cache_mut() -> &'static mut ReadCache {
    // SAFETY: single core; data cache access is serialised by the filesystem lock.
    unsafe { &mut *core::ptr::addr_of_mut!(RUNTIME_READ_CACHE) }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn write_cache_mut() -> &'static mut WriteCache {
    // SAFETY: single core; data cache access is serialised by the filesystem lock.
    unsafe { &mut *core::ptr::addr_of_mut!(RUNTIME_WRITE_CACHE) }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn read_cache_clear() {
    read_cache_mut().valid = false;
    read_cache_mut().len = 0;
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn write_cache_discard() {
    let cache = write_cache_mut();
    cache.valid = false;
    cache.dirty = false;
    cache.len = 0;
}

/// Read the authoritative first cluster and size for a file's directory entry
/// so a descriptor cursor stays coherent after another descriptor flushed the
/// shared write-behind cache.
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn read_dirent_chain_size(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    dir_cluster: u32,
    short_slot: u32,
) -> Result<(u32, u32), &'static str> {
    let (lba, off) = directory_slot_location_io(volume, io, dir_cluster, short_slot)?;
    let data = if volume.dirent_cache.valid && volume.dirent_cache.lba == lba {
        volume.dirent_cache.data
    } else {
        if volume.dirent_cache.valid && volume.dirent_cache.dirty {
            flush_dirent_cache(volume, io)?;
        }
        let mut sector = SectorBuf::zero();
        io.read_sector(lba, &mut sector.0)?;
        volume.dirent_cache = DirCache {
            valid: true,
            dirty: false,
            lba,
            data: sector.0,
        };
        sector.0
    };
    let high = read_u16_le(&data, off + 20) as u32;
    let low = read_u16_le(&data, off + 26) as u32;
    let size = read_u32_le(&data, off + 28);
    Ok(((high << 16) | low, size))
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn current_write_epoch() -> u32 {
    WRITE_EPOCH.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn bump_write_epoch() {
    WRITE_EPOCH.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub(crate) fn runtime_cache_namespace_reset(
    volume: &mut FatVolume,
) -> Result<(), &'static str> {
    write_cache_flush(volume)?;
    write_cache_discard();
    read_cache_clear();
    bump_write_epoch();
    Ok(())
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub(crate) fn runtime_cache_clear() {
    write_cache_discard();
    read_cache_clear();
    bump_write_epoch();
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn read_cache_serve(cursor: &FileCursor, offset: u64, out: &mut [u8]) -> bool {
    let cache = read_cache_mut();
    if !cache.valid
        || cache.first_cluster != cursor.first_cluster
        || cache.file_size != cursor.size
        || offset < cache.start
        || offset + out.len() as u64 > cache.start + cache.len as u64
    {
        return false;
    }
    let local = (offset - cache.start) as usize;
    out.copy_from_slice(&cache.data.0[local..local + out.len()]);
    true
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn fill_read_cache(
    volume: &mut FatVolume,
    cursor: &mut FileCursor,
    offset: u64,
    count: usize,
) -> Result<bool, &'static str> {
    if offset % 512 != 0 || count == 0 || count > READ_AHEAD_BYTES {
        return Ok(false);
    }
    let available = cursor.size as u64 - offset;
    let mut fill_len = available.min(READ_AHEAD_BYTES as u64) as usize;
    fill_len &= !511usize;
    if fill_len < count || fill_len < 512 {
        return Ok(false);
    }
    let cache = read_cache_mut();
    cache.valid = false;
    cache.len = 0;
    let cluster_bytes = volume.cluster_bytes as u64;
    let spc = volume.sectors_per_cluster as u32;
    let mut io = VirtioIo;
    let mut hint = *cursor;
    let mut done = 0usize;
    while done < fill_len {
        let absolute = offset + done as u64;
        let cluster_index = (absolute / cluster_bytes) as u32;
        let in_cluster = (absolute % cluster_bytes) as u32;
        if in_cluster % 512 != 0 {
            cache.valid = false;
            return Ok(false);
        }
        let cluster = cluster_at_index(volume, &mut io, &mut hint, cluster_index)?;
        let sector_in_cluster = in_cluster / 512;
        let want = ((fill_len - done) / 512).min(MAX_BATCH_BYTES / 512);
        let start_lba = cluster_sector_lba(volume, cluster, sector_in_cluster);
        let mut cur_cluster = cluster;
        let mut cur_index = cluster_index;
        let mut sec = sector_in_cluster;
        let mut lba = start_lba;
        let mut batch_sectors = 0usize;
        let mut last_cluster = cluster;
        let mut last_index = cluster_index;
        while batch_sectors < want {
            batch_sectors += 1;
            last_cluster = cur_cluster;
            last_index = cur_index;
            if batch_sectors == want {
                break;
            }
            let expected = lba + 1;
            sec += 1;
            if sec < spc {
                lba = expected;
                continue;
            }
            let next_index = cur_index + 1;
            let mut probe = hint;
            probe.hint_index = cur_index;
            probe.hint_cluster = cur_cluster;
            let next = match cluster_at_index(volume, &mut io, &mut probe, next_index) {
                Ok(next)
                    if next >= 2
                        && next <= volume.max_cluster()
                        && cluster_sector_lba(volume, next, 0) == expected =>
                {
                    next
                }
                _ => break,
            };
            cur_cluster = next;
            cur_index = next_index;
            sec = 0;
            lba = expected;
        }
        let bytes = batch_sectors * 512;
        io.read_sectors_batch(start_lba, &mut cache.data.0[done..done + bytes])?;
        hint.hint_index = last_index;
        hint.hint_cluster = last_cluster;
        done += bytes;
    }
    cache.valid = true;
    cache.first_cluster = cursor.first_cluster;
    cache.file_size = cursor.size;
    cache.start = offset;
    cache.len = fill_len;
    cursor.hint_index = hint.hint_index;
    cursor.hint_cluster = hint.hint_cluster;
    Ok(true)
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub(crate) fn write_cache_flush(volume: &mut FatVolume) -> Result<(), &'static str> {
    let cache = write_cache_mut();
    if !cache.dirty || cache.len == 0 {
        cache.dirty = false;
        cache.len = 0;
        return Ok(());
    }
    let dir_cluster = cache.dir_cluster;
    let short_slot = cache.short_slot;
    let start = cache.start;
    let mut cursor = cache.cursor;
    let chunk_limit = MAX_BATCH_BYTES.min(MAX_NEW_CLUSTERS * volume.cluster_bytes as usize);
    let mut done = 0usize;
    while done < cache.len {
        let chunk = (cache.len - done).min(chunk_limit);
        let result = write_at_runtime_direct(
            volume,
            &mut cursor,
            dir_cluster,
            short_slot,
            start + done as u64,
            &cache.data.0[done..done + chunk],
            false,
        );
        match result {
            Ok(written) if written == chunk => done += chunk,
            Ok(_) => {
                cache.valid = false;
                cache.dirty = false;
                cache.len = 0;
                return Err("short-write");
            }
            Err(reason) => {
                cache.valid = false;
                cache.dirty = false;
                cache.len = 0;
                return Err(reason);
            }
        }
    }
    cache.cursor = cursor;
    cache.start = cache.cursor.size as u64;
    cache.len = 0;
    cache.dirty = false;
    cache.valid = true;
    let read = read_cache_mut();
    if read.valid && read.first_cluster == cache.cursor.first_cluster && cache.cursor.first_cluster != 0 {
        read.valid = false;
        read.len = 0;
    }
    Ok(())
}

pub fn read_at_runtime(
    dir_cluster: u32,
    short_slot: u32,
    cursor: &mut FileCursor,
    offset: u64,
    out: &mut [u8],
) -> Result<usize, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        let write_key_matches = {
            let cache = write_cache_mut();
            cache.valid && cache.dir_cluster == dir_cluster && cache.short_slot == short_slot
        };
        if write_key_matches {
            let dirty = write_cache_mut().dirty;
            if dirty {
                write_cache_flush(volume)?;
            }
            let cache = write_cache_mut();
            if cache.valid {
                cursor.first_cluster = cache.cursor.first_cluster;
                cursor.size = cache.cursor.size;
            }
            cursor.epoch = current_write_epoch();
        } else if cursor.epoch != current_write_epoch() {
            // The spawn path passes the sentinel (u32::MAX, u32::MAX) with a
            // cursor already filled from its resolved directory entry; it has
            // no directory slot to re-read.
            if dir_cluster != u32::MAX || short_slot != u32::MAX {
                let (first_cluster, size) =
                    read_dirent_chain_size(volume, &mut io, dir_cluster, short_slot)?;
                cursor.first_cluster = first_cluster;
                cursor.size = size;
            }
            cursor.epoch = current_write_epoch();
        }
        if offset >= cursor.size as u64 {
            return Ok(0);
        }
        let available = cursor.size as u64 - offset;
        let count = (out.len() as u64).min(available) as usize;
        if count == 0 {
            return Ok(0);
        }
        if count <= READ_AHEAD_BYTES {
            if read_cache_serve(cursor, offset, &mut out[..count]) {
                return Ok(count);
            }
            if offset % 512 == 0
                && fill_read_cache(volume, cursor, offset, count)?
                && read_cache_serve(cursor, offset, &mut out[..count])
            {
                return Ok(count);
            }
        }
        let cluster_bytes = volume.cluster_bytes as u64;
        let spc = volume.sectors_per_cluster as u32;
        let mut done = 0usize;
        while done < count {
            let absolute = offset + done as u64;
            let cluster_index = (absolute / cluster_bytes) as u32;
            let in_cluster = (absolute % cluster_bytes) as u32;
            let cluster = cluster_at_index(volume, &mut io, cursor, cluster_index)?;
            let sector_in_cluster = in_cluster / 512;
            let in_sector = (in_cluster % 512) as usize;
            if in_sector == 0 && count - done >= 512 {
                let max_sectors = ((count - done) / 512).min(8);
                let start_lba = cluster_sector_lba(volume, cluster, sector_in_cluster);
                let sectors_per_cluster = volume.sectors_per_cluster as u32;
                let mut sec_in = sector_in_cluster;
                let mut cur_cluster = cluster;
                let mut cur_index = cluster_index;
                let mut lba = start_lba;
                let mut batch_sectors = 0usize;
                let mut last_cluster = cluster;
                let mut last_index = cluster_index;
                while batch_sectors < max_sectors {
                    batch_sectors += 1;
                    last_cluster = cur_cluster;
                    last_index = cur_index;
                    if batch_sectors == max_sectors {
                        break;
                    }
                    let expected_lba = lba + 1;
                    sec_in += 1;
                    if sec_in < sectors_per_cluster {
                        lba = expected_lba;
                        continue;
                    }
                    let next_index = cur_index + 1;
                    let mut probe = *cursor;
                    probe.hint_index = cur_index;
                    probe.hint_cluster = cur_cluster;
                    let next = match cluster_at_index(volume, &mut io, &mut probe, next_index) {
                        Ok(next)
                            if next >= 2
                                && next <= volume.max_cluster()
                                && cluster_sector_lba(volume, next, 0) == expected_lba =>
                        {
                            next
                        }
                        _ => break,
                    };
                    cur_cluster = next;
                    cur_index = next_index;
                    sec_in = 0;
                    lba = expected_lba;
                }
                io.read_sectors_batch(start_lba, &mut out[done..done + batch_sectors * 512])?;
                cursor.hint_index = last_index;
                cursor.hint_cluster = last_cluster;
                done += batch_sectors * 512;
                continue;
            }
            let sector_lba = cluster_sector_lba(volume, cluster, sector_in_cluster);
            let mut sector = SectorBuf::zero();
            io.read_sector(sector_lba, &mut sector.0)?;
            let room_sector = 512 - in_sector;
            let room_cluster = (cluster_bytes - in_cluster as u64) as usize;
            let room = room_sector.min(room_cluster).min(count - done);
            out[done..done + room].copy_from_slice(&sector.0[in_sector..in_sector + room]);
            done += room;
        }
        let _ = spc;
        Ok(done)
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (dir_cluster, short_slot, cursor, offset, out);
        Err("not-mounted")
    }
}

fn write_cluster_slice(
    volume: &FatVolume,
    io: &mut dyn BlockIo,
    cluster: u32,
    cluster_offset: u32,
    data: &[u8],
    new_cluster: bool,
) -> Result<(), &'static str> {
    if data.is_empty() {
        return Ok(());
    }
    let cluster_bytes = volume.cluster_bytes;
    if cluster_offset as usize + data.len() > cluster_bytes as usize {
        return Err("write-span-error");
    }
    let mut position = 0usize;
    while position < data.len() {
        let within = cluster_offset as usize + position;
        let sector_in_cluster = (within / 512) as u32;
        let in_sector = within % 512;
        let room = (512 - in_sector).min(data.len() - position);
        let lba = cluster_sector_lba(volume, cluster, sector_in_cluster);
        let mut sector = SectorBuf::zero();
        if !new_cluster {
            io.read_sector(lba, &mut sector.0)?;
        }
        sector.0[in_sector..in_sector + room].copy_from_slice(&data[position..position + room]);
        io.write_sector(lba, &sector.0)?;
        position += room;
    }
    Ok(())
}

fn zero_new_cluster(
    volume: &FatVolume,
    io: &mut dyn BlockIo,
    cluster: u32,
) -> Result<(), &'static str> {
    let zero = SectorBuf::zero();
    for sector in 0..volume.sectors_per_cluster as u32 {
        write_cluster_sector(volume, io, cluster, sector, &zero.0)?;
    }
    Ok(())
}

/// Write bytes at `offset` (or append when `append` is true). The write either
/// succeeds fully or returns an error, except that a disk I/O error can occur
/// after some data sectors were written (metadata is only changed after both
/// FAT copies are updated). Returns the number of bytes written and updates the
/// cursor's first cluster and size.
pub fn write_at_runtime(
    cursor: &mut FileCursor,
    dir_cluster: u32,
    short_slot: u32,
    offset: u64,
    data: &[u8],
    append: bool,
) -> Result<usize, &'static str> {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        if data.len() > MAX_IO_BYTES {
            return Err("invalid-length");
        }
        if data.is_empty() {
            return Ok(0);
        }
        let Some(volume) = runtime_volume_mut() else {
            return Err("not-mounted");
        };
        if volume.read_only {
            return Err("read-only");
        }
        let cache_key_matches = {
            let cache = write_cache_mut();
            cache.valid && cache.dir_cluster == dir_cluster && cache.short_slot == short_slot
        };
        if cache_key_matches {
            let cache = write_cache_mut();
            cursor.first_cluster = cache.cursor.first_cluster;
            cursor.size = (cache.start + cache.len as u64) as u32;
            cursor.epoch = current_write_epoch();
        } else {
            if write_cache_mut().valid && write_cache_mut().dirty {
                write_cache_flush(volume)?;
            }
            if write_cache_mut().valid {
                write_cache_discard();
            }
            if cursor.epoch != current_write_epoch() {
                let mut io = VirtioIo;
                let (first_cluster, size) =
                    read_dirent_chain_size(volume, &mut io, dir_cluster, short_slot)?;
                cursor.first_cluster = first_cluster;
                cursor.size = size;
                cursor.epoch = current_write_epoch();
            }
        }
        let start = if append {
            cursor.size as u64
        } else {
            offset
        };
        if start > cursor.size as u64 {
            return Err("invalid-offset");
        }
        let end = start
            .checked_add(data.len() as u64)
            .ok_or("file-too-large")?;
        if end > MAX_FILE_BYTES {
            return Err("file-too-large");
        }
        let read = read_cache_mut();
        if read.valid && cursor.first_cluster != 0 && read.first_cluster == cursor.first_cluster {
            read.valid = false;
            read.len = 0;
        }
        if cache_key_matches {
            let (expected_end, needs_flush) = {
                let cache = write_cache_mut();
                (cache.start + cache.len as u64, cache.len + data.len() > WRITE_BACK_BYTES)
            };
            if start == cursor.size as u64 && start == expected_end && data.len() <= WRITE_BACK_BYTES {
                if needs_flush {
                    write_cache_flush(volume)?;
                    let cache = write_cache_mut();
                    cursor.first_cluster = cache.cursor.first_cluster;
                    cursor.size = cache.cursor.size;
                    cursor.epoch = current_write_epoch();
                }
                let cache = write_cache_mut();
                if cache.len + data.len() <= WRITE_BACK_BYTES {
                    let old_len = cache.len;
                    cache.data.0[old_len..old_len + data.len()].copy_from_slice(data);
                    cache.len = old_len + data.len();
                    cache.dirty = cache.len != 0;
                    cursor.first_cluster = cache.cursor.first_cluster;
                    cursor.size = (cache.start + cache.len as u64) as u32;
                    cursor.epoch = current_write_epoch();
                    return Ok(data.len());
                }
            }
            let authoritative = {
                let cache = write_cache_mut();
                (cache.valid, cache.dirty, cache.cursor)
            };
            if authoritative.1 {
                write_cache_flush(volume)?;
            } else {
                write_cache_discard();
            }
            if authoritative.0 {
                cursor.first_cluster = authoritative.2.first_cluster;
                cursor.size = authoritative.2.size;
            }
            cursor.epoch = current_write_epoch();
        } else if write_cache_mut().dirty {
            write_cache_flush(volume)?;
            write_cache_discard();
        }
        if start == cursor.size as u64 && data.len() <= WRITE_BACK_BYTES {
            let cache = write_cache_mut();
            cache.valid = true;
            cache.dirty = true;
            cache.dir_cluster = dir_cluster;
            cache.short_slot = short_slot;
            cache.start = start;
            cache.len = data.len();
            cache.cursor = *cursor;
            cache.data.0[..data.len()].copy_from_slice(data);
            cache.cursor.size = start as u32;
            cursor.size = end as u32;
            cursor.epoch = current_write_epoch();
            return Ok(data.len());
        }
        return write_at_runtime_direct(volume, cursor, dir_cluster, short_slot, offset, data, append);
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        let _ = (cursor, dir_cluster, short_slot, offset, data, append);
        Err("not-mounted")
    }
}

#[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn write_at_runtime_direct(
    volume: &mut FatVolume,
    cursor: &mut FileCursor,
    dir_cluster: u32,
    short_slot: u32,
    offset: u64,
    data: &[u8],
    append: bool,
) -> Result<usize, &'static str> {
    {
        if data.len() > MAX_BATCH_BYTES {
            return Err("invalid-length");
        }
        let mut io = VirtioIo;
        if data.is_empty() {
            return Ok(0);
        }
        let start = if append {
            cursor.size as u64
        } else {
            offset
        };
        if start > cursor.size as u64 {
            return Err("invalid-offset");
        }
        let end = start
            .checked_add(data.len() as u64)
            .ok_or("file-too-large")?;
        if end > MAX_FILE_BYTES {
            return Err("file-too-large");
        }
        let cluster_bytes = volume.cluster_bytes as u64;
        let new_size = (cursor.size as u64).max(end);
        if new_size > MAX_FILE_BYTES {
            return Err("file-too-large");
        }
        let (current_clusters, old_last) = chain_stats(volume, &mut io, cursor.first_cluster)?;
        let needed_clusters = ((new_size + cluster_bytes - 1) / cluster_bytes) as u32;
        let new_clusters_count = needed_clusters.saturating_sub(current_clusters) as usize;
        if new_clusters_count > MAX_NEW_CLUSTERS {
            return Err("too-many-clusters");
        }
        let mut new_clusters = [0u32; MAX_NEW_CLUSTERS];
        if new_clusters_count > 0 {
            find_free_clusters(volume, &mut io, new_clusters_count, &mut new_clusters)?;
        }
        // Data phase: write every cluster touched by [start, end). Full new
        // clusters are written directly, batching consecutive clusters; partial
        // new clusters are zeroed first so their tail bytes stay deterministic.
        let first_needed_index = (start / cluster_bytes) as u32;
        let last_needed_index = ((end - 1) / cluster_bytes) as u32;
        let mut cluster_index = first_needed_index;
        while cluster_index <= last_needed_index {
            let is_new = cluster_index >= current_clusters;
            let cluster = if is_new {
                let offset_in_new = (cluster_index - current_clusters) as usize;
                if offset_in_new >= new_clusters_count {
                    return Err("chain-shorter-than-size");
                }
                new_clusters[offset_in_new]
            } else {
                cluster_at_index(volume, &mut io, cursor, cluster_index)?
            };
            let cluster_start_byte = cluster_index as u64 * cluster_bytes;
            let write_lo = start.max(cluster_start_byte);
            let write_hi = end.min(cluster_start_byte + cluster_bytes);
            if write_lo >= write_hi {
                cluster_index += 1;
                continue;
            }
            let data_lo = (write_lo - start) as usize;
            let data_hi = (write_hi - start) as usize;
            let cluster_off = (write_lo - cluster_start_byte) as u32;
            if cluster_off == 0
                && write_hi - write_lo == cluster_bytes
                && cluster_bytes as usize <= MAX_BATCH_BYTES
            {
                let mut run_clusters = 1usize;
                let mut run_bytes = cluster_bytes as usize;
                let mut prev_cluster = cluster;
                while cluster_index + run_clusters as u32 <= last_needed_index
                    && run_bytes + cluster_bytes as usize <= MAX_BATCH_BYTES
                {
                    let next_index = cluster_index + run_clusters as u32;
                    let next_cluster = if next_index < current_clusters {
                        cluster_at_index(volume, &mut io, cursor, next_index)?
                    } else {
                        let next_new = (next_index - current_clusters) as usize;
                        if next_new >= new_clusters_count {
                            break;
                        }
                        new_clusters[next_new]
                    };
                    if prev_cluster.checked_add(1) != Some(next_cluster) {
                        break;
                    }
                    let next_start = next_index as u64 * cluster_bytes;
                    if start.max(next_start) != next_start
                        || end.min(next_start + cluster_bytes) != next_start + cluster_bytes
                    {
                        break;
                    }
                    prev_cluster = next_cluster;
                    run_clusters += 1;
                    run_bytes += cluster_bytes as usize;
                }
                let lba = cluster_sector_lba(volume, cluster, 0);
                io.write_sectors_batch(lba, &data[data_lo..data_lo + run_bytes])?;
                cluster_index += run_clusters as u32;
                continue;
            }
            if is_new {
                zero_new_cluster(volume, &mut io, cluster)?;
                write_cluster_slice(
                    volume,
                    &mut io,
                    cluster,
                    cluster_off,
                    &data[data_lo..data_hi],
                    true,
                )?;
            } else {
                write_cluster_slice(
                    volume,
                    &mut io,
                    cluster,
                    cluster_off,
                    &data[data_lo..data_hi],
                    false,
                )?;
            }
            cluster_index += 1;
        }
        // FAT phase only when new clusters are needed: both copies are written
        // before the directory entry is updated.
        let mut first_cluster = cursor.first_cluster;
        if new_clusters_count > 0 {
            let mut updates = [(0u32, 0u32); MAX_NEW_CLUSTERS + 1];
            let mut update_count = 0usize;
            if current_clusters == 0 {
                first_cluster = new_clusters[0];
            } else {
                updates[update_count] = (old_last, new_clusters[0]);
                update_count += 1;
            }
            for i in 0..new_clusters_count {
                let next_value = if i + 1 < new_clusters_count {
                    new_clusters[i + 1]
                } else {
                    0x0FFF_FFFF
                };
                updates[update_count] = (new_clusters[i], next_value);
                update_count += 1;
            }
            write_fat_updates(volume, &mut io, &updates[..update_count])?;
        }
        // Directory entry phase (last): update first cluster and size.
        if first_cluster != cursor.first_cluster || (new_size as u32) != cursor.size {
            update_dirent_fields(
                volume,
                &mut io,
                dir_cluster,
                short_slot,
                first_cluster,
                new_size as u32,
            )?;
        }
                    cursor.first_cluster = first_cluster;
            cursor.size = new_size as u32;
            cursor.hint_index = 0;
            cursor.hint_cluster = 0;
            cursor.epoch = current_write_epoch();
            Ok(data.len())
    }
}

// ---------------------------------------------------------------------------
// Fixture mount helper (read-only validation only).
// ---------------------------------------------------------------------------

pub struct FixtureMountInfo {
    pub read_only: bool,
    pub dirty: bool,
    pub cluster_count: u32,
    pub cluster_bytes: u32,
    pub root_cluster: u32,
    pub hints_ignored: bool,
}

/// Validate a volume from any BlockIo without writing. Used by the M3D gate's
/// malformed/positive fixture pack. The caller owns the I/O object; no global
/// state or heap is touched.
pub fn mount_fixture(
    io: &mut dyn BlockIo,
    capacity: u64,
) -> Result<FixtureMountInfo, &'static str> {
    let mut volume = FatVolume::EMPTY;
    volume.cache_clear();
    validate_and_mount(&mut volume, io, capacity, false)?;
    Ok(FixtureMountInfo {
        read_only: volume.read_only,
        dirty: volume.dirty_on_mount,
        cluster_count: volume.cluster_count,
        cluster_bytes: volume.cluster_bytes,
        root_cluster: volume.root_cluster,
        hints_ignored: volume.hints_ignored,
    })
}

/// Validate every on-disk bound and the entire reachable directory tree.
/// `writable` is true only for the runtime mount; fixture validation never
/// writes the clean bit.
fn validate_and_mount(
    volume: &mut FatVolume,
    io: &mut dyn BlockIo,
    capacity: u64,
    writable: bool,
) -> Result<(), &'static str> {
    // SAFETY: single-core mount diagnostic; IF=0.
    unsafe { *core::ptr::addr_of_mut!(ATTEMPTED_CLUSTERS) = 0; }
    let (bpb, _boot) = probe_geometry(io, capacity)?;
    io.set_write_window(
        bpb.partition_lba,
        bpb.partition_lba.saturating_add(bpb.partition_sectors),
    );
    volume.source = bpb.source;
    volume.partition_type = bpb.partition_type;
    volume.partition_lba = bpb.partition_lba;
    volume.partition_sectors = bpb.partition_sectors;
    volume.base_lba = bpb.partition_lba;
    volume.total_sectors = bpb.total_sectors;
    volume.bytes_per_sector = 512;
    volume.sectors_per_cluster = bpb.sectors_per_cluster;
    volume.cluster_bytes = bpb.sectors_per_cluster as u32 * 512;
    volume.reserved_sectors = bpb.reserved;
    volume.num_fats = bpb.num_fats;
    volume.fat_start_lba = volume.base_lba + bpb.reserved as u64;
    volume.fat_size_sectors = bpb.fat_size;
    volume.data_start_lba = volume.base_lba + bpb.data_start_rel as u64;
    volume.cluster_count = bpb.cluster_count;
    volume.root_cluster = bpb.root_cluster;
    volume.media = bpb.media;
    volume.fsinfo_lba = volume.base_lba + bpb.fsinfo_sector as u64;
    volume.mounted = false;
    volume.read_only = true;
    volume.cache_clear();
    volume.next_free_hint = 2;

    // FSInfo signatures and untrusted hints.
    let mut fsinfo = SectorBuf::zero();
    io.read_sector(volume.fsinfo_lba, &mut fsinfo.0)?;
    if read_u32_le(&fsinfo.0, 0) != 0x4161_5252
        || read_u32_le(&fsinfo.0, 484) != 0x6141_7272
        || read_u32_le(&fsinfo.0, 508) != 0xAA55_0000
    {
        return Err("bad-fsinfo-signature");
    }
    let free_hint = read_u32_le(&fsinfo.0, 488);
    let next_hint = read_u32_le(&fsinfo.0, 492);
    volume.fsinfo_free_hint = free_hint;
    volume.fsinfo_next_hint = next_hint;
    volume.hints_ignored = free_hint > volume.cluster_count
        || !(next_hint == u32::MAX || (next_hint >= 2 && next_hint <= volume.max_cluster()));

    // Reserved FAT entries and the clean-shutdown bit.
    let fat0 = fat_read_entry(volume, io, 0)?;
    if (fat0 & 0xFF) as u8 != volume.media {
        return Err("bad-fat-reserved");
    }
    let fat1 = fat_read_entry(volume, io, 1)?;
    let clean = fat1 & CLEAN_SHUTDOWN_MASK != 0;
    let dirty = !clean;
    volume.dirty_on_mount = dirty;

    // Validate the root directory chain and the complete reachable tree.
    owned_clear();
    validate_chain_mark(volume, io, volume.root_cluster, None)?;
    let mut stack: [(u32, u8); 256] = [(0, 0); 256];
    let mut stack_len = 0usize;
    stack[stack_len] = (volume.root_cluster, 0);
    stack_len += 1;
    while stack_len > 0 {
        stack_len -= 1;
        let (dir_cluster, depth) = stack[stack_len];
        let max = volume.max_cluster();
        let mut entry_index = 0u64;
        loop {
            let Some(entry) = directory_entry_at(volume, io, dir_cluster, entry_index)? else {
                break;
            };
            entry_index += 1;
            let name = entry.name();
            if name == b"." || name == b".." {
                if entry.first_cluster != 0
                    && (entry.first_cluster < 2 || entry.first_cluster > max)
                {
                    return Err("dirent-cluster-out-of-range");
                }
                continue;
            }
            validate_new_name(name)?;
            if entry.is_dir() {
                if entry.first_cluster < 2 || entry.first_cluster > max {
                    return Err("dirent-cluster-out-of-range");
                }
                if depth as usize + 1 > MAX_DIR_DEPTH {
                    return Err("directory-too-deep");
                }
                validate_chain_mark(volume, io, entry.first_cluster, None)?;
                if stack_len >= stack.len() {
                    return Err("directory-too-deep");
                }
                stack[stack_len] = (entry.first_cluster, depth + 1);
                stack_len += 1;
            } else if entry.first_cluster == 0 {
                if entry.size != 0 {
                    return Err("file-zero-cluster-nonzero-size");
                }
            } else {
                if entry.first_cluster < 2 || entry.first_cluster > max {
                    return Err("dirent-cluster-out-of-range");
                }
                validate_chain_mark(volume, io, entry.first_cluster, Some(entry.size))?;
            }
        }
    }

    // One-time mount scan: compute the live free-cluster count and first free
    // cluster. Runtime allocation/free then adjusts both in memory (no scans).
    // The on-disk FSInfo hints remain untrusted hints only.
    let (free_clusters, first_free) = count_free_clusters(volume, io)?;
    volume.free_clusters = free_clusters;
    volume.next_free_hint = if first_free >= 2 && first_free <= volume.max_cluster() {
        first_free
    } else {
        2
    };

    // Decide writability before any write, then apply protection once. A
    // read-only mount writes nothing (no FAT dirty bit, no FSInfo). Virtio-blk
    // keeps its clean-volume default. A protected backend (NVMe, AHCI) mounts
    // read-only unless the partition has the Forgeframe type GUID AND the disk
    // serial matches `forgeframe.nvme_write=<serial>` exactly; an MBR or
    // non-Forgeframe partition is never writable on those backends. Never
    // relax protection around the mount: a read-only mount stays protected
    // for its whole lifetime.
    let rule: &'static str;
    let read_only = if !writable {
        rule = "fixture";
        true
    } else if dirty {
        rule = "dirty-volume";
        true
    } else if bpb.read_only_attribute {
        rule = "read-only-attribute";
        true
    } else if crate::block::is_protected_backend() {
        if !bpb.forgeframe_type {
            rule = "partition-type-not-forgeframe";
            true
        } else if crate::limine::nvme_write_serial().is_none() {
            rule = "serial-option-absent";
            true
        } else if !crate::block::write_selected() {
            rule = "serial-mismatch";
            true
        } else {
            rule = "serial-match";
            false
        }
    } else {
        rule = "virtio-blk";
        false
    };
    volume.read_only = read_only;
    volume.write_rule = rule;
    volume.forgeframe_partition = bpb.forgeframe_type;
    io.apply_write_protection(read_only);
    if !read_only {
        // Mark dirty in both FAT copies for the whole read-write session.
        if let Err(error) = set_clean_bit(volume, io, false) {
            volume.read_only = true;
            io.apply_write_protection(true);
            return Err(error);
        }
    }
    volume.mounted = true;
    Ok(())
}

// ---------------------------------------------------------------------------
// M3D gate helpers: diagnostic lookup for path resolution + clean bit query.
// ---------------------------------------------------------------------------

pub fn lookup_path_info(
    components: &[&[u8]],
    want_dir: bool,
) -> Result<LookupResult, &'static str> {
    let root = runtime_root_cluster().ok_or("not-mounted")?;
    let mut dir = root;
    if components.is_empty() {
        return Ok(LookupResult::Dir(root));
    }
    for (index, component) in components.iter().enumerate() {
        let entry = lookup_entry(dir, component)?.ok_or("not-found")?;
        let is_last = index + 1 == components.len();
        if is_last {
            if want_dir || entry.is_dir() {
                if entry.is_dir() {
                    return Ok(LookupResult::Dir(entry.first_cluster));
                }
                if want_dir {
                    return Err("not-a-directory");
                }
                return Ok(LookupResult::File(entry));
            }
            return Ok(LookupResult::File(entry));
        }
        if !entry.is_dir() {
            return Err("not-a-directory");
        }
        dir = entry.first_cluster;
    }
    Err("not-found")
}

/// Read-only summary of a full runtime directory walk for the NVMe gate.
#[cfg(any(feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub struct WalkSummary {
    pub dirs: u32,
    pub files: u32,
    pub entries: u32,
    pub bytes: u64,
}

#[cfg(any(feature = "nvme-gate-test", feature = "ahci-gate-test"))]
fn walk_dir_read_only(
    dir_cluster: u32,
    depth: usize,
    summary: &mut WalkSummary,
) -> Result<(), &'static str> {
    if depth > MAX_DIR_DEPTH {
        return Err("directory-too-deep");
    }
    summary.dirs += 1;
    let mut index = 0u64;
    loop {
        let Some((name_len, name_buf, _attr, _stamp)) =
            list_dir_index_runtime(dir_cluster, index)?
        else {
            break;
        };
        let name = &name_buf[..name_len];
        let entry = lookup_entry(dir_cluster, name)?.ok_or("walk-entry-missing")?;
        summary.entries += 1;
        let (cluster_bytes, clusters) = {
            let volume = runtime_volume_mut().ok_or("not-mounted")?;
            let mut io = VirtioIo;
            let bytes = volume.cluster_bytes;
            let clusters = if entry.first_cluster == 0 {
                0
            } else {
                chain_stats(volume, &mut io, entry.first_cluster)?.0
            };
            (bytes, clusters)
        };
        if entry.is_dir() {
            if entry.first_cluster < 2 || clusters == 0 {
                return Err("walk-directory-cluster");
            }
            walk_dir_read_only(entry.first_cluster, depth + 1, summary)?;
        } else {
            if entry.first_cluster == 0 {
                if entry.size != 0 {
                    return Err("file-zero-cluster-nonzero-size");
                }
            } else {
                let need = chain_clusters_needed(entry.size, cluster_bytes);
                if clusters < need {
                    return Err("chain-shorter-than-size");
                }
            }
            summary.files += 1;
            summary.bytes += entry.size as u64;
        }
        index += 1;
    }
    Ok(())
}

/// Gate helper: walk every directory and resolve every entry of the mounted
/// volume through the runtime read path without writing. Used to prove a
/// read-only NVMe mount leaves the image byte-identical after a full walk.
#[cfg(any(feature = "nvme-gate-test", feature = "ahci-gate-test"))]
pub fn read_only_walk_runtime() -> Result<WalkSummary, &'static str> {
    let root = runtime_root_cluster().ok_or("not-mounted")?;
    let mut summary = WalkSummary {
        dirs: 0,
        files: 0,
        entries: 0,
        bytes: 0,
    };
    walk_dir_read_only(root, 0, &mut summary)?;
    Ok(summary)
}

pub enum LookupResult {
    Dir(u32),
    File(ScannedEntry),
}

/// Read the raw on-disk volume geometry into MountInfo for the gate summary.
pub fn runtime_mount_info() -> MountInfo {
    runtime_volume_info()
}

/// Verify both FAT copies currently match (read-only diagnostic for the gate).
pub fn runtime_fat_copies_match() -> bool {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return false;
        };
        let bytes = volume.fat_size_sectors as usize * 512;
        if bytes > 8 * 1024 * 1024 {
            return false;
        }
        let mut offset = 0usize;
        while offset < volume.fat_size_sectors as usize {
            let mut a = SectorBuf::zero();
            let mut b = SectorBuf::zero();
            let lba1 = volume.fat_start_lba + offset as u64;
            let lba2 = lba1 + volume.fat_size_sectors as u64;
            if io.read_sector(lba1, &mut a.0).is_err() || io.read_sector(lba2, &mut b.0).is_err() {
                return false;
            }
            if a.0 != b.0 {
                return false;
            }
            offset += 1;
        }
        return true;
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        false
    }
}

#[cfg(feature = "m3d-gate-test")]
pub fn runtime_clean_bit() -> bool {
    #[cfg(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test"))]
    {
        let mut io = VirtioIo;
        let Some(volume) = runtime_volume_mut() else {
            return false;
        };
        match fat_read_entry(volume, &mut io, 1) {
            Ok(value) => value & CLEAN_SHUTDOWN_MASK != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(any(not(feature = "qemu-test-exit"), feature = "m3d-gate-test", feature = "m3e-gate-test", feature = "m4c-gate-test", feature = "m4e-gate-test", feature = "m4f-gate-test", feature = "m5a-gate-test", feature = "m5c-gate-test", feature = "m5p-gate-test", feature = "nvme-gate-test", feature = "ahci-gate-test")))]
    {
        false
    }
}
