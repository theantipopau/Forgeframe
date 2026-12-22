//! Forgeframe M5C gate driver: FAT32 wall-clock timestamps/stat, process list,
//! kill permissions and shutdown/restart.
//! Case 1 (first boot, shell role): timestamps, host-file preservation, rename
//! created time, seconds-apart ordering, stat/readdir metadata, process list,
//! CPU-tick rise, shell kill of a spawned child, refusal to kill the
//! compositor, non-shell child refusals, then write a marker and restart.
//! Case 2 (second boot): start a file copy, leave it open, call shutdown(1).

#![no_std]
#![no_main]

#[path = "sys.rs"]
mod sys;

use core::arch::global_asm;

const PATH_BUSY: &[u8] = b"/disk/bin/busy";
const PATH_CHILD: &[u8] = b"/disk/bin/child";
const ARG_BUSY: &[u8] = b"busy\0";
const ARG_CHILD: &[u8] = b"child\0";
const KILLED_BY_SHELL_STATUS: u64 = 0x4000_0000_0000_0000 | 14;
const COPY_BYTES: usize = 8192;

static mut COPY_BUF: [u8; COPY_BYTES] = [0; COPY_BYTES];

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

fn put_hex32(value: u32) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    put(b"0x");
    let mut nibble = 8i32;
    while nibble > 0 {
        nibble -= 1;
        put(&[HEX[((value >> (nibble * 4)) & 0xf) as usize]]);
    }
}

fn put_yes_no(value: bool) {
    put(if value { b"yes" } else { b"no" });
}

fn value_str(value: u64) -> &'static str {
    let mut digits = [0u8; 20];
    let mut count = 0usize;
    if value == 0 {
        return "0";
    }
    let mut v = value;
    while v != 0 && count < 20 {
        digits[count] = b'0' + (v % 10) as u8;
        v /= 10;
        count += 1;
    }
    // Return a static lifetime slice only for small values is not possible
    // without allocation; callers use put_u64 instead. This helper is unused.
    let _ = digits;
    ""
}

fn write_all(path: &[u8], data: &[u8]) -> bool {
    let fd = sys::open_flags(path, sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd < 0 {
        return false;
    }
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + 100).min(data.len());
        let n = sys::write(fd as u64, &data[offset..end]);
        if n <= 0 {
            let _ = sys::close(fd as u64);
            return false;
        }
        offset += n as usize;
    }
    sys::close(fd as u64) == 0
}

fn stat_of(path: &[u8]) -> Option<sys::VfsStat> {
    let mut s = sys::VfsStat::ZERO;
    if sys::stat(path, &mut s) == 0 {
        Some(s)
    } else {
        None
    }
}

fn decode_fields(dos: u32) -> (u32, u32, u32, u32, u32, u32) {
    let date = dos >> 16;
    let time = dos & 0xffff;
    let year = 1980 + (date >> 9);
    let month = (date >> 5) & 0xf;
    let day = date & 0x1f;
    let hour = time >> 11;
    let minute = (time >> 5) & 0x3f;
    let second = (time & 0x1f) * 2;
    (year, month, day, hour, minute, second)
}

fn valid_dos(dos: u64) -> bool {
    let value = dos as u32;
    let (y, m, d, h, mi, s) = decode_fields(value);
    (1980..=2107).contains(&y)
        && (1..=12).contains(&m)
        && (1..=31).contains(&d)
        && h < 24
        && mi < 60
        && s < 60
}

fn plausible_current(dos: u64) -> bool {
    if dos == 0 {
        return false;
    }
    let (y, m, d, h, _mi, _s) = decode_fields(dos as u32);
    // Gate RTC base is 2026-12-17T00:00:00Z; +10:00 gives 2026-12-17 10:xx.
    y == 2026 && m == 12 && d == 17 && h == 10
}

fn list_processes() -> ([sys::ProcessEntry; 8], i64) {
    let mut entries = [sys::ProcessEntry::ZERO; 8];
    let count = sys::process_list(&mut entries);
    (entries, count)
}

fn case_first() -> bool {
    let mut passed = 0u64;
    let mut total = 0u64;

    // 1. Host-made image file keeps its exact original dates.
    let host_ok = match stat_of(b"/disk/host.txt") {
        Some(s) => {
            let created = ((s.created_dos & 0xffff_ffff) as u32)
                == ((0x5864u32 << 16) | 0x28c4u32);
            let modified = ((s.modified_dos & 0xffff_ffff) as u32)
                == ((0x5864u32 << 16) | 0x28c4u32);
            let access = ((s.accessed_dos & 0xffff_ffff) as u32) == (0x5864u32 << 16);
            let ok = created && modified && access && (s.attributes & 0x20) != 0;
            put(b"FORGEFRAME: m5c user host-file created-dos=");
            put_hex32(s.created_dos as u32);
            put(b" modified-dos=");
            put_hex32(s.modified_dos as u32);
            put(b" accessed-dos=");
            put_hex32(s.accessed_dos as u32);
            put(b" attr=");
            put_hex32(s.attributes as u32);
            put(b" preserved=");
            put_yes_no(ok);
            put(b"\r\n");
            ok
        }
        None => {
            put(b"FORGEFRAME: m5c user host-file stat-failed\r\n");
            false
        }
    };
    total += 1;
    if host_ok {
        passed += 1;
    }

    // 2. New file carries plausible current wall-clock dates.
    let created_ok = write_all(b"/disk/new-a.txt", b"alpha timestamp\n");
    let new_stat = if created_ok {
        stat_of(b"/disk/new-a.txt")
    } else {
        None
    };
    let new_ok = match new_stat {
        Some(s) => {
            let ok = s.size == 16
                && valid_dos(s.created_dos)
                && valid_dos(s.modified_dos)
                && s.accessed_dos != 0
                && plausible_current(s.created_dos)
                && plausible_current(s.modified_dos)
                && (s.attributes & 0x20) != 0;
            put(b"FORGEFRAME: m5c user new-file size=");
            put_u64(s.size);
            put(b" created-dos=");
            put_hex32(s.created_dos as u32);
            put(b" modified-dos=");
            put_hex32(s.modified_dos as u32);
            put(b" accessed-dos=");
            put_hex32(s.accessed_dos as u32);
            put(b" attr=");
            put_hex32(s.attributes as u32);
            put(b" pass=");
            put_yes_no(ok);
            put(b"\r\n");
            ok
        }
        None => {
            put(b"FORGEFRAME: m5c user new-file stat-failed pass=no\r\n");
            false
        }
    };
    total += 1;
    if new_ok {
        passed += 1;
    }

    // 3. readdir metadata trailer matches stat.
    let mut readdir_ok = false;
    let dir_fd = sys::open_flags(b"/disk", sys::O_READ | sys::O_DIRECTORY);
    if dir_fd >= 0 {
        let mut buf = [0u8; 300];
        let mut index = 0u64;
        loop {
            let n = sys::readdir_fd(dir_fd as u64, index, &mut buf);
            if n <= 0 {
                break;
            }
            let name = &buf[..n as usize];
            if name == b"new-a.txt" && new_stat.is_some() {
                let s = new_stat.unwrap();
                let meta_off = n as usize + 1;
                if meta_off + 8 <= buf.len() {
                    let meta = &buf[meta_off..meta_off + 8];
                    let modified = u32::from_le_bytes([meta[0], meta[1], meta[2], meta[3]]);
                    let attr = meta[4];
                    readdir_ok = modified == s.modified_dos as u32
                        && attr == s.attributes as u8
                        && meta[5] == 0
                        && meta[6] == 0
                        && meta[7] == 0;
                    put(b"FORGEFRAME: m5c user readdir name=new-a.txt modified-dos=");
                    put_hex32(modified);
                    put(b" attr=0x");
                    put_hex32(attr as u32);
                    put(b" pass=");
                    put_yes_no(readdir_ok);
                    put(b"\r\n");
                }
                break;
            }
            index += 1;
        }
        let _ = sys::close(dir_fd as u64);
    }
    if !readdir_ok {
        put(b"FORGEFRAME: m5c user readdir metadata-missing pass=no\r\n");
    }
    total += 1;
    if readdir_ok {
        passed += 1;
    }

    // 4. mkdir sets directory attributes and current dates.
    let mkdir_ret = sys::mkdir(b"/disk/newdir");
    let dir_ok = match stat_of(b"/disk/newdir") {
        Some(s) => {
            let ok = mkdir_ret == 0
                && s.kind == 2
                && (s.attributes & 0x10) != 0
                && valid_dos(s.created_dos)
                && valid_dos(s.modified_dos)
                && plausible_current(s.created_dos);
            put(b"FORGEFRAME: m5c user mkdir ret=");
            put_i64(mkdir_ret);
            put(b" kind=");
            put_u64(s.kind);
            put(b" attr=");
            put_hex32(s.attributes as u32);
            put(b" created-dos=");
            put_hex32(s.created_dos as u32);
            put(b" pass=");
            put_yes_no(ok);
            put(b"\r\n");
            ok
        }
        None => {
            put(b"FORGEFRAME: m5c user mkdir stat-failed pass=no\r\n");
            false
        }
    };
    total += 1;
    if dir_ok {
        passed += 1;
    }

    // 5. Two files written seconds apart order by modified DOS time.
    let wrote_old = write_all(b"/disk/first.txt", b"first\n");
    let old_before = stat_of(b"/disk/first.txt");
    sys::sleep_ticks(350);
    let wrote_new = write_all(b"/disk/second.txt", b"second\n");
    let old_after = stat_of(b"/disk/first.txt");
    let second = stat_of(b"/disk/second.txt");
    let order_ok = match (wrote_old, old_before, wrote_new, old_after, second) {
        (true, Some(before), true, Some(after), Some(second)) => {
            let first_mod = after.modified_dos as u32;
            let second_mod = second.modified_dos as u32;
            let ok = second_mod > first_mod
                && second_mod >= before.modified_dos as u32
                && (second_mod & 0xffff) != (first_mod & 0xffff);
            put(b"FORGEFRAME: m5c user ordering first-modified=");
            put_hex32(first_mod);
            put(b" second-modified=");
            put_hex32(second_mod);
            put(b" second-greater=");
            put_yes_no(ok);
            put(b" pass=");
            put_yes_no(ok);
            put(b"\r\n");
            ok
        }
        _ => {
            put(b"FORGEFRAME: m5c user ordering setup-failed pass=no\r\n");
            false
        }
    };
    total += 1;
    if order_ok {
        passed += 1;
    }

    // 6. Write updates modified time; rename keeps created time; truncate updates.
    let rename_ok = match stat_of(b"/disk/first.txt") {
        Some(before) => {
            sys::sleep_ticks(350);
            let renamed = sys::rename(b"/disk/first.txt", b"/disk/renamed.txt");
            match stat_of(b"/disk/renamed.txt") {
                Some(after) => {
                    let trunc_fd = sys::open_flags(
                        b"/disk/renamed.txt",
                        sys::O_WRITE | sys::O_TRUNC,
                    );
                    let trunc_ret = if trunc_fd >= 0 {
                        sys::close(trunc_fd as u64)
                    } else {
                        trunc_fd
                    };
                    let after_trunc = stat_of(b"/disk/renamed.txt");
                    let created_kept = after.created_dos == before.created_dos;
                    let modified_advanced = (after.modified_dos as u32) > (before.modified_dos as u32);
                    let trunc_ok = match after_trunc {
                        Some(t) => {
                            trunc_ret == 0
                                && t.size == 0
                                && t.created_dos == before.created_dos
                                && t.modified_dos != 0
                                && plausible_current(t.modified_dos)
                        }
                        None => false,
                    };
                    let ok = renamed == 0
                        && created_kept
                        && modified_advanced
                        && trunc_ok
                        && stat_of(b"/disk/first.txt").is_none();
                    put(b"FORGEFRAME: m5c user rename-created-before=");
                    put_hex32(before.created_dos as u32);
                    put(b" after=");
                    put_hex32(after.created_dos as u32);
                    put(b" modified-before=");
                    put_hex32(before.modified_dos as u32);
                    put(b" modified-after=");
                    put_hex32(after.modified_dos as u32);
                    put(b" created-kept=");
                    put_yes_no(created_kept);
                    put(b" modified-advanced=");
                    put_yes_no(modified_advanced);
                    put(b" truncate-ret=");
                    put_i64(trunc_ret);
                    put(b" pass=");
                    put_yes_no(ok);
                    put(b"\r\n");
                    ok
                }
                None => {
                    put(b"FORGEFRAME: m5c user rename stat-failed pass=no\r\n");
                    false
                }
            }
        }
        None => false,
    };
    total += 1;
    if rename_ok {
        passed += 1;
    }

    // 6b. set_attr sets hidden, system and read-only on a file and a folder;
    // other bits, /ram and missing paths are refused.
    let both = sys::ATTR_READ_ONLY | sys::ATTR_HIDDEN | sys::ATTR_SYSTEM;
    let set_file = sys::set_attr(b"/disk/new-a.txt", both);
    let set_dir = sys::set_attr(b"/disk/newdir", both);
    let file_after = stat_of(b"/disk/new-a.txt");
    let dir_after = stat_of(b"/disk/newdir");
    let mut readdir_file_attr = 0u8;
    let mut readdir_dir_attr = 0u8;
    let attr_fd = sys::open_flags(b"/disk", sys::O_READ | sys::O_DIRECTORY);
    if attr_fd >= 0 {
        let mut buf = [0u8; 300];
        let mut index = 0u64;
        loop {
            let n = sys::readdir_fd(attr_fd as u64, index, &mut buf);
            if n <= 0 {
                break;
            }
            let name = &buf[..n as usize];
            let meta_off = n as usize + 1;
            if meta_off + 8 <= buf.len() {
                let attr = buf[meta_off + 4];
                if name == b"new-a.txt" {
                    readdir_file_attr = attr;
                }
                if name == b"newdir" {
                    readdir_dir_attr = attr;
                }
            }
            index += 1;
        }
        let _ = sys::close(attr_fd as u64);
    }
    let file_ok = match file_after {
        Some(s) => {
            s.kind == 1
                && (s.attributes & 0x27) == 0x27
                && (s.attributes & 0x10) == 0
                && readdir_file_attr == s.attributes as u8
        }
        None => false,
    };
    let dir_ok = match dir_after {
        Some(s) => {
            s.kind == 2
                && (s.attributes & 0x17) == 0x17
                && (s.attributes & 0x20) == 0
                && readdir_dir_attr == s.attributes as u8
        }
        None => false,
    };
    let bad_archive = sys::set_attr(b"/disk/host.txt", 0x20);
    let bad_label = sys::set_attr(b"/disk/host.txt", 0x08);
    let bad_dirbit = sys::set_attr(b"/disk/host.txt", 0x10);
    let host_after = stat_of(b"/disk/host.txt");
    let host_unchanged = host_after.map_or(false, |s| (s.attributes & 0x27) == 0x20);
    let ram_ret = sys::set_attr(b"/ram/hello.txt", sys::ATTR_HIDDEN);
    let mount_ret = sys::set_attr(b"/disk", sys::ATTR_HIDDEN);
    let missing_ret = sys::set_attr(b"/disk/does-not-exist", sys::ATTR_HIDDEN);
    let empty_ret = sys::set_attr(b"", sys::ATTR_HIDDEN);
    let refusals_ok = bad_archive == -1
        && bad_label == -1
        && bad_dirbit == -1
        && host_unchanged
        && ram_ret == -3
        && mount_ret == -3
        && missing_ret == -5
        && empty_ret == -1;
    let set_attr_ok = set_file == 0 && set_dir == 0 && file_ok && dir_ok && refusals_ok;
    put(b"FORGEFRAME: m5c user set-attr file-ret=");
    put_i64(set_file);
    put(b" dir-ret=");
    put_i64(set_dir);
    put(b" file-attr=");
    put_hex32(file_after.map_or(0, |s| s.attributes as u32));
    put(b" readdir-file-attr=");
    put_hex32(readdir_file_attr as u32);
    put(b" dir-attr=");
    put_hex32(dir_after.map_or(0, |s| s.attributes as u32));
    put(b" readdir-dir-attr=");
    put_hex32(readdir_dir_attr as u32);
    put(b" bad-archive=");
    put_i64(bad_archive);
    put(b" bad-label=");
    put_i64(bad_label);
    put(b" bad-dirbit=");
    put_i64(bad_dirbit);
    put(b" host-unchanged=");
    put_yes_no(host_unchanged);
    put(b" ram=");
    put_i64(ram_ret);
    put(b" mount=");
    put_i64(mount_ret);
    put(b" missing=");
    put_i64(missing_ret);
    put(b" empty=");
    put_i64(empty_ret);
    put(b" pass=");
    put_yes_no(set_attr_ok);
    put(b"\r\n");
    total += 1;
    if set_attr_ok {
        passed += 1;
    }

    // 7. Process list matches known processes (driver + compositor).
    let (entries, count) = list_processes();
    let self_pid = sys::getpid() as u64;
    let mut self_found = false;
    let mut compositor_pid = 0u64;
    let mut listed = 0u64;
    if count > 0 {
        for i in 0..count as usize {
            let e = entries[i];
            if e.pid == 0 {
                continue;
            }
            listed += 1;
            put(b"FORGEFRAME: m5c user proc pid=");
            put_u64(e.pid);
            put(b" parent=");
            put_u64(e.parent);
            put(b" name=");
            put(e.name_str().as_bytes());
            put(b" state=");
            put_u64(e.state);
            put(b" pages=");
            put_u64(e.pages);
            put(b" cpu-ticks=");
            put_u64(e.cpu_ticks);
            put(b"\r\n");
            if e.pid == self_pid && e.name_str() == "m5c-driver" {
                self_found = e.parent == 0 && e.pages > 0 && (e.state == 1 || e.state == 2);
            }
            if e.name_str() == "compositor" {
                compositor_pid = e.pid;
            }
        }
    }
    let list_ok = count >= 2
        && listed == count as u64
        && self_found
        && compositor_pid != 0;
    put(b"FORGEFRAME: m5c user process-list count=");
    put_i64(count);
    put(b" self=");
    put_u64(self_pid);
    put(b" self-found=");
    put_yes_no(self_found);
    put(b" compositor=");
    put_u64(compositor_pid);
    put(b" pass=");
    put_yes_no(list_ok);
    put(b"\r\n");
    total += 1;
    if list_ok {
        passed += 1;
    }

    // 8. CPU ticks rise for a busy spawned process; shell kills it.
    let argv = [ARG_BUSY.as_ptr() as u64];
    let stdio = [-1i64, -1i64, -1i64];
    let busy_pid = sys::spawn_stdio(PATH_BUSY, &argv, &stdio);
    let mut ticks1 = 0u64;
    let mut ticks2 = 0u64;
    let mut busy_found = false;
    if busy_pid > 0 {
        sys::sleep_ticks(40);
        let (entries1, _) = list_processes();
        for e in entries1.iter() {
            if e.pid == busy_pid as u64 {
                busy_found = true;
                ticks1 = e.cpu_ticks;
            }
        }
        sys::sleep_ticks(60);
        let (entries2, _) = list_processes();
        for e in entries2.iter() {
            if e.pid == busy_pid as u64 {
                ticks2 = e.cpu_ticks;
            }
        }
    }
    let ticks_ok = busy_found && ticks2 > ticks1;
    put(b"FORGEFRAME: m5c user cpu-ticks pid=");
    put_i64(busy_pid);
    put(b" first=");
    put_u64(ticks1);
    put(b" second=");
    put_u64(ticks2);
    put(b" rose=");
    put_yes_no(ticks2 > ticks1);
    put(b" pass=");
    put_yes_no(ticks_ok);
    put(b"\r\n");
    total += 1;
    if ticks_ok {
        passed += 1;
    }

    let kill_ret = if busy_pid > 0 {
        sys::kill(busy_pid as u64)
    } else {
        -1
    };
    let mut status = 0u64;
    let mut reaped = false;
    if busy_pid > 0 && kill_ret == 0 {
        for _ in 0..200 {
            let r = sys::wait_nohang(busy_pid as u64, &mut status as *mut u64 as u64);
            if r == 0 {
                reaped = true;
                break;
            }
            sys::sleep_ticks(1);
        }
    }
    let kill_ok = kill_ret == 0 && reaped && status == KILLED_BY_SHELL_STATUS;
    put(b"FORGEFRAME: m5c user shell-kill target=");
    put_i64(busy_pid);
    put(b" ret=");
    put_i64(kill_ret);
    put(b" reaped=");
    put_yes_no(reaped);
    put(b" status=");
    put_hex32((status & 0xffff_ffff) as u32);
    put(b" status-reason=");
    put_u64(status & 0xffff);
    put(b" pass=");
    put_yes_no(kill_ok);
    put(b"\r\n");
    total += 1;
    if kill_ok {
        passed += 1;
    }

    // 9. Shell cannot kill the compositor (system process).
    let comp_kill = if compositor_pid != 0 {
        sys::kill(compositor_pid)
    } else {
        0
    };
    let comp_refused = compositor_pid != 0 && comp_kill == sys::E_NOT_PERMITTED;
    put(b"FORGEFRAME: m5c user kill-compositor target=");
    put_u64(compositor_pid);
    put(b" ret=");
    put_i64(comp_kill);
    put(b" expected=-3 pass=");
    put_yes_no(comp_refused);
    put(b"\r\n");
    total += 1;
    if comp_refused {
        passed += 1;
    }

    // 10. Non-shell caller (spawned child) is refused shutdown and system kill.
    let child_argv = [ARG_CHILD.as_ptr() as u64];
    let child_pid = sys::spawn_stdio(PATH_CHILD, &child_argv, &stdio);
    let mut child_status = 0u64;
    let mut child_reaped = false;
    if child_pid > 0 {
        for _ in 0..400 {
            let r = sys::wait_nohang(child_pid as u64, &mut child_status as *mut u64 as u64);
            if r == 0 {
                child_reaped = true;
                break;
            }
            sys::sleep_ticks(1);
        }
    }
    let child_ok = child_pid > 0 && child_reaped && child_status == 0;
    put(b"FORGEFRAME: m5c user non-shell-child pid=");
    put_i64(child_pid);
    put(b" reaped=");
    put_yes_no(child_reaped);
    put(b" status=");
    put_u64(child_status);
    put(b" pass=");
    put_yes_no(child_ok);
    put(b"\r\n");
    total += 1;
    if child_ok {
        passed += 1;
    }

    // 11. Marker and restart through the shell-only syscall.
    let marker_ok = write_all(b"/disk/restart-marker", b"m5c restart marker\n");
    let all_ok = passed == total && marker_ok;
    put(b"FORGEFRAME: m5c user first-boot checks=");
    put_u64(total);
    put(b" passed=");
    put_u64(passed);
    put(b" marker=");
    put_yes_no(marker_ok);
    put(b" pass=");
    put_yes_no(all_ok);
    put(b"\r\n");
    if !all_ok {
        return false;
    }
    put(b"FORGEFRAME: m5c user calling shutdown mode=2 restart\r\n");
    let ret = sys::shutdown(2);
    put(b"FORGEFRAME: m5c user shutdown-restart returned=");
    put_i64(ret);
    put(b"\r\n");
    false
}

fn case_second() -> bool {
    put(b"FORGEFRAME: m5c user second-boot marker-present restart-returned-to-kernel=yes\r\n");
    // Start a copy, leave the file open, and power off while the data is still
    // in the FAT32 write-back cache. Shutdown must flush it and set the clean bit.
    let fd = sys::open_flags(b"/disk/copy.bin", sys::O_WRITE | sys::O_CREATE | sys::O_TRUNC);
    if fd < 0 {
        put(b"FORGEFRAME: m5c user copy open-failed\r\n");
        return false;
    }
    unsafe {
        let buf = &mut *core::ptr::addr_of_mut!(COPY_BUF);
        for i in 0..COPY_BYTES {
            buf[i] = (i & 0xff) as u8;
        }
        let mut offset = 0usize;
        while offset < COPY_BYTES {
            let end = (offset + 1024).min(COPY_BYTES);
            let n = sys::write(fd as u64, &buf[offset..end]);
            if n <= 0 {
                return false;
            }
            offset += n as usize;
        }
    }
    put(b"FORGEFRAME: m5c user copy-in-progress path=/disk/copy.bin bytes=8192 fd-open=yes action=shutdown-poweroff\r\n");
    let ret = sys::shutdown(1);
    put(b"FORGEFRAME: m5c user shutdown-poweroff returned=");
    put_i64(ret);
    put(b"\r\n");
    false
}

#[no_mangle]
pub extern "C" fn user_main(case: u64) -> ! {
    let _ = value_str;
    let ok = match case {
        1 => case_first(),
        2 => case_second(),
        _ => false,
    };
    sys::exit(if ok { 0 } else { 1 });
}
