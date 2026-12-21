//! Milestone 5A pipes: bounded 4 KiB ring buffers with reference-counted ends.
//!
//! The table is a fixed static array (`MAX_PIPES = 16`, each with a 4 KiB
//! byte ring, 64 KiB total). A pipe object stays allocated while at least one
//! reader or writer reference exists; every fd/stdio slot that holds a pipe
//! end owns one reference. Closing the last writer makes readers see EOF at
//! the end of the buffered bytes; closing the last reader makes writers get
//! `E_BROKEN_PIPE` (-13). All operations run on the single core with
//! interrupts disabled and never allocate.

use core::sync::atomic::{AtomicU64, Ordering};

/// System-wide limit of live pipe objects.
pub const MAX_PIPES: usize = 16;
/// Maximum pipe ends (read or write) a single process may hold across its
/// descriptor table and its stdio slots.
pub const MAX_PIPE_ENDS_PER_PROCESS: usize = 8;
/// Capacity of each pipe ring in bytes.
pub const PIPE_BYTES: usize = 4096;

#[derive(Clone, Copy)]
struct Pipe {
    active: bool,
    readers: u16,
    writers: u16,
    head: usize,
    len: usize,
    data: [u8; PIPE_BYTES],
}

const EMPTY_PIPE: Pipe = Pipe {
    active: false,
    readers: 0,
    writers: 0,
    head: 0,
    len: 0,
    data: [0; PIPE_BYTES],
};

static mut PIPES: [Pipe; MAX_PIPES] = [EMPTY_PIPE; MAX_PIPES];

static ACTIVE_PIPES: AtomicU64 = AtomicU64::new(0);
static TOTAL_ENDS: AtomicU64 = AtomicU64::new(0);
static CREATED_PIPES: AtomicU64 = AtomicU64::new(0);
static RELEASED_PIPES: AtomicU64 = AtomicU64::new(0);

fn pipe_ref(index: usize) -> &'static Pipe {
    // SAFETY: single core, IF=0 at every call site; index is checked by callers
    // and the table is never reallocated.
    unsafe { &(*core::ptr::addr_of!(PIPES))[index] }
}

fn pipe_mut(index: usize) -> &'static mut Pipe {
    // SAFETY: single core, IF=0, exclusive logical access by the caller.
    unsafe { &mut (*core::ptr::addr_of_mut!(PIPES))[index] }
}

/// Allocate one inactive pipe object. Reference counts start at zero; the
/// caller adds the reader and writer references when it installs the ends.
pub fn create() -> Option<u16> {
    for index in 0..MAX_PIPES {
        let pipe = pipe_mut(index);
        if !pipe.active {
            *pipe = EMPTY_PIPE;
            pipe.active = true;
            ACTIVE_PIPES.fetch_add(1, Ordering::Relaxed);
            CREATED_PIPES.fetch_add(1, Ordering::Relaxed);
            return Some(index as u16);
        }
    }
    None
}

pub fn is_active(index: usize) -> bool {
    index < MAX_PIPES && pipe_ref(index).active
}

pub fn add_reader(index: usize) -> bool {
    if !is_active(index) {
        return false;
    }
    let pipe = pipe_mut(index);
    pipe.readers = pipe.readers.saturating_add(1);
    TOTAL_ENDS.fetch_add(1, Ordering::Relaxed);
    true
}

pub fn add_writer(index: usize) -> bool {
    if !is_active(index) {
        return false;
    }
    let pipe = pipe_mut(index);
    pipe.writers = pipe.writers.saturating_add(1);
    TOTAL_ENDS.fetch_add(1, Ordering::Relaxed);
    true
}

fn maybe_release(index: usize) {
    let pipe = pipe_mut(index);
    if pipe.active && pipe.readers == 0 && pipe.writers == 0 {
        pipe.active = false;
        pipe.head = 0;
        pipe.len = 0;
        ACTIVE_PIPES.fetch_sub(1, Ordering::Relaxed);
        RELEASED_PIPES.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn close_reader(index: usize) -> bool {
    if !is_active(index) {
        return false;
    }
    let pipe = pipe_mut(index);
    if pipe.readers == 0 {
        return false;
    }
    pipe.readers -= 1;
    TOTAL_ENDS.fetch_sub(1, Ordering::Relaxed);
    maybe_release(index);
    true
}

pub fn close_writer(index: usize) -> bool {
    if !is_active(index) {
        return false;
    }
    let pipe = pipe_mut(index);
    if pipe.writers == 0 {
        return false;
    }
    pipe.writers -= 1;
    TOTAL_ENDS.fetch_sub(1, Ordering::Relaxed);
    maybe_release(index);
    true
}

pub fn readers(index: usize) -> u16 {
    if index < MAX_PIPES {
        pipe_ref(index).readers
    } else {
        0
    }
}

pub fn writers(index: usize) -> u16 {
    if index < MAX_PIPES {
        pipe_ref(index).writers
    } else {
        0
    }
}

pub fn available(index: usize) -> usize {
    if index < MAX_PIPES {
        pipe_ref(index).len
    } else {
        0
    }
}

pub fn free_space(index: usize) -> usize {
    if index < MAX_PIPES {
        PIPE_BYTES - pipe_ref(index).len
    } else {
        0
    }
}

/// Append bytes into the ring, up to the free space. Returns the count written.
pub fn push(index: usize, data: &[u8]) -> usize {
    if index >= MAX_PIPES {
        return 0;
    }
    let pipe = pipe_mut(index);
    if !pipe.active || data.is_empty() {
        return 0;
    }
    let take = data.len().min(PIPE_BYTES - pipe.len);
    let mut written = 0usize;
    while written < take {
        let tail = (pipe.head + pipe.len) % PIPE_BYTES;
        pipe.data[tail] = data[written];
        pipe.len += 1;
        written += 1;
    }
    written
}

/// Remove buffered bytes from the ring into `out`. Returns the count read.
pub fn pop(index: usize, out: &mut [u8]) -> usize {
    if index >= MAX_PIPES {
        return 0;
    }
    let pipe = pipe_mut(index);
    if !pipe.active || out.is_empty() {
        return 0;
    }
    let take = out.len().min(pipe.len);
    let mut read = 0usize;
    while read < take {
        out[read] = pipe.data[pipe.head];
        pipe.head = (pipe.head + 1) % PIPE_BYTES;
        pipe.len -= 1;
        read += 1;
    }
    read
}

/// Discard all buffered bytes (defensive cleanup helper).
#[allow(dead_code)]
pub fn reset(index: usize) {
    if index < MAX_PIPES {
        let pipe = pipe_mut(index);
        pipe.head = 0;
        pipe.len = 0;
    }
}

pub fn active_count() -> usize {
    ACTIVE_PIPES.load(Ordering::Relaxed) as usize
}

pub fn total_ends() -> u64 {
    TOTAL_ENDS.load(Ordering::Relaxed)
}

#[cfg_attr(any(not(feature = "m5a-gate-test"), feature = "m5c-gate-test"), allow(dead_code))]
pub fn created_total() -> u64 {
    CREATED_PIPES.load(Ordering::Relaxed)
}

#[cfg_attr(any(not(feature = "m5a-gate-test"), feature = "m5c-gate-test"), allow(dead_code))]
pub fn released_total() -> u64 {
    RELEASED_PIPES.load(Ordering::Relaxed)
}
