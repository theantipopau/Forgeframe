//! Milestone 4B: PS/2 mouse driver on the i8042 auxiliary port and IOAPIC
//! IRQ12.
//!
//! The IRQ handler reads auxiliary bytes, checks packet sync, decodes standard
//! 3-byte packets (or 4-byte IntelliMouse packets with wheel), pushes fixed
//! events into `crate::input` and returns. It allocates nothing, prints nothing
//! and sends no EOI itself.

#![cfg_attr(not(feature = "m4b-gate-test"), allow(dead_code))]

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::x86_64::{inb, outb};
use crate::input::{self, InputEvent};

const PORT_DATA: u16 = 0x60;
const PORT_STATUS: u16 = 0x64;
const PORT_COMMAND: u16 = 0x64;

const STATUS_OUTPUT_FULL: u8 = 1 << 0;
const STATUS_INPUT_FULL: u8 = 1 << 1;
const STATUS_AUX_DATA: u8 = 1 << 5;

const CMD_READ_CONFIG: u8 = 0x20;
const CMD_WRITE_CONFIG: u8 = 0x60;
const CMD_ENABLE_AUX: u8 = 0xA8;
const CMD_WRITE_AUX: u8 = 0xD4;

const MOUSE_SET_DEFAULTS: u8 = 0xF6;
const MOUSE_SET_SAMPLE_RATE: u8 = 0xF3;
const MOUSE_GET_ID: u8 = 0xF2;
const MOUSE_ENABLE_REPORTING: u8 = 0xF4;

const MAX_PACKET_BYTES: usize = 4;

#[derive(Clone, Copy)]
struct Decoded {
    events: [InputEvent; 4],
    count: usize,
}

impl Decoded {
    const EMPTY: Self = Self {
        events: [InputEvent::EMPTY; 4],
        count: 0,
    };

    fn push(&mut self, event: InputEvent) {
        if self.count < self.events.len() {
            self.events[self.count] = event;
            self.count += 1;
        }
    }
}

#[derive(Clone, Copy)]
struct MouseState {
    packet: [u8; MAX_PACKET_BYTES],
    index: usize,
    packet_len: usize,
    buttons: u8,
    sync_errors: u64,
    overflow_errors: u64,
    packets: u64,
}

impl MouseState {
    const fn new(packet_len: usize) -> Self {
        Self {
            packet: [0; MAX_PACKET_BYTES],
            index: 0,
            packet_len,
            buttons: 0,
            sync_errors: 0,
            overflow_errors: 0,
            packets: 0,
        }
    }
}

static mut STATE: MouseState = MouseState::new(3);
static READY: AtomicBool = AtomicBool::new(false);
static WHEEL: AtomicBool = AtomicBool::new(false);

fn wait_input_clear() -> bool {
    let mut spins = 0u32;
    while spins < 100_000 {
        // SAFETY: fixed legacy 8042 status port read at CPL0.
        if unsafe { inb(PORT_STATUS) } & STATUS_INPUT_FULL == 0 {
            return true;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    false
}

fn wait_output_full() -> bool {
    let mut spins = 0u32;
    while spins < 100_000 {
        // SAFETY: fixed legacy 8042 status port read at CPL0.
        if unsafe { inb(PORT_STATUS) } & STATUS_OUTPUT_FULL != 0 {
            return true;
        }
        spins += 1;
        core::hint::spin_loop();
    }
    false
}

fn read_data() -> Option<u8> {
    if !wait_output_full() {
        return None;
    }
    // SAFETY: status reported a byte in the output buffer.
    Some(unsafe { inb(PORT_DATA) })
}

fn write_data(byte: u8) -> bool {
    if !wait_input_clear() {
        return false;
    }
    // SAFETY: input buffer empty; write one 8042 data byte.
    unsafe { outb(PORT_DATA, byte) };
    true
}

fn write_command(byte: u8) -> bool {
    if !wait_input_clear() {
        return false;
    }
    // SAFETY: input buffer empty; write one 8042 command byte.
    unsafe { outb(PORT_COMMAND, byte) };
    true
}

fn flush_output() {
    for _ in 0..64 {
        // SAFETY: fixed status port.
        if unsafe { inb(PORT_STATUS) } & STATUS_OUTPUT_FULL == 0 {
            break;
        }
        // SAFETY: discard any stale byte.
        let _ = unsafe { inb(PORT_DATA) };
    }
}

fn mouse_write(byte: u8) -> bool {
    write_command(CMD_WRITE_AUX) && write_data(byte)
}

fn read_ack() -> bool {
    for _ in 0..8 {
        match read_data() {
            Some(0xFA) => return true,
            Some(0xFE) => return false,
            Some(_) => continue,
            None => return false,
        }
    }
    false
}

fn mouse_command(byte: u8) -> bool {
    mouse_write(byte) && read_ack()
}

/// Enable the auxiliary port and configure the PS/2 mouse for IRQ12. Tries the
/// IntelliMouse sample-rate sequence to enable a 4th wheel byte.
pub fn init() -> bool {
    flush_output();
    let ports_ok = write_command(CMD_ENABLE_AUX);
    let mut config_ok = false;
    if write_command(CMD_READ_CONFIG) {
        if let Some(mut value) = read_data() {
            // Enable second-port IRQ (bit 1) and clear second-port clock disable
            // (bit 5). First-port settings from keyboard init stay untouched.
            value |= 0x02;
            value &= !0x20;
            config_ok = write_command(CMD_WRITE_CONFIG) && write_data(value);
        }
    }
    flush_output();
    let defaults_ok = mouse_command(MOUSE_SET_DEFAULTS);
    // IntelliMouse magic sequence: 200, 100, 80 samples/s.
    let mut magic_ok = true;
    for rate in [200u8, 100, 80] {
        magic_ok &= mouse_write(MOUSE_SET_SAMPLE_RATE) && read_ack();
        magic_ok &= mouse_write(rate) && read_ack();
    }
    let mut device_id = 0u8;
    let id_ok = magic_ok && mouse_write(MOUSE_GET_ID) && read_ack() && {
        match read_data() {
            Some(id) => {
                device_id = id;
                true
            }
            None => false,
        }
    };
    let wheel = id_ok && (device_id == 3 || device_id == 4);
    if !wheel {
        // Return to defaults when a wheel device was not detected.
        let _ = mouse_command(MOUSE_SET_DEFAULTS);
    }
    let reporting_ok = mouse_command(MOUSE_ENABLE_REPORTING);
    flush_output();
    let ready = ports_ok && config_ok && defaults_ok && reporting_ok;
    WHEEL.store(wheel, Ordering::SeqCst);
    // SAFETY: single-threaded boot, interrupts disabled during init.
    unsafe {
        *core::ptr::addr_of_mut!(STATE) = MouseState::new(if wheel { 4 } else { 3 });
    }
    READY.store(ready, Ordering::SeqCst);
    crate::kprintln!(
        "FORGEFRAME: m4b mouse init ready={} wheel={} device-id={} packets={} irq=12 vector=67",
        if ready { "yes" } else { "no" },
        if wheel { "yes" } else { "no" },
        device_id,
        if wheel { 4 } else { 3 }
    );
    ready
}

fn decode_packet(state: &mut MouseState, packet: [u8; MAX_PACKET_BYTES]) -> Decoded {
    let mut decoded = Decoded::EMPTY;
    let flags = packet[0];
    if flags & 0xC0 != 0 {
        state.overflow_errors += 1;
        return decoded;
    }
    let mut dx = packet[1] as i32;
    let mut dy = packet[2] as i32;
    if flags & 0x10 != 0 {
        dx -= 256;
    }
    if flags & 0x20 != 0 {
        dy -= 256;
    }
    // PS/2 Y is positive up; input events use screen coordinates (positive down).
    let dy_screen = -dy;

    let buttons = flags & 0x07;
    if dx != 0 || dy_screen != 0 {
        decoded.push(InputEvent {
            kind: input::INPUT_MOUSE_MOVE,
            mods: 0,
            code: 0,
            value: 0,
            dx,
            dy: dy_screen,
            reserved: 0,
        });
    }
    let mut bit = 0u8;
    while bit < 3 {
        let mask = 1u8 << bit;
        let was = state.buttons & mask != 0;
        let now = buttons & mask != 0;
        if was != now {
            decoded.push(InputEvent {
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
        bit += 1;
    }
    state.buttons = buttons;

    if state.packet_len == 4 {
        let nibble = (packet[3] & 0x0f) as i32;
        let wheel = if nibble >= 8 { nibble - 16 } else { nibble };
        if wheel != 0 {
            decoded.push(InputEvent {
                kind: input::INPUT_MOUSE_WHEEL,
                mods: 0,
                code: 0,
                value: wheel,
                dx: 0,
                dy: 0,
                reserved: 0,
            });
        }
    }
    decoded
}

fn feed_byte(state: &mut MouseState, byte: u8) -> Decoded {
    if state.index == 0 {
        // Standard PS/2 packet sync bit: bit 3 must be set.
        if byte & 0x08 == 0 {
            state.sync_errors += 1;
            return Decoded::EMPTY;
        }
        if byte & 0xC0 != 0 {
            state.overflow_errors += 1;
            return Decoded::EMPTY;
        }
    }
    state.packet[state.index] = byte;
    state.index += 1;
    if state.index < state.packet_len {
        return Decoded::EMPTY;
    }
    state.index = 0;
    state.packets += 1;
    let packet = state.packet;
    decode_packet(state, packet)
}

/// IRQ12 handler: read auxiliary bytes, decode packets and push events.
pub fn handle_irq() {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    for _ in 0..16 {
        // SAFETY: fixed 8042 status port, interrupts disabled in the IRQ gate.
        let status = unsafe { inb(PORT_STATUS) };
        if status & STATUS_OUTPUT_FULL == 0 {
            break;
        }
        if status & STATUS_AUX_DATA == 0 {
            // A keyboard byte is waiting at the front of the shared port.
            break;
        }
        // SAFETY: status reported an auxiliary byte in the output buffer.
        let byte = unsafe { inb(PORT_DATA) };
        // SAFETY: single core, IF=0, state is only touched here and at init.
        let state = unsafe { &mut *core::ptr::addr_of_mut!(STATE) };
        let decoded = feed_byte(state, byte);
        let mut index = 0usize;
        while index < decoded.count {
            let _ = input::push_from_irq(decoded.events[index]);
            index += 1;
        }
    }
}

pub fn sync_error_count() -> u64 {
    // SAFETY: single core; read only.
    unsafe { (*core::ptr::addr_of!(STATE)).sync_errors }
}

pub fn overflow_error_count() -> u64 {
    // SAFETY: single core; read only.
    unsafe { (*core::ptr::addr_of!(STATE)).overflow_errors }
}

pub fn packet_count() -> u64 {
    // SAFETY: single core; read only.
    unsafe { (*core::ptr::addr_of!(STATE)).packets }
}

pub fn wheel_supported() -> bool {
    WHEEL.load(Ordering::Relaxed)
}

/// M4B gate check: feed an out-of-sync byte, recover with a valid 3-byte
/// packet, then repeat once. Runs on a private parser copy so the live mouse
/// state and cursor do not change.
#[cfg(feature = "m4b-gate-test")]
pub fn run_sync_loss_probe() -> bool {
    let mut state = MouseState::new(3);
    let _ = feed_byte(&mut state, 0x00);
    let first_sync = state.sync_errors == 1;
    let mut decoded = feed_byte(&mut state, 0x08);
    if decoded.count == 0 {
        decoded = feed_byte(&mut state, 10);
    }
    if decoded.count == 0 {
        decoded = feed_byte(&mut state, 0);
    }
    let first_move = decoded.count == 1
        && decoded.events[0].kind == input::INPUT_MOUSE_MOVE
        && decoded.events[0].dx == 10
        && decoded.events[0].dy == 0;
    let _ = feed_byte(&mut state, 0x55);
    let _ = feed_byte(&mut state, 0x08);
    let _ = feed_byte(&mut state, 5);
    let _ = feed_byte(&mut state, 0);
    let recovered = state.sync_errors == 2 && state.packets == 2;
    first_sync && first_move && recovered && state.overflow_errors == 0
}
