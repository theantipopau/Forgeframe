//! Forgeframe M4E compositor window-cap probe.
//!
//! Runs next to the compositor and desktop shell (five shell windows already
//! exist: taskbar, Start, Quick Settings, Notifications and the tooltip). Opens
//! ordinary 64x64 windows until the documented 64-window cap is
//! reached, pipelines three more create requests and proves each is refused
//! with ACK -11, destroys one window, proves one create recovers, then destroys
//! every window it owns and exits 0. Every create passes the same shared
//! buffer handle; the kernel gate checks that refusal and teardown left no
//! compositor handles, mappings or shared-memory objects behind.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

global_asm!(
    r#"
    .section .text._start, "ax"
    .global _start
_start:
    jmp user_main
    "#
);

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    sys::exit(99)
}

const WINDOW_W: u64 = 64;
const WINDOW_H: u64 = 64;
const BUFFER_BYTES: u64 = WINDOW_W * WINDOW_H * 4;
const APP_WINDOWS: u64 = 59;

static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

fn put(bytes: &[u8]) {
    let mut index = 0usize;
    while index < bytes.len() {
        let byte = bytes[index];
        // SAFETY: single-threaded user process.
        unsafe {
            let len = *core::ptr::addr_of!(LOG_LEN);
            if len < 512 {
                let buf = &mut *core::ptr::addr_of_mut!(LOG_BUF);
                buf[len] = byte;
                *core::ptr::addr_of_mut!(LOG_LEN) = len + 1;
            }
        }
        if byte == b'\n' {
            // SAFETY: single-threaded user process.
            unsafe {
                let len = *core::ptr::addr_of!(LOG_LEN);
                let buf = &*core::ptr::addr_of!(LOG_BUF);
                let mut written = 0usize;
                while written < len {
                    let result = sys::write(1, &buf[written..len]);
                    if result <= 0 {
                        break;
                    }
                    written += result as usize;
                }
                *core::ptr::addr_of_mut!(LOG_LEN) = 0;
            }
        }
        index += 1;
    }
}

fn put_u64(mut value: u64) {
    if value == 0 {
        put(b"0");
        return;
    }
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    while value != 0 && count < 20 {
        digits[count] = b'0' + (value % 10) as u8;
        value /= 10;
        count += 1;
    }
    while count != 0 {
        count -= 1;
        put(&[digits[count]]);
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put(b"-");
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
    }
}

fn message(kind: u32, flags: u32, arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, handle: u64) -> sys::Message {
    sys::Message {
        kind,
        flags,
        sender_pid: 0,
        arg0,
        arg1,
        arg2,
        arg3,
        arg4,
        handle,
    }
}

fn send_request(request: &sys::Message) -> i64 {
    sys::channel_send(0, request)
}

fn receive_ack(id: u64) -> i64 {
    loop {
        let mut ack = sys::Message::EMPTY;
        let received = sys::channel_recv(&mut ack);
        if received != 0 {
            return received;
        }
        if ack.kind == sys::MSG_FONT || ack.kind == sys::MSG_ICONS {
            // M4V-1/M4V-2 shared read-only resource offers are asynchronous
            // push messages; the cap probe does not use them.
            continue;
        }
        if ack.kind != sys::MSG_ACK || ack.arg0 != id {
            return -1;
        }
        return ack.arg1 as i64;
    }
}

fn request_ack(request: &sys::Message) -> i64 {
    let sent = send_request(request);
    if sent != 0 {
        return sent;
    }
    receive_ack(request.arg0)
}

fn create_request(id: u64, handle: u64) -> sys::Message {
    message(
        sys::MSG_WINDOW_CREATE,
        sys::MSG_FLAG_PASS_HANDLE,
        id,
        40,
        40,
        WINDOW_W,
        WINDOW_H,
        handle,
    )
}

fn create_window(id: u64, handle: u64) -> i64 {
    request_ack(&create_request(id, handle))
}

fn destroy_window(id: u64) -> i64 {
    let request = message(sys::MSG_WINDOW_DESTROY, 0, id, 0, 0, 0, 0, 0);
    request_ack(&request)
}

fn finish(ok: bool) -> ! {
    put(b"FORGEFRAME: m4e probe result=");
    put(if ok { b"PASS" } else { b"FAIL" });
    put(b" created=59 refused=3 recovered=1 destroyed=60\r\n");
    sys::exit(if ok { 0 } else { 1 })
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    put(b"FORGEFRAME: m4e probe start\r\n");
    if sys::channel_open() != 0 {
        put(b"FORGEFRAME: m4e probe error=channel-open\r\n");
        finish(false);
    }
    let handle = sys::shm_create(BUFFER_BYTES);
    if handle < 0 {
        put(b"FORGEFRAME: m4e probe error=shm-create\r\n");
        finish(false);
    }
    let handle = handle as u64;

    let mut created = 0u64;
    let mut id = 1u64;
    while id <= APP_WINDOWS {
        let code = create_window(id, handle);
        if code != 0 {
            put(b"FORGEFRAME: m4e probe create-failed id=");
            put_u64(id);
            put(b" code=");
            put_i64(code);
            put(b"\r\n");
            finish(false);
        }
        created += 1;
        id += 1;
    }
    put(b"FORGEFRAME: m4e probe opened count=");
    put_u64(created);
    put(b" app-windows total-windows=64 cap=64\r\n");

    // Pipeline all three over-cap creates before reading any ACK so the
    // compositor handle headroom must cover a full queue of pending requests.
    let first_refused = id;
    while id <= APP_WINDOWS + 3 {
        let request = create_request(id, handle);
        let sent = send_request(&request);
        if sent != 0 {
            put(b"FORGEFRAME: m4e probe error=send-refused id=");
            put_u64(id);
            put(b" code=");
            put_i64(sent);
            put(b"\r\n");
            finish(false);
        }
        id += 1;
    }
    let mut refused = 0u64;
    id = first_refused;
    while id <= APP_WINDOWS + 3 {
        let code = receive_ack(id);
        put(b"FORGEFRAME: m4e probe window-refused id=");
        put_u64(id);
        put(b" code=");
        put_i64(code);
        put(b"\r\n");
        if code == -11 {
            refused += 1;
        }
        id += 1;
    }
    if refused != 3 {
        put(b"FORGEFRAME: m4e probe error=refusal-count refused=");
        put_u64(refused);
        put(b"\r\n");
        finish(false);
    }

    let destroyed = destroy_window(1);
    if destroyed != 0 {
        put(b"FORGEFRAME: m4e probe error=destroy-one code=");
        put_i64(destroyed);
        put(b"\r\n");
        finish(false);
    }
    let recovery_id = APP_WINDOWS + 4;
    // The compositor releases the destroyed window's slot, handle and mapping
    // immediately and plays the close from a compositor-owned snapshot, so an
    // immediate create recovers the slot with no wait.
    let recovered = create_window(recovery_id, handle);
    put(b"FORGEFRAME: m4e probe window-recover id=");
    put_u64(recovery_id);
    put(b" code=");
    put_i64(recovered);
    put(b"\r\n");
    if recovered != 0 {
        finish(false);
    }

    let mut destroyed_count = 1u64;
    id = 2u64;
    while id <= APP_WINDOWS {
        if destroy_window(id) != 0 {
            put(b"FORGEFRAME: m4e probe error=destroy id=");
            put_u64(id);
            put(b"\r\n");
            finish(false);
        }
        destroyed_count += 1;
        id += 1;
    }
    if destroy_window(recovery_id) != 0 {
        put(b"FORGEFRAME: m4e probe error=destroy-recovery\r\n");
        finish(false);
    }
    destroyed_count += 1;
    let _ = sys::handle_close(handle);
    put(b"FORGEFRAME: m4e probe closed count=60 destroyed=");
    put_u64(destroyed_count);
    put(b"\r\n");
    finish(true);
}
