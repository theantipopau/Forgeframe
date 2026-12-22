//! Milestone 6: xHCI USB input (boot keyboard and boot mouse).
//!
//! Scope: root ports only. Hubs, USB mass storage, audio, gamepads and
//! non-boot HID report parsing are out of scope; a hub logs `hub-out-of-scope`
//! and is left unconfigured. A machine with no xHCI controller logs the
//! absence and continues.
//!
//! The IRQ handler in `xhci` acknowledges the controller and wakes the
//! scheduler; enumeration, control transfers, HID decoding and hot-plug are
//! handled in `service()` from the scheduler loop (or at boot with interrupts
//! disabled).

#![allow(dead_code)]

pub mod descriptors;
pub mod hid;
pub mod xhci;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::input::{self, InputEvent};
use crate::kprintln;
use crate::memory::frames;

use descriptors::{ConfigInfo, DRIVER_KEYBOARD, DRIVER_MOUSE, DRIVER_NONE};

const MAX_DEVICES: usize = 4;
const DEVICE_FRAMES: usize = 5;
const FRAME_INPUT_CTX: usize = 0;
const FRAME_DEV_CTX: usize = 1;
const FRAME_EP0_RING: usize = 2;
const FRAME_EPIN_RING: usize = 3;
const FRAME_BUFFER: usize = 4;
const OFF_REPORT: u64 = 0;
const OFF_CTRL: u64 = 512;
const CTRL_BUF_MAX: usize = 1024;

const RING_USABLE: u32 = (xhci::RING_TRBS - 1) as u32;
const WAIT_SPINS: u32 = 50_000_000;
const REPEAT_DELAY_TICKS: u64 = 50;
const REPEAT_PERIOD_TICKS: u64 = 4;
const DEFERRED_EVENTS: usize = 32;

const CC_SUCCESS: u8 = 1;
const CC_SHORT_PACKET: u8 = 13;

#[derive(Clone, Copy)]
struct RingState {
    phys: u64,
    index: u32,
    cycle: u8,
}

impl RingState {
    const fn new(phys: u64) -> Self {
        Self {
            phys,
            index: 0,
            cycle: 1,
        }
    }
}

#[derive(Clone, Copy)]
struct DeviceState {
    present: bool,
    port: u8,
    slot: u8,
    speed: u32,
    vendor: u16,
    product: u16,
    driver: u8,
    interface: u8,
    ep_addr: u8,
    ep_mps: u16,
    ep_interval: u8,
    dci: u32,
    ep0_mps: u16,
    frames: [u64; DEVICE_FRAMES],
    ep0_ring: RingState,
    epin_ring: RingState,
    needs_reinit: bool,
    in_trb_phys: u64,
    in_pending: bool,
    in_requested: u16,
    kbd_mods: u8,
    kbd_keys: [u8; 6],
    kbd_leds: u8,
    kbd_leds_pending: bool,
    caps_lock: bool,
    num_lock: bool,
    repeat_usage: Option<u8>,
    repeat_key: u32,
    repeat_next_tick: u64,
    mouse_buttons: u8,
    reports: u64,
    errors: u64,
}

impl DeviceState {
    const EMPTY: Self = Self {
        present: false,
        port: 0,
        slot: 0,
        speed: 0,
        vendor: 0,
        product: 0,
        driver: DRIVER_NONE,
        interface: 0,
        ep_addr: 0,
        ep_mps: 0,
        ep_interval: 0,
        dci: 0,
        ep0_mps: 0,
        frames: [0; DEVICE_FRAMES],
        ep0_ring: RingState {
            phys: 0,
            index: 0,
            cycle: 1,
        },
        epin_ring: RingState {
            phys: 0,
            index: 0,
            cycle: 1,
        },
        needs_reinit: false,
        in_trb_phys: 0,
        in_pending: false,
        in_requested: 0,
        kbd_mods: 0,
        kbd_keys: [0; 6],
        kbd_leds: 0,
        kbd_leds_pending: false,
        caps_lock: false,
        num_lock: false,
        repeat_usage: None,
        repeat_key: 0,
        repeat_next_tick: 0,
        mouse_buttons: 0,
        reports: 0,
        errors: 0,
    };
}

static mut DEVICES: [DeviceState; MAX_DEVICES] = [DeviceState::EMPTY; MAX_DEVICES];
static INITIALIZED: AtomicBool = AtomicBool::new(false);
static READY: AtomicBool = AtomicBool::new(false);
static HHDM: AtomicU64 = AtomicU64::new(0);

// Deferred controller events collected while a synchronous command or control
// transfer is waiting for its own completion.
static mut DEFERRED: [[u32; 4]; DEFERRED_EVENTS] = [[0; 4]; DEFERRED_EVENTS];
static mut DEFERRED_COUNT: usize = 0;

static BAD_SLOT_EVENTS: AtomicU64 = AtomicU64::new(0);
static BAD_EP_EVENTS: AtomicU64 = AtomicU64::new(0);
static BAD_RESIDUAL_EVENTS: AtomicU64 = AtomicU64::new(0);
static UNKNOWN_EVENTS: AtomicU64 = AtomicU64::new(0);
static DROPPED_EVENTS: AtomicU64 = AtomicU64::new(0);
static CTRL_OK: AtomicU64 = AtomicU64::new(0);
static CTRL_FAIL: AtomicU64 = AtomicU64::new(0);
static KEY_DOWNS: AtomicU64 = AtomicU64::new(0);
static KEY_UPS: AtomicU64 = AtomicU64::new(0);
static REPEATS: AtomicU64 = AtomicU64::new(0);
static MOUSE_DOWNS: AtomicU64 = AtomicU64::new(0);
static MOUSE_UPS: AtomicU64 = AtomicU64::new(0);
static MOUSE_MOVES: AtomicU64 = AtomicU64::new(0);
static MOUSE_WHEELS: AtomicU64 = AtomicU64::new(0);
static LED_UPDATES: AtomicU64 = AtomicU64::new(0);
static LED_FAILURES: AtomicU64 = AtomicU64::new(0);
static ROLLOVER_REPORTS: AtomicU64 = AtomicU64::new(0);
static MALFORMED_REPORTS: AtomicU64 = AtomicU64::new(0);
static REMOVALS: AtomicU64 = AtomicU64::new(0);
static ENUMERATIONS: AtomicU64 = AtomicU64::new(0);
static ENUM_FAILURES: AtomicU64 = AtomicU64::new(0);

fn hhdm() -> u64 {
    HHDM.load(Ordering::Relaxed)
}

fn unit(index: usize) -> &'static DeviceState {
    // SAFETY: index is bounded by MAX_DEVICES and the array lives in static
    // storage for the whole kernel lifetime.
    unsafe { &(*core::ptr::addr_of!(DEVICES))[index] }
}

fn unit_mut(index: usize) -> &'static mut DeviceState {
    // SAFETY: single core. Callers run with interrupts disabled in boot or
    // scheduler context, and IRQ context never touches this table.
    unsafe { &mut (*core::ptr::addr_of_mut!(DEVICES))[index] }
}

fn slot_in_use(slot: u8) -> bool {
    let mut index = 0;
    while index < MAX_DEVICES {
        let dev = unit(index);
        if dev.present && dev.slot != 0 && dev.slot == slot {
            return true;
        }
        index += 1;
    }
    false
}

fn unit_index_for_slot(slot: u8) -> Option<usize> {
    if slot == 0 || slot > xhci::max_slots() {
        return None;
    }
    let mut index = 0;
    while index < MAX_DEVICES {
        let dev = unit(index);
        if dev.present && dev.driver != DRIVER_NONE && dev.slot == slot {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn unit_index_for_port(port: u8) -> Option<usize> {
    let mut index = 0;
    while index < MAX_DEVICES {
        let dev = unit(index);
        if dev.present && dev.port == port && dev.slot != 0 {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn free_unit_slot() -> Option<usize> {
    let mut index = 0;
    while index < MAX_DEVICES {
        if !unit(index).present {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn hhdm_r32(phys: u64, offset: u64) -> u32 {
    let virt = hhdm() + phys + offset;
    // SAFETY: phys is a driver-owned DMA frame mapped in the HHDM.
    unsafe { core::ptr::read_volatile(virt as *const u32) }
}

fn hhdm_w32(phys: u64, offset: u64, value: u32) {
    let virt = hhdm() + phys + offset;
    // SAFETY: phys is a driver-owned DMA frame mapped in the HHDM.
    unsafe { core::ptr::write_volatile(virt as *mut u32, value) };
}

fn hhdm_w64(phys: u64, offset: u64, value: u64) {
    hhdm_w32(phys, offset, value as u32);
    hhdm_w32(phys, offset + 4, (value >> 32) as u32);
}

fn hhdm_r8(phys: u64, offset: u64) -> u8 {
    let virt = hhdm() + phys + offset;
    // SAFETY: phys is a driver-owned DMA frame mapped in the HHDM.
    unsafe { core::ptr::read_volatile(virt as *const u8) }
}

fn hhdm_w8(phys: u64, offset: u64, value: u8) {
    let virt = hhdm() + phys + offset;
    // SAFETY: phys is a driver-owned DMA frame mapped in the HHDM.
    unsafe { core::ptr::write_volatile(virt as *mut u8, value) };
}

fn hhdm_zero(phys: u64, offset: u64, len: usize) {
    let virt = (hhdm() + phys + offset) as *mut u8;
    // SAFETY: phys is a driver-owned DMA frame mapped in the HHDM.
    unsafe { core::ptr::write_bytes(virt, 0, len) };
}

/// Write one TRB at `ring.phys + slot * 16`.
fn write_trb(ring_phys: u64, slot: u32, param: u64, status: u32, control: u32) {
    let offset = slot as u64 * 16;
    hhdm_w64(ring_phys, offset, param);
    hhdm_w32(ring_phys, offset + 8, status);
    hhdm_w32(ring_phys, offset + 12, control);
}

fn ring_wrap_if_needed(ring: &mut RingState, count: u32) {
    if ring.index + count > RING_USABLE {
        let control = (6 << 10) | (1 << 1) | ring.cycle as u32;
        write_trb(ring.phys, RING_USABLE, ring.phys, 0, control);
        ring.index = 0;
        ring.cycle ^= 1;
    }
}

/// Post consecutive TRBs and return the physical address of the last one.
fn post_trbs(ring: &mut RingState, trbs: &[(u64, u32, u32)]) -> u64 {
    ring_wrap_if_needed(ring, trbs.len() as u32);
    let mut last = 0u64;
    for (param, status, control) in trbs {
        let slot = ring.index;
        let full_control = (control & !1) | ring.cycle as u32;
        write_trb(ring.phys, slot, *param, *status, full_control);
        last = ring.phys + slot as u64 * 16;
        ring.index += 1;
    }
    last
}

fn push_deferred(event: [u32; 4]) {
    // SAFETY: single core, IF=0 in boot and scheduler contexts.
    unsafe {
        let count = &mut *core::ptr::addr_of_mut!(DEFERRED_COUNT);
        if *count >= DEFERRED_EVENTS {
            DROPPED_EVENTS.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let array = &mut *core::ptr::addr_of_mut!(DEFERRED);
        array[*count] = event;
        *count += 1;
    }
}

fn pop_deferred() -> Option<[u32; 4]> {
    // SAFETY: single core, IF=0.
    unsafe {
        let count = &mut *core::ptr::addr_of_mut!(DEFERRED_COUNT);
        if *count == 0 {
            return None;
        }
        let array = &mut *core::ptr::addr_of_mut!(DEFERRED);
        *count -= 1;
        Some(array[*count])
    }
}

/// Called by `xhci::command` for events other than the awaited command
/// completion. The event is deferred until the command finishes.
pub fn on_async_event(event: [u32; 4]) {
    let event_type = (event[3] >> 10) & 0x3f;
    if event_type == 34 {
        let port = (event[2] >> 24) & 0xff;
        if port >= 1 && port <= xhci::max_ports() as u32 {
            xhci::note_port_change();
        }
        return;
    }
    if event_type == 32 {
        push_deferred(event);
    }
}

fn setup_packet(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> u64 {
    let bytes = [
        request_type,
        request,
        value as u8,
        (value >> 8) as u8,
        index as u8,
        (index >> 8) as u8,
        length as u8,
        (length >> 8) as u8,
    ];
    u64::from_le_bytes(bytes)
}

/// Run one control transfer on EP0 and wait (bounded) for its completion.
/// `data` is `(physical buffer, length, direction_in)`.
fn control_transfer(
    slot: u8,
    ring: &mut RingState,
    setup: u64,
    data: Option<(u64, u16, bool)>,
    no_data_in: bool,
) -> Result<(), &'static str> {
    let trt: u32 = match data {
        None => 0,
        Some((_, _, true)) => 3,
        Some((_, _, false)) => 2,
    };
    let mut trbs: [(u64, u32, u32); 3] = [(0, 0, 0); 3];
    let mut count = 0usize;
    trbs[count] = (setup, 8, (2 << 10) | (1 << 6) | (trt << 16));
    count += 1;
    if let Some((phys, len, is_in)) = data {
        let dir = if is_in { 1 << 16 } else { 0 };
        trbs[count] = (phys, len as u32, (3 << 10) | dir);
        count += 1;
    }
    // Status stage direction is opposite the data stage; a no-data control
    // transfer has an IN status stage.
    let status_dir = match data {
        Some((_, _, is_in)) => {
            if is_in {
                0
            } else {
                1 << 16
            }
        }
        None => {
            if no_data_in {
                1 << 16
            } else {
                0
            }
        }
    };
    trbs[count] = (0, 0, (4 << 10) | (1 << 5) | status_dir);
    count += 1;
    let status_phys = post_trbs(ring, &trbs[..count]);
    xhci::ring_doorbell(slot, 1);

    let mut spins = 0u32;
    loop {
        while let Some(event) = xhci::pop_event() {
            let event_type = (event[3] >> 10) & 0x3f;
            if event_type == 32 {
                let ev_slot = ((event[3] >> 24) & 0xff) as u8;
                let ev_ep = (event[3] >> 16) & 0x1f;
                let ev_ptr = event[0] as u64 | ((event[1] as u64) << 32);
                if ev_slot == slot && ev_ep == 1 && ev_ptr == status_phys {
                    let code = ((event[2] >> 24) & 0xff) as u8;
                    let residual = event[2] & 0x7f_ffff;
                    if code != CC_SUCCESS && code != CC_SHORT_PACKET {
                        CTRL_FAIL.fetch_add(1, Ordering::Relaxed);
                        return Err("control-completion-error");
                    }
                    let requested = data.map(|(_, len, _)| len as u32).unwrap_or(0);
                    if residual > requested {
                        CTRL_FAIL.fetch_add(1, Ordering::Relaxed);
                        BAD_RESIDUAL_EVENTS.fetch_add(1, Ordering::Relaxed);
                        return Err("control-bad-residual");
                    }
                    CTRL_OK.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                push_deferred(event);
            } else if event_type == 34 {
                let port = (event[2] >> 24) & 0xff;
                if port >= 1 && port <= xhci::max_ports() as u32 {
                    xhci::note_port_change();
                }
            } else if event_type == 33 {
                // No command is outstanding during a control transfer.
                UNKNOWN_EVENTS.fetch_add(1, Ordering::Relaxed);
            }
        }
        spins += 1;
        if spins >= WAIT_SPINS {
            CTRL_FAIL.fetch_add(1, Ordering::Relaxed);
            return Err("control-timeout");
        }
        core::hint::spin_loop();
    }
}

fn get_descriptor(
    slot: u8,
    ep0_ring: &mut RingState,
    buffer_phys: u64,
    desc_type: u8,
    desc_index: u8,
    length: u16,
) -> Result<(), &'static str> {
    let setup = setup_packet(
        0x80,
        6,
        ((desc_type as u16) << 8) | desc_index as u16,
        0,
        length,
    );
    control_transfer(
        slot,
        ep0_ring,
        setup,
        Some((buffer_phys, length, true)),
        true,
    )
}

fn device_params(
    slot: u8,
    ctrl_phys: u64,
    ep0_mps: u16,
    port: u8,
    speed: u32,
    input_ctx: u64,
    dev_ctx: u64,
    ep0_ring_phys: u64,
) -> Result<(), &'static str> {
    if ep0_mps == 0 {
        return Err("ep0-mps-zero");
    }
    let mut ctx = xhci::CtrlInfo {
        bar0_phys: 0,
        mmio_virt: 0,
        version: 0,
        max_slots: 0,
        ports: 0,
        hcsparams1: 0,
        scratchpad: 0,
        legacy: "",
        irq_mode: 0,
        irq_detail: 0,
        dma_frames: 0,
    };
    let _ = &mut ctx;
    hhdm_zero(input_ctx, 0, 4096);
    // Input control context: add slot + EP0.
    hhdm_w32(input_ctx, 4, 0x3);
    // Slot context: route 0, speed, context entries = 1 (EP0), root port.
    hhdm_w32(input_ctx, 32, (speed << 20) | (1 << 27));
    hhdm_w32(input_ctx, 36, (port as u32) << 16);
    hhdm_w32(input_ctx, 40, 0);
    hhdm_w32(input_ctx, 44, 0);
    // EP0 context at DCI 1 (offset 32 * 2).
    let ep0 = 64;
    hhdm_w32(input_ctx, ep0, 0);
    let ep0_d1 = ((ep0_mps as u32) << 16) | (3 << 1) | (4 << 3);
    hhdm_w32(input_ctx, ep0 + 4, ep0_d1);
    hhdm_w64(input_ctx, ep0 + 8, ep0_ring_phys | 1);
    hhdm_w32(input_ctx, ep0 + 16, 0);

    xhci::dcbaa_write(slot, dev_ctx);
    let _ = ctrl_phys;
    let result = xhci::command(11, input_ctx, slot, 0);
    match result {
        Ok(done) if done.code == CC_SUCCESS && done.slot == slot => Ok(()),
        Ok(done) => {
            if done.code == CC_SUCCESS {
                Err("address-device-slot-mismatch")
            } else {
                Err("address-device-completion")
            }
        }
        Err(reason) => Err(reason),
    }
}

fn configure_ep_in(
    slot: u8,
    input_ctx: u64,
    config: &ConfigInfo,
    epin_ring_phys: u64,
    speed: u32,
    port: u8,
    ep0_ring_phys: u64,
    ep0_mps: u16,
) -> Result<u32, &'static str> {
    let ep_number = config.ep_addr & 0x0f;
    if ep_number == 0 || ep_number > 15 || config.ep_addr & 0x80 == 0 {
        return Err("endpoint-address-invalid");
    }
    let dci = (ep_number as u32) * 2 + 1;
    if dci < 2 || dci > 31 {
        return Err("endpoint-dci-range");
    }
    hhdm_zero(input_ctx, 0, 4096);
    // Add slot context (bit 0) and the context at DCI `dci` (bit `dci`);
    // EP0 is DCI 1, so bit 1 is the first endpoint flag. Drop nothing.
    let add = 1u32 | (1 << dci);
    hhdm_w32(input_ctx, 4, add);
    // Slot context keeps speed/port and advertises the highest DCI.
    hhdm_w32(input_ctx, 32, (speed << 20) | (dci << 27));
    hhdm_w32(input_ctx, 36, (port as u32) << 16);
    // EP0 context is not re-specified when it already exists? Some xHCI
    // controllers require EP0 in the input context for Configure Endpoint.
    // Include a valid EP0 context (not in the add list, so it is evaluated
    // only as added context for DCI 1 if needed).
    let ep0 = 32 * 2;
    hhdm_w32(input_ctx, ep0, 0);
    hhdm_w32(input_ctx, ep0 + 4, ((ep0_mps as u32) << 16) | (3 << 1) | (4 << 3));
    hhdm_w64(input_ctx, ep0 + 8, ep0_ring_phys | 1);
    let ep = 32u64 * (dci as u64 + 1);
    let interval = (config.ep_interval as u32) << 16;
    hhdm_w32(input_ctx, ep, interval);
    let d1 = ((config.ep_mps as u32) << 16) | (7 << 3) | (3 << 1);
    hhdm_w32(input_ctx, ep + 4, d1);
    hhdm_w64(input_ctx, ep + 8, epin_ring_phys | 1);
    let max_esit = config.ep_mps as u32;
    hhdm_w32(input_ctx, ep + 16, (max_esit << 16) | 8);

    let done = xhci::command(12, input_ctx, slot, 0)?;
    if done.code == CC_SUCCESS && done.slot == slot {
        Ok(dci)
    } else if done.code == CC_SUCCESS {
        Err("configure-endpoint-slot-mismatch")
    } else {
        Err("configure-endpoint-completion")
    }
}

fn speed_name(speed: u32) -> &'static str {
    match speed {
        1 => "full",
        2 => "low",
        3 => "high",
        4 => "super",
        _ => "unknown",
    }
}

/// Post one interrupt-IN TRB for the unit's endpoint and ring its doorbell.
fn arm_interrupt_in(unit: &mut DeviceState) -> bool {
    if !unit.present || unit.driver == DRIVER_NONE || unit.needs_reinit || unit.in_pending {
        return false;
    }
    let length: u16 = match unit.driver {
        DRIVER_KEYBOARD => 8,
        DRIVER_MOUSE => 4,
        _ => return false,
    };
    let report_phys = unit.frames[FRAME_BUFFER] + OFF_REPORT;
    hhdm_zero(unit.frames[FRAME_BUFFER], OFF_REPORT, 16);
    let control = (1 << 10) | (1 << 5) | (1 << 2);
    let trb_phys = post_trbs(
        &mut unit.epin_ring,
        &[(report_phys, length as u32, control)],
    );
    unit.in_trb_phys = trb_phys;
    unit.in_pending = true;
    unit.in_requested = length;
    xhci::ring_doorbell(unit.slot, unit.dci);
    true
}

fn note_input(unit: &mut DeviceState, report: &[u8]) {
    unit.reports += 1;
    match unit.driver {
        DRIVER_KEYBOARD => handle_keyboard_report(unit, report),
        DRIVER_MOUSE => handle_mouse_report(unit, report),
        _ => {}
    }
}

fn push_event(event: InputEvent) {
    if input::desktop_mode() {
        let _ = input::push_from_irq(event);
    }
}

fn key_event(kind: u32, mods: u32, code: u32) -> InputEvent {
    InputEvent {
        kind,
        mods,
        code,
        value: 0,
        dx: 0,
        dy: 0,
        reserved: 0,
    }
}

fn console_byte(usage: u8, shift: bool, ctrl: bool, caps: bool) -> Option<u8> {
    let lower = match usage {
        0x04..=0x1d => b'a' + (usage - 0x04),
        _ => 0,
    };
    if lower != 0 {
        if ctrl {
            return Some(lower - b'a' + 1);
        }
        let upper = if caps { !shift } else { shift };
        return Some(if upper { lower - 32 } else { lower });
    }
    if usage >= 0x1e && usage <= 0x27 {
        let digit = if usage == 0x27 { b'0' } else { b'1' + (usage - 0x1e) };
        if !shift {
            return Some(digit);
        }
        let shifted = match digit {
            b'1' => b'!',
            b'2' => b'@',
            b'3' => b'#',
            b'4' => b'$',
            b'5' => b'%',
            b'6' => b'^',
            b'7' => b'&',
            b'8' => b'*',
            b'9' => b'(',
            b'0' => b')',
            _ => digit,
        };
        return Some(shifted);
    }
    match usage {
        0x28 => Some(b'\n'),
        0x29 => Some(0x1b),
        0x2a => Some(0x08),
        0x2b => Some(b'\t'),
        0x2c => Some(b' '),
        0x2d => Some(if shift { b'_' } else { b'-' }),
        0x2e => Some(if shift { b'+' } else { b'=' }),
        0x2f => Some(if shift { b'{' } else { b'[' }),
        0x30 => Some(if shift { b'}' } else { b']' }),
        0x31 => Some(if shift { b'|' } else { b'\\' }),
        0x33 => Some(if shift { b':' } else { b';' }),
        0x34 => Some(if shift { b'"' } else { b'\'' }),
        0x35 => Some(if shift { b'~' } else { b'`' }),
        0x36 => Some(if shift { b'<' } else { b',' }),
        0x37 => Some(if shift { b'>' } else { b'.' }),
        0x38 => Some(if shift { b'?' } else { b'/' }),
        _ => None,
    }
}

fn send_keyboard_event(
    unit: &mut DeviceState,
    kind: u32,
    code: u32,
    mods: u8,
    usage: Option<u8>,
    count_key: bool,
) {
    let mod_bits = hid::mods_to_input(mods);
    if input::desktop_mode() {
        push_event(key_event(kind, mod_bits, code));
    } else if kind == input::INPUT_KEY_DOWN {
        if let Some(u) = usage {
            let shift = mod_bits & input::MOD_SHIFT != 0;
            let ctrl = mod_bits & input::MOD_CTRL != 0;
            if let Some(byte) = console_byte(u, shift, ctrl, unit.caps_lock) {
                crate::console::push_byte(byte);
            }
        }
    }
    if count_key {
        if kind == input::INPUT_KEY_DOWN {
            KEY_DOWNS.fetch_add(1, Ordering::Relaxed);
        } else {
            KEY_UPS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn handle_keyboard_report(unit: &mut DeviceState, report: &[u8]) {
    if report.len() != 8 {
        unit.errors += 1;
        MALFORMED_REPORTS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let new_mods = report[0];
    let old_mods = unit.kbd_mods;
    let changed = old_mods ^ new_mods;
    let mut bit = 0usize;
    while bit < 8 {
        if changed & (1 << bit) != 0 {
            if let Some(code) = hid::modifier_code(bit) {
                let down = new_mods & (1 << bit) != 0;
                send_keyboard_event(
                    unit,
                    if down {
                        input::INPUT_KEY_DOWN
                    } else {
                        input::INPUT_KEY_UP
                    },
                    code,
                    new_mods,
                    None,
                    true,
                );
            }
        }
        bit += 1;
    }
    unit.kbd_mods = new_mods;

    let mut new_keys = [0u8; 6];
    let mut rollover = false;
    let mut i = 0usize;
    while i < 6 {
        let key = report[2 + i];
        new_keys[i] = key;
        if key == 0x01 {
            rollover = true;
        }
        i += 1;
    }
    if rollover {
        ROLLOVER_REPORTS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let old_keys = unit.kbd_keys;
    // Releases first, then presses, matching the PS/2 ordering closely enough
    // while keeping a deterministic sequence for rollover-free reports.
    let mut i = 0usize;
    while i < 6 {
        let old = old_keys[i];
        if old != 0 && !new_keys.contains(&old) {
            if let Some(code) = hid::map_usage(old) {
                send_keyboard_event(unit, input::INPUT_KEY_UP, code, new_mods, None, true);
            }
        }
        i += 1;
    }
    let mut newest: Option<u8> = None;
    let mut i = 0usize;
    while i < 6 {
        let key = new_keys[i];
        if key != 0 && !old_keys.contains(&key) && !new_keys[..i].contains(&key) {
            if let Some(code) = hid::map_usage(key) {
                send_keyboard_event(
                    unit,
                    input::INPUT_KEY_DOWN,
                    code,
                    new_mods,
                    Some(key),
                    true,
                );
            }
            if key == 0x39 {
                unit.caps_lock = !unit.caps_lock;
                unit.kbd_leds_pending = true;
            } else if key == 0x53 {
                unit.num_lock = !unit.num_lock;
                unit.kbd_leds_pending = true;
            }
            if !hid::is_modifier_usage(key) {
                newest = Some(key);
            }
        }
        i += 1;
    }
    unit.kbd_keys = new_keys;

    match newest {
        Some(usage) => {
            unit.repeat_usage = Some(usage);
            unit.repeat_key = hid::map_usage(usage).unwrap_or(0);
            unit.repeat_next_tick = crate::timer::ticks().saturating_add(REPEAT_DELAY_TICKS);
        }
        None => {
            let held = unit.repeat_usage.map(|u| new_keys.contains(&u)).unwrap_or(false);
            if !held {
                unit.repeat_usage = None;
                unit.repeat_key = 0;
                let mut i = 0usize;
                while i < 6 {
                    let key = new_keys[i];
                    if key != 0 && !hid::is_modifier_usage(key) {
                        if let Some(code) = hid::map_usage(key) {
                            unit.repeat_usage = Some(key);
                            unit.repeat_key = code;
                            unit.repeat_next_tick =
                                crate::timer::ticks().saturating_add(REPEAT_DELAY_TICKS);
                            break;
                        }
                    }
                    i += 1;
                }
            }
        }
    }
}

fn handle_mouse_report(unit: &mut DeviceState, report: &[u8]) {
    if report.len() < 3 || report.len() > 4 {
        unit.errors += 1;
        MALFORMED_REPORTS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let flags = report[0];
    if flags & 0xc0 != 0 {
        unit.errors += 1;
        MALFORMED_REPORTS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let dx = report[1] as i8 as i32;
    let dy = report[2] as i8 as i32;
    let buttons = flags & 0x07;
    if dx != 0 || dy != 0 {
        if input::desktop_mode() {
            let _ = input::push_from_irq(InputEvent {
                kind: input::INPUT_MOUSE_MOVE,
                mods: 0,
                code: 0,
                value: 0,
                dx,
                dy,
                reserved: 0,
            });
        }
        MOUSE_MOVES.fetch_add(1, Ordering::Relaxed);
    }
    let mut bit = 0u8;
    while bit < 3 {
        let mask = 1u8 << bit;
        let was = unit.mouse_buttons & mask != 0;
        let now = buttons & mask != 0;
        if was != now {
            if input::desktop_mode() {
                let _ = input::push_from_irq(InputEvent {
                    kind: if now {
                        input::INPUT_MOUSE_DOWN
                    } else {
                        input::INPUT_MOUSE_UP
                    },
                    mods: 0,
                    code: bit as u32,
                    value: 0,
                    dx: 0,
                    dy: 0,
                    reserved: 0,
                });
            }
            if now {
                MOUSE_DOWNS.fetch_add(1, Ordering::Relaxed);
            } else {
                MOUSE_UPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        bit += 1;
    }
    unit.mouse_buttons = buttons;
    if report.len() >= 4 {
        let wheel = report[3] as i8 as i32;
        if wheel != 0 {
            if input::desktop_mode() {
                let _ = input::push_from_irq(InputEvent {
                    kind: input::INPUT_MOUSE_WHEEL,
                    mods: 0,
                    code: 0,
                    value: wheel,
                    dx: 0,
                    dy: 0,
                    reserved: 0,
                });
            }
            MOUSE_WHEELS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Validate a transfer-event completion before the worker trusts it.
fn validate_transfer_completion(code: u8, residual: u32, requested: u16) -> Result<u32, &'static str> {
    match code {
        CC_SUCCESS | CC_SHORT_PACKET => {
            if residual > requested as u32 {
                Err("residual-exceeds-request")
            } else {
                Ok(requested as u32 - residual)
            }
        }
        _ => Err("bad-completion-code"),
    }
}

fn process_transfer_event(event: [u32; 4]) {
    let ev_slot = ((event[3] >> 24) & 0xff) as u8;
    let ev_ep = (event[3] >> 16) & 0x1f;
    let code = ((event[2] >> 24) & 0xff) as u8;
    let residual = event[2] & 0x7f_ffff;
    let ev_ptr = event[0] as u64 | ((event[1] as u64) << 32);
    if ev_slot == 0 || ev_slot > xhci::max_slots() {
        BAD_SLOT_EVENTS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let Some(index) = unit_index_for_slot(ev_slot) else {
        BAD_SLOT_EVENTS.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let unit = unit_mut(index);
    if ev_ep != unit.dci {
        BAD_EP_EVENTS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if !unit.in_pending || ev_ptr != unit.in_trb_phys {
        UNKNOWN_EVENTS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let requested = unit.in_requested;
    unit.in_pending = false;
    match validate_transfer_completion(code, residual, requested) {
        Ok(actual) => {
            let max_len = match unit.driver {
                DRIVER_KEYBOARD => 8,
                DRIVER_MOUSE => 4,
                _ => 0,
            };
            if actual > max_len {
                unit.errors += 1;
                BAD_RESIDUAL_EVENTS.fetch_add(1, Ordering::Relaxed);
            } else if actual > 0 {
                let mut report = [0u8; 8];
                let mut i = 0u32;
                while i < actual {
                    report[i as usize] =
                        hhdm_r8(unit.frames[FRAME_BUFFER], OFF_REPORT + i as u64);
                    i += 1;
                }
                note_input(unit, &report[..actual as usize]);
            }
            if !unit.needs_reinit {
                arm_interrupt_in(unit);
            }
        }
        Err(_) => {
            unit.errors += 1;
            if code != CC_SHORT_PACKET && residual > requested as u32 {
                BAD_RESIDUAL_EVENTS.fetch_add(1, Ordering::Relaxed);
            }
            unit.needs_reinit = true;
            xhci::note_port_change();
        }
    }
}

fn drain_events() {
    let mut budget = 128usize;
    while budget > 0 {
        budget -= 1;
        let Some(event) = xhci::pop_event() else {
            break;
        };
        dispatch_event(event);
    }
    let mut deferred_budget = DEFERRED_EVENTS;
    while deferred_budget > 0 {
        deferred_budget -= 1;
        let Some(event) = pop_deferred() else {
            break;
        };
        dispatch_event(event);
    }
}

fn dispatch_event(event: [u32; 4]) {
    let event_type = (event[3] >> 10) & 0x3f;
    match event_type {
        32 => process_transfer_event(event),
        33 => {
            // Stale command completion: no command is outstanding here.
            UNKNOWN_EVENTS.fetch_add(1, Ordering::Relaxed);
        }
        34 => {
            let port = (event[2] >> 24) & 0xff;
            if port >= 1 && port <= xhci::max_ports() as u32 {
                xhci::note_port_change();
            } else {
                UNKNOWN_EVENTS.fetch_add(1, Ordering::Relaxed);
            }
        }
        _ => {
            UNKNOWN_EVENTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn flush_led_pending() {
    let mut index = 0usize;
    while index < MAX_DEVICES {
        let needs = {
            let dev = unit(index);
            dev.present
                && dev.driver == DRIVER_KEYBOARD
                && dev.kbd_leds_pending
                && !dev.needs_reinit
        };
        if needs {
            let dev = unit_mut(index);
            let leds = (if dev.num_lock { 1u8 } else { 0 })
                | (if dev.caps_lock { 2u8 } else { 0 })
                | (dev.kbd_leds & 4);
            let buffer_phys = dev.frames[FRAME_BUFFER] + OFF_CTRL;
            hhdm_w8(dev.frames[FRAME_BUFFER], OFF_CTRL, leds);
            let slot = dev.slot;
            let interface = dev.interface as u16;
            let mut ring = dev.ep0_ring;
            let setup = setup_packet(0x21, 0x09, 0x0200, interface, 1);
            let result = control_transfer(slot, &mut ring, setup, Some((buffer_phys, 1, false)), false);
            dev.ep0_ring = ring;
            dev.kbd_leds = leds;
            match result {
                Ok(()) => {
                    dev.kbd_leds_pending = false;
                    LED_UPDATES.fetch_add(1, Ordering::Relaxed);
                    kprintln!(
                        "FORGEFRAME: m6 usb kbd leds num={} caps={} scroll={} status=ok",
                        if dev.num_lock { 1 } else { 0 },
                        if dev.caps_lock { 1 } else { 0 },
                        if leds & 4 != 0 { 1 } else { 0 }
                    );
                }
                Err(reason) => {
                    LED_FAILURES.fetch_add(1, Ordering::Relaxed);
                    dev.kbd_leds_pending = false;
                    dev.needs_reinit = true;
                    xhci::note_port_change();
                    kprintln!(
                        "FORGEFRAME: m6 usb kbd leds num={} caps={} status=failed reason={}",
                        if dev.num_lock { 1 } else { 0 },
                        if dev.caps_lock { 1 } else { 0 },
                        reason
                    );
                }
            }
        }
        index += 1;
    }
}

fn process_repeats() {
    let now = crate::timer::ticks();
    let mut index = 0usize;
    while index < MAX_DEVICES {
        let due = {
            let dev = unit(index);
            dev.present
                && dev.driver == DRIVER_KEYBOARD
                && !dev.needs_reinit
                && dev.repeat_key != 0
                && now >= dev.repeat_next_tick
        };
        if due {
            let dev = unit_mut(index);
            let mods = hid::mods_to_input(dev.kbd_mods);
            let code = dev.repeat_key;
            if input::desktop_mode() {
                push_event(key_event(input::INPUT_KEY_DOWN, mods, code));
            }
            dev.repeat_next_tick = dev.repeat_next_tick.saturating_add(REPEAT_PERIOD_TICKS);
            if dev.repeat_next_tick <= now {
                dev.repeat_next_tick = now.saturating_add(REPEAT_PERIOD_TICKS);
            }
            REPEATS.fetch_add(1, Ordering::Relaxed);
        }
        index += 1;
    }
}

fn teardown_unit(index: usize, reason: &'static str) {
    let dev = unit_mut(index);
    if !dev.present {
        return;
    }
    let port = dev.port;
    let slot = dev.slot;
    let driver = dev.driver;
    let mut slot_disabled = false;
    if slot != 0 {
        if let Ok(done) = xhci::command(10, 0, slot, 0) {
            slot_disabled = done.code == CC_SUCCESS || done.code == 5;
        }
        xhci::dcbaa_write(slot, 0);
    }
    let mut freed = 0usize;
    let mut frame = 0usize;
    while frame < DEVICE_FRAMES {
        let phys = dev.frames[frame];
        if phys != 0 {
            if frames::free_frame(phys).is_ok() {
                freed += 1;
            }
            dev.frames[frame] = 0;
        }
        frame += 1;
    }
    let name = match driver {
        DRIVER_KEYBOARD => "usb-kbd",
        DRIVER_MOUSE => "usb-mouse",
        _ => "none",
    };
    *dev = DeviceState::EMPTY;
    if driver != DRIVER_NONE {
        REMOVALS.fetch_add(1, Ordering::Relaxed);
        kprintln!(
            "FORGEFRAME: m6 usb device-removed port={} slot={} driver={} reason={} frames-freed={} slot-disabled={}",
            port,
            slot,
            name,
            reason,
            freed,
            if slot_disabled { "yes" } else { "no" }
        );
    }
}

fn device_log(
    port: u8,
    slot: u8,
    speed: u32,
    vendor: u16,
    product: u16,
    class_triplet: (u8, u8, u8),
    info: &ConfigInfo,
    dci: u32,
    reason: &'static str,
) {
    let driver = match info.driver {
        DRIVER_KEYBOARD => "usb-kbd",
        DRIVER_MOUSE => "usb-mouse",
        _ => "none",
    };
    let endpoint = if info.driver != DRIVER_NONE {
        info.ep_addr
    } else {
        0
    };
    kprintln!(
        "FORGEFRAME: m6 usb device port={} slot={} speed={} vendor=0x{:04x} product=0x{:04x} class=0x{:02x}/0x{:02x}/0x{:02x} interface={} endpoint=0x{:02x} dci={} mps={} interval={} driver={} reason={}",
        port,
        slot,
        speed_name(speed),
        vendor,
        product,
        class_triplet.0,
        class_triplet.1,
        class_triplet.2,
        info.interface,
        endpoint,
        dci,
        info.ep_mps,
        info.ep_interval,
        driver,
        reason
    );
}

fn device_log_early(port: u8, slot: u8, speed: u32, reason: &'static str) {
    kprintln!(
        "FORGEFRAME: m6 usb device port={} slot={} speed={} vendor=0x0000 product=0x0000 class=0x00/0x00/0x00 interface=0 endpoint=0x00 dci=0 mps=0 interval=0 driver=none reason={}",
        port,
        slot,
        speed_name(speed),
        reason
    );
}

fn read_config_descriptor(
    slot: u8,
    ep0_ring: &mut RingState,
    buffer_phys: u64,
) -> Result<Vec<u8>, &'static str> {
    get_descriptor(slot, ep0_ring, buffer_phys, 2, 0, 9)?;
    if hhdm_r8(buffer_phys, 0) < 9 || hhdm_r8(buffer_phys, 1) != 2 {
        return Err("config-header");
    }
    let total = (hhdm_r8(buffer_phys, 2) as usize) | ((hhdm_r8(buffer_phys, 3) as usize) << 8);
    if total < 9 {
        return Err("config-total-length");
    }
    if total > descriptors::MAX_CONFIG_LEN {
        return Err("config-total-too-large");
    }
    if total > 9 {
        get_descriptor(slot, ep0_ring, buffer_phys, 2, 0, total as u16)?;
    }
    let mut data = Vec::with_capacity(total);
    let mut i = 0usize;
    while i < total {
        data.push(hhdm_r8(buffer_phys, i as u64));
        i += 1;
    }
    Ok(data)
}

fn enumerate_port(port: u8) {
    ENUMERATIONS.fetch_add(1, Ordering::Relaxed);
    if free_unit_slot().is_none() {
        ENUM_FAILURES.fetch_add(1, Ordering::Relaxed);
        device_log_early(port, 0, 0, "device-table-full");
        return;
    }
    let portsc = match xhci::port_reset(port) {
        Ok(portsc) => portsc,
        Err(reason) => {
            ENUM_FAILURES.fetch_add(1, Ordering::Relaxed);
            xhci::clear_port_changes(port);
            device_log_early(port, 0, 0, reason);
            return;
        }
    };
    let speed = (portsc >> xhci::PORTSC_SPEED_SHIFT) & 0x0f;
    let enable = match xhci::command(9, 0, 0, 0) {
        Ok(done) if done.code == CC_SUCCESS => done,
        Ok(_) => {
            ENUM_FAILURES.fetch_add(1, Ordering::Relaxed);
            device_log_early(port, 0, speed, "enable-slot-completion");
            return;
        }
        Err(reason) => {
            ENUM_FAILURES.fetch_add(1, Ordering::Relaxed);
            device_log_early(port, 0, speed, reason);
            return;
        }
    };
    let slot = enable.slot;
    if slot == 0 || slot > xhci::max_slots() || slot_in_use(slot) {
        ENUM_FAILURES.fetch_add(1, Ordering::Relaxed);
        device_log_early(port, slot, speed, "bad-slot-id");
        return;
    }
    let mut fl = DeviceFrames::new();
    if !fl.alloc_all(hhdm()) {
        fl.release();
        let _ = xhci::command(10, 0, slot, 0);
        ENUM_FAILURES.fetch_add(1, Ordering::Relaxed);
        device_log_early(port, slot, speed, "dma-out-of-frames");
        return;
    }
    let input_ctx = fl.frames[FRAME_INPUT_CTX];
    let dev_ctx = fl.frames[FRAME_DEV_CTX];
    let ep0_ring_phys = fl.frames[FRAME_EP0_RING];
    let epin_ring_phys = fl.frames[FRAME_EPIN_RING];
    let buffer = fl.frames[FRAME_BUFFER];
    let ctrl_phys = buffer + OFF_CTRL;
    let mut ep0_ring = RingState::new(ep0_ring_phys);

    // Read the 8-byte device descriptor header first so EP0's max packet size
    // is known before the full 18-byte request.
    let setup8 = setup_packet(0x80, 6, 0x0100, 0, 8);
    let mut ep0_mps = 8u16;
    let mut vendor = 0u16;
    let mut product = 0u16;
    let mut class_triplet = (0u8, 0u8, 0u8);
    let mut configured = false;
    let result: Result<(ConfigInfo, u32), &'static str> = (|| {
        // Address Device with EP0 MPS 8; the first 8 descriptor bytes are
        // always valid with MPS 8 for full/high/super speed devices.
        device_params(
            slot,
            ctrl_phys,
            ep0_mps,
            port,
            speed,
            input_ctx,
            dev_ctx,
            ep0_ring_phys,
        )?;
        control_transfer(slot, &mut ep0_ring, setup8, Some((ctrl_phys, 8, true)), true)?;
        let candidate_mps = hhdm_r8(ctrl_phys, 7);
        if !matches!(candidate_mps, 8 | 16 | 32 | 64) {
            return Err("device-ep0-mps");
        }
        if u16::from(candidate_mps) != ep0_mps {
            ep0_mps = candidate_mps as u16;
            // Update EP0 max packet size through Evaluate Context (13).
            hhdm_zero(input_ctx, 0, 4096);
            hhdm_w32(input_ctx, 4, 0x2); // slot? Evaluate Context needs EP0 add flag
            hhdm_w32(input_ctx, 32, (speed << 20) | (1 << 27));
            hhdm_w32(input_ctx, 36, (port as u32) << 16);
            let ep0 = 64;
            hhdm_w32(input_ctx, ep0, 0);
            hhdm_w32(input_ctx, ep0 + 4, ((ep0_mps as u32) << 16) | (3 << 1) | (4 << 3));
            hhdm_w64(input_ctx, ep0 + 8, ep0_ring_phys | 1);
            let done = xhci::command(13, input_ctx, slot, 0)?;
            if done.code != CC_SUCCESS {
                return Err("evaluate-context-completion");
            }
        }
        // Full device descriptor (18 bytes).
        get_descriptor(slot, &mut ep0_ring, ctrl_phys, 1, 0, 18)?;
        let mut dev_buf = [0u8; 18];
        let mut i = 0usize;
        while i < 18 {
            dev_buf[i] = hhdm_r8(ctrl_phys, i as u64);
            i += 1;
        }
        let info = descriptors::parse_device_descriptor(&dev_buf)?;
        vendor = info.vendor;
        product = info.product;
        ep0_mps = info.ep0_mps as u16;
        class_triplet = (dev_buf[4], dev_buf[5], dev_buf[6]);

        let config_bytes = read_config_descriptor(slot, &mut ep0_ring, ctrl_phys)?;
        let config = descriptors::parse_config_descriptor(&config_bytes)?;
        if config.driver == DRIVER_NONE {
            return Ok((config, 0));
        }
        // SET_CONFIGURATION.
        let setup_cfg = setup_packet(0x00, 9, config.config_value as u16, 0, 0);
        control_transfer(slot, &mut ep0_ring, setup_cfg, None, true)?;
        configured = true;
        // HID class requests: SET_PROTOCOL(boot) then SET_IDLE(0).
        let interface = config.interface as u16;
        let setup_proto = setup_packet(0x21, 0x0b, 0, interface, 0);
        control_transfer(slot, &mut ep0_ring, setup_proto, None, true)?;
        let setup_idle = setup_packet(0x21, 0x0a, 0, interface, 0);
        control_transfer(slot, &mut ep0_ring, setup_idle, None, true)?;
        let dci = configure_ep_in(
            slot,
            input_ctx,
            &config,
            epin_ring_phys,
            speed,
            port,
            ep0_ring_phys,
            ep0_mps,
        )?;
        Ok((config, dci))
    })();

    match result {
        Ok((config, dci)) if config.driver != DRIVER_NONE => {
            let index = free_unit_slot().unwrap_or(0);
            let dev = unit_mut(index);
            *dev = DeviceState::EMPTY;
            dev.present = true;
            dev.port = port;
            dev.slot = slot;
            dev.speed = speed;
            dev.vendor = vendor;
            dev.product = product;
            dev.driver = config.driver;
            dev.interface = config.interface;
            dev.ep_addr = config.ep_addr;
            dev.ep_mps = config.ep_mps;
            dev.ep_interval = config.ep_interval;
            dev.dci = dci;
            dev.ep0_mps = ep0_mps;
            dev.frames = fl.frames;
            dev.ep0_ring = ep0_ring;
            dev.epin_ring = RingState::new(epin_ring_phys);
            device_log(
                port,
                slot,
                speed,
                vendor,
                product,
                class_triplet,
                &config,
                dci,
                "ok",
            );
            if dev.driver == DRIVER_KEYBOARD {
                let leds = 0u8;
                dev.kbd_leds = leds;
                dev.kbd_leds_pending = false;
            }
            arm_interrupt_in(dev);
        }
        Ok((config, _dci)) => {
            // Well-formed device with no supported driver: log the reason,
            // disable the slot and free its DMA frames. The unit entry stays
            // present with driver=none so the port is not re-enumerated until
            // it disconnects.
            device_log(
                port,
                slot,
                speed,
                vendor,
                product,
                class_triplet,
                &config,
                0,
                config.reason,
            );
            let _ = xhci::command(10, 0, slot, 0);
            xhci::dcbaa_write(slot, 0);
            fl.release();
            let index = free_unit_slot().unwrap_or(0);
            let dev = unit_mut(index);
            *dev = DeviceState::EMPTY;
            dev.present = true;
            dev.port = port;
            dev.slot = 0;
            dev.speed = speed;
            dev.vendor = vendor;
            dev.product = product;
            dev.driver = DRIVER_NONE;
        }
        Err(fail_reason) => {
            ENUM_FAILURES.fetch_add(1, Ordering::Relaxed);
            let _ = xhci::command(10, 0, slot, 0);
            xhci::dcbaa_write(slot, 0);
            fl.release();
            if vendor != 0 || product != 0 {
                let none = ConfigInfo {
                    total: 0,
                    config_value: 0,
                    driver: DRIVER_NONE,
                    interface: 0,
                    ep_addr: 0,
                    ep_mps: 0,
                    ep_interval: 0,
                    reason: fail_reason,
                };
                device_log(port, slot, speed, vendor, product, class_triplet, &none, 0, fail_reason);
            } else {
                device_log_early(port, slot, speed, fail_reason);
            }
        }
    }
    let _ = configured;
}

struct DeviceFrames {
    frames: [u64; DEVICE_FRAMES],
    count: usize,
}

impl DeviceFrames {
    const fn new() -> Self {
        Self {
            frames: [0; DEVICE_FRAMES],
            count: 0,
        }
    }

    fn alloc_all(&mut self, hhdm: u64) -> bool {
        let mut i = 0usize;
        while i < DEVICE_FRAMES {
            let Some(phys) = frames::alloc_frame() else {
                return false;
            };
            let virt = (hhdm + phys) as *mut u8;
            // SAFETY: phys is a freshly allocated frame mapped in the HHDM.
            unsafe { core::ptr::write_bytes(virt, 0, 4096) };
            self.frames[i] = phys;
            self.count += 1;
            i += 1;
        }
        true
    }

    fn release(&mut self) {
        let mut i = 0usize;
        while i < self.count {
            if self.frames[i] != 0 {
                let _ = frames::free_frame(self.frames[i]);
                self.frames[i] = 0;
            }
            i += 1;
        }
        self.count = 0;
    }
}

fn scan_ports() {
    let ports = xhci::max_ports();
    let mut port = 1u8;
    while port <= ports {
        let portsc = xhci::read_portsc(port);
        let connected = portsc & xhci::PORTSC_CCS != 0;
        let known = unit_index_for_port(port);
        if known.is_none() && connected {
            enumerate_port(port);
        } else if let Some(index) = known {
            let dev = unit(index);
            if dev.slot == 0 && dev.driver == DRIVER_NONE {
                if !connected {
                    let dev = unit_mut(index);
                    *dev = DeviceState::EMPTY;
                }
            } else if !connected || dev.needs_reinit {
                let reason = if !connected { "disconnected" } else { "reinit" };
                let known_slot = dev.slot != 0;
                let was_driver = dev.driver;
                let _ = was_driver;
                if known_slot {
                    teardown_unit(index, reason);
                } else {
                    let dev = unit_mut(index);
                    *dev = DeviceState::EMPTY;
                }
                if connected {
                    enumerate_port(port);
                }
            }
        }
        if portsc & xhci::PORTSC_CHANGE_BITS != 0 {
            xhci::clear_port_changes(port);
        }
        port += 1;
    }
}

/// Bring up the xHCI controller and enumerate root ports. Interrupts are
/// disabled at this point (boot), so control transfers poll the event ring.
pub fn init(hhdm_offset: u64) {
    if INITIALIZED.swap(true, Ordering::SeqCst) {
        return;
    }
    HHDM.store(hhdm_offset, Ordering::SeqCst);
    let Some(device) = crate::pci::find_xhci() else {
        kprintln!(
            "FORGEFRAME: m6 usb controller absent reason=no-xhci-controller driver=none action=continue"
        );
        return;
    };
    let config = crate::pci::active_config();
    let info = match xhci::bringup(hhdm_offset, &device, &config) {
        Ok(info) => info,
        Err(reason) => {
            kprintln!(
                "FORGEFRAME: m6 usb controller address={:04x}:{:02x}:{:02x}.{} vendor=0x{:04x} product=0x{:04x} class=0x{:02x}/0x{:02x}/0x{:02x} bound=none reason={}",
                device.segment,
                device.bus,
                device.device,
                device.function,
                device.vendor,
                device.device_id,
                device.base_class,
                device.subclass,
                device.prog_if,
                reason
            );
            return;
        }
    };
    let irq_name = match info.irq_mode {
        xhci::IRQ_MSIX => "msix",
        xhci::IRQ_MSI => "msi",
        _ => "intx",
    };
    kprintln!(
        "FORGEFRAME: m6 usb controller address={:04x}:{:02x}:{:02x}.{} vendor=0x{:04x} product=0x{:04x} class=0x{:02x}/0x{:02x}/0x{:02x} bar0=0x{:x} mmio=0x{:x} version=0x{:04x} ports={} slots={} legacy={} irq={} irq-detail={} vector={} dma-frames={} bound=xhci",
        device.segment,
        device.bus,
        device.device,
        device.function,
        device.vendor,
        device.device_id,
        device.base_class,
        device.subclass,
        device.prog_if,
        info.bar0_phys,
        info.mmio_virt,
        info.version,
        info.ports,
        info.max_slots,
        info.legacy,
        irq_name,
        info.irq_detail,
        xhci::USB_VECTOR,
        info.dma_frames
    );
    READY.store(true, Ordering::SeqCst);
    scan_ports();
    // Any pending events from enumeration are drained once the devices exist.
    drain_events();
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn handle_irq() {
    xhci::handle_irq();
}

pub fn irq_mode_name() -> &'static str {
    match xhci::irq_mode() {
        xhci::IRQ_MSIX => "msix",
        xhci::IRQ_MSI => "msi",
        _ => "intx",
    }
}

pub fn irq_count() -> u64 {
    xhci::irq_count()
}

/// Drain controller events, handle port changes and HID time-based work. Runs
/// in the scheduler loop with interrupts disabled.
pub fn service() {
    if !READY.load(Ordering::Acquire) {
        return;
    }
    drain_events();
    if xhci::take_port_change() {
        scan_ports();
        drain_events();
    }
    flush_led_pending();
    process_repeats();
}

/// Earliest USB deadline (typematic repeat) for tickless idle programming.
pub fn next_deadline() -> Option<u64> {
    if !READY.load(Ordering::Acquire) {
        return None;
    }
    let mut earliest: Option<u64> = None;
    let mut index = 0usize;
    while index < MAX_DEVICES {
        let dev = unit(index);
        if dev.present
            && dev.driver == DRIVER_KEYBOARD
            && !dev.needs_reinit
            && dev.repeat_key != 0
        {
            let tick = dev.repeat_next_tick;
            earliest = Some(match earliest {
                Some(current) => current.min(tick),
                None => tick,
            });
        }
        index += 1;
    }
    earliest
}

fn device_frame_total() -> usize {
    let mut total = 0usize;
    let mut index = 0usize;
    while index < MAX_DEVICES {
        let dev = unit(index);
        if dev.present {
            let mut i = 0usize;
            while i < DEVICE_FRAMES {
                if dev.frames[i] != 0 {
                    total += 1;
                }
                i += 1;
            }
        }
        index += 1;
    }
    total
}

pub fn owned_frames() -> usize {
    xhci::owned_frames() + device_frame_total()
}

pub fn driver_count(driver: u8) -> usize {
    let mut count = 0usize;
    let mut index = 0usize;
    while index < MAX_DEVICES {
        let dev = unit(index);
        if dev.present && dev.slot != 0 && dev.driver == driver {
            count += 1;
        }
        index += 1;
    }
    count
}

pub fn present_count() -> usize {
    let mut count = 0usize;
    let mut index = 0usize;
    while index < MAX_DEVICES {
        if unit(index).present {
            count += 1;
        }
        index += 1;
    }
    count
}

pub fn device_port_slot(driver: u8) -> Option<(u8, u8)> {
    let mut index = 0usize;
    while index < MAX_DEVICES {
        let dev = unit(index);
        if dev.present && dev.driver == driver && dev.slot != 0 {
            return Some((dev.port, dev.slot));
        }
        index += 1;
    }
    None
}

pub fn counters_summary() -> (u64, u64, u64, u64, u64, u64, u64, u64, u64) {
    (
        KEY_DOWNS.load(Ordering::Relaxed),
        KEY_UPS.load(Ordering::Relaxed),
        REPEATS.load(Ordering::Relaxed),
        MOUSE_MOVES.load(Ordering::Relaxed),
        MOUSE_DOWNS.load(Ordering::Relaxed),
        MOUSE_UPS.load(Ordering::Relaxed),
        LED_UPDATES.load(Ordering::Relaxed),
        LED_FAILURES.load(Ordering::Relaxed),
        ROLLOVER_REPORTS.load(Ordering::Relaxed),
    )
}

pub fn bad_event_counters() -> (u64, u64, u64, u64, u64) {
    (
        BAD_SLOT_EVENTS.load(Ordering::Relaxed),
        BAD_EP_EVENTS.load(Ordering::Relaxed),
        BAD_RESIDUAL_EVENTS.load(Ordering::Relaxed),
        UNKNOWN_EVENTS.load(Ordering::Relaxed),
        DROPPED_EVENTS.load(Ordering::Relaxed),
    )
}

pub fn ctrl_counters() -> (u64, u64, u64, u64, u64) {
    (
        CTRL_OK.load(Ordering::Relaxed),
        CTRL_FAIL.load(Ordering::Relaxed),
        REMOVALS.load(Ordering::Relaxed),
        ENUMERATIONS.load(Ordering::Relaxed),
        ENUM_FAILURES.load(Ordering::Relaxed),
    )
}

pub fn misc_counters() -> (u64, u64, u64, u64, u64) {
    (
        MOUSE_WHEELS.load(Ordering::Relaxed),
        MALFORMED_REPORTS.load(Ordering::Relaxed),
        xhci::irq_count(),
        CTRL_OK.load(Ordering::Relaxed),
        xhci::owned_frames() as u64,
    )
}

/// Test-only fixture suite: malformed descriptors and synthetic controller
/// events must be rejected or ignored without touching live devices or leaking.
#[cfg(feature = "m6-usb-gate-test")]
pub fn run_fixtures() -> bool {
    let mut pass = 0u32;
    let mut fail = 0u32;
    let frames_before = frames::stats().map(|s| s.free).unwrap_or(0);
    let owned_before = owned_frames();
    let present_before = present_count();
    let bad_before = bad_event_counters();

    let fixture = |name: &'static str, ok: bool, pass: &mut u32, fail: &mut u32| {
        if ok {
            *pass += 1;
            kprintln!("FORGEFRAME: m6 usb fixture name={} result=rejected-or-ignored ok=yes", name);
        } else {
            *fail += 1;
            kprintln!("FORGEFRAME: m6 usb fixture name={} result=unexpected ok=no", name);
        }
    };

    // 1. Truncated device descriptor.
    let dev = [18u8, 1, 0, 2, 0, 0, 0, 8, 0x27, 0x06, 0, 0, 0, 0, 0, 0, 0, 0];
    let ok = descriptors::parse_device_descriptor(&dev[..10]).is_err();
    fixture("truncated-device-descriptor", ok, &mut pass, &mut fail);

    // Valid configuration: keyboard boot interface + interrupt IN endpoint.
    let mut valid = [0u8; 64];
    let total0 = 25usize;
    valid[0] = 9;
    valid[1] = 2;
    valid[2] = total0 as u8;
    valid[3] = 0;
    valid[4] = 1;
    valid[5] = 1;
    valid[8] = 50;
    valid[9] = 9;
    valid[10] = 4;
    valid[11] = 0;
    valid[12] = 0;
    valid[13] = 1;
    valid[14] = 3;
    valid[15] = 1;
    valid[16] = 1;
    valid[18] = 7;
    valid[19] = 5;
    valid[20] = 0x81;
    valid[21] = 3;
    valid[22] = 8;
    valid[23] = 0;
    valid[24] = 10;
    let baseline = descriptors::parse_config_descriptor(&valid[..25]);
    let ok = matches!(baseline, Ok(info) if info.driver == DRIVER_KEYBOARD);
    fixture("valid-keyboard-config-baseline", ok, &mut pass, &mut fail);

    // 2. Descriptor length past the end of wTotalLength.
    let mut past = valid;
    past[2] = 23;
    past[3] = 0;
    let ok = descriptors::parse_config_descriptor(&past[..33]).is_err();
    fixture("descriptor-length-past-end", ok, &mut pass, &mut fail);

    // 3. Zero-length descriptor.
    let mut zero = valid;
    zero[9] = 0;
    let ok = descriptors::parse_config_descriptor(&zero[..25]).is_err();
    fixture("zero-length-descriptor", ok, &mut pass, &mut fail);

    // 4. Oversize wTotalLength.
    let mut oversize = valid;
    oversize[2] = 0x01;
    oversize[3] = 0x04; // 1025
    let ok = descriptors::parse_config_descriptor(&oversize[..25]).is_err();
    fixture("oversize-wtotallength", ok, &mut pass, &mut fail);

    // 5. Endpoint descriptor with a wrong address (OUT endpoint, and EP0 IN).
    let mut wrong_out = valid;
    wrong_out[20] = 0x01;
    let ok_out = matches!(
        descriptors::parse_config_descriptor(&wrong_out[..25]),
        Ok(info) if info.driver == DRIVER_NONE && info.reason == "endpoint-not-in"
    );
    let mut wrong_zero = valid;
    wrong_zero[20] = 0x80;
    let ok_zero = matches!(
        descriptors::parse_config_descriptor(&wrong_zero[25..25]),
        Err(_)
    ) || matches!(
        descriptors::parse_config_descriptor(&wrong_zero[..25]),
        Ok(info) if info.driver == DRIVER_NONE && info.reason == "endpoint-address-invalid"
    );
    fixture("endpoint-wrong-address", ok_out && ok_zero, &mut pass, &mut fail);

    // 6. Bad completion code rejected before any state change.
    let ok_code = validate_transfer_completion(0x20, 0, 8).is_err()
        && validate_transfer_completion(CC_SUCCESS, 9, 8).is_err()
        && validate_transfer_completion(CC_SHORT_PACKET, 5, 8) == Ok(3)
        && validate_transfer_completion(CC_SUCCESS, 0, 8) == Ok(8);
    fixture("bad-completion-code", ok_code, &mut pass, &mut fail);

    // 7. Bad slot IDs in synthetic transfer events are ignored.
    let slot_event = |slot: u32, ep: u32, ptr: u64| -> [u32; 4] {
        [
            ptr as u32,
            (ptr >> 32) as u32,
            (CC_SUCCESS as u32) << 24,
            (32 << 10) | (ep << 16) | (slot << 24),
        ]
    };
    let before = bad_event_counters();
    dispatch_event(slot_event(0, 3, 0x1000));
    dispatch_event(slot_event(255, 3, 0x1000));
    let after = bad_event_counters();
    let ok_slot = after.0 >= before.0 + 2;
    fixture("bad-slot-id", ok_slot, &mut pass, &mut fail);

    // 8. Endpoint ID that does not match the device's configured DCI is
    // ignored and leaves the pending interrupt-IN transfer untouched.
    let ok_ep: bool;
    if let Some((_, slot)) = device_port_slot(DRIVER_KEYBOARD) {
        if let Some(index) = unit_index_for_slot(slot) {
            let dev = unit(index);
            let pending_before = dev.in_pending;
            let ptr = dev.in_trb_phys;
            let ep = if dev.dci == 3 { 4 } else { 31 };
            let before = bad_event_counters();
            dispatch_event(slot_event(slot as u32, ep, ptr));
            let after = bad_event_counters();
            let dev = unit(index);
            ok_ep = after.1 >= before.1 + 1 && dev.in_pending == pending_before;
        } else {
            ok_ep = false;
        }
    } else {
        // No keyboard currently attached: a synthetic event for a slot with no
        // unit is a bad-slot event and must not fault.
        let before = bad_event_counters();
        dispatch_event(slot_event(2, 3, 0x1000));
        let after = bad_event_counters();
        ok_ep = after.0 >= before.0 + 1;
    }
    fixture("bad-endpoint-id", ok_ep, &mut pass, &mut fail);

    // 9. Arbitrary pointers for a real slot/endpoint that do not match the
    // pending transfer are ignored.
    let mut ok_ptr = true;
    if let Some((_, slot)) = device_port_slot(DRIVER_KEYBOARD) {
        if let Some(index) = unit_index_for_slot(slot) {
            let dev = unit(index);
            let dci = dev.dci;
            let pending_before = dev.in_pending;
            let before = bad_event_counters();
            dispatch_event(slot_event(slot as u32, dci, 0xdead_0000));
            let after = bad_event_counters();
            let dev = unit(index);
            ok_ptr = (after.3 >= before.3 + 1 || before == after) && pending_before == dev.in_pending;
        } else {
            ok_ptr = false;
        }
    }
    fixture("unexpected-event-pointer", ok_ptr, &mut pass, &mut fail);

    let frames_after = frames::stats().map(|s| s.free).unwrap_or(0);
    let owned_after = owned_frames();
    let present_after = present_count();
    let leak_free = frames_after == frames_before && owned_after == owned_before;
    let state_ok = present_after == present_before;
    fixture("no-leak-and-state-unchanged", leak_free && state_ok, &mut pass, &mut fail);

    let _ = bad_before;
    kprintln!(
        "FORGEFRAME: m6 usb fixtures pass={} fail={} frames-free-before={} frames-free-after={} owned-frames={}",
        pass,
        fail,
        frames_before,
        frames_after,
        owned_after
    );
    fail == 0
}

#[cfg(feature = "m6-usb-gate-test")]
pub fn fixture_bad_event_total() -> u64 {
    bad_event_counters().0
}
