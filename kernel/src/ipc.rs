//! M4A: shared memory objects, per-process handles, client/compositor
//! channels and the compositor framebuffer grant.
//!
//! All state is static and bounded. No heap allocation happens in any syscall
//! or completion path, and nothing here runs in interrupt context. Every user
//! pointer is validated through `process::validate_user_write`,
//! `process::copy_from_user` or `process::copy_to_user_in_root` before use.

#![allow(dead_code)]

use crate::arch::x86_64::paging;
use crate::kprintln;
use crate::limine;
use crate::memory::frames;
use crate::process::{
    self, ProcessResources, SyscallFrame, E_BAD_POINTER, E_EXISTS, E_INVALID_ARGUMENT,
    E_NO_SPACE, E_NOT_FOUND, E_NOT_PERMITTED, E_QUEUE_FULL, E_TOO_LARGE,
};
use crate::sched::MAX_PROCESSES;

/// Documented per-process handle table limit for ordinary processes.
pub const MAX_HANDLES: usize = 20;
/// Documented maximum desktop windows. The compositor holds one passed
/// buffer handle and one shared-memory mapping per window.
pub const MAX_WINDOWS: usize = 64;
/// Documented compositor-role handle limit: one handle per window plus one
/// full channel queue (8) of headroom, so pipelined create requests that arrive
/// at the window cap are all translated and refused by the compositor with
/// window-limit ACKs instead of failing earlier in the handle-pass path.
pub const MAX_COMPOSITOR_HANDLES: usize = MAX_WINDOWS + CHANNEL_CAPACITY;
/// Documented compositor-role mapping limit, matching its handle limit.
pub const MAX_COMPOSITOR_MAPPINGS: usize = MAX_WINDOWS + CHANNEL_CAPACITY;
/// Physical table dimensions: large enough for the compositor role. Ordinary
/// processes are still limited to `MAX_HANDLES` / `MAX_SHM_MAPPINGS`.
const HANDLE_TABLE_SLOTS: usize = MAX_COMPOSITOR_HANDLES;
const MAPPING_TABLE_SLOTS: usize = MAX_COMPOSITOR_MAPPINGS;
/// Documented maximum shared-memory objects in the system.
pub const MAX_SHM_OBJECTS: usize = 72;
/// Documented maximum pages in one shared-memory object (1920x1080x4 bytes).
pub const MAX_SHM_OBJECT_PAGES: usize = 2025;
/// Documented maximum bytes in one shared-memory object.
pub const MAX_SHM_OBJECT_BYTES: u64 = (MAX_SHM_OBJECT_PAGES as u64) * 4096;
/// Documented per-process shared-memory page quota (16 MiB). One process
/// cannot take the whole system pool; over-quota requests return -11 before
/// any object, handle or frame state changes.
pub const MAX_SHM_PAGES_PER_PROCESS: usize = 4096;
/// Documented per-process shared-memory byte quota (16 MiB).
pub const MAX_SHM_BYTES_PER_PROCESS: u64 = (MAX_SHM_PAGES_PER_PROCESS as u64) * 4096;
/// Documented system-wide shared-memory cap: min(available free frames / 8,
/// MAX_SHM_TOTAL_CAP_PAGES). The dynamic limit is computed once at boot.
pub const MAX_SHM_TOTAL_CAP_PAGES: usize = 16_384;
/// Documented per-process shared-memory mapping cap for ordinary processes.
pub const MAX_SHM_MAPPINGS: usize = 20;
/// Documented maximum client/compositor channels.
pub const MAX_CHANNELS: usize = 8;
/// Documented fixed channel queue capacity in messages.
pub const CHANNEL_CAPACITY: usize = 8;
/// Documented fixed message size in bytes.
pub const MESSAGE_BYTES: usize = 64;
/// Shared-memory mapping window: one 8,294,400-byte slot per mapping table
/// slot (72 slots, ending below 0x7000_0000; stride matches the maximum object
/// so 1920x1080 32-bit buffers fit without overlap).
pub const SHM_MAP_BASE: u64 = 0x4000_0000;
pub const SHM_MAP_STRIDE: u64 = MAX_SHM_OBJECT_BYTES;
/// Framebuffer mapping window for the compositor. Placed above the largest
/// shared-memory mapping slot (72 slots end at 0x6398_8000, below 0x7000_0000).
pub const FB_MAP_BASE: u64 = 0x7000_0000;
/// Documented maximum framebuffer pages mapped for the compositor.
pub const MAX_FB_PAGES: usize = 4096;

/// `shm_map` flag: map the object read-only (R, NX, user). A write by the
/// process that holds the mapping faults and kills only that process.
pub const SHM_MAP_FLAG_READ_ONLY: u64 = 1;
/// Message flag: the sender's `handle` field names a shared-memory handle to
/// translate into the receiver's handle table.
pub const MSG_FLAG_PASS_HANDLE: u32 = 1;
/// Client -> compositor: create a window backed by a passed shared buffer.
pub const MSG_WINDOW_CREATE: u32 = 1;
/// Client -> compositor: destroy a window.
pub const MSG_WINDOW_DESTROY: u32 = 2;
/// Client -> compositor: move a window.
pub const MSG_WINDOW_MOVE: u32 = 3;
/// Client -> compositor: resize a window.
pub const MSG_WINDOW_RESIZE: u32 = 4;
/// Client -> compositor: raise a window to the top of the z-order.
pub const MSG_WINDOW_RAISE: u32 = 5;
/// Client -> compositor: show or hide a window.
pub const MSG_WINDOW_SHOW: u32 = 6;
/// Client -> compositor: a content rectangle changed in the client buffer.
pub const MSG_BUFFER_UPDATE: u32 = 7;
/// Client -> compositor: no operation (used by the queue-full limit probe).
pub const MSG_NOOP: u32 = 8;
/// Compositor -> client: acknowledgement for a window request.
pub const MSG_ACK: u32 = 0x8001;
/// Kernel -> compositor: a client channel closed because its process died.
pub const MSG_PEER_GONE: u32 = 0x8002;
/// Compositor -> client: one input event (matches user/src/sys.rs).
pub const MSG_INPUT: u32 = 0x8003;
/// Compositor -> client: close request for one window. `arg0` is the window
/// id; `arg1`..`arg4`, `flags` and `handle` are 0, and `sender_pid` is the
/// compositor pid. The client destroys the window with `MSG_WINDOW_DESTROY`.
/// If the window still exists `WINDOW_CLOSE_TIMEOUT_TICKS` after the request
/// is queued, the compositor destroys it itself.
pub const MSG_WINDOW_CLOSE: u32 = 0x800C;
/// Client -> compositor: the client received `MSG_WINDOW_CLOSE` and owns the
/// close (for example while showing a confirmation prompt). `arg0` is the
/// window id; `arg1`..`arg4`, `flags` and `handle` are 0, and `sender_pid` is
/// the client pid (filled by the kernel). The compositor cancels that
/// window's close deadline; the client later destroys it or keeps it open.
pub const MSG_WINDOW_CLOSE_ACK: u32 = 0x800D;
/// Documented window close timeout in 100 Hz scheduler ticks (500 ticks = 5 s).
pub const WINDOW_CLOSE_TIMEOUT_TICKS: u64 = 500;

/// Fixed 64-byte message layout shared by kernel and user space.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    pub kind: u32,
    pub flags: u32,
    pub sender_pid: u64,
    pub arg0: u64,
    pub arg1: u64,
    pub arg2: u64,
    pub arg3: u64,
    pub arg4: u64,
    pub handle: u64,
}

const _: () = assert!(core::mem::size_of::<Message>() == MESSAGE_BYTES);

impl Message {
    pub const EMPTY: Self = Self {
        kind: 0,
        flags: 0,
        sender_pid: 0,
        arg0: 0,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };

    pub fn to_bytes(&self) -> [u8; MESSAGE_BYTES] {
        let mut out = [0u8; MESSAGE_BYTES];
        put_u32(&mut out, 0, self.kind);
        put_u32(&mut out, 4, self.flags);
        put_u64(&mut out, 8, self.sender_pid);
        put_u64(&mut out, 16, self.arg0);
        put_u64(&mut out, 24, self.arg1);
        put_u64(&mut out, 32, self.arg2);
        put_u64(&mut out, 40, self.arg3);
        put_u64(&mut out, 48, self.arg4);
        put_u64(&mut out, 56, self.handle);
        out
    }

    pub fn from_bytes(bytes: &[u8; MESSAGE_BYTES]) -> Self {
        Self {
            kind: get_u32(bytes, 0),
            flags: get_u32(bytes, 4),
            sender_pid: get_u64(bytes, 8),
            arg0: get_u64(bytes, 16),
            arg1: get_u64(bytes, 24),
            arg2: get_u64(bytes, 32),
            arg3: get_u64(bytes, 40),
            arg4: get_u64(bytes, 48),
            handle: get_u64(bytes, 56),
        }
    }
}

fn put_u32(out: &mut [u8; MESSAGE_BYTES], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(out: &mut [u8; MESSAGE_BYTES], offset: usize, value: u64) {
    out[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn get_u32(bytes: &[u8; MESSAGE_BYTES], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

fn get_u64(bytes: &[u8; MESSAGE_BYTES], offset: usize) -> u64 {
    u64::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
        bytes[offset + 4],
        bytes[offset + 5],
        bytes[offset + 6],
        bytes[offset + 7],
    ])
}

/// Framebuffer geometry copied out by `SYS_FB_MAP` (96 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FbInfo {
    pub base: u64,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u64,
    pub red_size: u64,
    pub red_shift: u64,
    pub green_size: u64,
    pub green_shift: u64,
    pub blue_size: u64,
    pub blue_shift: u64,
    pub reserved: u64,
}

const _: () = assert!(core::mem::size_of::<FbInfo>() == 96);

#[derive(Clone, Copy)]
struct HandleEntry {
    kind: u8,
    object: u8,
}

impl HandleEntry {
    const EMPTY: Self = Self { kind: 0, object: 0 };
}

#[derive(Clone, Copy)]
struct Mapping {
    used: bool,
    object: u8,
    pages: u16,
    base: u64,
    read_only: bool,
}

impl Mapping {
    const EMPTY: Self = Self {
        used: false,
        object: 0,
        pages: 0,
        base: 0,
        read_only: false,
    };
}

#[derive(Clone, Copy)]
struct ShmObject {
    used: bool,
    sealed: bool,
    pages: u16,
    refs: u32,
    frames: [u64; MAX_SHM_OBJECT_PAGES],
}

impl ShmObject {
    const EMPTY: Self = Self {
        used: false,
        sealed: false,
        pages: 0,
        refs: 0,
        frames: [0; MAX_SHM_OBJECT_PAGES],
    };
}

#[derive(Clone, Copy)]
struct MessageQueue {
    messages: [Message; CHANNEL_CAPACITY],
    head: u8,
    len: u8,
}

impl MessageQueue {
    const EMPTY: Self = Self {
        messages: [Message::EMPTY; CHANNEL_CAPACITY],
        head: 0,
        len: 0,
    };

    fn push(&mut self, message: Message) -> bool {
        if self.len as usize >= CHANNEL_CAPACITY {
            return false;
        }
        let index = (self.head as usize + self.len as usize) % CHANNEL_CAPACITY;
        self.messages[index] = message;
        self.len += 1;
        true
    }

    fn pop(&mut self) -> Option<Message> {
        if self.len == 0 {
            return None;
        }
        let message = self.messages[self.head as usize];
        self.head = ((self.head as usize + 1) % CHANNEL_CAPACITY) as u8;
        self.len -= 1;
        Some(message)
    }

    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
}

#[derive(Clone, Copy)]
struct Channel {
    used: bool,
    client_pid: u64,
    client_slot: usize,
    c2s: MessageQueue,
    s2c: MessageQueue,
    peer_gone_pending: bool,
}

impl Channel {
    const EMPTY: Self = Self {
        used: false,
        client_pid: 0,
        client_slot: 0,
        c2s: MessageQueue::EMPTY,
        s2c: MessageQueue::EMPTY,
        peer_gone_pending: false,
    };
}

#[derive(Clone, Copy)]
struct CompositorState {
    assigned: bool,
    alive: bool,
    slot: usize,
    pid: u64,
    fb_mapped: bool,
    fb_pages: usize,
    fb_offset: u64,
    fb_wc: bool,
}

impl CompositorState {
    const EMPTY: Self = Self {
        assigned: false,
        alive: false,
        slot: 0,
        pid: 0,
        fb_mapped: false,
        fb_pages: 0,
        fb_offset: 0,
        fb_wc: false,
    };
}

static mut HANDLES: [[HandleEntry; HANDLE_TABLE_SLOTS]; MAX_PROCESSES] =
    [[HandleEntry::EMPTY; HANDLE_TABLE_SLOTS]; MAX_PROCESSES];
static mut MAPPINGS: [[Mapping; MAPPING_TABLE_SLOTS]; MAX_PROCESSES] =
    [[Mapping::EMPTY; MAPPING_TABLE_SLOTS]; MAX_PROCESSES];
static mut SHM_OBJECTS: [ShmObject; MAX_SHM_OBJECTS] = [ShmObject::EMPTY; MAX_SHM_OBJECTS];
static mut SHM_TOTAL_PAGES: usize = 0;
static mut SHM_TOTAL_LIMIT: usize = 0;
static mut CHANNELS: [Channel; MAX_CHANNELS] = [Channel::EMPTY; MAX_CHANNELS];
static mut PROC_CHANNEL: [i8; MAX_PROCESSES] = [-1; MAX_PROCESSES];
static mut COMPOSITOR: CompositorState = CompositorState::EMPTY;

fn handles() -> &'static mut [[HandleEntry; HANDLE_TABLE_SLOTS]; MAX_PROCESSES] {
    // SAFETY: single core, IF=0 in every syscall/scheduler path; callers do not
    // hold overlapping mutable borrows of this table.
    unsafe { &mut *core::ptr::addr_of_mut!(HANDLES) }
}

fn mappings() -> &'static mut [[Mapping; MAPPING_TABLE_SLOTS]; MAX_PROCESSES] {
    // SAFETY: as `handles`.
    unsafe { &mut *core::ptr::addr_of_mut!(MAPPINGS) }
}

fn shm_objects() -> &'static mut [ShmObject; MAX_SHM_OBJECTS] {
    // SAFETY: as `handles`.
    unsafe { &mut *core::ptr::addr_of_mut!(SHM_OBJECTS) }
}

/// Debug snapshot used by the M4E gate: live shared-memory objects, occupied
/// handles in the compositor's table, and occupied compositor mappings.
pub fn usage_snapshot() -> (u32, u32, u32) {
    let objects = {
        let table = shm_objects();
        let mut count = 0u32;
        let mut index = 0usize;
        while index < MAX_SHM_OBJECTS {
            if table[index].used {
                count += 1;
            }
            index += 1;
        }
        count
    };
    // SAFETY: single core, IF=0 in every syscall/scheduler path; copy the
    // small state record before reading the tables.
    let comp = unsafe { *core::ptr::addr_of!(COMPOSITOR) };
    if !comp.assigned || !comp.alive || comp.slot >= MAX_PROCESSES {
        return (objects, 0, 0);
    }
    let mut comp_handles = 0u32;
    {
        let table = &handles()[comp.slot];
        let mut index = 0usize;
        while index < MAX_COMPOSITOR_HANDLES {
            if table[index].kind != 0 {
                comp_handles += 1;
            }
            index += 1;
        }
    }
    let mut comp_mappings = 0u32;
    {
        let table = &mappings()[comp.slot];
        let mut index = 0usize;
        while index < MAX_COMPOSITOR_MAPPINGS {
            if table[index].used {
                comp_mappings += 1;
            }
            index += 1;
        }
    }
    (objects, comp_handles, comp_mappings)
}

fn total_pages() -> &'static mut usize {
    // SAFETY: as `handles`.
    unsafe { &mut *core::ptr::addr_of_mut!(SHM_TOTAL_PAGES) }
}

fn total_limit() -> usize {
    // SAFETY: single core, IF=0; initialized once in `init`.
    unsafe { *core::ptr::addr_of!(SHM_TOTAL_LIMIT) }
}

fn channels() -> &'static mut [Channel; MAX_CHANNELS] {
    // SAFETY: as `handles`.
    unsafe { &mut *core::ptr::addr_of_mut!(CHANNELS) }
}

fn proc_channel() -> &'static mut [i8; MAX_PROCESSES] {
    // SAFETY: as `handles`.
    unsafe { &mut *core::ptr::addr_of_mut!(PROC_CHANNEL) }
}

fn compositor() -> &'static mut CompositorState {
    // SAFETY: as `handles`.
    unsafe { &mut *core::ptr::addr_of_mut!(COMPOSITOR) }
}

/// Effective handle limit for `slot`: the compositor role gets the larger cap
/// sized to `MAX_WINDOWS`; every other process keeps the documented default.
fn effective_handle_limit(slot: usize) -> usize {
    let state = compositor();
    if state.assigned && state.alive && state.slot == slot && state.pid != 0 {
        MAX_COMPOSITOR_HANDLES
    } else {
        MAX_HANDLES
    }
}

/// Effective mapping limit for `slot`, matching the compositor role cap.
fn effective_mapping_limit(slot: usize) -> usize {
    let state = compositor();
    if state.assigned && state.alive && state.slot == slot && state.pid != 0 {
        MAX_COMPOSITOR_MAPPINGS
    } else {
        MAX_SHM_MAPPINGS
    }
}

/// Reset all M4A state at boot and log the documented limits.
pub fn init() {
    // SAFETY: single-threaded boot, IF=0, before any process exists.
    unsafe {
        *core::ptr::addr_of_mut!(HANDLES) =
            [[HandleEntry::EMPTY; HANDLE_TABLE_SLOTS]; MAX_PROCESSES];
        *core::ptr::addr_of_mut!(MAPPINGS) =
            [[Mapping::EMPTY; MAPPING_TABLE_SLOTS]; MAX_PROCESSES];
        *core::ptr::addr_of_mut!(SHM_OBJECTS) = [ShmObject::EMPTY; MAX_SHM_OBJECTS];
        *core::ptr::addr_of_mut!(SHM_TOTAL_PAGES) = 0;
        *core::ptr::addr_of_mut!(CHANNELS) = [Channel::EMPTY; MAX_CHANNELS];
        *core::ptr::addr_of_mut!(PROC_CHANNEL) = [-1; MAX_PROCESSES];
        *core::ptr::addr_of_mut!(COMPOSITOR) = CompositorState::EMPTY;
    }
    let free_frames = frames::stats().map(|stats| stats.free).unwrap_or(0);
    let limit = ((free_frames / 8) as usize).min(MAX_SHM_TOTAL_CAP_PAGES);
    // SAFETY: single-threaded boot, IF=0, before any process exists.
    unsafe {
        *core::ptr::addr_of_mut!(SHM_TOTAL_LIMIT) = limit;
    }
    kprintln!(
        "FORGEFRAME: m4a ipc init max-handles={} max-shm-objects={} max-shm-object-pages={} max-shm-object-bytes={} max-shm-total-pages={} max-shm-total-cap-pages={} free-frames-at-init={} max-mappings-per-process={} shm-map-base=0x{:x} shm-map-stride={} channel-capacity={} message-bytes={} max-shm-pages-per-process={} max-shm-bytes-per-process={} max-windows={} max-compositor-handles={} max-compositor-mappings={}",
        MAX_HANDLES,
        MAX_SHM_OBJECTS,
        MAX_SHM_OBJECT_PAGES,
        MAX_SHM_OBJECT_BYTES,
        limit,
        MAX_SHM_TOTAL_CAP_PAGES,
        free_frames,
        MAX_SHM_MAPPINGS,
        SHM_MAP_BASE,
        SHM_MAP_STRIDE,
        CHANNEL_CAPACITY,
        MESSAGE_BYTES,
        MAX_SHM_PAGES_PER_PROCESS,
        MAX_SHM_BYTES_PER_PROCESS,
        MAX_WINDOWS,
        MAX_COMPOSITOR_HANDLES,
        MAX_COMPOSITOR_MAPPINGS
    );
}

/// Assign the compositor role to the first process that asks for it.
pub fn assign_compositor(slot: usize, pid: u64) -> bool {
    let state = compositor();
    if state.assigned {
        return false;
    }
    state.assigned = true;
    state.alive = true;
    state.slot = slot;
    state.pid = pid;
    state.fb_mapped = false;
    state.fb_pages = 0;
    state.fb_offset = 0;
    state.fb_wc = false;
    true
}

/// Release the compositor role after the M6 input probe exits so the gate can
/// start the real compositor process. Test-only helper.
#[cfg(feature = "m6-usb-gate-test")]
pub fn release_gate_compositor_role() {
    *compositor() = CompositorState::EMPTY;
}

pub fn compositor_assigned() -> bool {
    compositor().assigned
}

pub fn compositor_alive() -> bool {
    compositor().alive
}

pub fn compositor_fb_mapped() -> bool {
    compositor().fb_mapped
}

/// True when the compositor framebuffer was mapped write-combining through
/// PAT entry 4 (false for the uncached fallback).
pub fn compositor_fb_wc() -> bool {
    compositor().fb_wc
}

/// True when a client channel has a compositor message or peer-gone event
/// queued for `slot`.
pub fn client_has_pending(slot: usize) -> bool {
    if slot >= MAX_PROCESSES {
        return false;
    }
    let index = proc_channel()[slot];
    if index < 0 {
        return false;
    }
    let channel_index = index as usize;
    if channel_index >= MAX_CHANNELS {
        return false;
    }
    let channel = channels()[channel_index];
    channel.used && (channel.s2c.len > 0 || channel.peer_gone_pending)
}

/// True when the compositor has client messages or peer-gone events queued.
/// `SYS_INPUT_READ` returns 1 so the compositor drains them with channel_recv.
pub fn compositor_has_work() -> bool {
    let state = compositor();
    if !state.assigned || !state.alive {
        return false;
    }
    for channel in channels().iter() {
        if channel.used && (channel.c2s.len > 0 || channel.peer_gone_pending) {
            return true;
        }
    }
    false
}

fn alloc_handle(slot: usize, object: usize) -> Option<u64> {
    let limit = effective_handle_limit(slot);
    let table = &mut handles()[slot];
    for index in 0..limit {
        let entry = &mut table[index];
        if entry.kind == 0 {
            entry.kind = 1;
            entry.object = object as u8;
            return Some(index as u64);
        }
    }
    None
}

fn lookup_handle(slot: usize, handle: u64) -> Option<usize> {
    if handle >= HANDLE_TABLE_SLOTS as u64 {
        return None;
    }
    let entry = handles()[slot][handle as usize];
    if entry.kind == 1 {
        Some(entry.object as usize)
    } else {
        None
    }
}

fn drop_object_ref(object: usize) {
    let objects = shm_objects();
    if object >= MAX_SHM_OBJECTS || !objects[object].used {
        return;
    }
    if objects[object].refs > 0 {
        objects[object].refs -= 1;
    }
    if objects[object].refs == 0 {
        let pages = objects[object].pages as usize;
        for index in 0..pages {
            let frame = objects[object].frames[index];
            if frame != 0 {
                let _ = frames::free_frame(frame);
            }
        }
        objects[object] = ShmObject::EMPTY;
        let total = total_pages();
        *total = total.saturating_sub(pages);
    }
}

fn close_handle_internal(slot: usize, handle: u64) -> bool {
    if handle >= HANDLE_TABLE_SLOTS as u64 {
        return false;
    }
    let entry = handles()[slot][handle as usize];
    if entry.kind == 0 {
        return false;
    }
    handles()[slot][handle as usize] = HandleEntry::EMPTY;
    drop_object_ref(entry.object as usize);
    true
}

fn alloc_shm_object(pages: usize) -> Option<usize> {
    let total = total_pages();
    let limit = total_limit();
    if limit == 0 || *total + pages > limit {
        return None;
    }
    let objects = shm_objects();
    let mut index = MAX_SHM_OBJECTS;
    for (candidate, object) in objects.iter().enumerate() {
        if !object.used {
            index = candidate;
            break;
        }
    }
    if index == MAX_SHM_OBJECTS {
        return None;
    }
    let hhdm = limine::hhdm_offset()?;
    // Write the frame list directly into the static object slot. A local
    // [u64; 2025] array would exceed the 16 KiB process kernel stack when this
    // path is inlined into the syscall dispatch frame.
    let mut page = 0usize;
    while page < pages {
        let Some(frame) = frames::alloc_frame() else {
            let mut undo = 0usize;
            while undo < page {
                let _ = frames::free_frame(objects[index].frames[undo]);
                objects[index].frames[undo] = 0;
                undo += 1;
            }
            return None;
        };
        // SAFETY: fresh frame owned by this object, HHDM maps managed frames,
        // and nothing else references it yet.
        unsafe {
            core::ptr::write_bytes((hhdm + frame) as *mut u8, 0, 4096);
        }
        objects[index].frames[page] = frame;
        page += 1;
    }
    // Clear the unused tail of a recycled slot without a large stack copy.
    while page < MAX_SHM_OBJECT_PAGES {
        objects[index].frames[page] = 0;
        page += 1;
    }
    objects[index].used = true;
    objects[index].sealed = false;
    objects[index].pages = pages as u16;
    objects[index].refs = 1;
    *total += pages;
    Some(index)
}

/// Pages of shared-memory objects currently referenced by a process through
/// its handles or mappings. Each object is counted once per process.
fn process_shm_pages(slot: usize) -> usize {
    let mut seen = [false; MAX_SHM_OBJECTS];
    let mut total = 0usize;
    for entry in handles()[slot].iter() {
        if entry.kind == 1 {
            let object = entry.object as usize;
            if object < MAX_SHM_OBJECTS && !seen[object] && shm_objects()[object].used {
                seen[object] = true;
                total = total.saturating_add(shm_objects()[object].pages as usize);
            }
        }
    }
    for mapping in mappings()[slot].iter() {
        if mapping.used {
            let object = mapping.object as usize;
            if object < MAX_SHM_OBJECTS && !seen[object] && shm_objects()[object].used {
                seen[object] = true;
                total = total.saturating_add(shm_objects()[object].pages as usize);
            }
        }
    }
    total
}

fn process_references_object(slot: usize, object: usize) -> bool {
    for entry in handles()[slot].iter() {
        if entry.kind == 1 && entry.object as usize == object {
            return true;
        }
    }
    for mapping in mappings()[slot].iter() {
        if mapping.used && mapping.object as usize == object {
            return true;
        }
    }
    false
}

fn translate_handle(sender_slot: usize, receiver_slot: usize, handle: u64) -> Result<u64, u64> {
    let Some(object) = lookup_handle(sender_slot, handle) else {
        return Err(E_INVALID_ARGUMENT);
    };
    let pages = shm_objects()[object].pages as usize;
    if !process_references_object(receiver_slot, object)
        && process_shm_pages(receiver_slot).saturating_add(pages) > MAX_SHM_PAGES_PER_PROCESS
    {
        kprintln!(
            "FORGEFRAME: m4a handle pass refused receiver-slot={} reason=process-quota pages={} used-pages={} max-pages-per-process={} ret=-11",
            receiver_slot,
            pages,
            process_shm_pages(receiver_slot),
            MAX_SHM_PAGES_PER_PROCESS
        );
        return Err(E_NO_SPACE);
    }
    let Some(new_handle) = alloc_handle(receiver_slot, object) else {
        kprintln!(
            "FORGEFRAME: m4a handle pass refused receiver-slot={} reason=handle-table-full max={} ret=-11",
            receiver_slot,
            effective_handle_limit(receiver_slot)
        );
        return Err(E_NO_SPACE);
    };
    shm_objects()[object].refs += 1;
    Ok(new_handle)
}

fn drop_queue(queue: &mut MessageQueue, receiver_slot: usize) {
    while let Some(message) = queue.pop() {
        if message.flags & MSG_FLAG_PASS_HANDLE != 0 {
            let _ = close_handle_internal(receiver_slot, message.handle);
        }
    }
}

fn shm_create(slot: usize, pid: u64, size: u64) -> u64 {
    if size == 0 || size % 4096 != 0 {
        kprintln!(
            "FORGEFRAME: m4a shm create refused pid={} reason=bad-size size={} ret=-1",
            pid,
            size
        );
        return E_INVALID_ARGUMENT;
    }
    let pages = (size / 4096) as usize;
    if pages > MAX_SHM_OBJECT_PAGES {
        kprintln!(
            "FORGEFRAME: m4a shm create refused pid={} reason=too-large pages={} max={} ret=-12",
            pid,
            pages,
            MAX_SHM_OBJECT_PAGES
        );
        return E_TOO_LARGE;
    }
    let handle_limit = effective_handle_limit(slot);
    if handles()[slot][..handle_limit]
        .iter()
        .all(|entry| entry.kind != 0)
    {
        kprintln!(
            "FORGEFRAME: m4a shm create refused pid={} reason=handle-table-full max={} ret=-11",
            pid,
            handle_limit
        );
        return E_NO_SPACE;
    }
    let used_by_process = process_shm_pages(slot);
    if used_by_process.saturating_add(pages) > MAX_SHM_PAGES_PER_PROCESS {
        kprintln!(
            "FORGEFRAME: m4a shm create refused pid={} reason=process-quota pages={} used-pages={} max-pages-per-process={} max-bytes-per-process={} ret=-11",
            pid,
            pages,
            used_by_process,
            MAX_SHM_PAGES_PER_PROCESS,
            MAX_SHM_BYTES_PER_PROCESS
        );
        return E_NO_SPACE;
    }
    let Some(object) = alloc_shm_object(pages) else {
        let limit = total_limit();
        let used = *total_pages();
        let reason = if limit == 0 || used.saturating_add(pages) > limit {
            "system-shm-limit"
        } else {
            "no-space"
        };
        kprintln!(
            "FORGEFRAME: m4a shm create refused pid={} reason={} pages={} used-pages={} max-total-pages={} cap-pages={} ret=-11",
            pid,
            reason,
            pages,
            used,
            limit,
            MAX_SHM_TOTAL_CAP_PAGES
        );
        return E_NO_SPACE;
    };
    let Some(handle) = alloc_handle(slot, object) else {
        drop_object_ref(object);
        return E_NO_SPACE;
    };
    kprintln!(
        "FORGEFRAME: m4a shm create pid={} handle={} pages={} bytes={}",
        pid,
        handle,
        pages,
        size
    );
    handle
}

fn shm_map(
    slot: usize,
    pid: u64,
    root: u64,
    resources: &mut ProcessResources,
    handle: u64,
    flags: u64,
) -> u64 {
    if flags != 0 && flags != SHM_MAP_FLAG_READ_ONLY {
        kprintln!(
            "FORGEFRAME: m4a shm map refused pid={} handle={} flags={} reason=bad-flags ret=-1",
            pid,
            handle,
            flags
        );
        return E_INVALID_ARGUMENT;
    }
    let Some(object) = lookup_handle(slot, handle) else {
        kprintln!(
            "FORGEFRAME: m4a shm map refused pid={} handle={} reason=bad-handle ret=-1",
            pid,
            handle
        );
        return E_INVALID_ARGUMENT;
    };
    let read_only = flags == SHM_MAP_FLAG_READ_ONLY;
    if !read_only && shm_objects()[object].sealed {
        kprintln!(
            "FORGEFRAME: m4a shm map refused pid={} handle={} object={} reason=sealed ret=-3",
            pid,
            handle,
            object
        );
        return E_NOT_PERMITTED;
    }
    let mapping_limit = effective_mapping_limit(slot);
    let mut mapping_slot = mapping_limit;
    for candidate in 0..mapping_limit {
        if !mappings()[slot][candidate].used {
            mapping_slot = candidate;
            break;
        }
    }
    if mapping_slot == mapping_limit {
        kprintln!(
            "FORGEFRAME: m4a shm map refused pid={} handle={} reason=mapping-limit max={} ret=-11",
            pid,
            handle,
            mapping_limit
        );
        return E_NO_SPACE;
    }
    let Some(hhdm) = limine::hhdm_offset() else {
        return E_NO_SPACE;
    };
    let base = SHM_MAP_BASE + (mapping_slot as u64) * SHM_MAP_STRIDE;
    let pages = shm_objects()[object].pages as usize;
    for page in 0..pages {
        let phys = shm_objects()[object].frames[page];
        let virt = base + (page as u64) * 4096;
        if let Err(reason) = paging::map_user_page_runtime(
            root,
            hhdm,
            virt,
            phys,
            !read_only,
            true,
            paging::CacheMode::WriteBack,
            &mut resources.table_frames,
            &mut resources.table_frame_count,
        ) {
            for undo in 0..page {
                let _ = paging::unmap_user_page_runtime(
                    root,
                    hhdm,
                    base + (undo as u64) * 4096,
                );
            }
            kprintln!(
                "FORGEFRAME: m4a shm map refused pid={} handle={} reason={} ret=-11",
                pid,
                handle,
                reason
            );
            return E_NO_SPACE;
        }
    }
    shm_objects()[object].refs += 1;
    mappings()[slot][mapping_slot] = Mapping {
        used: true,
        object: object as u8,
        pages: pages as u16,
        base,
        read_only,
    };
    kprintln!(
        "FORGEFRAME: m4a shm map pid={} handle={} base=0x{:x} pages={} object={} perm={}",
        pid,
        handle,
        base,
        pages,
        object,
        if read_only { "ro" } else { "rw" }
    );
    base
}

fn shm_seal_ro(slot: usize, pid: u64, handle: u64) -> u64 {
    let Some(object) = lookup_handle(slot, handle) else {
        kprintln!(
            "FORGEFRAME: m4a shm seal refused pid={} handle={} reason=bad-handle ret=-1",
            pid,
            handle
        );
        return E_INVALID_ARGUMENT;
    };
    if shm_objects()[object].sealed {
        kprintln!(
            "FORGEFRAME: m4a shm seal pid={} handle={} object={} already=yes ret=0",
            pid,
            handle,
            object
        );
        return 0;
    }
    let mut writable = 0u32;
    let mut writable_holder = 0usize;
    for (holder, table) in mappings().iter().enumerate() {
        for mapping in table.iter() {
            if mapping.used && mapping.object as usize == object && !mapping.read_only {
                if writable == 0 {
                    writable_holder = holder;
                }
                writable += 1;
            }
        }
    }
    if writable > 0 {
        kprintln!(
            "FORGEFRAME: m4a shm seal refused pid={} handle={} object={} reason=writable-mapping count={} holder-slot={} ret=-3",
            pid,
            handle,
            object,
            writable,
            writable_holder
        );
        return E_NOT_PERMITTED;
    }
    shm_objects()[object].sealed = true;
    kprintln!(
        "FORGEFRAME: m4a shm seal pid={} handle={} object={} ret=0",
        pid,
        handle,
        object
    );
    0
}

fn shm_unmap(slot: usize, pid: u64, root: u64, address: u64) -> u64 {
    let mapping_limit = effective_mapping_limit(slot);
    let mut found = mapping_limit;
    for candidate in 0..mapping_limit {
        let mapping = mappings()[slot][candidate];
        if mapping.used && mapping.base == address {
            found = candidate;
            break;
        }
    }
    if found == mapping_limit {
        kprintln!(
            "FORGEFRAME: m4a shm unmap refused pid={} addr=0x{:x} reason=not-mapped ret=-1",
            pid,
            address
        );
        return E_INVALID_ARGUMENT;
    }
    let mapping = mappings()[slot][found];
    if let Some(hhdm) = limine::hhdm_offset() {
        for page in 0..mapping.pages as usize {
            let _ = paging::unmap_user_page_runtime(
                root,
                hhdm,
                mapping.base + (page as u64) * 4096,
            );
        }
    }
    mappings()[slot][found] = Mapping::EMPTY;
    drop_object_ref(mapping.object as usize);
    kprintln!(
        "FORGEFRAME: m4a shm unmap pid={} base=0x{:x} pages={}",
        pid,
        address,
        mapping.pages
    );
    0
}

fn handle_close(slot: usize, pid: u64, handle: u64) -> u64 {
    if close_handle_internal(slot, handle) {
        kprintln!("FORGEFRAME: m4a handle close pid={} handle={}", pid, handle);
        0
    } else {
        kprintln!(
            "FORGEFRAME: m4a handle close refused pid={} handle={} reason=bad-handle ret=-1",
            pid,
            handle
        );
        E_INVALID_ARGUMENT
    }
}

fn shm_size(slot: usize, pid: u64, handle: u64) -> u64 {
    let Some(object) = lookup_handle(slot, handle) else {
        kprintln!(
            "FORGEFRAME: m4a shm size refused pid={} handle={} reason=bad-handle ret=-1",
            pid,
            handle
        );
        return E_INVALID_ARGUMENT;
    };
    (shm_objects()[object].pages as u64) * 4096
}

fn fb_map(
    slot: usize,
    pid: u64,
    root: u64,
    resources: &mut ProcessResources,
    is_compositor: bool,
    pointer: u64,
    length: u64,
) -> u64 {
    let state = compositor();
    if !is_compositor || !state.assigned || !state.alive || state.pid != pid || state.slot != slot
    {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason=not-compositor ret=-3",
            pid
        );
        return E_NOT_PERMITTED;
    }
    let size = core::mem::size_of::<FbInfo>() as u64;
    if length < size {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason=short-buffer len={} need={} ret=-1",
            pid,
            length,
            size
        );
        return E_INVALID_ARGUMENT;
    }
    if let Err(reason) = process::validate_user_write(root, pointer, size) {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            pointer
        );
        return E_BAD_POINTER;
    }
    let Some(fb) = limine::framebuffer() else {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason=no-framebuffer ret=-5",
            pid
        );
        return E_NOT_FOUND;
    };
    let bpp = fb.bpp as u64;
    if fb.memory_model != 1
        || fb.width == 0
        || fb.height == 0
        || fb.pitch == 0
        || (bpp != 16 && bpp != 24 && bpp != 32)
        || fb.pitch < fb.width * (bpp / 8)
    {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason=unsupported-format ret=-5",
            pid
        );
        return E_NOT_FOUND;
    }
    let Some(bytes) = fb.pitch.checked_mul(fb.height) else {
        return E_TOO_LARGE;
    };
    let address = fb.address as usize as u64;
    if address == 0 || bytes == 0 {
        return E_NOT_FOUND;
    }
    // Limine reports the framebuffer as a virtual address (HHDM). Translate
    // it to the physical page frames that the compositor mapping must use.
    let Some(hhdm) = limine::hhdm_offset() else {
        return E_NO_SPACE;
    };
    let mapping = paging::probe(address, Some(hhdm));
    if !mapping.walked || !mapping.mapped {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason=framebuffer-unmapped ret=-5",
            pid
        );
        return E_NOT_FOUND;
    }
    let start_phys = mapping.physical & !0xfff;
    let offset = address & 0xfff;
    let Some(total) = offset.checked_add(bytes) else {
        return E_TOO_LARGE;
    };
    let pages = ((total + 4095) / 4096) as usize;
    if pages > MAX_FB_PAGES {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason=too-many-pages pages={} max={} ret=-12",
            pid,
            pages,
            MAX_FB_PAGES
        );
        return E_TOO_LARGE;
    }
    if !state.fb_mapped {
        let cache = crate::pat::framebuffer_cache_mode();
        for page in 0..pages {
            let phys = start_phys + (page as u64) * 4096;
            let virt = FB_MAP_BASE + (page as u64) * 4096;
            if let Err(reason) = paging::map_user_page_runtime(
                root,
                hhdm,
                virt,
                phys,
                true,
                true,
                cache,
                &mut resources.table_frames,
                &mut resources.table_frame_count,
            ) {
                for undo in 0..page {
                    let _ = paging::unmap_user_page_runtime(
                        root,
                        hhdm,
                        FB_MAP_BASE + (undo as u64) * 4096,
                    );
                }
                kprintln!(
                    "FORGEFRAME: m4a fb map refused pid={} reason={} ret=-11",
                    pid,
                    reason
                );
                return E_NO_SPACE;
            }
        }
        state.fb_mapped = true;
        state.fb_pages = pages;
        state.fb_offset = offset;
        state.fb_wc = cache == paging::CacheMode::WriteCombining;
        // Desktop keyboard input now goes to the compositor input ring.
        crate::input::set_desktop_mode(true);
        #[cfg(any(
            not(feature = "qemu-test-exit"),
            feature = "framebuffer-console"
        ))]
        crate::framebuffer::console_suspend_for_compositor();
        let walk = paging::probe_from(root, FB_MAP_BASE, Some(hhdm));
        let pat_index = if cache == paging::CacheMode::WriteCombining { 4 } else { 0 };
        kprintln!(
            "FORGEFRAME: m4a fb mapped pid={} base=0x{:x} pages={} cache={} pat={} pcd={} pwt={} walked={} nx=yes owner=compositor console=serial-only desktop-input=compositor",
            pid,
            FB_MAP_BASE + offset,
            pages,
            cache.name(),
            pat_index,
            yes_no(walk.pcd),
            yes_no(walk.pwt),
            yes_no(walk.walked && walk.mapped)
        );
    }
    let info = FbInfo {
        base: FB_MAP_BASE + offset,
        width: fb.width,
        height: fb.height,
        pitch: fb.pitch,
        bpp,
        red_size: fb.red_mask_size as u64,
        red_shift: fb.red_mask_shift as u64,
        green_size: fb.green_mask_size as u64,
        green_shift: fb.green_mask_shift as u64,
        blue_size: fb.blue_mask_size as u64,
        blue_shift: fb.blue_mask_shift as u64,
        // M4F: the reserved field carries the display scale percentage so
        // the compositor and toolkit chrome follow the boot selection.
        reserved: crate::display::scale_percent(),
    };
    // SAFETY: FbInfo is repr(C) with 12 plain u64 fields (96 bytes) and no
    // padding; the slice is valid for the duration of the copy.
    let bytes_slice = unsafe {
        core::slice::from_raw_parts(&info as *const FbInfo as *const u8, size as usize)
    };
    if let Err(reason) = process::copy_to_user_in_root(root, pointer, bytes_slice) {
        kprintln!(
            "FORGEFRAME: m4a fb map refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            pointer
        );
        return E_BAD_POINTER;
    }
    0
}

fn channel_open(slot: usize, pid: u64, is_compositor: bool) -> u64 {
    if is_compositor {
        kprintln!(
            "FORGEFRAME: m4a channel open refused pid={} reason=compositor-role ret=-3",
            pid
        );
        return E_NOT_PERMITTED;
    }
    if !compositor().alive {
        kprintln!(
            "FORGEFRAME: m4a channel open refused pid={} reason=no-compositor ret=-5",
            pid
        );
        return E_NOT_FOUND;
    }
    let existing = proc_channel()[slot];
    if existing >= 0 {
        let index = existing as usize;
        if index < MAX_CHANNELS && channels()[index].used && channels()[index].client_pid == pid {
            kprintln!(
                "FORGEFRAME: m4a channel open refused pid={} reason=already-open ret=-7",
                pid
            );
            return E_EXISTS;
        }
        proc_channel()[slot] = -1;
    }
    let mut free = MAX_CHANNELS;
    for (candidate, channel) in channels().iter().enumerate() {
        if !channel.used {
            free = candidate;
            break;
        }
    }
    if free == MAX_CHANNELS {
        kprintln!(
            "FORGEFRAME: m4a channel open refused pid={} reason=channel-table-full max={} ret=-11",
            pid,
            MAX_CHANNELS
        );
        return E_NO_SPACE;
    }
    channels()[free] = Channel {
        used: true,
        client_pid: pid,
        client_slot: slot,
        c2s: MessageQueue::EMPTY,
        s2c: MessageQueue::EMPTY,
        peer_gone_pending: false,
    };
    proc_channel()[slot] = free as i8;
    kprintln!(
        "FORGEFRAME: m4a channel open pid={} slot={}",
        pid,
        free
    );
    0
}

fn channel_send(
    frame: &SyscallFrame,
    slot: usize,
    pid: u64,
    is_compositor: bool,
) -> u64 {
    let mut raw = [0u8; MESSAGE_BYTES];
    if let Err(reason) = process::copy_from_user(&mut raw, frame.rsi) {
        kprintln!(
            "FORGEFRAME: m4a channel send refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid,
            reason,
            frame.rsi
        );
        return E_BAD_POINTER;
    }
    let mut message = Message::from_bytes(&raw);
    let peer_pid = frame.rdi;
    if is_compositor {
        let state = compositor();
        if !state.assigned || !state.alive || state.pid != pid || state.slot != slot {
            return E_NOT_PERMITTED;
        }
        let mut found = MAX_CHANNELS;
        for (candidate, channel) in channels().iter().enumerate() {
            if channel.used && channel.client_pid == peer_pid && !channel.peer_gone_pending {
                found = candidate;
                break;
            }
        }
        if found == MAX_CHANNELS {
            kprintln!(
                "FORGEFRAME: m4a channel send refused pid={} peer={} reason=peer-gone ret=-5",
                pid,
                peer_pid
            );
            return E_NOT_FOUND;
        }
        if channels()[found].s2c.len as usize >= CHANNEL_CAPACITY {
            // Input bursts are flow-controlled by the compositor: a full
            // client channel returns -4 so the compositor keeps the event in
            // its pending input queue instead of dropping a keystroke. Do not
            // log that normal backpressure as a refusal.
            if message.kind != MSG_INPUT {
                kprintln!(
                    "FORGEFRAME: m4a channel send refused pid={} peer={} reason=queue-full ret=-4",
                    pid,
                    peer_pid
                );
            }
            return E_QUEUE_FULL;
        }
        let receiver_slot = channels()[found].client_slot;
        if message.flags & MSG_FLAG_PASS_HANDLE != 0 {
            match translate_handle(slot, receiver_slot, message.handle) {
                Ok(handle) => message.handle = handle,
                Err(code) => {
                    kprintln!(
                        "FORGEFRAME: m4a channel send refused pid={} peer={} reason=handle-pass ret={}",
                        pid,
                        peer_pid,
                        code as i64
                    );
                    return code;
                }
            }
        } else {
            message.handle = 0;
        }
        message.sender_pid = pid;
        if !channels()[found].s2c.push(message) {
            return E_QUEUE_FULL;
        }
        crate::sched::wake_client_for_channel(receiver_slot);
        crate::sched::wake_compositor_for_channel();
        return 0;
    }
    if peer_pid != 0 {
        kprintln!(
            "FORGEFRAME: m4a channel send refused pid={} peer={} reason=bad-peer ret=-1",
            pid,
            peer_pid
        );
        return E_INVALID_ARGUMENT;
    }
    let state = compositor();
    if !state.alive {
        kprintln!(
            "FORGEFRAME: m4a channel send refused pid={} reason=no-compositor ret=-5",
            pid
        );
        return E_NOT_FOUND;
    }
    let index = proc_channel()[slot];
    if index < 0 {
        kprintln!(
            "FORGEFRAME: m4a channel send refused pid={} reason=no-channel ret=-3",
            pid
        );
        return E_NOT_PERMITTED;
    }
    let channel_index = index as usize;
    if channel_index >= MAX_CHANNELS
        || !channels()[channel_index].used
        || channels()[channel_index].client_pid != pid
    {
        return E_NOT_PERMITTED;
    }
    if channels()[channel_index].c2s.len as usize >= CHANNEL_CAPACITY {
        kprintln!(
            "FORGEFRAME: m4a channel send refused pid={} reason=queue-full ret=-4",
            pid
        );
        return E_QUEUE_FULL;
    }
    let receiver_slot = state.slot;
    if message.flags & MSG_FLAG_PASS_HANDLE != 0 {
        match translate_handle(slot, receiver_slot, message.handle) {
            Ok(handle) => message.handle = handle,
            Err(code) => {
                kprintln!(
                    "FORGEFRAME: m4a channel send refused pid={} reason=handle-pass ret={}",
                    pid,
                    code as i64
                );
                return code;
            }
        }
    } else {
        message.handle = 0;
    }
    message.sender_pid = pid;
    if !channels()[channel_index].c2s.push(message) {
        return E_QUEUE_FULL;
    }
    crate::sched::wake_compositor_for_channel();
    0
}

/// True when the calling client process has an open compositor channel and
/// the compositor is alive. Used by `SYS_WAIT_EVENT` for `msg_ptr != 0`.
pub fn wait_event_channel_valid(slot: usize, pid: u64) -> bool {
    if slot >= MAX_PROCESSES {
        return false;
    }
    let state = compositor();
    if !state.assigned || !state.alive {
        return false;
    }
    let index = proc_channel()[slot];
    if index < 0 {
        return false;
    }
    let channel_index = index as usize;
    channel_index < MAX_CHANNELS
        && channels()[channel_index].used
        && channels()[channel_index].client_pid == pid
}

/// Readiness and optional copy-out for the message part of `SYS_WAIT_EVENT`.
/// Returns Ok(true) when a compositor message is queued (and, for a nonzero
/// `msg_ptr`, has been copied out and consumed), Ok(false) when none is queued,
/// and Err(-3) when a destination was supplied without a live channel or
/// Err(-2) when the destination copy fails. With `msg_ptr == 0` a queued
/// message is reported ready without being consumed.
pub fn wait_event_message(slot: usize, pid: u64, root: u64, msg_ptr: u64) -> Result<bool, u64> {
    if !wait_event_channel_valid(slot, pid) {
        if msg_ptr == 0 {
            return Ok(false);
        }
        return Err(E_NOT_PERMITTED);
    }
    let index = proc_channel()[slot];
    if index < 0 || index as usize >= MAX_CHANNELS {
        return Ok(false);
    }
    let channel_index = index as usize;
    if channels()[channel_index].s2c.len == 0 {
        return Ok(false);
    }
    if msg_ptr == 0 {
        return Ok(true);
    }
    if let Err(reason) = process::validate_user_write(root, msg_ptr, MESSAGE_BYTES as u64) {
        kprintln!(
            "FORGEFRAME: m5p wait_event message refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid, reason, msg_ptr
        );
        return Err(E_BAD_POINTER);
    }
    let Some(message) = channels()[channel_index].s2c.pop() else {
        return Ok(false);
    };
    let bytes = message.to_bytes();
    if let Err(reason) = process::copy_to_user_in_root(root, msg_ptr, &bytes) {
        kprintln!(
            "FORGEFRAME: m5p wait_event message refused pid={} reason={} ptr=0x{:016x} ret=-2",
            pid, reason, msg_ptr
        );
        return Err(E_BAD_POINTER);
    }
    Ok(true)
}

/// Try to complete a blocked (or immediate) channel receive. Returns `None`
/// only when the caller must block: the compositor has no queued message or
/// peer-gone event, or a client has no message and the compositor is alive.
pub fn try_complete_recv(
    slot: usize,
    pid: u64,
    root: u64,
    is_compositor: bool,
    pointer: u64,
) -> Option<u64> {
    if is_compositor {
        let state = compositor();
        if !state.assigned || !state.alive || state.pid != pid || state.slot != slot {
            return Some(E_NOT_PERMITTED);
        }
        let mut found = MAX_CHANNELS;
        for (candidate, channel) in channels().iter().enumerate() {
            if channel.used && (channel.c2s.len > 0 || channel.peer_gone_pending) {
                found = candidate;
                break;
            }
        }
        if found == MAX_CHANNELS {
            return None;
        }
        if let Err(reason) = process::validate_user_write(root, pointer, MESSAGE_BYTES as u64) {
            kprintln!(
                "FORGEFRAME: m4a channel recv refused pid={} reason={} ptr=0x{:016x} ret=-2",
                pid,
                reason,
                pointer
            );
            return Some(E_BAD_POINTER);
        }
        let peer_gone = channels()[found].c2s.len == 0;
        let message = if !peer_gone {
            match channels()[found].c2s.pop() {
                Some(message) => message,
                None => return None,
            }
        } else {
            let client_pid = channels()[found].client_pid;
            Message {
                kind: MSG_PEER_GONE,
                flags: 0,
                sender_pid: client_pid,
                arg0: 0,
                arg1: 0,
                arg2: 0,
                arg3: 0,
                arg4: 0,
                handle: 0,
            }
        };
        let bytes = message.to_bytes();
        if let Err(reason) = process::copy_to_user_in_root(root, pointer, &bytes) {
            kprintln!(
                "FORGEFRAME: m4a channel recv refused pid={} reason={} ptr=0x{:016x} ret=-2",
                pid,
                reason,
                pointer
            );
            return Some(E_BAD_POINTER);
        }
        if peer_gone {
            channels()[found] = Channel::EMPTY;
        }
        return Some(0);
    }
    let index = proc_channel()[slot];
    if index < 0 {
        if !compositor().alive {
            return Some(E_NOT_FOUND);
        }
        return Some(E_NOT_PERMITTED);
    }
    let channel_index = index as usize;
    if channel_index >= MAX_CHANNELS
        || !channels()[channel_index].used
        || channels()[channel_index].client_pid != pid
    {
        if !compositor().alive {
            return Some(E_NOT_FOUND);
        }
        return Some(E_NOT_PERMITTED);
    }
    if channels()[channel_index].s2c.len > 0 {
        if let Err(reason) = process::validate_user_write(root, pointer, MESSAGE_BYTES as u64) {
            kprintln!(
                "FORGEFRAME: m4a channel recv refused pid={} reason={} ptr=0x{:016x} ret=-2",
                pid,
                reason,
                pointer
            );
            return Some(E_BAD_POINTER);
        }
        let Some(message) = channels()[channel_index].s2c.pop() else {
            return None;
        };
        let bytes = message.to_bytes();
        if let Err(reason) = process::copy_to_user_in_root(root, pointer, &bytes) {
            kprintln!(
                "FORGEFRAME: m4a channel recv refused pid={} reason={} ptr=0x{:016x} ret=-2",
                pid,
                reason,
                pointer
            );
            return Some(E_BAD_POINTER);
        }
        return Some(0);
    }
    if !compositor().alive {
        return Some(E_NOT_FOUND);
    }
    None
}

/// Called from `mark_zombie` for every exiting or faulting process. It only
/// updates bounded static state and never allocates or frees frames.
pub fn on_process_zombie(slot: usize, pid: u64) {
    let state = compositor();
    if state.assigned && state.pid == pid {
        state.alive = false;
        crate::input::set_desktop_mode(false);
        crate::input::clear();
        let comp_slot = state.slot;
        for index in 0..MAX_CHANNELS {
            if channels()[index].used {
                let client_slot = channels()[index].client_slot;
                drop_queue(&mut channels()[index].c2s, comp_slot);
                drop_queue(&mut channels()[index].s2c, client_slot);
                channels()[index].c2s.clear();
                channels()[index].s2c.clear();
                channels()[index].peer_gone_pending = false;
                crate::sched::wake_client_for_channel(client_slot);
            }
        }
        return;
    }
    let index = proc_channel()[slot];
    if index >= 0 {
        let channel_index = index as usize;
        if channel_index < MAX_CHANNELS
            && channels()[channel_index].used
            && channels()[channel_index].client_pid == pid
        {
            let comp_slot = state.slot;
            let client_slot = channels()[channel_index].client_slot;
            drop_queue(&mut channels()[channel_index].c2s, comp_slot);
            drop_queue(&mut channels()[channel_index].s2c, client_slot);
            channels()[channel_index].c2s.clear();
            channels()[channel_index].s2c.clear();
            channels()[channel_index].peer_gone_pending = true;
            crate::sched::wake_compositor_for_channel();
        }
        proc_channel()[slot] = -1;
    }
}

/// Release every M4A resource owned by a reaped process: unmap shared and
/// framebuffer pages from its root, close handles, and release its channel.
/// Runs in scheduler context outside interrupt context, before the process's
/// page-table frames are freed.
pub fn release_process(slot: usize, pid: u64, root: u64) {
    let hhdm = limine::hhdm_offset();
    for mapping_index in 0..MAPPING_TABLE_SLOTS {
        let mapping = mappings()[slot][mapping_index];
        if !mapping.used {
            continue;
        }
        if let Some(hhdm) = hhdm {
            for page in 0..mapping.pages as usize {
                let _ = paging::unmap_user_page_runtime(
                    root,
                    hhdm,
                    mapping.base + (page as u64) * 4096,
                );
            }
        }
        mappings()[slot][mapping_index] = Mapping::EMPTY;
        drop_object_ref(mapping.object as usize);
    }
    let state = compositor();
    if state.assigned && state.pid == pid && state.fb_mapped {
        if let Some(hhdm) = hhdm {
            for page in 0..state.fb_pages {
                let _ = paging::unmap_user_page_runtime(
                    root,
                    hhdm,
                    FB_MAP_BASE + (page as u64) * 4096,
                );
            }
        }
        state.fb_mapped = false;
        state.fb_pages = 0;
        state.fb_offset = 0;
        state.fb_wc = false;
    }
    for handle in 0..HANDLE_TABLE_SLOTS {
        if handles()[slot][handle].kind != 0 {
            let _ = close_handle_internal(slot, handle as u64);
        }
    }
    if state.assigned && state.pid == pid {
        let comp_slot = state.slot;
        for index in 0..MAX_CHANNELS {
            if channels()[index].used {
                let client_slot = channels()[index].client_slot;
                drop_queue(&mut channels()[index].c2s, comp_slot);
                drop_queue(&mut channels()[index].s2c, client_slot);
                channels()[index] = Channel::EMPTY;
            }
        }
        for entry in proc_channel().iter_mut() {
            *entry = -1;
        }
    } else {
        let index = proc_channel()[slot];
        if index >= 0 {
            let channel_index = index as usize;
            if channel_index < MAX_CHANNELS
                && channels()[channel_index].used
                && channels()[channel_index].client_pid == pid
            {
                if channels()[channel_index].peer_gone_pending && state.alive {
                    // Keep the channel record until the compositor receives
                    // the synthetic peer-gone message.
                } else {
                    let comp_slot = state.slot;
                    let client_slot = channels()[channel_index].client_slot;
                    drop_queue(&mut channels()[channel_index].c2s, comp_slot);
                    drop_queue(&mut channels()[channel_index].s2c, client_slot);
                    channels()[channel_index] = Channel::EMPTY;
                }
            }
            proc_channel()[slot] = -1;
        }
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// Outcome of one M4A syscall.
pub enum IpcOutcome {
    Done(u64),
    Block { ptr: u64 },
}

/// Dispatch one M4A syscall for the current process.
pub fn dispatch(
    number: u64,
    frame: &SyscallFrame,
    slot: usize,
    pid: u64,
    root: u64,
    resources: &mut ProcessResources,
    is_compositor: bool,
) -> IpcOutcome {
    let value = match number {
        process::SYS_SHM_CREATE => shm_create(slot, pid, frame.rdi),
        process::SYS_SHM_MAP => shm_map(slot, pid, root, resources, frame.rdi, frame.rsi),
        process::SYS_SHM_UNMAP => shm_unmap(slot, pid, root, frame.rdi),
        process::SYS_HANDLE_CLOSE => handle_close(slot, pid, frame.rdi),
        process::SYS_CHANNEL_OPEN => channel_open(slot, pid, is_compositor),
        process::SYS_CHANNEL_SEND => channel_send(frame, slot, pid, is_compositor),
        process::SYS_CHANNEL_RECV => {
            let pointer = frame.rdi;
            if let Err(reason) =
                process::validate_user_write(root, pointer, MESSAGE_BYTES as u64)
            {
                kprintln!(
                    "FORGEFRAME: m4a channel recv refused pid={} reason={} ptr=0x{:016x} ret=-2",
                    pid,
                    reason,
                    pointer
                );
                return IpcOutcome::Done(E_BAD_POINTER);
            }
            match try_complete_recv(slot, pid, root, is_compositor, pointer) {
                Some(result) => return IpcOutcome::Done(result),
                None => return IpcOutcome::Block { ptr: pointer },
            }
        }
        process::SYS_FB_MAP => {
            fb_map(slot, pid, root, resources, is_compositor, frame.rdi, frame.rsi)
        }
        process::SYS_SHM_SIZE => shm_size(slot, pid, frame.rdi),
        process::SYS_SHM_SEAL_RO => shm_seal_ro(slot, pid, frame.rdi),
        _ => E_INVALID_ARGUMENT,
    };
    IpcOutcome::Done(value)
}
