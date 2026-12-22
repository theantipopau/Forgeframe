//! Milestone 3D: virtual filesystem over the read-only RAM image and FAT32.
//!
//! Mounts: `/` (virtual root), `/ram` (read-only M3A FFRAMFS1) and `/disk`
//! (FAT32 on virtio-blk). Per-process current working directories start at `/`
//! and use the VFS `chdir` syscall. Windows drive-letter mapping (for example
//! `C:\` to `/disk`) is planned for the compatibility layer and is NOT
//! implemented here.
//!
//! Paths are UTF-8, at most 128 bytes including separators, and are resolved
//! relative to the caller's current directory. `.` and `..` components are
//! normalized lexically before lookup, repeated slashes collapse, and the
//! result is always absolute. Name components are validated against the FAT32
//! name rules (at most 63 UTF-16 units, no `\ / : * ? " < > |`, no control
//! bytes, no reserved device names such as CON or COM1).
//!
//! Limits: `MAX_FILE_BYTES = 64 MiB`, `MAX_NAME_UNITS = 63 UTF-16 units`,
//! `MAX_PATH_BYTES = 128`, `MAX_FDS = 8` at fd 3..10, `MAX_IO_BYTES = 4096`.
//! `/ram` is read-only: every write, create, truncate, unlink, mkdir, rmdir or
//! rename that touches it returns `-3` (not permitted).

#![allow(dead_code)]

use crate::fat32::{self, FileCursor};
use crate::kprintln;
use crate::process;
use crate::ramfs;

pub const MAX_PATH_BYTES: usize = 128;
pub const MAX_FDS: usize = 8;
pub const FD_BASE: u64 = 3;
pub const MAX_IO_BYTES: usize = 4096;
pub const MAX_NAME_UNITS: usize = fat32::MAX_NAME_UNITS;
pub const MAX_FILE_BYTES: u64 = fat32::MAX_FILE_BYTES;

#[repr(align(512))]
struct IoBuffer([u8; MAX_IO_BYTES]);

// open flags (rdx of SYS_OPEN).
pub const O_READ: u64 = 1;
pub const O_WRITE: u64 = 2;
pub const O_CREATE: u64 = 4;
pub const O_TRUNC: u64 = 8;
pub const O_APPEND: u64 = 16;
pub const O_DIRECTORY: u64 = 32;
pub const OPEN_FLAGS_MASK: u64 = O_READ | O_WRITE | O_CREATE | O_TRUNC | O_APPEND | O_DIRECTORY;

// Syscall numbers from the single table in docs/process-model.md.
pub const SYS_WRITE: u64 = 1;
pub const SYS_READ: u64 = 2;
pub const SYS_OPEN: u64 = 5;
pub const SYS_CLOSE: u64 = 6;
pub const SYS_UNLINK: u64 = 10;
pub const SYS_MKDIR: u64 = 11;
pub const SYS_RMDIR: u64 = 12;
pub const SYS_RENAME: u64 = 13;
pub const SYS_FSYNC: u64 = 14;
pub const SYS_CHDIR: u64 = 15;
pub const SYS_READDIR_FD: u64 = 16;
/// M5C stat(path_ptr, path_len, stat_ptr) -> 0 or negative error.
pub const SYS_STAT: u64 = 34;
/// M6 set_attr(path_ptr, path_len, attrs) -> 0 or negative error.
pub const SYS_SET_ATTR: u64 = 41;

// Documented negative error codes.
pub const E_INVALID_ARGUMENT: i64 = -1;
pub const E_BAD_POINTER: i64 = -2;
pub const E_NOT_PERMITTED: i64 = -3;
pub const E_NOT_FOUND: i64 = -5;
pub const E_NO_FDS: i64 = -6;
pub const E_EXISTS: i64 = -7;
pub const E_NOT_DIR: i64 = -8;
pub const E_IS_DIR: i64 = -9;
pub const E_NOT_EMPTY: i64 = -10;
pub const E_NO_SPACE: i64 = -11;
pub const E_TOO_LARGE: i64 = -12;
pub const E_BROKEN_PIPE: i64 = -13;
pub const E_IO: i64 = -14;

#[derive(Clone, Copy)]
pub enum FdKind {
    Closed,
    /// Default console stdin/stdout slots. They are never closeable and exist
    /// only in the three stdio slots, never in the fd table at 3..10.
    ConsoleIn,
    ConsoleOut,
    /// Pipe ends. The index names a bounded pipe object in `crate::pipe`.
    PipeRead { pipe: u16 },
    PipeWrite { pipe: u16 },
    RamFile { file_index: u16, offset: u32 },
    RamDir,
    RootDir,
    DiskFile {
        dir_cluster: u32,
        short_slot: u32,
        cursor: FileCursor,
        offset: u32,
        append: bool,
    },
    DiskDir { cluster: u32 },
}

#[derive(Clone, Copy)]
pub struct FdEntry {
    pub kind: FdKind,
    pub flags: u64,
    pub readable: bool,
    pub writable: bool,
}

/// Default stdio binding for processes spawned without redirection: fd 0 is
/// the console input, fd 1 is the console output and fd 2 is closed (the
/// legacy M2/M3/M4 behaviour). `spawn_stdio` with -1 selects the console for
/// stdin/stdout and the console output for stderr.
pub const DEFAULT_STDIO: [FdEntry; 3] = [
    FdEntry::CONSOLE_IN,
    FdEntry::CONSOLE_OUT,
    FdEntry::CLOSED,
];

impl FdEntry {
    pub const CLOSED: Self = Self {
        kind: FdKind::Closed,
        flags: 0,
        readable: false,
        writable: false,
    };

    pub const CONSOLE_IN: Self = Self {
        kind: FdKind::ConsoleIn,
        flags: 0,
        readable: true,
        writable: false,
    };

    pub const CONSOLE_OUT: Self = Self {
        kind: FdKind::ConsoleOut,
        flags: 0,
        readable: false,
        writable: true,
    };

    pub fn pipe_read(pipe: u16) -> Self {
        Self {
            kind: FdKind::PipeRead { pipe },
            flags: 0,
            readable: true,
            writable: false,
        }
    }

    pub fn pipe_write(pipe: u16) -> Self {
        Self {
            kind: FdKind::PipeWrite { pipe },
            flags: 0,
            readable: false,
            writable: true,
        }
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.kind, FdKind::Closed)
    }

    /// A bound descriptor owns real state beyond the default console slots:
    /// a file, directory or pipe end. Used for stdio slots 0..2.
    pub fn is_bound(&self) -> bool {
        !matches!(
            self.kind,
            FdKind::Closed | FdKind::ConsoleIn | FdKind::ConsoleOut
        )
    }

    pub fn is_pipe(&self) -> bool {
        matches!(self.kind, FdKind::PipeRead { .. } | FdKind::PipeWrite { .. })
    }

    pub fn is_dir(&self) -> bool {
        matches!(
            self.kind,
            FdKind::RamDir | FdKind::RootDir | FdKind::DiskDir { .. }
        )
    }
}

pub fn init() {
    kprintln!(
        "FORGEFRAME: m3d vfs mounts=/,/ram{},/disk{} max-path-bytes={} max-name-units={} max-file-bytes={} max-fds={} fd-base={} max-io-bytes={} case=insensitive-preserving cwd=per-process fixed-timestamp={} ram=read-only drive-letters=planned-not-implemented",
        if true { "(ro)" } else { "" },
        if fat32::is_mounted() {
            if fat32::is_read_only() { "(ro)" } else { "(rw)" }
        } else {
            "(unmounted)"
        },
        MAX_PATH_BYTES,
        MAX_NAME_UNITS,
        MAX_FILE_BYTES,
        MAX_FDS,
        FD_BASE,
        MAX_IO_BYTES,
        fat32::FIXED_TIMESTAMP_TEXT
    );
}

fn map_fat_error(reason: &'static str) -> i64 {
    match reason {
        "not-found" => E_NOT_FOUND,
        "exists" => E_EXISTS,
        "not-a-directory" | "not-dir" => E_NOT_DIR,
        "is-a-directory" | "is-dir" => E_IS_DIR,
        "not-empty" => E_NOT_EMPTY,
        "no-space" => E_NO_SPACE,
        "file-too-large" | "too-many-clusters" | "directory-too-large"
        | "directory-too-deep" => E_TOO_LARGE,
        "read-only" => E_NOT_PERMITTED,
        "invalid-name" | "reserved-name" | "name-too-long" | "invalid-length"
        | "invalid-offset" | "empty" | "too-long" | "nul" | "invalid-utf8"
        | "not-absolute" | "not-mounted" | "invalid-directory-parent"
        | "directory-cycle" => E_INVALID_ARGUMENT,
        "io-error" => E_IO,
        _ => E_IO,
    }
}

fn path_str(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes).unwrap_or("?")
}

/// Normalize a user path against the process current directory. The result is
/// an absolute, UTF-8, slash-separated path with no trailing slash (except
/// `/`), no `.` or `..`, and no repeated slashes.
pub fn normalize_path(
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    input: &[u8],
    out: &mut [u8; MAX_PATH_BYTES],
) -> Result<usize, &'static str> {
    if input.is_empty() {
        return Err("empty");
    }
    if input.len() > MAX_PATH_BYTES {
        return Err("too-long");
    }
    let Ok(text) = core::str::from_utf8(input) else {
        return Err("invalid-utf8");
    };
    if input.contains(&0) {
        return Err("nul");
    }
    let mut length = 0usize;
    if input[0] != b'/' {
        let existing = (cwd_len as usize).min(MAX_PATH_BYTES);
        if existing == 0 || cwd[0] != b'/' {
            out[0] = b'/';
            length = 1;
        } else {
            out[..existing].copy_from_slice(&cwd[..existing]);
            length = existing;
        }
    }
    let _ = text;
    for component in input.split(|byte| *byte == b'/') {
        if component.is_empty() || component == b"." {
            continue;
        }
        if component == b".." {
            if length <= 1 {
                length = 0;
            } else {
                while length > 0 && out[length - 1] != b'/' {
                    length -= 1;
                }
                if length > 0 {
                    length -= 1; // remove the separating slash
                }
            }
            continue;
        }
        fat32::validate_new_name(component)?;
        if length == 0 {
            out[0] = b'/';
            length = 1;
        } else if length > 1 && out[length - 1] != b'/' {
            if length >= MAX_PATH_BYTES {
                return Err("too-long");
            }
            out[length] = b'/';
            length += 1;
        }
        if length + component.len() > MAX_PATH_BYTES {
            return Err("too-long");
        }
        out[length..length + component.len()].copy_from_slice(component);
        length += component.len();
    }
    if length == 0 {
        out[0] = b'/';
        length = 1;
    }
    Ok(length)
}

fn copy_user_path(
    root: u64,
    pid: u64,
    op: &'static str,
    pointer: u64,
    length: u64,
    out: &mut [u8; MAX_PATH_BYTES],
) -> Result<usize, i64> {
    if length == 0 {
        kprintln!(
            "FORGEFRAME: m3d fs {} refused pid={} reason=empty ret=-1",
            op,
            pid
        );
        return Err(E_INVALID_ARGUMENT);
    }
    if length > MAX_PATH_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m3d fs {} refused pid={} reason=too-long len={} max={} ret=-1",
            op,
            pid,
            length,
            MAX_PATH_BYTES
        );
        return Err(E_INVALID_ARGUMENT);
    }
    if let Err(reason) = process::copy_from_user_in_root(root, &mut out[..length as usize], pointer) {
        kprintln!(
            "FORGEFRAME: m3d fs {} refused pid={} reason=bad-pointer detail={} ptr=0x{:016x} len={} ret=-2",
            op,
            pid,
            reason,
            pointer,
            length
        );
        return Err(E_BAD_POINTER);
    }
    Ok(length as usize)
}

fn normalize_or_log(
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    input: &[u8],
    out: &mut [u8; MAX_PATH_BYTES],
    op: &'static str,
    pid: u64,
) -> Result<usize, i64> {
    let mut norm = [0u8; MAX_PATH_BYTES];
    match normalize_path(cwd, cwd_len, input, &mut norm) {
        Ok(length) => {
            out[..length].copy_from_slice(&norm[..length]);
            Ok(length)
        }
        Err(reason) => {
            let ret = match reason {
                "too-long" => E_INVALID_ARGUMENT,
                _ => E_INVALID_ARGUMENT,
            };
            kprintln!(
                "FORGEFRAME: m3d fs {} refused pid={} reason={} len={} ret={}",
                op,
                pid,
                reason,
                input.len(),
                ret
            );
            Err(ret)
        }
    }
}

#[derive(Clone, Copy)]
enum Resolved {
    RootDir,
    RamDir,
    RamFile { file_index: usize, size: usize },
    DiskMount,
    DiskDir {
        cluster: u32,
        entry: fat32::ScannedEntry,
    },
    DiskFile {
        dir_cluster: u32,
        entry: fat32::ScannedEntry,
    },
    NotFound,
}

fn split_last<'a>(path: &'a [u8]) -> Option<(&'a [u8], &'a [u8], &'a [u8])> {
    // Returns (parent_path, name) for a non-root absolute path; parent_path is
    // "/" for top-level entries.
    if path.len() <= 1 || path[0] != b'/' {
        return None;
    }
    let mut slash = None;
    let mut index = 1usize;
    while index < path.len() {
        if path[index] == b'/' {
            slash = Some(index);
        }
        index += 1;
    }
    match slash {
        Some(position) => Some((&path[..position], &path[position + 1..], path)),
        None => Some((&path[..1], &path[1..], path)),
    }
}

fn parent_cluster_for(path: &[u8]) -> Result<u32, i64> {
    // path is a normalized /disk/... path whose last component is the name.
    let Some((_parent_path, _name, _full)) = split_last(path) else {
        return Err(E_NOT_PERMITTED);
    };
    let Some(root) = fat32::runtime_root_cluster() else {
        return Err(E_NOT_FOUND);
    };
    if !fat32::is_mounted() {
        return Err(E_NOT_FOUND);
    }
    let rest = &path[1..];
    let mut cluster = root;
    let mut component_index = 0usize;
    for component in rest.split(|byte| *byte == b'/') {
        if component_index == 0 {
            // "disk" mount component
            if component != b"disk" {
                return Err(E_NOT_PERMITTED);
            }
            component_index += 1;
            continue;
        }
        // Is this the last component?
        let is_last = {
            let mut remaining = false;
            let mut seen = 0usize;
            for _ in rest.split(|byte| *byte == b'/') {
                if seen > component_index {
                    remaining = true;
                    break;
                }
                seen += 1;
            }
            !remaining
        };
        if is_last {
            break;
        }
        if let Err(reason) = fat32::validate_new_name(component) {
            return Err(map_fat_error(reason));
        }
        match fat32::lookup_entry(cluster, component) {
            Ok(Some(entry)) => {
                if !entry.is_dir() {
                    return Err(E_NOT_DIR);
                }
                cluster = entry.first_cluster;
            }
            Ok(None) => return Err(E_NOT_FOUND),
            Err(reason) => return Err(map_fat_error(reason)),
        }
        component_index += 1;
    }
    Ok(cluster)
}

fn resolve_root_or_ram(path: &[u8]) -> Option<Resolved> {
    if path == b"/" {
        return Some(Resolved::RootDir);
    }
    if path == b"/ram" {
        return Some(Resolved::RamDir);
    }
    if let Some(rest) = path.strip_prefix(b"/ram/") {
        if rest.contains(&b'/') {
            return Some(Resolved::NotFound);
        }
        if let Ok(name) = core::str::from_utf8(rest) {
            if let Some(index) = ramfs::lookup(name) {
                let size = ramfs::file(index).map(|file| file.data.len()).unwrap_or(0);
                return Some(Resolved::RamFile {
                    file_index: index,
                    size,
                });
            }
        }
        return Some(Resolved::NotFound);
    }
    None
}

/// M3E: read one executable from `/disk` into a bounded kernel buffer.
///
/// The path is copied with the normal validated path helper, normalized
/// relative to the caller cwd, and must resolve below `/disk/`. All other
/// locations (including `/ram`) are refused with `-3`. On success returns
/// `(bytes_read, normalized_path_len)` and fills `path_out`. Refusals are
/// logged here with the M3E reason; the caller maps the error code.
pub fn read_spawn_file(
    root: u64,
    pid: u64,
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    pointer: u64,
    length: u64,
    out: &mut [u8],
    path_out: &mut [u8; MAX_PATH_BYTES],
) -> Result<(usize, usize), (i64, &'static str)> {
    if length == 0 {
        kprintln!(
            "FORGEFRAME: m3e spawn refused pid={} reason=empty-path path=\"\" ret=-1",
            pid
        );
        return Err((E_INVALID_ARGUMENT, "empty-path"));
    }
    if length > MAX_PATH_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m3e spawn refused pid={} reason=path-too-long path=\"?\" len={} max={} ret=-1",
            pid,
            length,
            MAX_PATH_BYTES
        );
        return Err((E_INVALID_ARGUMENT, "path-too-long"));
    }
    let mut raw = [0u8; MAX_PATH_BYTES];
    if let Err(detail) = process::copy_from_user_in_root(root, &mut raw[..length as usize], pointer) {
        kprintln!(
            "FORGEFRAME: m3e spawn refused pid={} reason=bad-path-pointer detail={} path=\"?\" ptr=0x{:016x} len={} ret=-2",
            pid,
            detail,
            pointer,
            length
        );
        return Err((E_BAD_POINTER, "bad-path-pointer"));
    }
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_path(cwd, cwd_len, &raw[..length as usize], &mut norm) {
        Ok(len) => len,
        Err(reason) => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} reason={} path=\"?\" len={} ret=-1",
                pid,
                reason,
                length
            );
            return Err((E_INVALID_ARGUMENT, reason));
        }
    };
    path_out[..norm_len].copy_from_slice(&norm[..norm_len]);
    let path = &norm[..norm_len];
    if path == b"/disk" || path.starts_with(b"/disk/") {
        if path == b"/disk" {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} reason=is-a-directory path=\"{}\" ret=-9",
                pid,
                path_str(path)
            );
            return Err((E_IS_DIR, "is-a-directory"));
        }
    } else {
        kprintln!(
            "FORGEFRAME: m3e spawn refused pid={} reason=not-disk-path path=\"{}\" ret=-3",
            pid,
            path_str(path)
        );
        return Err((E_NOT_PERMITTED, "not-disk-path"));
    }
    match resolve(path) {
        Resolved::DiskFile { entry, .. } => {
            let size = entry.size as u64;
            if size > out.len() as u64 {
                kprintln!(
                    "FORGEFRAME: m3e spawn refused pid={} reason=file-too-large path=\"{}\" size={} max={} ret=-12",
                    pid,
                    path_str(path),
                    size,
                    out.len()
                );
                return Err((E_TOO_LARGE, "file-too-large"));
            }
            let mut cursor = FileCursor {
                first_cluster: entry.first_cluster,
                size: entry.size,
                hint_index: 0,
                hint_cluster: 0,
                epoch: 0,
            };
            match fat32::read_at_runtime(u32::MAX, u32::MAX, &mut cursor, 0, &mut out[..size as usize]) {
                Ok(count) if count == size as usize => Ok((count, norm_len)),
                Ok(_) => {
                    kprintln!(
                        "FORGEFRAME: m3e spawn refused pid={} reason=short-read path=\"{}\" ret=-14",
                        pid,
                        path_str(path)
                    );
                    Err((E_IO, "short-read"))
                }
                Err(reason) => {
                    kprintln!(
                        "FORGEFRAME: m3e spawn refused pid={} reason={} path=\"{}\" ret=-14",
                        pid,
                        reason,
                        path_str(path)
                    );
                    Err((E_IO, reason))
                }
            }
        }
        Resolved::DiskMount | Resolved::DiskDir { .. } => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} reason=is-a-directory path=\"{}\" ret=-9",
                pid,
                path_str(path)
            );
            Err((E_IS_DIR, "is-a-directory"))
        }
        Resolved::NotFound => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} reason=not-found path=\"{}\" ret=-5",
                pid,
                path_str(path)
            );
            Err((E_NOT_FOUND, "not-found"))
        }
        _ => {
            kprintln!(
                "FORGEFRAME: m3e spawn refused pid={} reason=not-disk-path path=\"{}\" ret=-3",
                pid,
                path_str(path)
            );
            Err((E_NOT_PERMITTED, "not-disk-path"))
        }
    }
}

fn resolve(path: &[u8]) -> Resolved {
    if let Some(result) = resolve_root_or_ram(path) {
        return result;
    }
    if path == b"/disk" {
        if !fat32::is_mounted() {
            return Resolved::NotFound;
        }
        return Resolved::DiskMount;
    }
    if !path.starts_with(b"/disk/") {
        return Resolved::NotFound;
    }
    if !fat32::is_mounted() {
        return Resolved::NotFound;
    }
    let Some(root) = fat32::runtime_root_cluster() else {
        return Resolved::NotFound;
    };
    let mut cluster = root;
    let mut count = 0usize;
    for part in path[6..].split(|byte| *byte == b'/') {
        if part.is_empty() || count >= 64 {
            return Resolved::NotFound;
        }
        count += 1;
    }
    let mut index = 0usize;
    for part in path[6..].split(|byte| *byte == b'/') {
        if part.is_empty() {
            return Resolved::NotFound;
        }
        if let Err(_) = fat32::validate_new_name(part) {
            return Resolved::NotFound;
        }
        match fat32::lookup_entry(cluster, part) {
            Ok(Some(entry)) => {
                let is_last = index + 1 == count;
                if is_last {
                    if entry.is_dir() {
                        return Resolved::DiskDir {
                            cluster: entry.first_cluster,
                            entry,
                        };
                    }
                    return Resolved::DiskFile {
                        dir_cluster: cluster,
                        entry,
                    };
                }
                if !entry.is_dir() {
                    return Resolved::NotFound;
                }
                cluster = entry.first_cluster;
            }
            Ok(None) => return Resolved::NotFound,
            Err(_) => return Resolved::NotFound,
        }
        index += 1;
    }
    Resolved::NotFound
}

fn is_ram_or_mount_path(path: &[u8]) -> bool {
    path == b"/" || path == b"/ram" || path.starts_with(b"/ram/") || path == b"/disk"
}

/// Find two free descriptor slots in the 3..10 table for `pipe()`.
pub fn find_two_free_fds(fds: &[FdEntry; MAX_FDS]) -> Option<(usize, usize)> {
    let mut first: Option<usize> = None;
    for index in 0..MAX_FDS {
        if !fds[index].is_open() {
            if let Some(a) = first {
                return Some((a, index));
            }
            first = Some(index);
        }
    }
    None
}

fn free_fd_index(fds: &[FdEntry; MAX_FDS]) -> Option<usize> {
    for (index, entry) in fds.iter().enumerate() {
        if !entry.is_open() {
            return Some(index);
        }
    }
    None
}

fn copy_out(root: u64, pointer: u64, source: &[u8]) -> Result<(), i64> {
    process::copy_to_user_in_root(root, pointer, source).map_err(|_| E_BAD_POINTER)
}

/// Create a new regular file under `/disk` for O_CREATE open. Returns the
/// parent directory cluster and the freshly scanned directory entry.
fn create_disk_file(path: &[u8]) -> Result<(u32, fat32::ScannedEntry), i64> {
    if !fat32::is_mounted() {
        return Err(E_NOT_FOUND);
    }
    if fat32::is_read_only() {
        return Err(E_NOT_PERMITTED);
    }
    if !path.starts_with(b"/disk/") {
        return Err(E_NOT_PERMITTED);
    }
    let rest = &path[6..];
    if rest.is_empty() || rest[rest.len() - 1] == b'/' {
        return Err(E_INVALID_ARGUMENT);
    }
    let Some(root) = fat32::runtime_root_cluster() else {
        return Err(E_NOT_FOUND);
    };
    let mut cluster = root;
    let mut current = 0usize;
    while current < rest.len() {
        let mut end = current;
        while end < rest.len() && rest[end] != b'/' {
            end += 1;
        }
        let part = &rest[current..end];
        if part.is_empty() {
            return Err(E_INVALID_ARGUMENT);
        }
        if end == rest.len() {
            if let Err(reason) = fat32::validate_new_name(part) {
                return Err(map_fat_error(reason));
            }
            return match fat32::create_file(cluster, part) {
                Ok(entry) => Ok((cluster, entry)),
                Err(reason) => Err(map_fat_error(reason)),
            };
        }
        if let Err(reason) = fat32::validate_new_name(part) {
            return Err(map_fat_error(reason));
        }
        match fat32::lookup_entry(cluster, part) {
            Ok(Some(entry)) => {
                if !entry.is_dir() {
                    return Err(E_NOT_DIR);
                }
                cluster = entry.first_cluster;
            }
            Ok(None) => return Err(E_NOT_FOUND),
            Err(reason) => return Err(map_fat_error(reason)),
        }
        current = end + 1;
    }
    Err(E_INVALID_ARGUMENT)
}

fn open_op(
    root: u64,
    pid: u64,
    fds: &mut [FdEntry; MAX_FDS],
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    pointer: u64,
    length: u64,
    flags_raw: u64,
) -> u64 {
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path_len = match copy_user_path(root, pid, "open", pointer, length, &mut path_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_or_log(cwd, cwd_len, &path_buf[..path_len], &mut norm, "open", pid)
    {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let path = &norm[..norm_len];
    let mut flags = flags_raw;
    if flags == 0 {
        flags = O_READ;
    }
    if flags & !OPEN_FLAGS_MASK != 0 {
        kprintln!(
            "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=bad-flags flags=0x{:x} ret=-1",
            pid,
            path_str(path),
            flags
        );
        return E_INVALID_ARGUMENT as u64;
    }
    let read = flags & O_READ != 0;
    let write = flags & O_WRITE != 0;
    let create = flags & O_CREATE != 0;
    let trunc = flags & O_TRUNC != 0;
    let append = flags & O_APPEND != 0;
    let directory = flags & O_DIRECTORY != 0;
    let flags_ok = (read || write)
        && (!(trunc || append) || write)
        && (!create || write)
        && (!directory || !(write || create || trunc || append));
    if !flags_ok {
        kprintln!(
            "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=bad-flags flags=0x{:x} ret=-1",
            pid,
            path_str(path),
            flags
        );
        return E_INVALID_ARGUMENT as u64;
    }
    let ram_volume = is_ram_or_mount_path(path) || path == b"/ram" || path.starts_with(b"/ram/");
    if ram_volume && (write || create || trunc || append) {
        kprintln!(
            "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=read-only-filesystem ret=-3",
            pid,
            path_str(path)
        );
        return E_NOT_PERMITTED as u64;
    }
    let resolved = resolve(path);
    let mut make_fd = |kind: FdKind, readable: bool, writable: bool, size: usize, open_flags: u64, label: &'static str| -> u64 {
        let Some(index) = free_fd_index(fds) else {
            kprintln!(
                "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=fd-table-full ret=-6",
                pid,
                path_str(path)
            );
            return E_NO_FDS as u64;
        };
        let fd = FD_BASE + index as u64;
        fds[index] = FdEntry {
            kind,
            flags: open_flags,
            readable,
            writable,
        };
        kprintln!(
            "FORGEFRAME: m3d fs open pid={} path=\"{}\" fd={} slot={} size={} kind={} flags=0x{:x}",
            pid,
            path_str(path),
            fd,
            index,
            size,
            label,
            open_flags
        );
        fd
    };
    match resolved {
        Resolved::NotFound => {
            if create {
                match create_disk_file(path) {
                    Ok((dir_cluster, entry)) => {
                        let cursor = FileCursor {
                            first_cluster: entry.first_cluster,
                            size: entry.size,
                            hint_index: 0,
                            hint_cluster: 0,
                            epoch: 0,
                        };
                        kprintln!(
                            "FORGEFRAME: m3d fs create-file pid={} path=\"{}\" dir-cluster={} short-slot={} first-cluster={} result=ok",
                            pid,
                            path_str(path),
                            dir_cluster,
                            entry.short_slot,
                            entry.first_cluster
                        );
                        return make_fd(
                            FdKind::DiskFile {
                                dir_cluster,
                                short_slot: entry.short_slot,
                                cursor,
                                offset: if append { entry.size } else { 0 },
                                append,
                            },
                            read,
                            write,
                            entry.size as usize,
                            flags,
                            "file",
                        );
                    }
                    Err(code) => {
                        kprintln!(
                            "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=create-failed ret={}",
                            pid,
                            path_str(path),
                            code
                        );
                        return code as u64;
                    }
                }
            }
            kprintln!(
                "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=not-found ret={}",
                pid,
                path_str(path),
                E_NOT_FOUND
            );
            E_NOT_FOUND as u64
        }
        Resolved::RootDir => {
            if !directory {
                kprintln!(
                    "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=is-a-directory ret=-9",
                    pid,
                    path_str(path)
                );
                return E_IS_DIR as u64;
            }
            make_fd(FdKind::RootDir, true, false, 0, flags, "dir")
        }
        Resolved::RamDir => {
            if !directory {
                kprintln!(
                    "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=is-a-directory ret=-9",
                    pid,
                    path_str(path)
                );
                return E_IS_DIR as u64;
            }
            make_fd(FdKind::RamDir, true, false, 0, flags, "dir")
        }
        Resolved::RamFile { file_index, size } => {
            if directory {
                kprintln!(
                    "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=not-a-directory ret=-8",
                    pid,
                    path_str(path)
                );
                return E_NOT_DIR as u64;
            }
            make_fd(
                FdKind::RamFile {
                    file_index: file_index as u16,
                    offset: 0,
                },
                true,
                false,
                size,
                flags,
                "file",
            )
        }
        Resolved::DiskMount => {
            if !directory {
                kprintln!(
                    "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=is-a-directory ret=-9",
                    pid,
                    path_str(path)
                );
                return E_IS_DIR as u64;
            }
            make_fd(FdKind::DiskDir { cluster: 0 }, true, false, 0, flags, "dir")
        }
        Resolved::DiskDir { cluster, .. } => {
            if !directory {
                kprintln!(
                    "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=is-a-directory ret=-9",
                    pid,
                    path_str(path)
                );
                return E_IS_DIR as u64;
            }
            make_fd(FdKind::DiskDir { cluster }, true, false, 0, flags, "dir")
        }
        Resolved::DiskFile {
            dir_cluster,
            entry,
        } => {
            if directory {
                kprintln!(
                    "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=not-a-directory ret=-8",
                    pid,
                    path_str(path)
                );
                return E_NOT_DIR as u64;
            }
            if (write || create || trunc) && fat32::is_read_only() {
                kprintln!(
                    "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=read-only-volume ret=-3",
                    pid,
                    path_str(path)
                );
                return E_NOT_PERMITTED as u64;
            }
            let mut cursor = FileCursor {
                first_cluster: entry.first_cluster,
                size: entry.size,
                hint_index: 0,
                hint_cluster: 0,
                epoch: 0,
            };
            if trunc {
                if let Err(reason) = fat32::truncate_entry(
                    dir_cluster,
                    entry.short_slot,
                    entry.first_cluster,
                ) {
                    let code = map_fat_error(reason);
                    kprintln!(
                        "FORGEFRAME: m3d fs open refused pid={} path=\"{}\" reason=truncate-{} ret={}",
                        pid,
                        path_str(path),
                        reason,
                        code
                    );
                    return code as u64;
                }
                cursor.first_cluster = 0;
                cursor.size = 0;
            }
            let size = cursor.size as usize;
            let offset = if append { cursor.size } else { 0 };
            make_fd(
                FdKind::DiskFile {
                    dir_cluster,
                    short_slot: entry.short_slot,
                    cursor,
                    offset,
                    append,
                },
                read,
                write,
                size,
                flags,
                "file",
            )
        }
    }
}

#[inline(never)]
fn read_op(
    root: u64,
    pid: u64,
    fds: &mut [FdEntry; MAX_FDS],
    stdio: &mut [FdEntry; 3],
    fd: u64,
    pointer: u64,
    length: u64,
) -> u64 {
    let entry: &mut FdEntry = if fd < FD_BASE {
        let index = fd as usize;
        if matches!(
            stdio[index].kind,
            FdKind::Closed
                | FdKind::ConsoleIn
                | FdKind::ConsoleOut
                | FdKind::PipeRead { .. }
                | FdKind::PipeWrite { .. }
        ) {
            kprintln!(
                "FORGEFRAME: m3d fs read refused pid={} reason=bad-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &mut stdio[index]
    } else if fd < FD_BASE + MAX_FDS as u64 {
        let index = (fd - FD_BASE) as usize;
        if !fds[index].is_open() {
            kprintln!(
                "FORGEFRAME: m3d fs read refused pid={} reason=closed-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &mut fds[index]
    } else {
        kprintln!(
            "FORGEFRAME: m3d fs read refused pid={} reason=bad-fd fd={} ret=-1",
            pid,
            fd
        );
        return E_INVALID_ARGUMENT as u64;
    };
    if length > MAX_IO_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m3d fs read refused pid={} reason=length-too-large fd={} len={} max={} ret=-1",
            pid,
            fd,
            length,
            MAX_IO_BYTES
        );
        return E_INVALID_ARGUMENT as u64;
    }
    if entry.is_dir() {
        kprintln!(
            "FORGEFRAME: m3d fs read refused pid={} reason=is-a-directory fd={} ret=-9",
            pid,
            fd
        );
        return E_IS_DIR as u64;
    }
    if !entry.readable {
        kprintln!(
            "FORGEFRAME: m3d fs read refused pid={} reason=write-only-fd fd={} ret=-3",
            pid,
            fd
        );
        return E_NOT_PERMITTED as u64;
    }
    if length == 0 {
        return 0;
    }
    if let Err(reason) = process::validate_user_write(root, pointer, length) {
        kprintln!(
            "FORGEFRAME: m3d fs read refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER as u64;
    }
    let mut buffer = IoBuffer([0u8; MAX_IO_BYTES]);
    let count = match entry.kind {
        FdKind::RamFile { file_index, offset } => {
            let Some(file) = ramfs::file(file_index as usize) else {
                return E_INVALID_ARGUMENT as u64;
            };
            let available = file.data.len().saturating_sub(offset as usize);
            let take = (length as usize).min(available);
            buffer.0[..take].copy_from_slice(&file.data[offset as usize..offset as usize + take]);
            entry.kind = FdKind::RamFile {
                file_index,
                offset: offset + take as u32,
            };
            take
        }
        FdKind::DiskFile {
            dir_cluster,
            short_slot,
            mut cursor,
            offset,
            append,
        } => {
            let result = fat32::read_at_runtime(
                dir_cluster,
                short_slot,
                &mut cursor,
                offset as u64,
                &mut buffer.0[..length as usize],
            );
            let take = match result {
                Ok(count) => count,
                Err(reason) => {
                    let code = map_fat_error(reason);
                    kprintln!(
                        "FORGEFRAME: m3d fs read refused pid={} reason={} fd={} ret={}",
                        pid,
                        reason,
                        fd,
                        code
                    );
                    return code as u64;
                }
            };
            if take != 0 {
                entry.kind = FdKind::DiskFile {
                    dir_cluster,
                    short_slot,
                    cursor,
                    offset: offset + take as u32,
                    append: append || append,
                };
            } else {
                entry.kind = FdKind::DiskFile {
                    dir_cluster,
                    short_slot,
                    cursor,
                    offset,
                    append,
                };
            }
            take
        }
        _ => return E_INVALID_ARGUMENT as u64,
    };
    if count != 0 {
        if let Err(code) = copy_out(root, pointer, &buffer.0[..count]) {
            kprintln!(
                "FORGEFRAME: m3d fs read refused pid={} reason=bad-pointer ptr=0x{:016x} len={} ret={}",
                pid,
                pointer,
                length,
                code
            );
            return code as u64;
        }
    }
    count as u64
}

#[inline(never)]
fn write_op(
    root: u64,
    pid: u64,
    fds: &mut [FdEntry; MAX_FDS],
    stdio: &mut [FdEntry; 3],
    fd: u64,
    pointer: u64,
    length: u64,
) -> u64 {
    let entry: &mut FdEntry = if fd < FD_BASE {
        let index = fd as usize;
        if matches!(
            stdio[index].kind,
            FdKind::Closed
                | FdKind::ConsoleIn
                | FdKind::ConsoleOut
                | FdKind::PipeRead { .. }
                | FdKind::PipeWrite { .. }
        ) {
            kprintln!(
                "FORGEFRAME: m3d fs write refused pid={} reason=bad-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &mut stdio[index]
    } else if fd < FD_BASE + MAX_FDS as u64 {
        let index = (fd - FD_BASE) as usize;
        if !fds[index].is_open() {
            kprintln!(
                "FORGEFRAME: m3d fs write refused pid={} reason=closed-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &mut fds[index]
    } else {
        kprintln!(
            "FORGEFRAME: m3d fs write refused pid={} reason=bad-fd fd={} ret=-1",
            pid,
            fd
        );
        return E_INVALID_ARGUMENT as u64;
    };
    match entry.kind {
        FdKind::RamFile { .. } | FdKind::RamDir => {
            kprintln!(
                "FORGEFRAME: m3d fs write refused pid={} reason=read-only-filesystem fd={} ret=-3",
                pid,
                fd
            );
            return E_NOT_PERMITTED as u64;
        }
        FdKind::RootDir | FdKind::DiskDir { .. } => {
            kprintln!(
                "FORGEFRAME: m3d fs write refused pid={} reason=is-a-directory fd={} ret=-9",
                pid,
                fd
            );
            return E_IS_DIR as u64;
        }
        FdKind::DiskFile { .. } => {}
        FdKind::Closed
        | FdKind::ConsoleIn
        | FdKind::ConsoleOut
        | FdKind::PipeRead { .. }
        | FdKind::PipeWrite { .. } => return E_INVALID_ARGUMENT as u64,
    }
    if !entry.writable {
        kprintln!(
            "FORGEFRAME: m3d fs write refused pid={} reason=read-only-fd fd={} ret=-3",
            pid,
            fd
        );
        return E_NOT_PERMITTED as u64;
    }
    if length > MAX_IO_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m3d fs write refused pid={} reason=length-too-large fd={} len={} max={} ret=-1",
            pid,
            fd,
            length,
            MAX_IO_BYTES
        );
        return E_INVALID_ARGUMENT as u64;
    }
    if length == 0 {
        return 0;
    }
    let mut buffer = IoBuffer([0u8; MAX_IO_BYTES]);
    if let Err(reason) = process::copy_from_user_in_root(root, &mut buffer.0[..length as usize], pointer)
    {
        kprintln!(
            "FORGEFRAME: m3d fs write refused pid={} reason=bad-pointer detail={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER as u64;
    }
    let (dir_cluster, short_slot, mut cursor, offset, append) = match entry.kind {
        FdKind::DiskFile {
            dir_cluster,
            short_slot,
            cursor,
            offset,
            append,
        } => (dir_cluster, short_slot, cursor, offset, append),
        _ => return E_INVALID_ARGUMENT as u64,
    };
    match fat32::write_at_runtime(
        &mut cursor,
        dir_cluster,
        short_slot,
        offset as u64,
        &buffer.0[..length as usize],
        append,
    ) {
        Ok(written) => {
            let new_offset = if append {
                cursor.size
            } else {
                offset + written as u32
            };
            entry.kind = FdKind::DiskFile {
                dir_cluster,
                short_slot,
                cursor,
                offset: new_offset,
                append,
            };
            kprintln!(
                "FORGEFRAME: m3d fs write pid={} fd={} bytes={} offset={} size={} append={} result=ok",
                pid,
                fd,
                written,
                new_offset,
                cursor.size,
                if append { "yes" } else { "no" }
            );
            written as u64
        }
        Err(reason) => {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m3d fs write refused pid={} fd={} reason={} len={} ret={}",
                pid,
                fd,
                reason,
                length,
                code
            );
            code as u64
        }
    }
}

fn close_op(pid: u64, fds: &mut [FdEntry; MAX_FDS], stdio: &mut [FdEntry; 3], fd: u64) -> u64 {
    let entry: &mut FdEntry = if fd < FD_BASE {
        let index = fd as usize;
        if !stdio[index].is_bound() {
            kprintln!(
                "FORGEFRAME: m3d fs close refused pid={} reason=bad-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &mut stdio[index]
    } else if fd < FD_BASE + MAX_FDS as u64 {
        let index = (fd - FD_BASE) as usize;
        if !fds[index].is_open() {
            kprintln!(
                "FORGEFRAME: m3d fs close refused pid={} reason=closed-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &mut fds[index]
    } else {
        kprintln!(
            "FORGEFRAME: m3d fs close refused pid={} reason=bad-fd fd={} ret=-1",
            pid,
            fd
        );
        return E_INVALID_ARGUMENT as u64;
    };
    if entry.is_pipe() {
        // Pipe ends are closed by the scheduler so the pipe reference count is
        // released; the VFS never owns a pipe reference.
        return E_INVALID_ARGUMENT as u64;
    }
    let flush_needed = matches!(entry.kind, FdKind::DiskFile { .. })
        && entry.writable
        && !fat32::is_read_only();
    if flush_needed {
        if let Err(reason) = fat32::flush_runtime() {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m3d fs close refused pid={} reason={} fd={} ret={}",
                pid,
                reason,
                fd,
                code
            );
            *entry = FdEntry::CLOSED;
            return code as u64;
        }
    }
    *entry = FdEntry::CLOSED;
    kprintln!("FORGEFRAME: m3d fs close pid={} fd={} ok=yes", pid, fd);
    0
}

#[inline(never)]
fn readdir_fd_op(
    root: u64,
    pid: u64,
    fds: &mut [FdEntry; MAX_FDS],
    fd: u64,
    index: u64,
    pointer: u64,
    length: u64,
) -> u64 {
    if fd < FD_BASE || fd >= FD_BASE + MAX_FDS as u64 {
        kprintln!(
            "FORGEFRAME: m3d fs readdir refused pid={} reason=bad-fd fd={} ret=-1",
            pid,
            fd
        );
        return E_INVALID_ARGUMENT as u64;
    }
    let slot = (fd - FD_BASE) as usize;
    if !fds[slot].is_open() {
        kprintln!(
            "FORGEFRAME: m3d fs readdir refused pid={} reason=closed-fd fd={} ret=-1",
            pid,
            fd
        );
        return E_INVALID_ARGUMENT as u64;
    }
    let entry = fds[slot];
    if !entry.is_dir() {
        kprintln!(
            "FORGEFRAME: m3d fs readdir refused pid={} reason=not-a-directory fd={} ret=-8",
            pid,
            fd
        );
        return E_NOT_DIR as u64;
    }
    if length == 0 || length > MAX_IO_BYTES as u64 {
        kprintln!(
            "FORGEFRAME: m3d fs readdir refused pid={} reason=bad-length len={} ret=-1",
            pid,
            length
        );
        return E_INVALID_ARGUMENT as u64;
    }
    if let Err(reason) = process::validate_user_write(root, pointer, length) {
        kprintln!(
            "FORGEFRAME: m3d fs readdir refused pid={} reason={} ptr=0x{:016x} len={} ret=-2",
            pid,
            reason,
            pointer,
            length
        );
        return E_BAD_POINTER as u64;
    }
    let mut name_buf = [0u8; 256];
    let mut entry_meta: (u8, u32) = (0x10, 0);
    let name: Option<&[u8]> = match entry.kind {
        FdKind::RootDir => {
            if index == 0 {
                Some(b"ram")
            } else if index == 1 && fat32::is_mounted() {
                Some(b"disk")
            } else {
                None
            }
        }
        FdKind::RamDir => {
            if index >= ramfs::file_count() as u64 {
                None
            } else if let Some(file) = ramfs::file(index as usize) {
                let bytes = file.name.as_bytes();
                let count = bytes.len().min(name_buf.len());
                name_buf[..count].copy_from_slice(&bytes[..count]);
                entry_meta = (0x20, 0);
                Some(&name_buf[..count])
            } else {
                None
            }
        }
        FdKind::DiskDir { cluster } => {
            let actual_cluster = if cluster == 0 {
                match fat32::runtime_root_cluster() {
                    Some(root_cluster) => root_cluster,
                    None => return E_IO as u64,
                }
            } else {
                cluster
            };
            match fat32::list_dir_index_runtime(actual_cluster, index) {
                Ok(Some((len, buf, attr, modified_dos))) => {
                    let count = len.min(name_buf.len());
                    name_buf[..count].copy_from_slice(&buf[..count]);
                    entry_meta = (attr, modified_dos);
                    Some(&name_buf[..count])
                }
                Ok(None) => None,
                Err(reason) => {
                    let code = map_fat_error(reason);
                    kprintln!(
                        "FORGEFRAME: m3d fs readdir refused pid={} reason={} fd={} ret={}",
                        pid,
                        reason,
                        fd,
                        code
                    );
                    return code as u64;
                }
            }
        }
        _ => None,
    };
    let Some(name) = name else {
        return 0;
    };
    if length < (name.len() + 1) as u64 {
        kprintln!(
            "FORGEFRAME: m3d fs readdir refused pid={} reason=buffer-too-small len={} need={} ret=-1",
            pid,
            length,
            name.len() + 1
        );
        return E_INVALID_ARGUMENT as u64;
    }
    let mut out = [0u8; 272];
    out[..name.len()].copy_from_slice(name);
    out[name.len()] = 0;
    let mut out_len = name.len() + 1;
    // Optional metadata trailer (8 bytes) after the NUL when the caller's
    // buffer has room: modified DOS date/time (u32 LE), FAT attributes (u8),
    // three reserved zero bytes. Older callers with small buffers still get
    // the NUL-terminated name and the same return value.
    if length >= (out_len + 8) as u64 {
        let meta = &mut out[out_len..out_len + 8];
        meta[0..4].copy_from_slice(&entry_meta.1.to_le_bytes());
        meta[4] = entry_meta.0;
        meta[5] = 0;
        meta[6] = 0;
        meta[7] = 0;
        out_len += 8;
    }
    if let Err(code) = copy_out(root, pointer, &out[..out_len]) {
        return code as u64;
    }
    name.len() as u64
}

/// M5C stat result (64 bytes, little-endian u64 fields).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VfsStat {
    pub size: u64,
    pub kind: u64,
    pub attributes: u64,
    pub created_dos: u64,
    pub modified_dos: u64,
    pub accessed_dos: u64,
    pub first_cluster: u64,
    pub reserved: u64,
}

impl VfsStat {
    const EMPTY: Self = Self {
        size: 0,
        kind: 0,
        attributes: 0,
        created_dos: 0,
        modified_dos: 0,
        accessed_dos: 0,
        first_cluster: 0,
        reserved: 0,
    };
}

fn stat_op(
    root: u64,
    pid: u64,
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    pointer: u64,
    length: u64,
    stat_pointer: u64,
) -> u64 {
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path_len = match copy_user_path(root, pid, "stat", pointer, length, &mut path_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_or_log(cwd, cwd_len, &path_buf[..path_len], &mut norm, "stat", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let path = &norm[..norm_len];
    let size = core::mem::size_of::<VfsStat>() as u64;
    if let Err(reason) = process::validate_user_write(root, stat_pointer, size) {
        kprintln!(
            "FORGEFRAME: m5c fs stat refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid, reason, stat_pointer
        );
        return E_BAD_POINTER as u64;
    }
    let mut stat = VfsStat::EMPTY;
    match resolve(path) {
        Resolved::RootDir | Resolved::RamDir | Resolved::DiskMount => {
            stat.kind = 2;
            stat.attributes = 0x10;
        }
        Resolved::RamFile { size: ram_size, .. } => {
            stat.kind = 1;
            stat.attributes = 0x20;
            stat.size = ram_size as u64;
        }
        Resolved::DiskDir { entry, .. } => {
            stat.kind = 2;
            stat.attributes = entry.attr as u64;
            stat.created_dos = ((entry.create_date as u64) << 16) | entry.create_time as u64;
            stat.modified_dos = ((entry.write_date as u64) << 16) | entry.write_time as u64;
            stat.accessed_dos = (entry.access_date as u64) << 16;
            stat.first_cluster = entry.first_cluster as u64;
        }
        Resolved::DiskFile { entry, .. } => {
            stat.kind = 1;
            stat.attributes = entry.attr as u64;
            stat.size = entry.size as u64;
            stat.created_dos = ((entry.create_date as u64) << 16) | entry.create_time as u64;
            stat.modified_dos = ((entry.write_date as u64) << 16) | entry.write_time as u64;
            stat.accessed_dos = (entry.access_date as u64) << 16;
            stat.first_cluster = entry.first_cluster as u64;
        }
        Resolved::NotFound => {
            kprintln!(
                "FORGEFRAME: m5c fs stat refused pid={} path=\"{}\" reason=not-found ret=-5",
                pid, path_str(path)
            );
            return E_NOT_FOUND as u64;
        }
    }
    let bytes = unsafe {
        core::slice::from_raw_parts(&stat as *const VfsStat as *const u8, size as usize)
    };
    if let Err(code) = copy_out(root, stat_pointer, bytes) {
        return code as u64;
    }
    kprintln!(
        "FORGEFRAME: m5c fs stat pid={} path=\"{}\" size={} kind={} attr=0x{:02x} created-dos=0x{:08x} modified-dos=0x{:08x} accessed-dos=0x{:08x} ret=0",
        pid, path_str(path), stat.size, stat.kind, stat.attributes,
        stat.created_dos, stat.modified_dos, stat.accessed_dos
    );
    0
}

fn set_attr_op(
    root: u64,
    pid: u64,
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    pointer: u64,
    length: u64,
    attrs: u64,
) -> u64 {
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path_len = match copy_user_path(root, pid, "set-attr", pointer, length, &mut path_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_or_log(cwd, cwd_len, &path_buf[..path_len], &mut norm, "set-attr", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let path = &norm[..norm_len];
    let settable = fat32::ATTR_SETTABLE as u64;
    if attrs & !settable != 0 {
        kprintln!(
            "FORGEFRAME: m5c fs set-attr refused pid={} path=\"{}\" reason=bad-attributes attrs=0x{:x} ret=-1",
            pid,
            path_str(path),
            attrs
        );
        return E_INVALID_ARGUMENT as u64;
    }
    if is_ram_or_mount_path(path) || path.starts_with(b"/ram/") {
        kprintln!(
            "FORGEFRAME: m5c fs set-attr refused pid={} path=\"{}\" reason=read-only-filesystem attrs=0x{:x} ret=-3",
            pid,
            path_str(path),
            attrs
        );
        return E_NOT_PERMITTED as u64;
    }
    if !path.starts_with(b"/disk/") {
        kprintln!(
            "FORGEFRAME: m5c fs set-attr refused pid={} path=\"{}\" reason=not-found attrs=0x{:x} ret=-5",
            pid,
            path_str(path),
            attrs
        );
        return E_NOT_FOUND as u64;
    }
    if !fat32::is_mounted() {
        kprintln!(
            "FORGEFRAME: m5c fs set-attr refused pid={} path=\"{}\" reason=not-mounted attrs=0x{:x} ret=-5",
            pid,
            path_str(path),
            attrs
        );
        return E_NOT_FOUND as u64;
    }
    let dir_cluster = match parent_cluster_for(path) {
        Ok(cluster) => cluster,
        Err(code) => {
            kprintln!(
                "FORGEFRAME: m5c fs set-attr refused pid={} path=\"{}\" reason=parent ret={}",
                pid,
                path_str(path),
                code
            );
            return code as u64;
        }
    };
    let Some((_, name, _)) = split_last(path) else {
        return E_INVALID_ARGUMENT as u64;
    };
    match fat32::set_entry_attr(dir_cluster, name, attrs as u8) {
        Ok(value) => {
            kprintln!(
                "FORGEFRAME: m5c fs set-attr pid={} path=\"{}\" attrs=0x{:02x} value=0x{:02x} ret=0",
                pid,
                path_str(path),
                attrs,
                value
            );
            0
        }
        Err(reason) => {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m5c fs set-attr refused pid={} path=\"{}\" reason={} attrs=0x{:x} ret={}",
                pid,
                path_str(path),
                reason,
                attrs,
                code
            );
            code as u64
        }
    }
}

fn unlink_op(
    root: u64,
    pid: u64,
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    pointer: u64,
    length: u64,
) -> u64 {
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path_len = match copy_user_path(root, pid, "unlink", pointer, length, &mut path_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_or_log(cwd, cwd_len, &path_buf[..path_len], &mut norm, "unlink", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let path = &norm[..norm_len];
    if is_ram_or_mount_path(path) || path.starts_with(b"/ram/") {
        kprintln!(
            "FORGEFRAME: m3d fs unlink refused pid={} path=\"{}\" reason=mount-or-read-only ret=-3",
            pid,
            path_str(path)
        );
        return E_NOT_PERMITTED as u64;
    }
    match resolve(path) {
        Resolved::NotFound => {
            kprintln!(
                "FORGEFRAME: m3d fs unlink refused pid={} path=\"{}\" reason=not-found ret=-5",
                pid,
                path_str(path)
            );
            E_NOT_FOUND as u64
        }
        Resolved::DiskDir { .. } => {
            kprintln!(
                "FORGEFRAME: m3d fs unlink refused pid={} path=\"{}\" reason=is-a-directory ret=-9",
                pid,
                path_str(path)
            );
            E_IS_DIR as u64
        }
        Resolved::DiskFile { dir_cluster, entry } => {
            match fat32::unlink_entry(dir_cluster, entry.name()) {
                Ok(()) => {
                    kprintln!(
                        "FORGEFRAME: m3d fs unlink pid={} path=\"{}\" result=ok",
                        pid,
                        path_str(path)
                    );
                    0
                }
                Err(reason) => {
                    let code = map_fat_error(reason);
                    kprintln!(
                        "FORGEFRAME: m3d fs unlink refused pid={} path=\"{}\" reason={} ret={}",
                        pid,
                        path_str(path),
                        reason,
                        code
                    );
                    code as u64
                }
            }
        }
        _ => {
            kprintln!(
                "FORGEFRAME: m3d fs unlink refused pid={} path=\"{}\" reason=read-only-or-mount ret=-3",
                pid,
                path_str(path)
            );
            E_NOT_PERMITTED as u64
        }
    }
}

fn mkdir_parent(path: &[u8], pid: u64, op: &'static str) -> Result<(u32, usize, usize), i64> {
    // Returns (parent cluster, name start offset, name length) or logs/returns.
    let Some((parent_path, name, _full)) = split_last(path) else {
        kprintln!(
            "FORGEFRAME: m3d fs {} refused pid={} path=\"{}\" reason=root-or-mount ret=-3",
            op,
            pid,
            path_str(path)
        );
        return Err(E_NOT_PERMITTED);
    };
    if !parent_path.starts_with(b"/disk") || parent_path == b"/disk" {
        if parent_path == b"/disk" {
            // allowed: parent is the disk mount root
        } else {
            let exists = parent_path == b"/" || parent_path.starts_with(b"/ram") || parent_path.starts_with(b"/disk");
            if !exists || parent_path.starts_with(b"/ram") || parent_path == b"/" {
                kprintln!(
                    "FORGEFRAME: m3d fs {} refused pid={} path=\"{}\" reason=cross-volume-or-read-only ret=-3",
                    op,
                    pid,
                    path_str(path)
                );
                return Err(E_NOT_PERMITTED);
            }
        }
    }
    if !fat32::is_mounted() {
        kprintln!(
            "FORGEFRAME: m3d fs {} refused pid={} path=\"{}\" reason=not-mounted ret=-5",
            op,
            pid,
            path_str(path)
        );
        return Err(E_NOT_FOUND);
    }
    if let Err(reason) = fat32::validate_new_name(name) {
        let code = map_fat_error(reason);
        kprintln!(
            "FORGEFRAME: m3d fs {} refused pid={} path=\"{}\" reason={} ret={}",
            op,
            pid,
            path_str(path),
            reason,
            code
        );
        return Err(code);
    }
    let cluster = match parent_cluster_for(path) {
        Ok(cluster) => cluster,
        Err(code) => {
            let reason = match code {
                E_NOT_FOUND => "parent-not-found",
                E_NOT_DIR => "parent-not-directory",
                _ => "parent-invalid",
            };
            kprintln!(
                "FORGEFRAME: m3d fs {} refused pid={} path=\"{}\" reason={} ret={}",
                op,
                pid,
                path_str(path),
                reason,
                code
            );
            return Err(code);
        }
    };
    let name_start = match parent_path.len() {
        1 => 1usize,
        length => length + 1,
    };
    Ok((cluster, name_start, name.len()))
}

fn mkdir_op(
    root: u64,
    pid: u64,
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    pointer: u64,
    length: u64,
) -> u64 {
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path_len = match copy_user_path(root, pid, "mkdir", pointer, length, &mut path_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_or_log(cwd, cwd_len, &path_buf[..path_len], &mut norm, "mkdir", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let path = &norm[..norm_len];
    if path == b"/" || path == b"/ram" || path == b"/disk" || path.starts_with(b"/ram/") {
        kprintln!(
            "FORGEFRAME: m3d fs mkdir refused pid={} path=\"{}\" reason=mount-or-read-only ret=-3",
            pid,
            path_str(path)
        );
        return E_NOT_PERMITTED as u64;
    }
    if !path.starts_with(b"/disk/") {
        kprintln!(
            "FORGEFRAME: m3d fs mkdir refused pid={} path=\"{}\" reason=cross-volume ret=-3",
            pid,
            path_str(path)
        );
        return E_NOT_PERMITTED as u64;
    }
    let (cluster, name_start, _name_len) = match mkdir_parent(path, pid, "mkdir") {
        Ok(v) => v,
        Err(code) => return code as u64,
    };
    let name = &path[name_start..];
    match fat32::create_directory(cluster, name) {
        Ok(entry) => {
            kprintln!(
                "FORGEFRAME: m3d fs mkdir pid={} path=\"{}\" cluster={} result=ok",
                pid,
                path_str(path),
                entry.first_cluster
            );
            0
        }
        Err(reason) => {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m3d fs mkdir refused pid={} path=\"{}\" reason={} ret={}",
                pid,
                path_str(path),
                reason,
                code
            );
            code as u64
        }
    }
}

fn rmdir_op(
    root: u64,
    pid: u64,
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    pointer: u64,
    length: u64,
) -> u64 {
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path_len = match copy_user_path(root, pid, "rmdir", pointer, length, &mut path_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_or_log(cwd, cwd_len, &path_buf[..path_len], &mut norm, "rmdir", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let path = &norm[..norm_len];
    if path == b"/" || path == b"/ram" || path == b"/disk" || path.starts_with(b"/ram/") {
        kprintln!(
            "FORGEFRAME: m3d fs rmdir refused pid={} path=\"{}\" reason=mount-or-read-only ret=-3",
            pid,
            path_str(path)
        );
        return E_NOT_PERMITTED as u64;
    }
    if !path.starts_with(b"/disk/") {
        kprintln!(
            "FORGEFRAME: m3d fs rmdir refused pid={} path=\"{}\" reason=cross-volume ret=-3",
            pid,
            path_str(path)
        );
        return E_NOT_PERMITTED as u64;
    }
    let (cluster, name_start, _name_len) = match mkdir_parent(path, pid, "rmdir") {
        Ok(v) => v,
        Err(code) => return code as u64,
    };
    let name = &path[name_start..];
    match fat32::remove_directory(cluster, name) {
        Ok(()) => {
            kprintln!(
                "FORGEFRAME: m3d fs rmdir pid={} path=\"{}\" result=ok",
                pid,
                path_str(path)
            );
            0
        }
        Err(reason) => {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m3d fs rmdir refused pid={} path=\"{}\" reason={} ret={}",
                pid,
                path_str(path),
                reason,
                code
            );
            code as u64
        }
    }
}

fn rename_op(
    root: u64,
    pid: u64,
    cwd: &[u8; MAX_PATH_BYTES],
    cwd_len: u8,
    old_ptr: u64,
    old_len: u64,
    new_ptr: u64,
    new_len: u64,
) -> u64 {
    let mut old_buf = [0u8; MAX_PATH_BYTES];
    let old_path_len = match copy_user_path(root, pid, "rename", old_ptr, old_len, &mut old_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut new_buf = [0u8; MAX_PATH_BYTES];
    let new_path_len = match copy_user_path(root, pid, "rename", new_ptr, new_len, &mut new_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut old_norm = [0u8; MAX_PATH_BYTES];
    let old_norm_len = match normalize_or_log(cwd, cwd_len, &old_buf[..old_path_len], &mut old_norm, "rename", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let old_path = &old_norm[..old_norm_len];
    let mut new_norm = [0u8; MAX_PATH_BYTES];
    let new_norm_len = match normalize_or_log(cwd, cwd_len, &new_buf[..new_path_len], &mut new_norm, "rename", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let new_path = &new_norm[..new_norm_len];
    let old_ram = old_path == b"/" || old_path == b"/ram" || old_path.starts_with(b"/ram/") || old_path == b"/disk";
    let new_ram = new_path == b"/" || new_path == b"/ram" || new_path.starts_with(b"/ram/") || new_path == b"/disk";
    if old_ram || new_ram || !old_path.starts_with(b"/disk/") || !new_path.starts_with(b"/disk/") {
        let reason = if old_path == b"/disk" || new_path == b"/disk" {
            "mount-point"
        } else if old_path.starts_with(b"/ram") || new_path.starts_with(b"/ram") {
            "read-only-filesystem"
        } else {
            "cross-volume-or-mount"
        };
        kprintln!(
            "FORGEFRAME: m3d fs rename refused pid={} from={} to={} reason={} ret=-3",
            pid,
            path_str(old_path),
            path_str(new_path),
            reason
        );
        return E_NOT_PERMITTED as u64;
    }
    let (_, old_name, _) = match split_last(old_path) {
        Some(v) => v,
        None => return E_INVALID_ARGUMENT as u64,
    };
    let (_, new_name, _) = match split_last(new_path) {
        Some(v) => v,
        None => return E_INVALID_ARGUMENT as u64,
    };
    if let Err(reason) = fat32::validate_new_name(new_name) {
        let code = map_fat_error(reason);
        kprintln!(
            "FORGEFRAME: m3d fs rename refused pid={} from={} to={} reason={} ret={}",
            pid,
            path_str(old_path),
            path_str(new_path),
            reason,
            code
        );
        return code as u64;
    }
    if !fat32::is_mounted() {
        return E_NOT_FOUND as u64;
    }
    let old_dir_cluster = match parent_cluster_for(old_path) {
        Ok(c) => c,
        Err(code) => {
            kprintln!(
                "FORGEFRAME: m3d fs rename refused pid={} from={} reason=source-parent ret={}",
                pid,
                path_str(old_path),
                code
            );
            return code as u64;
        }
    };
    let new_dir_cluster = match parent_cluster_for(new_path) {
        Ok(c) => c,
        Err(code) => {
            kprintln!(
                "FORGEFRAME: m3d fs rename refused pid={} to={} reason=target-parent ret={}",
                pid,
                path_str(new_path),
                code
            );
            return code as u64;
        }
    };
    match fat32::lookup_entry(old_dir_cluster, old_name) {
        Ok(Some(_)) => {}
        Ok(None) => {
            kprintln!(
                "FORGEFRAME: m3d fs rename refused pid={} from={} reason=not-found ret=-5",
                pid,
                path_str(old_path)
            );
            return E_NOT_FOUND as u64;
        }
        Err(reason) => {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m3d fs rename refused pid={} from={} reason={} ret={}",
                pid,
                path_str(old_path),
                reason,
                code
            );
            return code as u64;
        }
    }
    match fat32::rename_entry(old_dir_cluster, old_name, new_dir_cluster, new_name) {
        Ok(()) => {
            kprintln!(
                "FORGEFRAME: m3d fs rename pid={} from={} to={} result=ok",
                pid,
                path_str(old_path),
                path_str(new_path)
            );
            0
        }
        Err(reason) => {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m3d fs rename refused pid={} from={} to={} reason={} ret={}",
                pid,
                path_str(old_path),
                path_str(new_path),
                reason,
                code
            );
            code as u64
        }
    }
}

fn fsync_op(pid: u64, fds: &[FdEntry; MAX_FDS], stdio: &[FdEntry; 3], fd: u64) -> u64 {
    let entry: &FdEntry = if fd < FD_BASE {
        let index = fd as usize;
        if !stdio[index].is_bound() || stdio[index].is_pipe() {
            kprintln!(
                "FORGEFRAME: m3d fs fsync refused pid={} reason=bad-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &stdio[index]
    } else if fd < FD_BASE + MAX_FDS as u64 {
        let index = (fd - FD_BASE) as usize;
        if !fds[index].is_open() {
            kprintln!(
                "FORGEFRAME: m3d fs fsync refused pid={} reason=closed-fd fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        &fds[index]
    } else {
        kprintln!(
            "FORGEFRAME: m3d fs fsync refused pid={} reason=bad-fd fd={} ret=-1",
            pid,
            fd
        );
        return E_INVALID_ARGUMENT as u64;
    };
    match entry.kind {
        FdKind::RootDir | FdKind::RamDir | FdKind::DiskDir { .. } => {
            kprintln!(
                "FORGEFRAME: m3d fs fsync refused pid={} reason=is-a-directory fd={} ret=-1",
                pid,
                fd
            );
            return E_INVALID_ARGUMENT as u64;
        }
        FdKind::RamFile { .. } => {
            kprintln!(
                "FORGEFRAME: m3d fs fsync refused pid={} reason=read-only-filesystem fd={} ret=-3",
                pid,
                fd
            );
            return E_NOT_PERMITTED as u64;
        }
        FdKind::DiskFile { .. } => {
            if !entry.writable {
                kprintln!(
                    "FORGEFRAME: m3d fs fsync refused pid={} reason=read-only-fd fd={} ret=-3",
                    pid,
                    fd
                );
                return E_NOT_PERMITTED as u64;
            }
            if fat32::is_read_only() {
                kprintln!(
                    "FORGEFRAME: m3d fs fsync refused pid={} reason=read-only-filesystem fd={} ret=-3",
                    pid,
                    fd
                );
                return E_NOT_PERMITTED as u64;
            }
        }
        FdKind::Closed
        | FdKind::ConsoleIn
        | FdKind::ConsoleOut
        | FdKind::PipeRead { .. }
        | FdKind::PipeWrite { .. } => return E_INVALID_ARGUMENT as u64,
    }
    match fat32::sync_runtime() {
        Ok(()) => {
            kprintln!(
                "FORGEFRAME: m3d fs fsync pid={} fd={} synced=yes result=ok",
                pid,
                fd
            );
            0
        }
        Err(reason) => {
            let code = map_fat_error(reason);
            kprintln!(
                "FORGEFRAME: m3d fs fsync refused pid={} fd={} reason={} ret={}",
                pid,
                fd,
                reason,
                code
            );
            code as u64
        }
    }
}

fn chdir_op(
    root: u64,
    pid: u64,
    cwd: &mut [u8; MAX_PATH_BYTES],
    cwd_len: &mut u8,
    pointer: u64,
    length: u64,
) -> u64 {
    let mut path_buf = [0u8; MAX_PATH_BYTES];
    let path_len = match copy_user_path(root, pid, "chdir", pointer, length, &mut path_buf) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let mut norm = [0u8; MAX_PATH_BYTES];
    let norm_len = match normalize_or_log(cwd, *cwd_len, &path_buf[..path_len], &mut norm, "chdir", pid) {
        Ok(len) => len,
        Err(code) => return code as u64,
    };
    let path = &norm[..norm_len];
    let is_dir = match resolve(path) {
        Resolved::RootDir | Resolved::RamDir | Resolved::DiskMount | Resolved::DiskDir { .. } => true,
        Resolved::DiskFile { .. } | Resolved::RamFile { .. } => false,
        Resolved::NotFound => {
            kprintln!(
                "FORGEFRAME: m3d fs chdir refused pid={} path=\"{}\" reason=not-found ret=-5",
                pid,
                path_str(path)
            );
            return E_NOT_FOUND as u64;
        }
    };
    if !is_dir {
        kprintln!(
            "FORGEFRAME: m3d fs chdir refused pid={} path=\"{}\" reason=not-a-directory ret=-8",
            pid,
            path_str(path)
        );
        return E_NOT_DIR as u64;
    }
    cwd[..norm_len].copy_from_slice(&norm[..norm_len]);
    *cwd_len = norm_len as u8;
    kprintln!(
        "FORGEFRAME: m3d fs chdir pid={} path=\"{}\" result=ok",
        pid,
        path_str(path)
    );
    0
}

/// Execute one VFS syscall from the scheduler. User pointers are validated via
/// the root-relative copy helpers, so this also works when completing a
/// previously blocked filesystem syscall from the scheduler's kernel root.
pub fn dispatch(
    number: u64,
    args: [u64; 4],
    root: u64,
    pid: u64,
    fds: &mut [FdEntry; MAX_FDS],
    stdio: &mut [FdEntry; 3],
    cwd: &mut [u8; MAX_PATH_BYTES],
    cwd_len: &mut u8,
) -> u64 {
    match number {
        SYS_OPEN => open_op(root, pid, fds, cwd, *cwd_len, args[0], args[1], args[2]),
        SYS_READ => read_op(root, pid, fds, stdio, args[0], args[1], args[2]),
        SYS_WRITE => write_op(root, pid, fds, stdio, args[0], args[1], args[2]),
        SYS_CLOSE => close_op(pid, fds, stdio, args[0]),
        SYS_READDIR_FD => readdir_fd_op(root, pid, fds, args[0], args[1], args[2], args[3]),
        SYS_UNLINK => unlink_op(root, pid, cwd, *cwd_len, args[0], args[1]),
        SYS_MKDIR => mkdir_op(root, pid, cwd, *cwd_len, args[0], args[1]),
        SYS_RMDIR => rmdir_op(root, pid, cwd, *cwd_len, args[0], args[1]),
        SYS_RENAME => rename_op(root, pid, cwd, *cwd_len, args[0], args[1], args[2], args[3]),
        SYS_FSYNC => fsync_op(pid, fds, stdio, args[0]),
        SYS_CHDIR => chdir_op(root, pid, cwd, cwd_len, args[0], args[1]),
        SYS_STAT => stat_op(root, pid, cwd, *cwd_len, args[0], args[1], args[2]),
        SYS_SET_ATTR => set_attr_op(root, pid, cwd, *cwd_len, args[0], args[1], args[2]),
        _ => E_INVALID_ARGUMENT as u64,
    }
}
