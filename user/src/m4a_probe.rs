//! Forgeframe M4A isolation and limit probe.
//!
//! Runs as an ordinary client process next to the compositor and the two demo
//! clients. It checks the documented shared-memory, handle, channel and
//! framebuffer error contracts from ring 3 and logs one PASS/FAIL line per
//! check.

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

static mut LOG_BUF: [u8; 512] = [0; 512];
static mut LOG_LEN: usize = 0;

/// Buffer one log line and write it with a single syscall so lines from the
/// probe and compositor processes never interleave mid-line on COM1.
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

fn put_byte(byte: u8) {
    put(&[byte]);
}

fn put_u64(mut value: u64) {
    if value == 0 {
        put_byte(b'0');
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
        put_byte(digits[count]);
    }
}

fn put_i64(value: i64) {
    if value < 0 {
        put_byte(b'-');
        put_u64(value.unsigned_abs());
    } else {
        put_u64(value as u64);
    }
}

static mut FAILURES: u64 = 0;

fn failures() -> &'static mut u64 {
    // SAFETY: single-threaded user process.
    unsafe { &mut *core::ptr::addr_of_mut!(FAILURES) }
}

fn check(name: &[u8], ok: bool, value: i64) {
    put(b"FORGEFRAME: m4a probe check=");
    put(name);
    put(b" result=");
    if ok {
        put(b"PASS");
    } else {
        put(b"FAIL");
        *failures() += 1;
    }
    put(b" value=");
    put_i64(value);
    put(b"\r\n");
}

fn expect(name: &[u8], actual: i64, expected: i64) {
    check(name, actual == expected, actual);
}

fn send_and_ack(name: &[u8], message: &sys::Message) -> i64 {
    let sent = sys::channel_send(0, message);
    if sent != 0 {
        check(name, false, sent);
        return sent;
    }
    loop {
        let mut ack = sys::Message::EMPTY;
        let received = sys::channel_recv(&mut ack);
        if received != 0 {
            check(name, false, received);
            return -1;
        }
        if ack.kind == sys::MSG_FONT || ack.kind == sys::MSG_ICONS {
            // M4V shared read-only resource offers are asynchronous pushes.
            continue;
        }
        if ack.kind != sys::MSG_ACK {
            check(name, false, received);
            return -1;
        }
        let code = ack.arg1 as i64;
        check(name, code == 0, code);
        return code;
    }
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    put(b"FORGEFRAME: m4a probe start\r\n");

    // Framebuffer grant: only the compositor may map it.
    let mut info = sys::FbInfo::ZERO;
    expect(b"fb-map-denied", sys::fb_map(&mut info), -3);

    // M4B isolation: only the compositor may read input events.
    let mut input_event = sys::InputEvent::EMPTY;
    expect(b"input-read-denied", sys::input_read(&mut input_event), -3);

    // Forged handles and handles before any object exists.
    expect(b"shm-map-forged-999", sys::shm_map(999), -1);
    expect(b"shm-map-forged-max", sys::shm_map(0xffff_ffff), -1);
    expect(b"shm-map-empty-table", sys::shm_map(0), -1);
    expect(b"shm-size-forged", sys::shm_size(999), -1);

    // Size validation.
    expect(b"shm-create-zero", sys::shm_create(0), -1);
    expect(b"shm-create-unaligned", sys::shm_create(4097), -1);
    expect(
        b"shm-create-too-large",
        sys::shm_create(sys::SHM_MAX_OBJECT_BYTES + 4096),
        -12,
    );

    // Read-only shared mapping: flag validation, readable content, and object
    // lifetime across handle close and final unmap.
    let ro_handle = sys::shm_create(4096);
    check(b"shm-map-ro-create", ro_handle == 0, ro_handle);
    let ro_rw = sys::shm_map(ro_handle as u64);
    check(b"shm-map-rw-create", ro_rw > 0, ro_rw);
    if ro_rw > 0 {
        unsafe {
            core::ptr::write_volatile(ro_rw as *mut u32, 0x1234_5678);
        }
    }
    expect(
        b"shm-map-ro-invalid-flag",
        sys::shm_map_flags(ro_handle as u64, 2),
        -1,
    );
    expect(b"shm-map-ro-unmap-rw", sys::shm_unmap(ro_rw as u64), 0);
    let ro_base = sys::shm_map_read_only(ro_handle as u64);
    check(b"shm-map-readonly", ro_base > 0, ro_base);
    if ro_base > 0 {
        let value = unsafe { core::ptr::read_volatile(ro_base as *const u32) };
        check(b"shm-map-ro-content", value == 0x1234_5678, value as i64);
    }
    expect(
        b"shm-map-ro-handle-close",
        sys::handle_close(ro_handle as u64),
        0,
    );
    if ro_base > 0 {
        let value = unsafe { core::ptr::read_volatile(ro_base as *const u32) };
        check(
            b"shm-map-ro-after-handle-close",
            value == 0x1234_5678,
            value as i64,
        );
        expect(b"shm-map-ro-unmap", sys::shm_unmap(ro_base as u64), 0);
    }

    // Mapping limit: twenty mappings per process.
    let handle = sys::shm_create(4096);
    check(b"shm-create-4k", handle == 0, handle);
    expect(b"shm-size-4k", sys::shm_size(0), 4096);
    let mut maps = [0i64; 20];
    let mut mapped = 0usize;
    while mapped < 20 {
        let base = sys::shm_map(0);
        if base < 0 {
            break;
        }
        maps[mapped] = base;
        mapped += 1;
    }
    check(b"shm-map-twenty", mapped == 20, mapped as i64);
    expect(b"shm-map-twenty-first-denied", sys::shm_map(0), -11);
    let mut unmap_index = 0usize;
    while unmap_index < mapped {
        let _ = sys::shm_unmap(maps[unmap_index] as u64);
        unmap_index += 1;
    }
    expect(b"shm-unmap-twice", sys::shm_unmap(maps[0] as u64), -1);
    expect(b"handle-close-0", sys::handle_close(0), 0);
    expect(b"shm-map-closed", sys::shm_map(0), -1);
    expect(b"handle-close-twice", sys::handle_close(0), -1);

    // Per-process handle table cap: twenty handles.
    let mut handles = [0i64; 20];
    let mut created = 0usize;
    while created < 20 {
        let h = sys::shm_create(4096);
        handles[created] = h;
        if h < 0 {
            break;
        }
        created += 1;
    }
    check(b"handle-table-twenty", created == 20, created as i64);
    expect(b"handle-table-twenty-first-denied", sys::shm_create(4096), -11);
    let mut index = 0usize;
    while index < created {
        let _ = sys::handle_close(handles[index] as u64);
        index += 1;
    }

    // System-wide object cap raised to 72 for the M4E desktop. A single probe
    // can still hold at most 40 objects (20 mapped objects whose handles were
    // closed plus 20 open handles). Create twenty objects, keep all twenty
    // alive through mappings after closing every handle, then fill the handle
    // table with twenty more objects before the next create is refused.
    let mut keep_handles = [0i64; 20];
    let mut keep_created = 0usize;
    while keep_created < 20 {
        let h = sys::shm_create(4096);
        keep_handles[keep_created] = h;
        if h < 0 {
            break;
        }
        keep_created += 1;
    }
    check(b"system-objects-twenty", keep_created == 20, keep_created as i64);
    let mut kept_bases = [0i64; 20];
    let mut kept_mapped = 0usize;
    while kept_mapped < 20 {
        let base = sys::shm_map(keep_handles[kept_mapped] as u64);
        kept_bases[kept_mapped] = base;
        if base < 0 {
            break;
        }
        kept_mapped += 1;
    }
    check(b"system-keep-twenty-mapped", kept_mapped == 20, kept_mapped as i64);
    let mut index = 0usize;
    while index < keep_created {
        let _ = sys::handle_close(keep_handles[index] as u64);
        index += 1;
    }
    let mut system_handles = [0i64; 20];
    let mut system_created = 0usize;
    while system_created < 20 {
        let h = sys::shm_create(4096);
        system_handles[system_created] = h;
        if h < 0 {
            break;
        }
        system_created += 1;
    }
    check(
        b"system-objects-twenty-more",
        system_created == 20,
        system_created as i64,
    );
    expect(
        b"handle-table-after-mappings-denied",
        sys::shm_create(4096),
        -11,
    );
    let mut index = 0usize;
    while index < system_created {
        let _ = sys::handle_close(system_handles[index] as u64);
        index += 1;
    }
    let mut index = 0usize;
    while index < kept_mapped {
        let _ = sys::shm_unmap(kept_bases[index] as u64);
        index += 1;
    }

    // Channel errors before and after opening.
    let mut message = sys::Message::EMPTY;
    expect(b"channel-recv-before-open", sys::channel_recv(&mut message), -3);
    expect(b"channel-open", sys::channel_open(), 0);
    expect(b"channel-open-twice", sys::channel_open(), -7);
    let noop = sys::Message {
        kind: sys::MSG_NOOP,
        flags: 0,
        sender_pid: 0,
        arg0: 0,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    expect(b"channel-send-bad-peer", sys::channel_send(123, &noop), -1);
    let bad_send = unsafe { sys::syscall3(sys::SYS_CHANNEL_SEND, 0, 0, 0) as i64 };
    expect(b"channel-send-bad-pointer", bad_send, -2);
    let bad_recv = unsafe { sys::syscall3(sys::SYS_CHANNEL_RECV, 0, 0, 0) as i64 };
    expect(b"channel-recv-bad-pointer", bad_recv, -2);
    let forged = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: 1,
        arg1: 0,
        arg2: 0,
        arg3: 256,
        arg4: 160,
        handle: 999,
    };
    expect(b"channel-send-forged-handle", sys::channel_send(0, &forged), -1);
    expect(b"channel-send-noop", sys::channel_send(0, &noop), 0);

    // Window model: create, move, resize, raise, hide/show and destroy a
    // probe-owned window backed by a probe-owned shared buffer.
    let window_handle = sys::shm_create(96 * 64 * 4);
    check(b"window-shm-create", window_handle == 0, window_handle);
    let window_buffer = sys::shm_map(0);
    check(b"window-shm-map", window_buffer > 0, window_buffer);
    if window_buffer > 0 {
        let mut offset = 0u64;
        while offset < 96 * 64 * 4 {
            unsafe {
                core::ptr::write_volatile((window_buffer as u64 + offset) as *mut u32, 0x0000_ff00);
            }
            offset += 4;
        }
    }
    let create = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: 7,
        arg1: 900,
        arg2: 100,
        arg3: 64,
        arg4: 48,
        handle: 0,
    };
    send_and_ack(b"window-create", &create);
    let create_second = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: 8,
        arg1: 1000,
        arg2: 100,
        arg3: 32,
        arg4: 24,
        handle: 0,
    };
    send_and_ack(b"window-create-second", &create_second);
    let move_msg = sys::Message {
        kind: sys::MSG_WINDOW_MOVE,
        flags: 0,
        sender_pid: 0,
        arg0: 7,
        arg1: 920,
        arg2: 120,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"window-move", &move_msg);
    let resize_msg = sys::Message {
        kind: sys::MSG_WINDOW_RESIZE,
        flags: 0,
        sender_pid: 0,
        arg0: 7,
        arg1: 96,
        arg2: 64,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"window-resize", &resize_msg);
    let raise_msg = sys::Message {
        kind: sys::MSG_WINDOW_RAISE,
        flags: 0,
        sender_pid: 0,
        arg0: 7,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"window-raise", &raise_msg);
    let hide_msg = sys::Message {
        kind: sys::MSG_WINDOW_SHOW,
        flags: 0,
        sender_pid: 0,
        arg0: 7,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"window-hide", &hide_msg);
    let show_msg = sys::Message {
        kind: sys::MSG_WINDOW_SHOW,
        flags: 0,
        sender_pid: 0,
        arg0: 7,
        arg1: 1,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"window-show", &show_msg);
    let destroy_msg = sys::Message {
        kind: sys::MSG_WINDOW_DESTROY,
        flags: 0,
        sender_pid: 0,
        arg0: 7,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"window-destroy", &destroy_msg);
    let destroy_second = sys::Message {
        kind: sys::MSG_WINDOW_DESTROY,
        flags: 0,
        sender_pid: 0,
        arg0: 8,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"window-destroy-second", &destroy_second);
    if window_buffer > 0 {
        expect(b"window-shm-unmap", sys::shm_unmap(window_buffer as u64), 0);
    }
    expect(b"window-handle-close", sys::handle_close(0), 0);

    // Seal: refused while a writable mapping is live (owner and a receiver),
    // permanent after sealing, writable maps refused for the owner and for a
    // receiver, read-only maps still work, and the object is freed after the
    // last handle and mapping close.
    let seal_handle = sys::shm_create(96 * 64 * 4);
    check(b"shm-seal-create", seal_handle == 0, seal_handle);
    expect(b"shm-seal-bad-handle", sys::shm_seal_ro(999), -1);
    let seal_rw = sys::shm_map(seal_handle as u64);
    check(b"shm-seal-rw-map", seal_rw > 0, seal_rw);
    if seal_rw > 0 {
        unsafe {
            core::ptr::write_volatile(seal_rw as *mut u32, 0x5ea1_0001);
        }
    }
    expect(
        b"shm-seal-refused-owner-writable",
        sys::shm_seal_ro(seal_handle as u64),
        -3,
    );
    expect(b"shm-seal-owner-unmap", sys::shm_unmap(seal_rw as u64), 0);

    // Pass the handle to the compositor (receiver). The compositor maps the
    // buffer writable for the window; seal must be refused while that mapping
    // is live.
    let seal_create = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: 9,
        arg1: 1000,
        arg2: 100,
        arg3: 64,
        arg4: 48,
        handle: seal_handle as u64,
    };
    send_and_ack(b"shm-seal-window-create", &seal_create);
    expect(
        b"shm-seal-refused-receiver-writable",
        sys::shm_seal_ro(seal_handle as u64),
        -3,
    );
    let seal_destroy = sys::Message {
        kind: sys::MSG_WINDOW_DESTROY,
        flags: 0,
        sender_pid: 0,
        arg0: 9,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    send_and_ack(b"shm-seal-window-destroy", &seal_destroy);

    expect(b"shm-seal", sys::shm_seal_ro(seal_handle as u64), 0);
    expect(b"shm-seal-again", sys::shm_seal_ro(seal_handle as u64), 0);
    expect(
        b"shm-map-after-seal-owner-writable-denied",
        sys::shm_map(seal_handle as u64),
        -3,
    );
    let seal_ro = sys::shm_map_read_only(seal_handle as u64);
    check(b"shm-map-after-seal-readonly", seal_ro > 0, seal_ro);
    if seal_ro > 0 {
        let value = unsafe { core::ptr::read_volatile(seal_ro as *const u32) };
        check(b"shm-map-after-seal-content", value == 0x5ea1_0001, value as i64);
    }
    // Pass the sealed handle to the compositor again. Its writable map must
    // be refused with -3, so the create fails.
    let sealed_create = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: sys::MSG_FLAG_PASS_HANDLE,
        sender_pid: 0,
        arg0: 10,
        arg1: 1000,
        arg2: 100,
        arg3: 64,
        arg4: 48,
        handle: seal_handle as u64,
    };
    let sealed_sent = sys::channel_send(0, &sealed_create);
    let mut sealed_ack = sys::Message::EMPTY;
    let sealed_recv = sys::channel_recv(&mut sealed_ack);
    check(
        b"shm-map-after-seal-receiver-writable-denied",
        sealed_sent == 0
            && sealed_recv == 0
            && sealed_ack.kind == sys::MSG_ACK
            && sealed_ack.arg1 as i64 != 0,
        sealed_ack.arg1 as i64,
    );
    // The handle still works after the receiver's refused request: close the
    // handle so the read-only mapping is the last reference, read the content,
    // then unmap and release the object.
    expect(b"shm-seal-handle-close", sys::handle_close(seal_handle as u64), 0);
    if seal_ro > 0 {
        let value = unsafe { core::ptr::read_volatile(seal_ro as *const u32) };
        check(b"shm-seal-after-handle-close", value == 0x5ea1_0001, value as i64);
        expect(b"shm-seal-unmap", sys::shm_unmap(seal_ro as u64), 0);
    }

    // Queue-full error: eight invalid window requests make the compositor
    // send eight ACKs without this process receiving them; the ninth ACK
    // must fail with -4 in the compositor. Then drain the eight ACKs.
    let invalid = sys::Message {
        kind: sys::MSG_WINDOW_CREATE,
        flags: 0,
        sender_pid: 0,
        arg0: 1,
        arg1: 0,
        arg2: 0,
        arg3: 0,
        arg4: 0,
        handle: 0,
    };
    let mut sent = 0u64;
    while sent < 8 {
        let result = sys::channel_send(0, &invalid);
        if result != 0 {
            break;
        }
        sent += 1;
    }
    check(b"queue-fill-send-eight", sent == 8, sent as i64);
    // Let the compositor consume the eight requests and fill this process's
    // reply queue with eight ACKs, then send a ninth request whose ACK must
    // fail with -4 in the compositor.
    sys::sleep_ticks(8);
    let ninth = sys::channel_send(0, &invalid);
    check(b"queue-overflow-send-ninth", ninth == 0, ninth);
    sys::sleep_ticks(8);
    let mut acks = 0u64;
    let mut ack_ok = true;
    while acks < 8 {
        let mut ack = sys::Message::EMPTY;
        let result = sys::channel_recv(&mut ack);
        if result != 0 || ack.kind != sys::MSG_ACK || ack.arg1 as i64 != -1 {
            ack_ok = false;
            break;
        }
        acks += 1;
    }
    check(b"queue-drain-eight-acks", ack_ok && acks == 8, acks as i64);

    let failed = *failures();
    put(b"FORGEFRAME: m4a probe ");
    if failed == 0 {
        put(b"PASS");
    } else {
        put(b"FAIL");
    }
    put(b" failures=");
    put_u64(failed);
    put(b"\r\n");
    sys::exit(if failed == 0 { 0 } else { 1 })
}
