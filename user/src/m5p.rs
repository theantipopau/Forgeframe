//! Forgeframe M5P gate driver: wait_event readiness, errors, blocking wakes,
//! EOF/broken pipe, kill while blocked, >10 KiB child output plus messages,
//! 10,000 wait/wake cycles and a tickless wait_event timeout.

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const CMD_SEND: u32 = 100;
const REPLY_KIND: u32 = 0x9001;
const PATH_CHILD: &[u8] = b"/disk/bin/child";
const ARG_CHILD: &[u8] = b"child\0";
const ARG_WRITER: &[u8] = b"writer\0";
const ARG_WAITER: &[u8] = b"waiter\0";
const ARG_PONG: &[u8] = b"pong\0";
const ARG_NOCHANNEL: &[u8] = b"nochannel\0";
const ARG_2: &[u8] = b"2\0";
const ARG_15: &[u8] = b"15\0";
const ARG_16: &[u8] = b"16\0";
const ARG_12288: &[u8] = b"12288\0";
const ARG_10000: &[u8] = b"10000\0";
const CYCLES: u64 = 10_000;
const KILLED_BY_PARENT_STATUS: u64 = 0x4000_0000_0000_0000 | 13;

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

fn put(bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let end = (offset + 200).min(bytes.len());
        let result = sys::write(1, &bytes[offset..end]);
        if result <= 0 {
            return;
        }
        offset += result as usize;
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
        put(&digits[count..count + 1]);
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

fn put_hex64(value: u64) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    put(b"0x");
    let mut nibble = 16i32;
    while nibble > 0 {
        nibble -= 1;
        put(&[HEX[((value >> (nibble * 4)) & 0xf) as usize]]);
    }
}

fn put_yes_no(value: bool) {
    put(if value { b"yes" } else { b"no" });
}

fn check(condition: bool, passed: &mut u64, total: &mut u64) -> bool {
    *total += 1;
    if condition {
        *passed += 1;
    }
    condition
}

fn ticks() -> u64 {
    let mut info = sys::SysInfo::ZERO;
    if sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64) == 0 {
        info.ticks
    } else {
        0
    }
}

fn idle_halts() -> u64 {
    let mut info = sys::SysInfo::ZERO;
    if sys::sysinfo_raw(&mut info, core::mem::size_of::<sys::SysInfo>() as u64) == 0 {
        info.idle_halts
    } else {
        0
    }
}

fn pattern(index: usize) -> u8 {
    ((index * 31 + 17) & 0xff) as u8
}

fn send_command(count: u64, interval: u64, first_delay: u64, base: u64) -> bool {
    let mut command = sys::Message::EMPTY;
    command.kind = CMD_SEND;
    command.arg0 = count;
    command.arg1 = interval;
    command.arg2 = first_delay;
    command.arg3 = base;
    sys::channel_send(0, &command) == 0
}

fn spawn_helper(argv: &[u64], stdio: &[i64; 3]) -> i64 {
    sys::spawn_stdio(PATH_CHILD, argv, stdio)
}

fn reap_wait(pid: i64) -> (bool, u64) {
    let mut status = 0u64;
    let mut tries = 0u32;
    loop {
        let result = sys::wait_nohang(pid as u64, &mut status as *mut u64 as u64);
        if result == 0 {
            return (true, status);
        }
        if result < 0 || tries >= 2000 {
            return (false, status);
        }
        tries += 1;
        sys::sleep_ticks(1);
    }
}

fn case_all() -> bool {
    let mut passed = 0u64;
    let mut total = 0u64;

    let open = sys::channel_open();
    check(open == 0, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user channel-open ret=");
    put_i64(open);
    put(b" pass=");
    put_yes_no(open == 0);
    put(b"\r\n");

    let mut err_pipe = [0u64; 2];
    let err_pipe_ok = sys::pipe(&mut err_pipe) == 0;
    let one = [err_pipe[0] as i64];

    // Error contract: all invalid arguments/fds fail before blocking and no
    // event is consumed; bad pointers return -2; no channel returns -3.
    let bad_args = sys::wait_event_raw(0, 0, 0, 5, 0) == -1
        && sys::wait_event_raw(0x1000, 32, 0, 0, 0) == -1
        && sys::wait_event_raw(0, 64, 0, 0, 0) == -1
        && err_pipe_ok
        && sys::wait_event_raw(0, 0, 0, 1, 0) == -1;
    check(bad_args, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user errors bad-args=");
    put_yes_no(bad_args);
    put(b"\r\n");

    let bad_fd_ret = sys::wait_event_raw(0x1000, 64, 0x10, 0, 0);
    let bad_msg_ret = sys::wait_event_raw(0x10, 64, 0, 0, 0);
    let bad_fd = [999i64];
    let bad_fd_val = sys::wait_event_raw(0, 0, bad_fd.as_ptr() as u64, 1, 0);
    let bad_console = sys::wait_event_raw(0, 0, [1i64].as_ptr() as u64, 1, 0);
    let bad_ptrs = bad_fd_ret == -2 && bad_msg_ret == -2 && bad_fd_val == -1 && bad_console == -1;
    check(bad_ptrs, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user errors bad-ptr-fds fds-ptr-ret=");
    put_i64(bad_fd_ret);
    put(b" msg-ptr-ret=");
    put_i64(bad_msg_ret);
    put(b" bad-fd-ret=");
    put_i64(bad_fd_val);
    put(b" console-ret=");
    put_i64(bad_console);
    put(b" pass=");
    put_yes_no(bad_ptrs);
    put(b"\r\n");

    // No-channel child: wait_event with msg_ptr != 0 must return -3.
    let argv_no = [ARG_CHILD.as_ptr() as u64, ARG_NOCHANNEL.as_ptr() as u64];
    let default_stdio = [-1i64, -1i64, -1i64];
    let no_pid = spawn_helper(&argv_no, &default_stdio);
    let (no_reaped, no_status) = if no_pid > 0 { reap_wait(no_pid) } else { (false, 1) };
    let no_ok = no_pid > 0 && no_reaped && no_status == 0;
    check(no_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user nochannel-child pid=");
    put_i64(no_pid);
    put(b" reaped=");
    put_yes_no(no_reaped);
    put(b" status=");
    put_u64(no_status);
    put(b" pass=");
    put_yes_no(no_ok);
    put(b"\r\n");

    // Poll and peek: msg_ptr = 0 reports a queued message without consuming it.
    let empty_poll = if err_pipe_ok {
        sys::wait_event_raw(0, 0, one.as_ptr() as u64, 1, 0)
    } else {
        -9
    };
    let mut msg = sys::Message::EMPTY;
    let no_message_poll = sys::wait_event(Some(&mut msg), &[], 0);
    let sent = send_command(1, 0, 0, 7);
    sys::sleep_ticks(3);
    let peek1 = sys::wait_event(None, &[], 0);
    let peek2 = sys::wait_event(None, &[], 0);
    let invalid_fd = [999i64];
    let invalid_with_msg =
        sys::wait_event_raw(&mut msg as *mut sys::Message as u64, 64, invalid_fd.as_ptr() as u64, 1, 0);
    let consumed = sys::wait_event(Some(&mut msg), &[], 0);
    let after_consume = sys::wait_event(None, &[], 0);
    let poll_ok = sent
        && empty_poll == 0
        && no_message_poll == 0
        && peek1 == 1
        && peek2 == 1
        && invalid_with_msg == -1
        && consumed == 1
        && msg.kind == REPLY_KIND
        && msg.arg0 == 7
        && after_consume == 0;
    check(poll_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user poll empty=");
    put_i64(empty_poll);
    put(b" nomessage=");
    put_i64(no_message_poll);
    put(b" peek1=");
    put_i64(peek1);
    put(b" peek2=");
    put_i64(peek2);
    put(b" invalid-with-msg=");
    put_i64(invalid_with_msg);
    put(b" consumed=");
    put_i64(consumed);
    put(b" tag=");
    put_u64(msg.arg0);
    put(b" after=");
    put_i64(after_consume);
    put(b" pass=");
    put_yes_no(poll_ok);
    put(b"\r\n");

    // Both ready at once: queued message + pipe data return bit0 | bit1.
    let sent_both = send_command(1, 0, 0, 8);
    sys::sleep_ticks(3);
    let wrote_both = if err_pipe_ok {
        sys::write(err_pipe[1], b"Q")
    } else {
        -9
    };
    let read_both = [err_pipe[0] as i64];
    let mut both_msg = sys::Message::EMPTY;
    let both_mask = sys::wait_event(Some(&mut both_msg), &read_both, 0);
    let mut both_byte = [0u8; 1];
    let both_read = sys::read(err_pipe[0], &mut both_byte);
    let both_ok = sent_both
        && wrote_both == 1
        && both_mask == 3
        && both_msg.kind == REPLY_KIND
        && both_msg.arg0 == 8
        && both_read == 1
        && both_byte[0] == b'Q';
    check(both_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user both-ready mask=");
    put_i64(both_mask);
    put(b" tag=");
    put_u64(both_msg.arg0);
    put(b" byte-read=");
    put_i64(both_read);
    put(b" pass=");
    put_yes_no(both_ok);
    put(b"\r\n");

    // Message arrives while blocked (u64::MAX = no timeout).
    let sent_blocked = send_command(1, 0, 20, 9);
    let t0 = ticks();
    let mut blocked_msg = sys::Message::EMPTY;
    let blocked_mask = sys::wait_event(Some(&mut blocked_msg), &[], u64::MAX);
    let t1 = ticks();
    let elapsed = t1.saturating_sub(t0);
    let blocked_ok = sent_blocked
        && blocked_mask == 1
        && blocked_msg.kind == REPLY_KIND
        && blocked_msg.arg0 == 9
        && elapsed >= 10;
    check(blocked_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user message-blocked mask=");
    put_i64(blocked_mask);
    put(b" tag=");
    put_u64(blocked_msg.arg0);
    put(b" elapsed=");
    put_u64(elapsed);
    put(b" pass=");
    put_yes_no(blocked_ok);
    put(b"\r\n");

    // Pipe data arrives while blocked, then EOF wakes the waiter.
    let mut p1 = [0u64; 2];
    let p1_ok = sys::pipe(&mut p1) == 0;
    let argv_w16 = [ARG_CHILD.as_ptr() as u64, ARG_WRITER.as_ptr() as u64, ARG_15.as_ptr() as u64, ARG_16.as_ptr() as u64];
    let stdio1 = [-1i64, p1[1] as i64, p1[1] as i64];
    let w1 = if p1_ok { spawn_helper(&argv_w16, &stdio1) } else { -1 };
    if p1_ok && w1 > 0 {
        let _ = sys::close(p1[1]);
    }
    let t0 = ticks();
    let p1_fds = [if p1_ok { p1[0] as i64 } else { -1 }];
    let p1_mask = sys::wait_event(None, &p1_fds, u64::MAX);
    let t1 = ticks();
    let p1_elapsed = t1.saturating_sub(t0);
    let mut p1_buf = [0u8; 16];
    let mut p1_got = 0usize;
    let mut p1_match = p1_ok && w1 > 0;
    while p1_got < 16 && p1_match {
        let n = sys::read(p1[0], &mut p1_buf[p1_got..]);
        if n <= 0 {
            p1_match = false;
            break;
        }
        p1_got += n as usize;
    }
    if p1_match {
        let mut i = 0usize;
        while i < 16 {
            if p1_buf[i] != pattern(i) {
                p1_match = false;
            }
            i += 1;
        }
    }
    let eof_mask = if p1_ok && w1 > 0 { sys::wait_event(None, &p1_fds, u64::MAX) } else { -9 };
    let mut eof_byte = [0u8; 1];
    let eof_read = if p1_ok && w1 > 0 { sys::read(p1[0], &mut eof_byte) } else { -9 };
    if p1_ok && w1 > 0 {
        let _ = sys::close(p1[0]);
    }
    let (w1_reaped, w1_status) = if w1 > 0 { reap_wait(w1) } else { (false, 1) };
    let p1_pass = p1_ok
        && w1 > 0
        && p1_mask == 2
        && p1_elapsed >= 8
        && p1_match
        && eof_mask == 2
        && eof_read == 0
        && w1_reaped
        && w1_status == 0;
    check(p1_pass, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user pipe-blocked mask=");
    put_i64(p1_mask);
    put(b" elapsed=");
    put_u64(p1_elapsed);
    put(b" bytes=");
    put_u64(p1_got as u64);
    put(b" eof-mask=");
    put_i64(eof_mask);
    put(b" eof-read=");
    put_i64(eof_read);
    put(b" child-status=");
    put_u64(w1_status);
    put(b" pass=");
    put_yes_no(p1_pass);
    put(b"\r\n");

    // Timeout: 0 = poll handled above; bounded tick timeout returns 0.
    let mut p2 = [0u64; 2];
    let p2_ok = sys::pipe(&mut p2) == 0;
    let p2_fds = [if p2_ok { p2[0] as i64 } else { -1 }];
    let t0 = ticks();
    let timeout_mask = if p2_ok {
        sys::wait_event(None, &p2_fds, 8)
    } else {
        -9
    };
    let t1 = ticks();
    let timeout_elapsed = t1.saturating_sub(t0);
    if p2_ok {
        let _ = sys::close(p2[1]);
        let _ = sys::close(p2[0]);
    }
    let timeout_ok = p2_ok && timeout_mask == 0 && timeout_elapsed >= 6;
    check(timeout_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user timeout mask=");
    put_i64(timeout_mask);
    put(b" elapsed=");
    put_u64(timeout_elapsed);
    put(b" pass=");
    put_yes_no(timeout_ok);
    put(b"\r\n");

    // EOF on a closed write end and broken pipe on a closed read end.
    let mut p3 = [0u64; 2];
    let p3_ok = sys::pipe(&mut p3) == 0;
    let p3_fds = [if p3_ok { p3[0] as i64 } else { -1 }];
    if p3_ok {
        let _ = sys::close(p3[1]);
    }
    let eof_poll = if p3_ok {
        sys::wait_event(None, &p3_fds, 0)
    } else {
        -9
    };
    let mut eof_buf = [0u8; 1];
    let eof_poll_read = if p3_ok {
        sys::read(p3[0], &mut eof_buf)
    } else {
        -9
    };
    if p3_ok {
        let _ = sys::close(p3[0]);
    }
    let eof_ok = p3_ok && eof_poll == 2 && eof_poll_read == 0;
    put(b"FORGEFRAME: m5p user eof mask=");
    put_i64(eof_poll);
    put(b" read=");
    put_i64(eof_poll_read);
    put(b" pass=");
    put_yes_no(eof_ok);
    put(b"\r\n");
    check(eof_ok, &mut passed, &mut total);

    let mut p4 = [0u64; 2];
    let p4_ok = sys::pipe(&mut p4) == 0;
    let p4_fds = [if p4_ok { p4[1] as i64 } else { -1 }];
    if p4_ok {
        let _ = sys::close(p4[0]);
    }
    let broken_poll = if p4_ok {
        sys::wait_event(None, &p4_fds, 0)
    } else {
        -9
    };
    let broken_write = if p4_ok {
        sys::write(p4[1], b"x")
    } else {
        -9
    };
    if p4_ok {
        let _ = sys::close(p4[1]);
    }
    let broken_ok = p4_ok && broken_poll == 2 && broken_write == sys::E_BROKEN_PIPE;
    check(broken_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user broken-pipe mask=");
    put_i64(broken_poll);
    put(b" write-ret=");
    put_i64(broken_write);
    put(b" pass=");
    put_yes_no(broken_ok);
    put(b"\r\n");

    if err_pipe_ok {
        let _ = sys::close(err_pipe[0]);
        let _ = sys::close(err_pipe[1]);
    }

    // Child prints 12288 bytes while the waiter also receives 30 messages.
    let mut p5 = [0u64; 2];
    let p5_ok = sys::pipe(&mut p5) == 0;
    let argv_w12k = [ARG_CHILD.as_ptr() as u64, ARG_WRITER.as_ptr() as u64, ARG_2.as_ptr() as u64, ARG_12288.as_ptr() as u64];
    let stdio5 = [-1i64, p5[1] as i64, p5[1] as i64];
    let w5 = if p5_ok { spawn_helper(&argv_w12k, &stdio5) } else { -1 };
    if p5_ok && w5 > 0 {
        let _ = sys::close(p5[1]);
    }
    let sent_many = send_command(30, 2, 1, 1000);
    let mut out_bytes = 0u64;
    let mut out_match = p5_ok && w5 > 0;
    let mut eof5 = false;
    let mut msgs = 0u64;
    let mut next_tag = 1000u64;
    let mut msg_match = true;
    let mut loops = 0u32;
    while out_match && (out_bytes < 12288 || msgs < 30 || !eof5) && loops < 20000 {
        loops += 1;
        let mut m = sys::Message::EMPTY;
        let r = if eof5 {
            sys::wait_event(Some(&mut m), &[], 5)
        } else {
            let watched = [p5[0] as i64];
            sys::wait_event(Some(&mut m), &watched, 5)
        };
        if r < 0 {
            out_match = false;
            break;
        }
        if r & 1 != 0 {
            if m.kind != REPLY_KIND || m.arg0 != next_tag {
                msg_match = false;
            } else {
                next_tag += 1;
                msgs += 1;
            }
        }
        if r & 2 != 0 && !eof5 {
            let mut buf = [0u8; 1024];
            let n = sys::read(p5[0], &mut buf);
            if n == 0 {
                eof5 = true;
            } else if n < 0 {
                out_match = false;
                break;
            } else {
                let count = n as usize;
                let mut i = 0usize;
                while i < count {
                    if buf[i] != pattern(out_bytes as usize + i) {
                        out_match = false;
                    }
                    i += 1;
                }
                out_bytes += count as u64;
            }
        }
    }
    if p5_ok && w5 > 0 {
        let _ = sys::close(p5[0]);
    }
    let (w5_reaped, w5_status) = if w5 > 0 { reap_wait(w5) } else { (false, 1) };
    let many_ok = p5_ok
        && sent_many
        && out_match
        && msg_match
        && out_bytes == 12288
        && msgs == 30
        && eof5
        && w5_reaped
        && w5_status == 0;
    check(many_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user many-output bytes=");
    put_u64(out_bytes);
    put(b" messages=");
    put_u64(msgs);
    put(b" eof=");
    put_yes_no(eof5);
    put(b" loops=");
    put_u64(loops as u64);
    put(b" child-status=");
    put_u64(w5_status);
    put(b" pass=");
    put_yes_no(many_ok);
    put(b"\r\n");

    // Kill a child while it is blocked in wait_event; process list shows state 13.
    let mut p6 = [0u64; 2];
    let p6_ok = sys::pipe(&mut p6) == 0;
    let argv_wait = [ARG_CHILD.as_ptr() as u64, ARG_WAITER.as_ptr() as u64];
    let stdio6 = [if p6_ok { p6[0] as i64 } else { -1 }, -1i64, -1i64];
    let w6 = if p6_ok { spawn_helper(&argv_wait, &stdio6) } else { -1 };
    if p6_ok && w6 > 0 {
        let _ = sys::close(p6[0]);
    }
    sys::sleep_ticks(10);
    let mut entries = [sys::ProcessEntry::ZERO; 8];
    let count = sys::process_list(&mut entries);
    let mut child_state = 0u64;
    let mut i = 0usize;
    while i < count.max(0) as usize && i < 8 {
        if entries[i].pid == w6 as u64 {
            child_state = entries[i].state;
        }
        i += 1;
    }
    let kill_ret = if w6 > 0 { sys::kill(w6 as u64) } else { -1 };
    let (w6_reaped, w6_status) = if w6 > 0 { reap_wait(w6) } else { (false, 1) };
    if p6_ok {
        let _ = sys::close(p6[1]);
    }
    let kill_ok = p6_ok
        && w6 > 0
        && child_state == 13
        && kill_ret == 0
        && w6_reaped
        && w6_status == KILLED_BY_PARENT_STATUS;
    check(kill_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user kill-blocked child=");
    put_i64(w6);
    put(b" state=");
    put_u64(child_state);
    put(b" kill-ret=");
    put_i64(kill_ret);
    put(b" reaped=");
    put_yes_no(w6_reaped);
    put(b" status=");
    put_hex64(w6_status);
    put(b" pass=");
    put_yes_no(kill_ok);
    put(b"\r\n");

    // 10,000 wait_event/wake cycles: parent and pong helper bounce one byte
    // per cycle through two pipes; then verify a wait_event tick deadline is
    // part of tickless idle (idle halts rise and the timeout expires on time).
    let mut to_child = [0u64; 2];
    let mut from_child = [0u64; 2];
    let pipes_ok = sys::pipe(&mut to_child) == 0 && sys::pipe(&mut from_child) == 0;
    let argv_pong = [ARG_CHILD.as_ptr() as u64, ARG_PONG.as_ptr() as u64, ARG_10000.as_ptr() as u64];
    let stdio_pong = [
        if pipes_ok { to_child[0] as i64 } else { -1 },
        if pipes_ok { from_child[1] as i64 } else { -1 },
        if pipes_ok { from_child[1] as i64 } else { -1 },
    ];
    let pong_pid = if pipes_ok {
        spawn_helper(&argv_pong, &stdio_pong)
    } else {
        -1
    };
    if pipes_ok && pong_pid > 0 {
        let _ = sys::close(to_child[0]);
        let _ = sys::close(from_child[1]);
    }
    let mut cycles = 0u64;
    let mut cycles_ok = pipes_ok && pong_pid > 0;
    let mut c = 0u64;
    while c < CYCLES && cycles_ok {
        let out = [b'a' + (c % 26) as u8];
        if sys::write(to_child[1], &out) != 1 {
            cycles_ok = false;
            break;
        }
        let watch = [from_child[0] as i64];
        if sys::wait_event(None, &watch, u64::MAX) != 2 {
            cycles_ok = false;
            break;
        }
        let mut back = [0u8; 1];
        if sys::read(from_child[0], &mut back) != 1 || back[0] != out[0] {
            cycles_ok = false;
            break;
        }
        cycles += 1;
        c += 1;
    }
    if pipes_ok && pong_pid > 0 {
        let _ = sys::close(to_child[1]);
        let _ = sys::close(from_child[0]);
    }
    let (pong_reaped, pong_status) = if pong_pid > 0 { reap_wait(pong_pid) } else { (false, 1) };
    let cycles_pass = cycles_ok && cycles == CYCLES && pong_reaped && pong_status == 0;
    check(cycles_pass, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user cycles count=");
    put_u64(cycles);
    put(b" child-status=");
    put_u64(pong_status);
    put(b" pass=");
    put_yes_no(cycles_pass);
    put(b"\r\n");

    let mut p_idle = [0u64; 2];
    let idle_pipe_ok = sys::pipe(&mut p_idle) == 0;
    let watch_idle = [if idle_pipe_ok { p_idle[0] as i64 } else { -1 }];
    let halts_before = idle_halts();
    let t0 = ticks();
    let idle_mask = if idle_pipe_ok {
        sys::wait_event(None, &watch_idle, 5)
    } else {
        -9
    };
    let t1 = ticks();
    let halts_after = idle_halts();
    let idle_elapsed = t1.saturating_sub(t0);
    let halt_delta = halts_after.saturating_sub(halts_before);
    if idle_pipe_ok {
        let _ = sys::close(p_idle[1]);
        let _ = sys::close(p_idle[0]);
    }
    let idle_ok = idle_pipe_ok && idle_mask == 0 && idle_elapsed >= 4 && halt_delta >= 1;
    check(idle_ok, &mut passed, &mut total);
    put(b"FORGEFRAME: m5p user tickless-wait mask=");
    put_i64(idle_mask);
    put(b" elapsed=");
    put_u64(idle_elapsed);
    put(b" idle-halts-before=");
    put_u64(halts_before);
    put(b" idle-halts-after=");
    put_u64(halts_after);
    put(b" idle-halts-delta=");
    put_u64(halt_delta);
    put(b" pass=");
    put_yes_no(idle_ok);
    put(b"\r\n");

    let ok = passed == total;
    put(b"FORGEFRAME: m5p user driver checks=");
    put_u64(total);
    put(b" passed=");
    put_u64(passed);
    put(b" cycles=");
    put_u64(cycles);
    put(b" idle-halts-delta=");
    put_u64(halt_delta);
    put(b" idle-ok=");
    put_yes_no(idle_ok);
    put(b" pass=");
    put_yes_no(ok);
    put(b"\r\n");
    ok
}

#[no_mangle]
pub extern "C" fn user_main(_case: u64) -> ! {
    let ok = case_all();
    sys::exit(if ok { 0 } else { 1 });
}
