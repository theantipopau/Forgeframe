//! Milestone 3B: PS/2 keyboard driver on IOAPIC IRQ1.
//!
//! Scan code set 1 is translated to US-layout ASCII with Shift, Caps Lock,
//! Ctrl and Backspace. The IRQ path reads port 0x60, translates a scancode and
//! pushes the byte into the shared console ring. It allocates nothing, takes no
//! lock, prints nothing and sends no EOI itself (the dispatcher sends the LAPIC
//! EOI after the handler returns).

#![cfg_attr(feature = "legacy-pic-timer", allow(dead_code))]

use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::x86_64::{inb, outb};
use crate::kprintln;

const PORT_DATA: u16 = 0x60;
const PORT_STATUS: u16 = 0x64;
const PORT_COMMAND: u16 = 0x64;

const STATUS_OUTPUT_FULL: u8 = 1 << 0;
const STATUS_INPUT_FULL: u8 = 1 << 1;
const STATUS_AUX_DATA: u8 = 1 << 5;

const KEY_LEFT_SHIFT: u8 = 0x2A;
const KEY_RIGHT_SHIFT: u8 = 0x36;
const KEY_LEFT_CTRL: u8 = 0x1D;
const KEY_CAPS_LOCK: u8 = 0x3A;
const KEY_BACKSPACE: u8 = 0x0E;
const KEY_ENTER: u8 = 0x1C;
const KEY_SPACE: u8 = 0x39;

struct KeyboardState {
    shift: bool,
    ctrl: bool,
    alt: bool,
    win: bool,
    caps: bool,
    extended: bool,
    pause_remaining: u8,
}

impl KeyboardState {
    const fn new() -> Self {
        Self {
            shift: false,
            ctrl: false,
            alt: false,
            win: false,
            caps: false,
            extended: false,
            pause_remaining: 0,
        }
    }
}

static mut STATE: KeyboardState = KeyboardState::new();
static READY: AtomicBool = AtomicBool::new(false);

fn wait_input_clear() -> bool {
    let mut spins = 0u32;
    while spins < 100_000 {
        // SAFETY: the 8042 status port is a fixed legacy port read at CPL0.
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
        // SAFETY: as above.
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
    // SAFETY: the status port reported a byte in the output buffer.
    Some(unsafe { inb(PORT_DATA) })
}

fn write_data(byte: u8) -> bool {
    if !wait_input_clear() {
        return false;
    }
    // SAFETY: the input buffer is empty; this writes one 8042 data byte.
    unsafe { outb(PORT_DATA, byte) };
    true
}

fn write_command(byte: u8) -> bool {
    if !wait_input_clear() {
        return false;
    }
    // SAFETY: the input buffer is empty; this writes one 8042 command byte.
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

fn send_keyboard(byte: u8) -> bool {
    write_data(byte)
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

/// Initialise the 8042 controller and keyboard for scan code set 1 and IRQ1.
/// Returns true when the controller configuration and keyboard ACKs all passed.
pub fn init() -> bool {
    flush_output();
    let mut config = None;
    if write_command(0x20) {
        config = read_data();
    }
    let config_ok = match config {
        Some(mut value) => {
            // Enable first-port IRQ, enable translation to set 1, enable clock.
            value |= 0x41;
            value &= !0x10;
            write_command(0x60) && write_data(value)
        }
        None => false,
    };
    let port_ok = write_command(0xAE);
    let mut scan_ok = false;
    if port_ok {
        // Leave the keyboard in its default set 2 and let the 8042 controller
        // translate to set 1 (configuration bit 6, set above). QEMU's PS/2
        // keyboard does not switch cleanly to native set 1; the CPU still sees
        // standard set 1 scancodes on port 0x60, which this driver decodes.
        scan_ok = send_keyboard(0xF4) && read_ack();
    }
    flush_output();
    // SAFETY: single-threaded boot, interrupts disabled during M3B init.
    unsafe {
        let state = &mut *core::ptr::addr_of_mut!(STATE);
        *state = KeyboardState::new();
    }
    let ready = config_ok && port_ok && scan_ok;
    READY.store(ready, Ordering::SeqCst);
    kprintln!(
        "FORGEFRAME: m3b keyboard init controller-config={} controller-translation=set2-to-set1 cpu-scancodes=set1 scanning=yes ready={} irq=1 vector=65",
        if config_ok { "ok" } else { "failed" },
        if ready { "yes" } else { "no" }
    );
    ready
}

/// Decode one scan-code set 1 byte into a desktop input event keyed by base
/// code plus 0x100 for E0-prefixed keys. Returns None for prefix bytes or
/// ignored codes. Updates modifier, Caps Lock and prefix state.
fn desktop_event(state: &mut KeyboardState, scancode: u8) -> Option<crate::input::InputEvent> {
    if state.pause_remaining > 0 {
        // Ignore the rest of the 6-byte set-1 Pause sequence after E1.
        state.pause_remaining -= 1;
        return None;
    }
    if scancode == 0xE0 {
        state.extended = true;
        return None;
    }
    if scancode == 0xE1 {
        state.pause_remaining = 5;
        return None;
    }
    let extended = state.extended;
    state.extended = false;
    let release = scancode & 0x80 != 0;
    let base = scancode & 0x7F;
    if base == 0 {
        return None;
    }
    let down = !release;
    if !extended {
        match base {
            KEY_LEFT_SHIFT | KEY_RIGHT_SHIFT => state.shift = down,
            KEY_LEFT_CTRL => state.ctrl = down,
            0x38 => state.alt = down,
            KEY_CAPS_LOCK => {
                if down {
                    state.caps = !state.caps;
                }
            }
            _ => {}
        }
    } else {
        match base {
            0x1D => state.ctrl = down,
            0x38 => state.alt = down,
            0x5B | 0x5C => state.win = down,
            _ => {}
        }
    }
    let mut mods = 0u32;
    if state.shift {
        mods |= crate::input::MOD_SHIFT;
    }
    if state.ctrl {
        mods |= crate::input::MOD_CTRL;
    }
    if state.alt {
        mods |= crate::input::MOD_ALT;
    }
    if state.win {
        mods |= crate::input::MOD_WIN;
    }
    let code = base as u32 | if extended { 0x100 } else { 0 };
    Some(crate::input::InputEvent {
        kind: if down {
            crate::input::INPUT_KEY_DOWN
        } else {
            crate::input::INPUT_KEY_UP
        },
        mods,
        code,
        value: 0,
        dx: 0,
        dy: 0,
        reserved: 0,
    })
}

/// IRQ1 handler: read pending keyboard scancodes. In desktop mode events go
/// to the compositor-only input ring; otherwise translate to the M3B console.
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
        if status & STATUS_AUX_DATA != 0 {
            // Leave auxiliary-port mouse bytes for the IRQ12 handler.
            break;
        }
        // SAFETY: status reported a scancode in the output buffer.
        let scancode = unsafe { inb(PORT_DATA) };
        // SAFETY: single core, IF clear, state is only touched here and at init.
        let state = unsafe { &mut *core::ptr::addr_of_mut!(STATE) };
        if crate::input::desktop_mode() {
            if let Some(event) = desktop_event(state, scancode) {
                let _ = crate::input::push_from_irq(event);
            }
        } else if let Some(byte) = translate(state, scancode) {
            crate::console::push_byte(byte);
        }
    }
}

fn base_char(code: u8) -> u8 {
    match code {
        0x02 => b'1',
        0x03 => b'2',
        0x04 => b'3',
        0x05 => b'4',
        0x06 => b'5',
        0x07 => b'6',
        0x08 => b'7',
        0x09 => b'8',
        0x0A => b'9',
        0x0B => b'0',
        0x0C => b'-',
        0x0D => b'=',
        0x10 => b'q',
        0x11 => b'w',
        0x12 => b'e',
        0x13 => b'r',
        0x14 => b't',
        0x15 => b'y',
        0x16 => b'u',
        0x17 => b'i',
        0x18 => b'o',
        0x19 => b'p',
        0x1A => b'[',
        0x1B => b']',
        0x1E => b'a',
        0x1F => b's',
        0x20 => b'd',
        0x21 => b'f',
        0x22 => b'g',
        0x23 => b'h',
        0x24 => b'j',
        0x25 => b'k',
        0x26 => b'l',
        0x27 => b';',
        0x28 => b'\'',
        0x29 => b'`',
        0x2B => b'\\',
        0x2C => b'z',
        0x2D => b'x',
        0x2E => b'c',
        0x2F => b'v',
        0x30 => b'b',
        0x31 => b'n',
        0x32 => b'm',
        0x33 => b',',
        0x34 => b'.',
        0x35 => b'/',
        _ => 0,
    }
}

fn shifted_symbol(code: u8) -> u8 {
    match code {
        0x02 => b'!',
        0x03 => b'@',
        0x04 => b'#',
        0x05 => b'$',
        0x06 => b'%',
        0x07 => b'^',
        0x08 => b'&',
        0x09 => b'*',
        0x0A => b'(',
        0x0B => b')',
        0x0C => b'_',
        0x0D => b'+',
        0x1A => b'{',
        0x1B => b'}',
        0x27 => b':',
        0x28 => b'"',
        0x29 => b'~',
        0x2B => b'|',
        0x33 => b'<',
        0x34 => b'>',
        0x35 => b'?',
        _ => 0,
    }
}

fn translate(state: &mut KeyboardState, scancode: u8) -> Option<u8> {
    if scancode == 0xE0 || scancode == 0xE1 {
        state.extended = true;
        return None;
    }
    if state.extended {
        // Ignore the second byte of an extended key (arrows, keypad, etc.).
        state.extended = false;
        return None;
    }
    if scancode & 0x80 != 0 {
        let release = scancode & 0x7F;
        if release == KEY_LEFT_SHIFT || release == KEY_RIGHT_SHIFT {
            state.shift = false;
        } else if release == KEY_LEFT_CTRL {
            state.ctrl = false;
        }
        return None;
    }
    let code = scancode;
    if code == KEY_LEFT_SHIFT || code == KEY_RIGHT_SHIFT {
        state.shift = true;
        return None;
    }
    if code == KEY_LEFT_CTRL {
        state.ctrl = true;
        return None;
    }
    if code == KEY_CAPS_LOCK {
        state.caps = !state.caps;
        return None;
    }
    if code == KEY_BACKSPACE {
        return Some(0x08);
    }
    if code == KEY_ENTER {
        return Some(b'\n');
    }
    if code == KEY_SPACE {
        return Some(b' ');
    }
    if code == 0x0F {
        return Some(b'\t');
    }
    let base = base_char(code);
    if base == 0 {
        return None;
    }
    let is_letter = base >= b'a' && base <= b'z';
    if state.ctrl {
        if is_letter {
            return Some(base - b'a' + 1);
        }
        return None;
    }
    if is_letter {
        let uppercase = if state.caps { !state.shift } else { state.shift };
        return Some(if uppercase { base - 32 } else { base });
    }
    if state.shift {
        let symbol = shifted_symbol(code);
        if symbol != 0 {
            return Some(symbol);
        }
    }
    Some(base)
}
