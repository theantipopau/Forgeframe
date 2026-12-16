//! Shared M3E argument-page parser for disk user programs.
//!
//! Layout (docs/process-model.md): one read-only user page at 0x7fd000.
//!   offset 0   magic "FFARGV1\0"
//!   offset 8   argc u64 LE
//!   offset 16  entries_off u64 LE (24)
//!   offset 24  argc entries, each { ptr u64 LE, len u64 LE }
//!   strings    packed NUL-terminated bytes after the entries
//!
//! The kernel copies all strings through validated user-copy helpers. This
//! parser checks the header and every entry against the 4 KiB page bounds
//! before returning any slice.

#![allow(dead_code)]

pub const USER_ARG_BASE: u64 = 0x7f_d000;
pub const USER_ARG_PAGE_SIZE: usize = 4096;
pub const MAX_ARGC: usize = 8;
pub const MAX_ARG_BYTES: usize = 2048;
pub const HEADER_BYTES: usize = 24;
pub const ENTRY_BYTES: usize = 16;

pub struct Args {
    base: u64,
    argc: usize,
}

fn read_u64_at(address: u64) -> u64 {
    let mut bytes = [0u8; 8];
    let mut index = 0usize;
    while index < 8 {
        // SAFETY: callers validate that `address + index` lies in the mapped
        // read-only argument page before reading.
        bytes[index] = unsafe { core::ptr::read_volatile((address + index as u64) as *const u8) };
        index += 1;
    }
    u64::from_le_bytes(bytes)
}

impl Args {
    /// Validate and wrap the kernel-built argument page. `args_ptr` and
    /// `argc_hint` are the initial RDI/RSI registers of a spawned program.
    pub unsafe fn new(args_ptr: u64, argc_hint: u64) -> Result<Self, &'static str> {
        if args_ptr != USER_ARG_BASE {
            return Err("bad-base");
        }
        if argc_hint as usize > MAX_ARGC {
            return Err("bad-argc");
        }
        let magic = [b'F', b'F', b'A', b'R', b'G', b'V', b'1', 0];
        let mut index = 0usize;
        while index < magic.len() {
            // SAFETY: the argument page is mapped read-only at the fixed base.
            let byte = unsafe { core::ptr::read_volatile((USER_ARG_BASE + index as u64) as *const u8) };
            if byte != magic[index] {
                return Err("bad-magic");
            }
            index += 1;
        }
        let header_argc = read_u64_at(USER_ARG_BASE + 8);
        if header_argc != argc_hint {
            return Err("argc-mismatch");
        }
        let entries_off = read_u64_at(USER_ARG_BASE + 16);
        if entries_off != HEADER_BYTES as u64 {
            return Err("bad-entries-offset");
        }
        let argc = argc_hint as usize;
        let strings_base = HEADER_BYTES + argc * ENTRY_BYTES;
        let mut total_visible = 0usize;
        let mut entry_index = 0usize;
        while entry_index < argc {
            let entry_address = USER_ARG_BASE + (HEADER_BYTES + entry_index * ENTRY_BYTES) as u64;
            let pointer = read_u64_at(entry_address);
            let length = read_u64_at(entry_address + 8);
            if pointer < USER_ARG_BASE + strings_base as u64
                || length > MAX_ARG_BYTES as u64
                || pointer
                    .checked_add(length)
                    .map(|end| end >= USER_ARG_BASE + USER_ARG_PAGE_SIZE as u64)
                    .unwrap_or(true)
            {
                return Err("bad-entry");
            }
            let end = pointer + length;
            // The string must be NUL-terminated and contain no interior NUL.
            // SAFETY: pointer..pointer+length+1 stays inside the read-only page
            // after the bounds check above.
            if unsafe { core::ptr::read_volatile(end as *const u8) } != 0 {
                return Err("unterminated-string");
            }
            let mut byte_index = 0usize;
            while byte_index < length as usize {
                // SAFETY: bounded by the validated entry length.
                if unsafe { core::ptr::read_volatile((pointer + byte_index as u64) as *const u8) } == 0 {
                    return Err("interior-nul");
                }
                byte_index += 1;
            }
            total_visible += length as usize + 1;
            if total_visible > MAX_ARG_BYTES {
                return Err("budget-exceeded");
            }
            entry_index += 1;
        }
        Ok(Self { base: USER_ARG_BASE, argc })
    }

    pub fn len(&self) -> usize {
        self.argc
    }

    pub fn get(&self, index: usize) -> Option<&'static [u8]> {
        if index >= self.argc {
            return None;
        }
        let entry_address = self.base + (HEADER_BYTES + index * ENTRY_BYTES) as u64;
        let pointer = read_u64_at(entry_address);
        let length = read_u64_at(entry_address + 8) as usize;
        // SAFETY: Args::new verified this pointer/length lies inside the
        // read-only argument page and is NUL-terminated.
        Some(unsafe { core::slice::from_raw_parts(pointer as *const u8, length) })
    }
}
