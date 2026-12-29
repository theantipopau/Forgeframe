# Process and syscall model

Status: M2 is complete. M2A (`8a53b36`), M2B (`8914296`) and M2C (`57891c7`)
are implemented and verified at 256 MiB and 512 MiB. M2C provides a
single-core preemptive round-robin scheduler with multiple live processes; the
M2B static ELF64 loader remains the only process creation path. M3A (read-only
RAM filesystem, `4bed792`), M3B (ACPI MADT/IOAPIC routing, COM1/PS2 console
input and built-in shell with a restart supervisor, `163e11d`), the Gate 2
real-logo boot screen (`df4cd19`), M3C (PCI enumeration and modern virtio-blk,
`975bfa6`) and M3D (VFS and FAT32 on virtio-blk, `e09a672`) are committed.
M3E (exec from disk) is implemented, verified at 256 MiB and 512 MiB and
committed; **M3 is complete.** Details and evidence are
in `docs/milestone-2a.md`, `docs/milestone-2b.md`, `docs/milestone-2c.md`,
`docs/milestone-3a.md`, `docs/milestone-3b.md`, `docs/milestone-3c.md`,
`docs/milestone-3d.md` and `docs/milestone-3e.md`.

## Address spaces

- One 4-level page table per process, owned by the kernel.
- The kernel is mapped in the higher half and shared by every address space;
  user mappings live in the lower half only.
- User pages are never writable and executable at the same time. M2B maps each
  static ELF64 `ET_EXEC` `PT_LOAD` segment as R, R+X or R+W, rejects dynamic or
  interpreted images, and enforces documented limits: 32 program headers, 8
  `PT_LOAD` segments and 128 mapped pages (512 KiB) per image. The cap was
  raised from 64 to 128 pages when M4G merged: the desktop compositor's
  bounded static caches (wallpaper run-length cache and window title/icon
  masks) put its image at 63 pages, one page below the old cap. The larger
  cap leaves 65 pages (260 KiB) of headroom for the desktop UI; per-process
  frames and page tables stay bounded (`MAX_USER_FRAMES = 145`: 128 ELF pages
  + 16 user stack pages + 1 argument page; `MAX_PROCESS_TABLES = 400`), and
  the 256 KiB spawn-from-disk file-size cap is unchanged. The user linker
  keeps the compiler-builtin `.got` in the read-only `PT_LOAD` segment so calls
  to linked helpers such as `memcpy`, `memset` and `memcmp` resolve; there are
  no runtime relocations.
- Every frame mapped into a user address space (ELF code, rodata, data/BSS,
  user stack, optional M3E argument page, page tables and the process kernel
  stack) is zeroed before mapping. Teardown returns frames to the allocator without zeroing them again;
  the next allocation zeroes a frame before it is mapped, so stale contents
  cannot leak across processes. The M2B zeroing gate proves the fill and scan
  processes reused the same six physical user frames; M2C's no-leak waves reuse
  frame sets across 31 scheduled processes without leaks.
- The user stack is 64 KiB (16 RW NX user pages, `0x7f0000..0x800000`), and
  every stack page counts against the per-process frame budget. A 4 KiB guard
  page sits below the stack (`0x7ef000..0x7f0000`) so overflow faults instead of
  corrupting adjacent memory. M3E places the read-only, non-executable user
  argument page directly below that guard (`0x7ee000..0x7ef000`); the M2B ELF
  reserved window is `USER_ARG_BASE..USER_STACK_TOP`, so ELF segments that would
  overlap the argument page are refused with `overlaps-user-stack`.
- Each process has a guarded 16 KiB supervisor kernel stack in PML4 index 510.
  Slots are at a 64 KiB stride (one guard page below, four mapped RW NX pages);
  slot 0 keeps the M2A/M2B addresses. On every switch CR3, the kernel stack and
  TSS.rsp0 change together with IF=0.
- `SMEP` is enabled in M2A before the first process; `SMAP` is enabled when the
  CPU supports it. All user access goes through validated copies: `copy_from_user`
  validates the active root and uses kernel buffers with `STAC`/`CLAC`;
  `copy_to_user_in_root` validates writable user pages in a chosen process root
  and writes through the HHDM physical alias, which also works from the
  scheduler's kernel root.

## Process table and scheduler

- Bounded static table: `MAX_PROCESSES = 8`. Creating a ninth process is refused
  before ELF validation or allocation (`reason=table-full`) with frames and heap
  unchanged. There is no heap allocation in interrupt context; the heap stays at
  its baseline because process management uses static PCBs and static buffers.
- Each PCB holds pid, state (`Ready`, `Running`, `Blocked`, `BlockedConsole`,
  `BlockedFsLock`, `BlockedChannel`, `BlockedSleep`, `BlockedInput`,
  `BlockedDisk`, `BlockedPipeRead`, `BlockedPipeWrite`, `BlockedWaitEvent`,
  `Zombie`), parent pid, page-table root, guarded kernel stack,
  saved register frame (`TrapFrame`), saved kernel continuation, saved FPU/SSE
  state, per-process syscall state, exit status and accounting counters.
- Pids are allocated monotonically and skip any pid still present in the table,
  including zombies, so a pid is not reused while a zombie exists.
- `TIME_SLICE_TICKS = 2` on the APIC vector-64 timer (nominal 100 Hz, about
  20 ms). The timer handler increments the tick atomic, sends EOI, then saves
  the interrupted user frame and `FXSAVE` state, marks the process `Ready`, and
  switches to the scheduler on the main kernel stack with the kernel CR3. It
  prints nothing and allocates nothing.
- The scheduler loop runs outside interrupt context with IF=0: it completes
  pending waits, reaps deferred zombies/orphans, picks the next `Ready` slot in
  round-robin order, and launches it. Launch sets TSS.rsp0 (read back), GS
  syscall state, CR3, RSP and the trap frame together, restores FPU state, and
  `iretq`s to ring 3 with IF restored from saved RFLAGS. If only blocked
  processes exist it idles until the next deadline or interrupt (see
  "M4F tickless idle" below). A normal boot with no live processes enters the
  scheduler-owned `idle_forever` loop; the M2C gate observes the same idle halt
  path with a bounded tick count instead of sleeping forever.
- FPU/SSE state uses FXSAVE/FXRSTOR (512-byte 16-byte-aligned area), not XSAVE.
  New processes start clean: all zero except `FCW=0x037F`, `FTW=0`, and
  `MXCSR=0x1F80`. The `x86_64-unknown-none` build target reports `fxsr` and no
  `sse`/`sse2`, so kernel Rust code emits no SSE instructions; disassembly of
  the M2C kernel shows only FXSAVE/FXRSTOR state instructions and no SSE data
  instructions.
- Per-process syscall state: `SyscallState { user_rsp, kernel_rsp }` is selected
  through `swapgs` and the GS base (`IA32_KERNEL_GS_BASE = &pcb.syscall_state`
  before every launch). SYSCALL stores user RSP at `gs:0` and loads the process
  kernel stack from `gs:8`; SYSRET restores it. No global holds a saved user
  RSP. Interrupts are never re-enabled inside a syscall: `IA32_FMASK` clears IF
  on entry and all handlers keep IF clear. A switched-out process resumes via
  `iretq`, which restores IF from its saved user RFLAGS; the idle loop enables
  IF only around `hlt`.

## Process lifecycle

1. `create`: the M2B validator checks one ELF64 image (embedded static or an
   M3E file read from `/disk`) before any allocation; the shared builder then
   builds a fresh address space, maps ELF segments, stack, optional argument
   page, guarded kernel stack and page tables, and installs a PCB. A full
   process table is refused before validation or allocation.
2. `run`: the scheduler launches the chosen process, switching CR3, kernel
   stack, TSS.rsp0 and GS syscall state together.
3. `block`: `wait(pid, status_ptr)` blocks a parent on a live child; if the
   child is already a zombie, `wait` copies the status out, reaps the child and
   returns immediately without blocking. `yield` verifies return 0, gives up the
   remainder of the slice, increments its yield count and becomes `Ready` again.
   A new spawn while a zombie exists gets a distinct pid because pid allocation
   skips every occupied table entry, including zombies.
4. `exit` / fault: every open file descriptor is closed automatically (the
   kernel logs `fds-closed ... reason=exit` or `reason=fault`), and the process
   becomes a `Zombie` with its status kept; normal exit stores the raw status, a
   ring-3 fault stores `CRASH_STATUS_BASE | reason_code` (base
   `0x4000_0000_0000_0000`, divide-error code 7). A process never frees the
   kernel stack it is running on.
5. `reap`: the parent's `wait` reaps a zombie child through the validated
   copy-out helper (blocked parent status is written into its saved RAX by the
   scheduler loop; child status is copied to its validated pointer). Any zombie
   whose parent is 0 or dead is reaped by the kernel as an orphan. Frame,
   page-table and kernel-stack freeing always happens outside interrupt context
   on the kernel root.

M2 uses one thread per process. Kernel threads are not exposed. This is a
deliberate limit, recorded so it is not mistaken for an oversight.

### Exit status encoding

`wait(pid, status_ptr)` copies one 64-bit status word. The PCB stores
`exit_status`, `killed` and `kill_reason`, but only the encoded status word is
returned through `wait`:

- **Normal exit:** `exit(status)` stores the user-supplied 64-bit value
  unchanged in `exit_status`, sets `killed = false` and `kill_reason = ""`.
  The kernel does not mask or interpret it. A normal zero status prints
  nothing in the shell; a non-zero normal status prints `exit status
  <decimal>`.
- **Killed:** a ring-3 fault calls `mark_zombie` with
  `kill_status(reason) = CRASH_STATUS_BASE | reason_code`, where
  `CRASH_STATUS_BASE = 0x4000_0000_0000_0000` (bit 62) and `reason_code` is a
  6-bit code in bits 5:0. The PCB also sets `killed = true` and stores the
  reason string in `kill_reason` for kernel logs and the supervisor
  (`reason=<name>`); `wait` does not copy the string, so the shell decodes
  bits 5:0. Bit 62 is reserved for killed statuses; code 0 and codes 16..62
  are unassigned. Unknown reason strings (including other exception vectors)
  map to code 63.

| Code | Reason string | Cause |
| --- | --- | --- |
| 1 | `user-stack-guard` | page fault in the unmapped user stack guard page |
| 2 | `kernel-address` | page fault at an address outside user space (kernel half) |
| 3 | `unmapped-write` | write to an unmapped user page |
| 4 | `unmapped-access` | access other than a write to an unmapped user page (read or fetch) |
| 5 | `user-fetch-denied` | present user page not executable (fetch protection fault) |
| 6 | `user-write-denied` | present user page not writable (write protection fault) |
| 7 | `divide-error` | #DE divide-by-zero or division overflow |
| 8 | `noncanonical-return` | SYSRET return target was noncanonical; process killed instead of ring-0 fault |
| 9 | `kernel-return` | SYSRET return target was in the kernel half; process killed instead of ring-0 fault |
| 10 | `page-fault` | other page fault not classified above |
| 11 | `invalid-opcode` | #UD invalid opcode |
| 12 | `general-protection` | #GP general protection fault |
| 13 | `killed-by-parent` | M5A parent `kill(pid)` terminated its direct child; status `0x4000_0000_0000_000d` |
| 14 | `killed-by-shell` | M5P shell-role `kill(pid)` terminated a non-system process; status `0x4000_0000_0000_000e` |
| 15 | `shutdown-stop` | M5P shutdown stopped the compositor cleanly; status `0x4000_0000_0000_000f` |
| 63 | (default) | any other reason string, e.g. another exception vector |

The shell prints `killed: <reason>` for a status with bit 62 set, for example
`killed: divide-error`, `killed: page-fault` or `killed: killed-by-parent`;
codes outside 1..15 print `killed: unknown`.

## RAM filesystem (M3A)

M3D mounts this image at `/ram` in the unified VFS. The limits and path rules
below describe the original M3A image format and gate; M3D's 128-byte path
limit, relative paths, case rules and `.`/`..` normalization now govern
`open`, `read`, `close`, `chdir` and `readdir_fd` for `/ram` as well.

- One read-only image, `FFRAMFS1`, is generated on the host by
  `scripts/ramfs_image.py` from `user/ramfs/` and embedded in the kernel. The
  kernel validates it at boot as untrusted input: header magic, version,
  offsets, file count, total size, entry reserved fields, flags, name ranges,
  UTF-8 names, forbidden name characters, duplicate names, data ranges and
  overlapping file data. The exact 32-byte header and 24-byte entry layout is
  in [`milestone-3a.md`](milestone-3a.md). A bad embedded image stops the boot
  with a `FATAL` line; 21 malformed fixtures are refused without a fault in the
  test-only bad-image pack.
- Path rules: copied in through `copy_from_user` with a fixed 64-byte maximum,
  non-empty, valid UTF-8, no NUL, must start with `/`, and no `..` substring.
  The leading `/` is stripped and the remaining root-level name is matched
  exactly (case-sensitive). Subdirectories, `.`/`..` resolution and Windows
  path syntax are not implemented. The future user-space compatibility layer
  will map drive letters, backslashes and case-insensitive Windows rules onto
  this native namespace; that mapping is planned and does not exist today.
- Each PCB owns a bounded table of `MAX_FDS = 8` descriptors at fd numbers
  3..10. An entry holds a file index, a per-descriptor byte offset and an open
  flag. Open files are closed automatically on normal exit and on a ring-3
  fault; the defensive reap path clears any leftover entry. No frames or heap
  are used by descriptors.
- `read` validates the destination as writable user memory before any copy,
  copies out through the validated HHDM helper, advances only that
  descriptor's offset, returns 0 at end of file, and loops at most the bytes
  available in the file so it can never expose bytes beyond the file. The
  per-call maximum is 4096 bytes.
- There is no write or create path. `open` has no flags argument and always
  opens read-only; `write` to any descriptor other than serial fd 1 returns
  `-3`.
- Error codes: `-1` invalid argument (bad/closed descriptor, bad path, path
  too long, read length too large), `-2` bad pointer, `-3` write not permitted,
  `-5` file not found, `-6` descriptor table full. None of these faults the
  kernel.

## VFS and FAT32 (M3D)

- **Mounts:** `/` is the virtual root (read-only directory listing `ram` and
  `disk`), `/ram` is the M3A read-only RAM filesystem, and `/disk` is the FAT32
  volume on modern virtio-blk. `/disk` is absent when no valid volume is
  mounted. `open`, `read`, `write`, `close`, `unlink`, `mkdir`, `rmdir`,
  `rename`, `fsync`, `chdir` and `readdir_fd` use the single syscall table
  below. Native paths are slash-separated; `C:\` drive letters are planned,
  not implemented.
- **Limits:** 128-byte paths, 63 UTF-16-unit name components (VFAT LFN, at most
  5 entries), 64 MiB maximum file size, 16 directory levels, 4,096-byte I/O,
  8 descriptors at fd 3..10, and the documented 64 MiB scratch disk (512-byte
  clusters, 126,976 clusters, 2 FAT copies).
- **Paths and names:** each process has a `cwd` starting at `/`; relative
  paths, `.`, `..`, repeated and trailing slashes normalize to an absolute
  path. Names are UTF-8, reject NUL/forbidden characters/trailing dot or space
  and reserved DOS device names, and are case-insensitive but case-preserving
  (stored spelling is returned by directory reads). LFN entries use VFAT
  checksums; valid 8.3 short names get `~N` suffixes on collision.
- **Untrusted volume validation:** MBR/whole-disk layout, BPB geometry, FAT32
  cluster count, both FAT copies, FSInfo signatures, directory bounds, LFN
  order/checksums, short names, cluster-chain bounds/loops, cross-links, lost
  clusters and `.`/`..` clusters are checked before mounting. Malformed
  volumes are refused without a fault; FSInfo hints are untrusted hints only.
- **Write safety and locking:** a read-write mount clears the FAT clean bit;
  data clusters are written before both FAT copies and the directory entry,
  and deletion marks the directory entry first and then frees its chain.
  `fsync` flushes updates and clean unmount sets the clean bit in both FAT
  copies and updates FSInfo. A volume that is dirty at mount is read-only and
  never modified (no fsck/repair). One kernel filesystem lock serialises
  operations; a waiting process blocks in the scheduler (no spinning) and no
  allocation happens in interrupt context. See `docs/milestone-3d.md` for the
  full rules, fixture list and host scratch workflow.
- **Errors:** `-1` invalid argument, `-2` bad pointer, `-3` not permitted,
  `-4` would block, `-5` not found, `-6` descriptor table full, `-7` exists,
  `-8` not a directory, `-9` is a directory, `-10` not empty, `-11` no space,
  `-12` too large, `-14` I/O error.

## Exec from disk (M3E)

M3E adds the single syscall 17 `spawn(path, len, argv_ptr, argc)`. It reads one
ELF64 file from `/disk` into a static bounded `262144`-byte kernel buffer,
checks the size before reading, and reuses the M2B validator and loader. A
missing file returns `-5`, a directory `-9`, a path outside `/disk` (including
`/ram` and `/`) `-3`, an empty/overlong/invalid path `-1`, a bad pointer `-2`,
an oversize file `-12`, a malformed or non-ELF image `-1` with the M2B reason
code, a full process table or out-of-frames condition `-11`, and an I/O error
`-14`. Refusals never fault the kernel and leave frames and heap unchanged.
The child is a normal child of the caller (`wait` works); there is no `fork`.

The argument page is one read-only, NX, user page at
`0x7ee000..0x7ef000`, directly below the unmapped stack guard
`0x7ef000..0x7f0000` and the 64 KiB user stack `0x7f0000..0x800000`. The child
enters with `RDI = 0x7ee000` and `RSI = argc`. Layout: offset 0 magic `FFARGV1\0`, offset 8
argc `u64` LE, offset 16 entries offset (`24`), offset 24 `argc` entries of
`{ ptr: u64 LE, len: u64 LE }`, then packed NUL-terminated string bytes; `ptr`
is absolute user address and `len` excludes the NUL. Limits are
`MAX_SPAWN_ARGC = 8` (argc 0 allowed; argv ignored) and
`MAX_SPAWN_ARG_BYTES = 2048` including terminators. The argv array and each
string byte are copied through `copy_from_user_in_root`; over-limit returns
`-12`. The page is filled before mapping, is never writable, and is freed with
the child.

The shell search rule is: built-ins win; otherwise only
`/disk/bin/<command>` is executed (always absolute, independent of cwd and of
typed slashes). A token with a `..` path component is refused before spawn, so
it cannot escape `/disk/bin`. Spaces split tokens, at most 8 tokens including
argv[0]; the shell waits for the child. A non-zero normal exit prints `exit
status <decimal>`; a killed child prints `killed: <reason>` decoded from the
status code (for example `killed: divide-error`); zero status is not printed.
A missing command prints `error: unknown command: <name> (error -5)`. See
`docs/milestone-3e.md` for limits, staged fixtures and gate evidence.

## Console input, shell and supervisor (M3B)

- ACPI discovery uses the Limine RSDP request; RSDP, XSDT/RSDT and MADT are
  parsed as untrusted bytes with signature, length, checksum and entry-bound
  checks. Every IOAPIC page from the MADT is mapped uncached (PCD+PWT), NX and
  supervisor-only in the higher-half MMIO window and verified by the page
  walker. ISA IRQ1 and IRQ4 are routed to vectors 65 and 66 on the boot CPU with
  source overrides applied; all other redirection entries are masked.
- COM1 receive (IRQ4) and PS/2 keyboard (IRQ1, scan code set 1 via 8042
  controller translation, US layout, Shift/Caps Lock/Ctrl/Backspace) push raw
  bytes into one fixed 32-byte ring. The IRQ handlers only read the device, push,
  count overflow, wake a blocked reader and return for EOI: no allocation, no
  lock the reader can hold, no printing.
- **Shared i8042 drain**: keyboard IRQ1 and mouse IRQ12 both call the central
  `i8042::drain()`. It reads port `0x60` only when status bit 0 (output buffer
  full) is set, routes bit 5 (AUX) set bytes to the mouse decoder and clear bytes
  to the keyboard decoder, and keeps draining until the output buffer is empty
  (up to a 4096-byte safety limit) instead of stopping at the other device's
  byte. No byte is discarded by the wrong handler and no interrupt relies on the
  other IRQ line to consume a leftover byte.
- `read(0, buf, len)` is the raw console path. When the ring is empty the caller
  enters `BlockedConsole` and sleeps in the scheduler; an IRQ marks it `Ready`
  and the scheduler copies out the bytes with pointer validation. Line editing
  (echo, Backspace, Ctrl+C, Enter, 64-byte maximum and overlong refusal) lives
  only in the user-space shell, `user/src/m3b.rs`, loaded through the M2B ELF
     loader. Built-ins win; any other command token is executed only as
   `/disk/bin/<command>` through M3E `SYS_SPAWN`, with its arguments, a wait
   and a printed result: a non-zero normal exit prints `exit status <decimal>`;
   a killed child prints `killed: <reason>` decoded from the status code (for
   example `killed: divide-error`); a zero exit prints nothing. There is no
   `PATH`, quoting, pipe or redirection.
- The kernel-side shell supervisor logs every exit or crash reason, checks
  frames and heap against baseline after every termination, and restarts the
  shell up to the documented limit of three restarts (four terminations). This
  is the first step towards the server edition's service supervisor; M6 will
  generalise the loop to named services and restart policy.

## Windows programs (planned)

Windows programs are planned to run as ordinary Forgeframe processes through
the user-space compatibility subsystem in
[`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md). They
have the same address-space rules, W^X mappings, guard pages and fault
containment as native processes. A Windows program that crashes kills only
its own process. The compatibility layer uses only the public syscall surface
and gets no kernel privileges; the kernel does not implement the NT kernel ABI
or Windows drivers. This is planned work: Forgeframe does not run Windows
programs today.

## Syscall ABI (M4B version)

- **Return convention (SYS_SYSINFO, M4K).** `sysinfo` returns the number of
  bytes written (`> 0`) on success and an error code (`<= 0`) on failure.
  `0` is never a success return. Callers test `> 0`; the old M3B `0` success
  return is gone.
- x86_64 `syscall`/`sysret`; SYSCALL loads CS/SS from `IA32_STAR`, clears
  IF/DF/TF/AC via `IA32_FMASK`, and enters `IA32_LSTAR`. The entry stub
  `swapgs`s to the process `SyscallState`, saves the user RSP there, and loads
  the process kernel RSP before touching memory.
- Number in `rax`, arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`.
- Return value in `rax`: non-negative result, or a negative error code from a
  small fixed set (`-1` invalid argument, `-2` bad pointer, `-3` not permitted,
  `-4` channel queue full (M4A), `-5` not found, `-6` descriptor table full, `-7` exists,
  `-8` not a directory, `-9` is a directory, `-10` not empty, `-11` no space,
  `-12` too large, `-13` broken pipe (M5A write with every read end closed),
  `-14` I/O error).
- No user pointer is dereferenced before validation. Copy-in and copy-out happen
  through kernel buffers or the validated HHDM copy-out helper.

### Syscall number table

This is the single table of syscall numbers. A call in the **assigned** rows is
implemented and dispatched in the current kernel. A **planned** number is
reserved for the named future call and is refused with `-1` until it is
implemented. A **test-only** number is compiled and dispatched only into the
gate image that names its feature; normal builds never dispatch any number in
the test range. All other numbers are reserved and return `-1`
(`E_INVALID_ARGUMENT`).

| Number | Category | Call / purpose | Arguments and status |
| --- | --- | --- | --- |
| 0 | assigned | `exit(status)` | `rdi` status; M2A, scheduler-aware zombie status in M2C |
| 1 | assigned | `write(fd, buf, len)` | `rdi` fd, `rsi` buffer, `rdx` length; fd 1 serial (M2A/M2B), console (M3B), RAM/disk file write added by M3D (up to 4,096 bytes); M5A pipe write end: blocks in `BlockedPipeWrite` when the 4 KiB ring is full, returns the bytes written (partial writes allowed), or `-13` when no reader end is open |
| 2 | assigned | `read(fd, buf, len)` | `rdi` fd, `rsi` buffer, `rdx` length; fd 0 blocking console (M3B), RAM files (M3A), `/disk` files and directories added by M3D (up to 4,096 bytes); M5A pipe read end: blocks in `BlockedPipeRead` when empty and a writer is open, returns `0` (EOF) when every write end is closed |
| 3 | assigned | `yield()` | no arguments; M2C |
| 4 | assigned | `wait(pid, status_ptr)` | `rdi` pid, `rsi` status pointer; M2C |
| 5 | assigned | `open(path, len, flags)` | `rdi` path, `rsi` length, `rdx` flags: `1` read, `2` write, `4` create, `8` truncate, `16` append, `32` directory (`0` means read-only); M3A read-only RAM files, M3D adds VFS paths and `/disk` read/write/create |
| 6 | assigned | `close(fd)` | `rdi` fd; M3A, closes RAM/root/`/disk` descriptors; M5A closes pipe ends (releasing one reference and waking the other end) and bound stdio file/pipe slots 0..2; default console slots 0/1 and bad/closed fds return `-1` |
| 7 | assigned | `readdir(index, buf, len)` | `rdi` index, `rsi` buffer, `rdx` length; M3B legacy `/ram` root listing, kept for M3B gates |
| 8 | assigned | `sysinfo(ptr, len)` | `rdi` buffer, `rsi` length; read-only `SysInfo` is 336 bytes (42 8-byte fields, no padding: M3B's 13 fields, M4F `display_scale_percent`, M5A `wall_time_seconds`, `wall_time_fraction_ticks`, `timezone_offset_minutes`, `wall_time_rtc_valid`, stabilisation `serial_dropped`, M5B `net_rx_frames`, `net_tx_frames`, `net_rx_dropped`, `net_bad_checksum`, `net_malformed`, `net_arp_requests`, `net_arp_replies`, `net_arp_cache_hits`, `net_arp_cache_misses`, `net_arp_expired`, `net_fragments_refused`, M5B-2 `net_link_up`, `net_config_state`, `net_ipv4`, `net_netmask`, `net_gateway`, `net_dns`, `net_dhcp_server`, `net_lease_seconds`, `net_lease_remaining_ticks`, `net_dhcp_enabled`, and M4V `clock_source` (1 invariant TSC, 2 ticks), `clock_hz`). Accepts any length from 104 bytes (the first released M3B 13-field size) upward, copies `min(len, 336)` bytes and returns the bytes written (104..336); `-1` when `len < 104`, `-2` bad pointer for the copied range |
| 9 | planned | `map(size, prot)` | reserved for the later memory slice; returns `-1` today |
| 10 | assigned (M3D) | `unlink(path, len, 0)` | `rdi` path, `rsi` length; remove a file and free its chain; directories return `-9` |
| 11 | assigned (M3D) | `mkdir(path, len, 0)` | `rdi` path, `rsi` length; create a directory with `.`/`..`; existing `-7`, missing parent `-5`, read-only `-3` |
| 12 | assigned (M3D) | `rmdir(path, len, 0)` | `rdi` path, `rsi` length; remove an empty directory; non-empty `-10`, file `-8`, mounts `-3`/`-1` |
| 13 | assigned (M3D) | `rename(old, old_len, new, new_len)` | `rdi` old path, `rsi` old length, `rdx` new path, `r10` new length; same-volume files/directories only; updates `..`; cross-volume/`/ram` returns `-3` |
| 14 | assigned (M3D) | `fsync(fd)` | `rdi` fd; flush a writable disk file's data, FAT copies, directory state and FSInfo free count/hint; bad/closed/directory fd `-1`, read-only/RAM `-3` |
| 15 | assigned (M3D) | `chdir(path, len, 0)` | `rdi` path, `rsi` length; set the per-process current directory to an existing validated directory |
| 16 | assigned (M3D) | `readdir_fd(fd, index, buf, len)` | `rdi` directory fd, `rsi` index, `rdx` buffer, `r10` length; list a VFS directory (length-prefixed name; EOF `0`, small buffer `-1`) |
| 17 | assigned (M3E) | `spawn(path, len, argv_ptr, argc)` | `rdi` path pointer, `rsi` length, `rdx` argv pointer (`u64` array), `r10` argc; reads an ELF64 from `/disk` through the M2B loader, copies the argument page through validated helpers, returns child pid or a negative error |
| 18 | assigned (M4A, limits M4B) | `shm_create(size)` | `rdi` size in bytes; must be non-zero and a multiple of 4096; returns a per-process handle or `-1` bad size, `-12` larger than 2025 pages (8,294,400 bytes; 1920x1080x4 fits one object), `-11` handle table full, per-process quota (4096 pages / 16 MiB) or system-wide page limit reached (`min(free_frames/8, 16384)` pages at boot, documented cap 64 MiB) |
| 19 | assigned (M4A, limits M4B, M4V flags) | `shm_map(handle, flags)` | `rdi` handle; `rsi` flags: `0` maps read/write, `1` (`SHM_MAP_FLAG_READ_ONLY`) maps read-only, other values return `-1`. `rsi` was previously unused and every old user wrapper passed `0`; the M4V read-only flag reuses it as flags. This in-place change is safe here only because all user code is built in-tree from this repository and rebuilt with the kernel. New arguments go in new syscalls from now on. Maps the object at `0x40000000 + slot*8294400`, NX and user; a read-only mapping has no writable bit, so a receiver write faults with `user-write-denied` and kills only that process. A writable map of a sealed object returns `-3`. The handle and each mapping hold object references; frames are freed when the last handle and mapping are gone. Returns the base address or `-1` bad handle/flags, `-3` sealed object mapped writable, `-11` mapping cap (20) or table/frame limit |
| 20 | assigned (M4A) | `shm_unmap(addr)` | `rdi` mapping base; unmaps every page of that mapping and drops its object reference; returns `0` or `-1` not mapped |
| 21 | assigned (M4A) | `handle_close(handle)` | `rdi` handle; closes the handle and drops its object reference; returns `0` or `-1` bad handle |
| 22 | assigned (M4A) | `channel_open()` | no arguments; opens the calling client's bounded channel to the compositor; returns `0`, `-3` compositor role, `-5` no compositor, `-7` already open, `-11` channel table full (8) |
| 23 | assigned (M4A) | `channel_send(peer_pid, msg_ptr)` | `rdi` peer pid (0 for a client to the compositor; client pid for the compositor), `rsi` 64-byte message; returns `0`, `-1` bad peer/handle, `-2` bad pointer, `-3` no channel/role, `-4` queue full (8), `-5` peer gone, `-11` receiver handle table full |
| 24 | assigned (M4A) | `channel_recv(msg_ptr)` | `rdi` 64-byte message destination; copies one queued message or blocks in `BlockedChannel` until one arrives; returns `0`, `-2` bad pointer, `-3` no channel, `-5` compositor gone; a dead client is reported to the compositor as `MSG_PEER_GONE` |
| 25 | assigned (M4A, WC M4V) | `fb_map(info_ptr, len)` | `rdi` 96-byte `FbInfo` destination, `rsi` length; only the first process started as compositor may map the framebuffer; maps write-combining through IA32_PAT entry 4 (4 KiB leaf PAT bit set, PCD and PWT clear) when CPUID reports PAT and the PAT read-back keeps every other entry; falls back to uncached (PCD+PWT) otherwise and logs it; NX, read/write user pages, page-walker verified, and suspends the kernel text console; returns `0`, `-1` short buffer, `-2` bad pointer, `-3` not compositor, `-5` no framebuffer, `-11` table/frame limit, `-12` more than 4096 pages |
| 26 | assigned (M4A) | `shm_size(handle)` | `rdi` handle; returns the object size in bytes or `-1` bad handle |
| 27 | assigned (M4A, M4C wakeable, M4V ns deadline) | `sleep(ticks)` | `rdi` tick count, or an absolute monotonic-nanosecond deadline when bit 62 is set (low 62 bits, from `clock_ns`); blocks in `BlockedSleep` until the deadline and returns `0`; zero value returns immediately. Bit 63 (M4C) requests wake-on-channel: a queued compositor message wakes the sleeper early with return `1` and a pending message returns `1` before blocking. A nanosecond sleep deadline is programmed into the one-shot APIC timer through tickless idle and participates in `next_ns_deadline`; with the invariant TSC source the wake is sub-tick (APIC counts round up so it never fires early), and with the tick-derived source the deadline rounds up to the tick boundary that satisfies it, so the clock never spins on a 1-count timer; the kernel logs `deadline-ns` instead of ticks for such sleeps |
| 28 | assigned (M4B, M4G ordering, M4H timeout, M4L2 poll) | `input_read(event_ptr, len, timeout_ticks)` | `rdi` 32-byte `InputEvent` destination, `rsi` length (must be 32), `rdx` bounded timeout in 100 Hz ticks (0 = no timeout, `u64::MAX` = nonblocking poll); compositor only. Copies one queued input event and returns `0` first; when the input ring is empty and channel work is pending, returns `1` without copying; returns `2` (`INPUT_READ_TIMEOUT`) without copying when a nonzero timeout expires or when a `u64::MAX` poll finds the ring empty. `-1` bad length, `-2` bad pointer, `-3` not the compositor (checked first). Blocks in `BlockedInput` until an input event is pushed by IRQ/keyboard, channel work wakes the compositor, or the optional tick deadline expires. A pending input deadline is included in the tickless idle deadline |
| 29 | assigned (M4C) | `getpid()` | no arguments; returns the calling process pid |
| 30 | assigned (M4C) | `wait_nohang(pid, status_ptr)` | `rdi` child pid, `rsi` status pointer; returns `0` after reaping an exited child into `status_ptr` (reap reason `wait-nohang`), `1` when the child is still live, `-2` bad status pointer, `-3` not this process's child |
| 31 | assigned (M5A) | `pipe(fds_ptr)` | `rdi` pointer to a 16-byte writable buffer; creates a bounded 4 KiB ring pipe and writes two little-endian u64 descriptor numbers (read end, write end) from the caller's fd table 3..10. Returns `0`; `-2` bad pointer, `-11` per-process pipe-end cap (8 ends = 4 pipes) or system pipe table full (16 pipes), `-6` no free fd slots. Precedence: per-process cap, then free fds, then system table |
| 32 | assigned (M5A) | `spawn_stdio(path_ptr, path_len, argv_ptr, argc, stdio_ptr)` | `rdi` path, `rsi` length, `rdx` argv pointer, `r10` argc, `r8` stdio pointer. `stdio_ptr` is `0` (or all three entries `-1`) for the default bindings, or points to three little-endian i64 fd numbers (stdin, stdout, stderr) selected from the caller's stdio slots 0..2 and fd table 3..10; each `-1` selects the default. Defaults are console input for fd 0 and console output for fds 1 and 2. The child receives the bindings as its own fds 0, 1, 2; each inherited pipe end adds one reference. Returns the child pid, `-1` bad/closed fd or bad spawn argument, `-2` bad pointer, `-3` wrong direction (stdin must be readable, stdout/stderr writable), `-9` directory, `-11` table/frames/pipe limit |
| 33 | assigned (M5A, extended M5P) | `kill(pid)` | `rdi` target pid. A parent may terminate its own direct children; the shell role may terminate any non-system process (not the compositor, shell role, or supervisor). Returns `0` and makes the target a zombie with killed status `0x4000_0000_0000_000d` (parent kill, reason 13 `killed-by-parent`) or `0x4000_0000_0000_000e` (shell kill, reason 14 `killed-by-shell`); an already-zombie direct child returns `0` without changing its status. Self, missing pid, a child targeting its parent, non-shell targeting a non-child, or shell targeting a system process returns `-3` with no side effects |
| 34 | assigned (M5P) | `stat(path_ptr, path_len, stat_ptr)` | `rdi` path, `rsi` length, `rdx` 64-byte writable buffer. Writes `VfsStat` (below); returns `0`, `-1` bad path, `-2` bad pointer, `-5` not found |
| 35 | assigned (M5P) | `shutdown(mode)` | `rdi` mode: `1` power off, `2` restart. Allowed only for the shell role; every other caller gets `-3`. Any other mode returns `-1`. Before power-off/restart: flush FAT32, clear the dirty bit with clean unmount, stop the compositor (`shutdown-stop`, status reason 15), log, then use ACPI |
| 36 | assigned (M5P) | `process_list(entries_ptr, max_entries)` | `rdi` buffer, `rsi` maximum entries (clamped to 8); writes up to `max_entries` 64-byte `ProcessEntry` records (below) and returns the count, or `-1` zero entries / `-2` bad pointer. Read-only |
| 37 | assigned (M5P) | `wait_event(msg_ptr, msg_len, fds_ptr, fd_count, timeout)` | `rdi` 0 or writable 64-byte message buffer, `rsi` 0 or 64, `rdx` pointer to 1..4 little-endian i64 pipe fds, `r10` fd count 0..=4, `r8` timeout (`0` poll, `u64::MAX` no timeout, otherwise 100 Hz ticks). Reads no other register; r9 is not read. Returns bitmask: bit 0 message, bit (1 + i) fd i ready (read end: bytes/EOF; write end: space/broken pipe), `0` timeout/poll. `msg_ptr = 0` reports a queued message without consuming it; with a pointer the message is copied and consumed. Errors: `-1` invalid argument/fd (validate all fds before blocking), `-2` bad pointer, `-3` no compositor channel when `msg_ptr != 0`. Blocks in `BlockedWaitEvent` after a final readiness check with interrupts disabled; re-checks after every wake; wakes on channel send, pipe write/close/exit/fault/kill and deadline included in tickless idle |
| 38 | assigned (M5B-2) | `net_info(ptr, len)` | `rdi` writable buffer, `rsi` length; copies the read-only 536-byte `NetInfo` snapshot (67 u64 fields, below); returns `0`, `-1` length below 536, `-2` bad pointer. No network I/O or blocking |
| 39 | assigned (M5B-2) | `icmp_echo(addr, payload_len, timeout_ticks)` | `rdi` packed IPv4 address (first octet in bits 31..24; must fit in 32 bits), `rsi` payload 0..=1400 bytes, `rdx` timeout 1..=3000 ticks. Returns round-trip ticks `>= 0`, `-1` invalid argument (payload/address/range/timeout), `-20` no link, `-23` unconfigured, `-21` timeout. Synchronous: retries the echo request every 25 ticks (10 while ARP resolves) until the reply or deadline and blocks in tickless idle |
| 40 | assigned (M5B-2) | `dns_resolve(name_ptr, name_len, out_ptr, timeout_ticks)` | `rdi` name bytes, `rsi` name length 1..=253, `rdx` writable output pointer (16 bytes are validated; up to 4 packed IPv4 addresses written in order as `count * 4` bytes), `r10` overall timeout 1..=3000 ticks. Returns address count 1..=4 or an error (below). Blocks in tickless idle until a response or deadline |
| 41 | assigned (M6) | `set_attr(path_ptr, path_len, attrs)` | `rdi` path, `rsi` length, `rdx` attribute bits. Sets read-only (`0x01`), hidden (`0x02`) and system (`0x04`) on an existing `/disk` file or folder; directory (`0x10`) and archive (`0x20`) bits are preserved and any other bit is refused with `-1`. Path validation and normalization are the same as `open`. `/` and `/ram` (and `/disk` itself) return `-3`; missing paths return `-5`; bad path `-1`, bad pointer `-2`, read-only volume `-3`, I/O error `-14`. Returns `0` on success. Attributes are visible through `stat`, the `readdir_fd` metadata trailer and the host FAT32/7-Zip checks; the volume stays clean |
| 42 | assigned (M4L2) | `input_read_batch(events_ptr, max_events)` | `rdi` destination for 32-byte `InputEvent` records, `rsi` maximum records 1..=32; compositor only and nonblocking. Copies all queued events up to `max_events` and returns the count, or `0` when the ring is empty. `-1` bad max, `-2` bad pointer, `-3` not the compositor. The compositor uses it with syscall 28 polling to drain a fast key burst with few syscalls |
| 43 | assigned (M4V) | `clock_ns()` | no arguments; returns monotonic nanoseconds from the kernel clock. Source is the TSC calibrated against PIT channel 2 at boot only when CPUID reports an invariant TSC (leaf 1 EDX bit 4 and leaf `0x80000007` EDX bit 8); otherwise the value derives from the 100 Hz tick count (10 ms resolution). `SysInfo.clock_source` reports 1 for invariant TSC and 2 for ticks, and `SysInfo.clock_hz` reports the calibrated TSC rate or 100 |
| 44 | assigned (M4V) | `map_anon(pages)` | `rdi` page count 1..=1024; allocates zeroed, read/write, NX, user pages in the caller's private `0x5000_0000..0x5200_0000` window (8192 pages, 32 MiB) backed by managed frames and returns the page-aligned base address. Allocations are first-fit, contiguous and page aligned; each process may hold at most 1024 live pages across 32 mappings. Errors: `-1` zero/invalid pages, `-12` per-process page or mapping cap, `-11` system cap (`min(free_frames/8, 4096)` pages), window exhaustion or frame shortage. Every mapping is verified through the page walker and logged; frames are freed by `unmap_anon`, exit and fault teardown |
| 45 | assigned (M4V) | `unmap_anon(addr)` | `rdi` page-aligned mapping base returned by `map_anon`; unmaps every page of that mapping, frees its frames and returns `0`. `-1` for an unaligned, unmapped or non-anon address; unmapping twice returns `-1` |
| 46 | assigned (M4V) | `wait_event_ns(msg_ptr, msg_len, fds_ptr, fd_count, deadline_ns)` | `rdi` 0 or writable 64-byte message buffer, `rsi` 0 or 64, `rdx` pointer to 1..4 little-endian i64 pipe fds, `r10` fd count 0..=4, `r8` absolute monotonic-nanosecond deadline from `clock_ns` (`0` poll, `u64::MAX` no timeout). Reads no other register; r9 is not read. Same readiness, return bitmask, `msg_ptr = 0` peek/consume rules, blocking state and errors (`-1`, `-2`, `-3`) as syscall 37. The nanosecond deadline participates in tickless idle: it is programmed into the one-shot APIC timer (sub-tick with the invariant TSC source, or rounded up to the next tick boundary with the tick-derived source) |
| 47 | assigned (M4V) | `shm_seal_ro(handle)` | `rdi` handle. Seals the shared-memory object read-only and permanently. Returns `0` on success (also when the object is already sealed), `-1` bad handle, `-3` while any writable mapping of that object is live in any process (owner or receiver). After sealing, any writable `shm_map` (flags `0`) of that object by any process returns `-3`, read-only maps (flags `1`) still work, handle passing is unchanged and `shm_unmap` is unchanged. The seal lives on the object and is never cleared |
| 48..0x7EFF | reserved | future assigned calls | not dispatched; return `-1` |
| 0x7F00 | test-only | `SYS_BLOCK` raw sector read/write | compiled only with feature `m3c-gate-test`; normal builds return `-1` |
| 0x7F01..0x7F7F | test-only reserved | future gate-only calls | not dispatched unless a gate feature compiles one; normal builds return `-1` |
| 0x7F80..0x7FFF | reserved (test range, never assigned) | none | not dispatched; return `-1` |
| 0x8000..`u64::MAX` | reserved | none | not dispatched; return `-1` |

The old M3C experiment used number 9 for `SYS_BLOCK`. That is removed: 9 is
kept for `map`, and all test-only syscalls now live in `0x7F00..=0x7FFF`. A
normal build was checked by calling both 9 and 0x7F00 from the shell and
requires `-1` for each. M3D dispatches numbers 10..16 and M3E dispatches number 17 from this table;
normal builds never dispatch the test range `0x7F00..=0x7FFF`.

Syscall 19 ABI note: `shm_map` previously read only `rdi`; `rsi` was unused
and every old user wrapper passed `0`. The M4V read-only flag reuses `rsi` as
flags. This in-place change is safe here only because all user code is built
in-tree from this repository and rebuilt with the kernel. New arguments go in
new syscalls from now on.

The shell, file manager and compositor use this same surface; none gets a
privileged shortcut.

### M4V visual enabler kernel interfaces

- **Write-combining framebuffer.** At boot, when CPUID leaf 1 EDX bit 16
  reports PAT, the kernel sets entry 4 of `IA32_PAT` (MSR `0x277`) to
  write-combining (type 1) and keeps every other entry as firmware left it
  (entry 0 stays write-back for ordinary RAM). It reloads CR3 to flush the TLB
  and logs `m4v pat supported=yes enabled=yes ...`. When PAT is absent or the
  read-back does not keep the other entries, it restores the old value, logs
  `action=uncached-fallback` and the framebuffer stays uncached. `fb_map` maps
  every framebuffer page with PAT index 4 (leaf bit 7, PCD clear, PWT clear)
  and verifies the leaf through the page walker; all other mappings are
  unchanged. A boot-time benchmark copies one full frame (pitch * height bytes)
  into the same framebuffer pages through a temporary kernel window with the
  uncached mapping and then the WC mapping and logs both TSC cycle counts with
  `note=tcg-numbers-not-hardware-results` (QEMU TCG numbers are not hardware
  results).

- **High-resolution clock and frame pacing.** At boot the kernel checks CPUID
  for an invariant TSC (leaf 1 EDX bit 4 and leaf `0x80000007` EDX bit 8).
  Only when both are set does it calibrate the TSC against a 10 ms PIT
  channel-2 window (`m4v clock source=tsc-invariant tsc-hz=...`) and use RDTSC
  for `clock_ns` (syscall 43); otherwise it logs
  `m4v clock source=ticks tick-hz=100 invariant-tsc=no resolution-ns=10000000`
  and derives nanoseconds from the tick count. `SysInfo` (336 bytes) appends
  `clock_source` (1 TSC, 2 ticks) and `clock_hz` at bytes 320 and 328.
  `sleep` (27) bit 62 and the new `wait_event_ns` (46) `r8` argument take an
  absolute monotonic-nanosecond deadline; syscall 37 keeps its original
  tick-only ABI and does not read `r9`. Tickless idle programs the earliest tick or
  nanosecond deadline into the one-shot APIC timer; the tickless idle path is
  otherwise unchanged and the idle desktop still uses one timer IRQ over 10 s.
  With an invariant TSC the APIC count rounds up for a sub-tick wake; with the
  tick-derived clock a nanosecond deadline rounds up to the next tick boundary
  because the clock only advances there. The `m4v-pace` probe sleeps 120 frames
  at 16,666,667 ns intervals and reports mean and maximum frame-interval error.
- **Read-only shared mappings and seal.** `shm_map` flag `1`
  (`SHM_MAP_FLAG_READ_ONLY`) maps shared pages read-only (R, NX, user); a
  write faults with `user-write-denied` and kills only the writing process.
  `shm_seal_ro` (syscall 47) sets a permanent read-only seal on the object:
  it returns `-3` while any writable mapping is live, and after sealing every
  writable `shm_map` of the object returns `-3` for the owner and for a
  receiver. Read-only maps, handle passing and `shm_unmap` keep working, and
  frames are freed when the last handle and mapping close.
- **Anonymous memory.** Syscalls 44 `map_anon(pages)` and 45 `unmap_anon(addr)`
  give each process a private window at `0x5000_0000..0x5200_0000` (8192
  pages, 32 MiB). Pages are zeroed before mapping, read/write, NX and user;
  each mapping is checked with the page walker. Limits: 1024 live pages and 32
  mappings per process, and `min(free_frames / 8, 4096)` pages system-wide
  (capped at 16 MiB). The first free contiguous run in the window is used, so
  a freed base is reused. `unmap_anon` returns `0` or `-1` (bad address,
  unaligned, not mapped). `map_anon` returns the base or `-1` bad page count,
  `-12` per-process cap, `-11` system cap/window/frame exhaustion. Frames are
  freed on unmap, process exit and fault teardown (the release hook runs
  before the generic process resource release).
- **Display resolution profiles.** `boot/limine-1080p.conf` and
  `boot/limine-1440p.conf` use Limine's `resolution:` directive to select
  1920x1080 and 2560x1440 and pass `forgeframe.resolution=WxH` on the cmdline.
  The kernel parses `forgeframe.resolution=WxH`, logs
  `m4v resolution requested=WxH actual=WxH match=yes/no source=cmdline` (or
  `requested=none ... source=boot-profile` when absent) and leaves the existing
  scale rule in charge: width < 1600 gives 100 percent, width < 2240 gives 125
  percent (1920x1080), width < 2880 gives 150 percent (2560x1440), otherwise
  200 percent. Build with `./scripts/build.sh --desktop-1080p` or
  `--desktop-1440p`. To change the resolution, edit the `resolution:` line in
  `boot/limine.conf` (or a profile config) so Limine selects the mode, and
  update `forgeframe.resolution=WxH` to match; the boot option records and
  verifies the requested mode against the selected framebuffer. At 2560x1440
  the compositor renders the wallpaper and 150 percent scale rule, while the
  full-screen desktop shell surface is still capped at 1920x1080 by the
  compositor's existing window limit (left for the visual overhaul).

### M5A pipes, stdio redirection and kill

- **Pipes.** `SYS_PIPE` (31) creates a bounded 4 KiB byte ring and installs two
  fd-table entries at the lowest free slots in 3..10: read end first, write end
  second. The system has a fixed table of 16 pipes (`MAX_PIPES = 16`, static
  64 KiB total, no heap) and each process may hold at most 8 pipe ends across
  its fd table and stdio slots (`MAX_PIPE_ENDS_PER_PROCESS = 8`, i.e. four
  pipes). Ends are reference counted per holding slot. `close`, normal exit and
  a fault release the caller's references; the pipe object is freed when both
  counts reach zero.
  Each reference release wakes the opposite end.
- **Blocking and EOF.** A read on an empty pipe with at least one writer
  blocks in scheduler state `BlockedPipeRead`; a write to a full pipe with at
  least one reader blocks in `BlockedPipeWrite` (a partial write that fits is
  returned immediately). The scheduler loop completes woken pipe operations
  (`complete_pipe_waits`) outside interrupt context and re-blocks if the
  condition no longer holds, so a blocked pipe never spins or polls. The last
  writer closing makes readers see `0` (EOF) after the buffered bytes; the last
  reader closing makes writers receive `-13` (`E_BROKEN_PIPE`), including a
  writer already blocked on the full ring. Reads and writes copy at most 4,096
  bytes per call through validated user-copy helpers.
- **stdio redirection.** `SYS_SPAWN_STDIO` (32) adds a fifth argument `r8`,
  `stdio_ptr`, to the M3E spawn layout. It points to three little-endian i64 fd
  numbers from the caller's table (or is `0` for the defaults; any entry `-1`
  selects the default). For a default entry, stdin is the console input and
  stdout/stderr are the console output. Passing a bound console slot, file or
  directory from the caller's table requires the right direction (stdin
  readable, stdout/stderr writable). The child gets its bindings as its own
  stdio slots 0, 1, 2; pipe ends add one reference each and bound file slots
  can be closed with `close(0..2)`. A process spawned through legacy `spawn`
  (17) keeps its old behaviour exactly: console input on fd 0, console output
  on fd 1 and fd 2 closed.
- **Kill.** `SYS_KILL` (33) lets a parent terminate only its own direct child.
  The victim becomes a zombie immediately with killed status
  `CRASH_STATUS_BASE | 13` (`0x4000_0000_0000_000d`, `killed-by-parent`); its
  descriptors, including pipe ends, are closed and the opposite pipe ends are
  woken. Killing an already-zombie child returns `0` without changing its
  status. Any other target (self, a missing pid, a child asking to kill its
  parent, or an unrelated process) returns `-3` and has no side effects.
- **Out of scope:** ptys, signals, job control and line discipline are not
  implemented; the Terminal keeps its own line editing and uses `/disk/bin`
  programs through `spawn_stdio`.
- **Gate evidence.** `scripts/m5a_test.py` boots the dedicated
  `m5a-gate-test` image at 256M and 512M with a fresh 64 MiB FAT32 scratch disk
  staged by `scripts/m5a_fixtures.py` (`/disk/bin/cat`, `bigout`, `crashout`,
  `killprobe` and 200 `/disk/bench` files). The kernel gate runs the embedded
  `m5a.elf` driver waves: a 12,288-byte output (`bigout`) read to EOF with FNV
  check while the writer blocks, a 5,000-byte echo through `/disk/bin/cat` with
  stdin/stdout pipes, EOF after the writer closes, a blocked reader woken by a
  write, broken-pipe `-13` both before any write and for a writer blocked on a
  full ring whose reader closes, `crashout` writing 100 bytes then dying with
  `divide-error` (parent sees EOF and status `0x4000_0000_0000_0007`), parent
  `kill` of a blocked child (`killed-by-parent` status), non-child kills
  returning `-3`, per-process pipe cap `-11`, fd-table full `-6`, a 16-pipe
  full-table wave refused with `-11`, and a parent exiting with pipes open
  while an orphan cat inherits ends. Every wave checks frames, heap, process
  table and pipe counts return to the boot baseline and logs `m5a NO-LEAK ...
  pipes-active=0 pipe-ends=0 pipes-created=31 pipes-released=31
  fat-full-scans=1` (created/released counts are per run).

### M4A shared memory, handles, channels and framebuffer grant

All M4A state is static and bounded; no syscall allocates from the kernel heap
and no interrupt handler touches it. Every user pointer is validated through
the copy helpers before use.

| Limit | Value |
| --- | --- |
| Maximum desktop windows (`MAX_WINDOWS`) | 64 |
| Handles per process | 20 ordinary processes; 72 for the compositor role (`MAX_COMPOSITOR_HANDLES = MAX_WINDOWS 64 + CHANNEL_CAPACITY 8`) |
| Shared-memory objects system-wide | 72 |
| Pages per shared-memory object | 2025 (8,294,400 bytes = 1920x1080 32-bit buffer) |
| Shared-memory pages per process | 4096 (16 MiB), counting each shared-memory object referenced by the process's handles or mappings once |
| Shared-memory pages system-wide | `min(free_frames_at_boot / 8, 16384)`; documented cap 64 MiB (16,384 pages). At 256 MiB with 50,734 free frames the limit is 6,341 pages; at 512 MiB it scales with free RAM |
| Shared-memory mappings per process | 20 ordinary processes; 72 for the compositor role (`MAX_COMPOSITOR_MAPPINGS`) |
| Channels | 8 |
| Messages per channel direction | 8 |
| Message size | 64 bytes |
| Shared-memory mapping window | `0x40000000`, seventy-two 8,294,400-byte slots (`stride=8294400`) ending at `0x63988000`, below `0x70000000` |
| Framebuffer mapping window | `0x70000000`, up to 4096 pages |

- A handle is an index into the calling process's own table. The same number
  in another process names nothing; handles are translated only when a message
  carries `MSG_FLAG_PASS_HANDLE` through the compositor channel. A forged or
  closed handle returns `-1`.
- **Window and role limits (M4E):** the compositor holds one passed buffer
  handle and one mapping per window. Its role cap is `MAX_WINDOWS + 8 = 72`
  handles and mappings: one per window plus one full channel queue (8) of
  headroom, so pipelined create requests that arrive at the window cap are
  still translated and refused by the compositor with window-limit ACKs
  instead of failing earlier in the handle-pass path. Ordinary processes keep
  20. When the compositor is at 64 windows it refuses another
  `MSG_WINDOW_CREATE` with ACK `-11`, logs `FORGEFRAME: m4a compositor
  window-refused owner=<pid> id=<id> reason=window-limit max=64 ret=-11`, and
  closes any passed handle (including handle 0) so the refusal leaves no
  object, handle or mapping behind. The M4E probe reaches the cap (59 app
  windows plus the five live shell surfaces including the M4L-3 tooltip, and
  the probe's one buffer object), proves three pipelined refusals, destroys one
  window and recovers one, then destroys all probe windows; the kernel gate
  checks `(shm-objects, compositor-handles, compositor-mappings) = (5, 5, 5)`
  after the probe exits, which are the five remaining shell surface objects. The round trip is logged
  in the IPC init line as `max-windows=64 max-compositor-handles=72
  max-compositor-mappings=72`.
- **Close and minimise animations during the window cap (M4V-2):** a closing
  window is removed from the window table, and its buffer handle and mapping
  are closed and unmapped, as soon as `MSG_WINDOW_DESTROY` is handled; the
  destroy ACK does not wait for the leave motion. The close animation plays
  from a compositor-owned snapshot in anonymous memory (a native-size RGBA
  layer) that does not use a window slot, client handle or client mapping, so
  it does not count toward the 64-window cap or the client's handle, mapping,
  shm or page quota. The snapshot pool is bounded: at most **4** concurrent
  close snapshots (`MAX_CLOSE_SNAPSHOTS = 4`), one anonymous mapping of at
  most 1024 pages each; a close that arrives with all 4 slots busy, with an
  oversized layer or when the anonymous map fails skips the animation and
  completes immediately. Reduced-motion mode starts no snapshot and completes
  immediately. A minimised window is not destroyed: it keeps its slot, handle
  and mapping because the app window still exists, and its minimise animation
  uses the compositor's single window-animation cache with no extra client
  resource.
- **Compositor cull boxes:** each present computes the bounding box of the
  fully opaque app windows and the bounding box of all visible app windows
  plus the largest shadow reach. Pixels outside the opaque box skip the
  top-opaque pre-scan, and pixels outside the reach box skip the app window
  loop; the shell taskbar and flyouts still draw on top. The boxes only cull
  work (a stale or missing box draws every window in order), so pixel output
  is unchanged; the M4E final wallpaper check and the M4C/M4V1C pixel checks
  cover pixels outside app-window reach. Coincident stacked windows with the
  same rect, fade and focus combine their identical shadows in one blend.
- A shared-memory object is freed when its last handle and its last mapping
  are gone. Mappings are read/write, NX and user; the writable+executable
  combination is refused. `shm_map(handle, 1)` (`SHM_MAP_FLAG_READ_ONLY`)
  maps read-only pages (R, NX, user); a write to that mapping faults with
  `user-write-denied` and kills only the writing process.
- **Sealing (M4V syscall 47).** `shm_seal_ro(handle)` seals an object
  read-only. It returns `-3` while any writable mapping of the object is live
  in any process (owner or receiver), and `-1` for a bad handle. On success it
  returns `0` and sets a permanent seal on the shared-memory object. After
  sealing, `shm_map` with flags `0` (writable) on that object returns `-3` for
  every process, including the owner and a receiver that got the handle
  through `MSG_FLAG_PASS_HANDLE`; read-only maps (`flags = 1`) still work,
  handle passing is unchanged and `shm_unmap` is unchanged. Sealing an already
  sealed object returns `0`. The seal lives on the object, not on a handle or
  mapping, so every holder sees it, and it is never cleared by close or
  unmap.
- **Per-process quota:** a process may reference at most 4096 shared-memory
  pages (16 MiB) through its handles and mappings. `shm_create` and handle
  passing (`MSG_FLAG_PASS_HANDLE`) check the quota before allocating an
  object, handle or frame; an over-quota request returns `-11` with no state
  change and logs `reason=process-quota`. Passing a handle for an object the
  receiver already references does not double-count it.
- Only the first process spawned with the compositor role may call `fb_map`.
  Any other process gets `-3`. The mapping uses PCD+PWT (uncached; IA32_PAT is
  not reprogrammed) and NX. When the compositor maps it, the kernel stops
  drawing the text console to the screen and keeps serial output. When the
  compositor dies, the kernel unmaps its pages, takes the screen back, redraws
  the console and logs `reason=<fault-or-exit> action=restore-kernel-console`.
- A client's `channel_recv` blocks in `ProcessState::BlockedChannel`; the
  scheduler loop completes it when a message arrives or the compositor dies.
  The compositor's receive blocks the same way until a client message or a
  synthetic `MSG_PEER_GONE` arrives. A full queue returns `-4`; a dead peer
  returns `-5`.
- Message layout (little-endian, 64 bytes): `kind u32@0`, `flags u32@4`,
  `sender_pid u64@8`, `arg0..arg4 u64@16..48`, `handle u64@56`.
- **Compositor/client message IDs:** every assigned kind is listed in this one
  table. `C` is a client app, `S` the shell, `K` the kernel and `Comp` the
  compositor. `0x800A` is unused; an unlisted kind is refused with `-1`.

| Kind | Decimal | Name | Direction | Purpose |
| --- | --- | --- | --- | --- |
| `0x0001` | 1 | `MSG_WINDOW_CREATE` | C/S -> Comp | Create window `arg0 = id`, `arg1..arg4 = x, y, w, h`; passed shm `handle` is the buffer |
| `0x0002` | 2 | `MSG_WINDOW_DESTROY` | C/S -> Comp | Destroy own window `arg0 = id` and release its buffer mapping |
| `0x0003` | 3 | `MSG_WINDOW_MOVE` | C -> Comp | Move own window `arg0 = id` to `arg1 = x`, `arg2 = y` (clamped to screen) |
| `0x0004` | 4 | `MSG_WINDOW_RESIZE` | C -> Comp | Resize own window `arg0 = id` to `arg1 = w`, `arg2 = h` |
| `0x0005` | 5 | `MSG_WINDOW_RAISE` | C -> Comp | Raise own window `arg0 = id` to the top of the z-order |
| `0x0006` | 6 | `MSG_WINDOW_SHOW` | C/S -> Comp | Show (`arg1 != 0`) or hide (`arg1 == 0`) window `arg0 = id` |
| `0x0007` | 7 | `MSG_BUFFER_UPDATE` | C -> Comp | Redraw window `arg0 = id` damage `arg1..arg4 = dx, dy, dw, dh` from the shm buffer |
| `0x0008` | 8 | `MSG_NOOP` | C -> Comp | No operation |
| `0x0009` | 9 | `MSG_WINDOW_SET_TITLE` | C -> Comp | Set window `arg0 = id` title from up to 32 bytes packed little-endian in `arg1..arg4` |
| `0x000A` | 10 | `MSG_WINDOW_ACTIVATE` | S -> Comp | Activate and focus window `arg0 = id` |
| `0x000B` | 11 | `MSG_WINDOW_MINIMIZE` | S -> Comp | Minimise window `arg0 = id` |
| `0x000C` | 12 | `MSG_SHELL_HELLO` | S -> Comp | Register the shell owner; later hellos from another pid are rejected |
| `0x000D` | 13 | `MSG_TEST_NOTIFY` | test client -> Comp | Post a test notification; accepted only in M4C gate test mode |
| `0x000E` | 14 | `MSG_SHELL_READY` | S -> Comp | Tell the compositor the shell surfaces are ready |
| `0x000F` | 15 | `MSG_CLIPBOARD_SET` | C -> Comp | Publish UTF-8 text: `arg0 = bytes`, shm `handle` passed with `MSG_FLAG_PASS_HANDLE`, max 4096 bytes |
| `0x0010` | 16 | `MSG_CLIPBOARD_GET` | C -> Comp | Read text into passed shm `handle`: `arg0 = max bytes`; focused, visible and user-input gated |
| `0x0011` | 17 | `MSG_SETTINGS_CHANGE` | C -> Comp | M4K Settings request: `arg0 = theme index (0 dark, 1 light, 2 high-contrast)`, `arg1 = accent index 0..7`, `arg2 = wallpaper mode (0 default, 1 solid)`, `arg3 = solid colour 0xRRGGBB` (ignored for default). Accepted only from a focused, visible window after a fresh qualifying user input event (the same grant as clipboard paste); refused requests log `m4k compositor settings refused requester=<pid> reason=unfocused, minimized, no-input or bad-request` and change nothing. Accepted requests save `/disk/etc/settings.cfg`, apply live and broadcast `MSG_THEME` with the new state |
| `0x8001` | 32769 | `MSG_ACK` | Comp -> C/S | Operation result: `arg0 = window id`, `arg1 = 0` or negative error |
| `0x8002` | 32770 | `MSG_PEER_GONE` | K -> Comp/C/S | Synthetic notice when the channel peer exits or dies |
| `0x8003` | 32771 | `MSG_INPUT` | Comp -> C/S | Input event: `arg0 = kind (low 32) / mods (high 32)`, `arg1 = code / value`, `arg2 = dx / dy`, `arg3 = window id` |
| `0x8004` | 32772 | `MSG_WINDOW_STATE` | Comp -> S | Window-state snapshot message (one per app window, then metadata); shell replies `MSG_SHELL_STATE_ACK` |
| `0x8005` | 32773 | `MSG_SHELL_DISMISS` | Comp -> S | Close the visible flyout: `arg0 = reason code` |
| `0x8006` | 32774 | `MSG_SHELL_COMMAND` | Comp -> S | Forward a shell command: `arg0 = 1` Win tap, `2` Quick Settings, `3` Notifications, `4` desktop, `5` Files |
| `0x8007` | 32775 | `MSG_SHELL_SCREEN` | Comp -> S | Screen geometry and startup settings, sent once on `MSG_SHELL_HELLO`: `arg0 = width`, `arg1 = height`, `arg2 = display scale percent`, `arg3 = packed settings (bits 0..7 theme index, bits 8..15 accent index, bit 16 = 1 when loaded from /disk/etc/settings.cfg, 0 for defaults)`, `arg4 = wallpaper colour 0xRRGGBB or 0xFFFF_FFFF for the default wallpaper` |
| `0x8008` | 32776 | `MSG_SHELL_NOTIFY` | Comp -> S | Forward a test notification from `MSG_TEST_NOTIFY` |
| `0x8009` | 32777 | `MSG_SHELL_REAP` | Comp -> S | Report a gone client whose windows were removed: `arg0 = pid` |
| `0x800A` | 32778 | — | — | Unused |
| `0x800B` | 32779 | `MSG_SHELL_STATE_ACK` | S -> Comp | Acknowledge a window-state snapshot |
| `0x800C` | 32780 | `MSG_WINDOW_CLOSE` | Comp -> C | Close request: `arg0 = window id`; a 500-tick deadline starts |
| `0x800D` | 32781 | `MSG_WINDOW_CLOSE_ACK` | C -> Comp | Client owns the close and prompts: `arg0 = window id`; cancels the deadline |
| `0x800E` | 32782 | `MSG_CLIPBOARD_DATA` | Comp -> C | Clipboard reply: `arg0 = bytes`, `arg1 = owner pid`, `arg2 = generation`; text is written into the requester's shm handle |
| `0x800F` | 32783 | `MSG_POPUP_DISMISS` | Comp -> C | Close transient popups (context menus): `arg0 = window id` |
| `0x8010` | 32784 | `MSG_THEME` | Comp -> C/S | Desktop theme changed: `arg0 = 0` dark, `1` light, `2` high-contrast, `arg1 = accent index 0..7`, `arg2 = wallpaper mode (0 default, 1 solid)`, `arg3 = solid colour 0xRRGGBB` |
| `0x8011` | 32785 | `MSG_FONT` | Comp -> C/S | Shared UI font handle (M4V-1): after window-create ACK and on scale-change broadcast, sent with `MSG_FLAG_PASS_HANDLE` and the font `handle`; `arg0 = display scale percent`, `arg1 = font generation`, `arg2 = fallback reason code (0 = ok)`, `arg3 = bytes`, `arg4 = pages`; no pass flag or handle means fallback |
| `0x8012` | 32786 | `MSG_ICONS` | Comp -> C/S | Shared read-only FFICON2 icon handle (M4V-2): after the window-create ACK and on a scale-change broadcast, sent with `MSG_FLAG_PASS_HANDLE` and the icon `handle`; `arg0 = display scale percent`, `arg1 = icon generation`, `arg2 = fallback reason code (0 = ok, then the codes in [M4V-2 shared read-only icons](#m4v-2-shared-read-only-icons-msg_icons))`, `arg3 = blob bytes`, `arg4 = 4 KiB pages`; no pass flag or handle means the embedded FFICON1 masks stay in use |
| `0x8013` | 32787 | `MSG_SCREEN_QUERY` | C -> Comp | Ask for the work area and cascade slot before a default window is created (M4V-1 polish): `arg0 = future window id`; the compositor replies to the sender with `MSG_SCREEN_INFO` |
| `0x8014` | 32788 | `MSG_SCREEN_INFO` | Comp -> C | Reply to `MSG_SCREEN_QUERY`: `arg0 = screen width`, `arg1 = work height` (screen height minus the taskbar), `arg2 = display scale percent`, `arg3 = cascade slot` (number of current non-shell windows) |

### M4V-2 shared read-only icons (`MSG_ICONS`)

Handoff note for Agent 1: `MSG_ICONS` is `0x8012` (32786), constant
`sys::MSG_ICONS` in `user/src/sys.rs`. It is a compositor-to-client message
only (`Comp -> C/S`). The kernel does not inspect or route it by name; it
travels over the existing channel with an optional passed handle. No kernel
change is needed for it.

- **Direction and timing.** The compositor sends `MSG_ICONS` to a window
  owner after the `MSG_WINDOW_CREATE` ACK, and broadcasts it to every current
  window owner when the display scale changes and the shared icon object is
  rebuilt. Shell, Files, Editor and Settings consume it through
  `ui::icon_loader::on_message`.
- **Message layout** (the standard 64-byte message from this document):
  `flags` has `MSG_FLAG_PASS_HANDLE` when `handle` is a valid sealed
  read-only shared-memory object; `arg0 = display scale percent` (100, 125,
  150, 200); `arg1 = icon generation` (increments on each rebuild, 0 before
  the first load); `arg2 = fallback reason code`; `arg3 = blob bytes`;
  `arg4 = blob pages` (4 KiB pages, the object size is `pages * 4096`);
  `handle = shared object handle`. Without the pass flag the receiver keeps
  the embedded FFICON1 masks.
- **Fallback reason codes** (compositor side): `0` ok, `1` missing blob
  (`ui-icons-missing`), `2` bad file size (`ui-icons-bad-size`), `3` open
  failed, `4` create failed, `5` map failed, `6` read failed, `7` invalid
  FFICON2 (`ui-icons-invalid`, the parser reason is logged), `8` unmap
  failed, `9` seal failed.
- **Blob source and object.** Scale `S` loads
  `/disk/system/icons/forgeframe-icons-<S>.fficon`. The compositor reads it
  into a shared object of `ceil(size / 4096)` pages, validates it with the
  untrusted FFICON2 parser, unmaps its writable mapping and seals the object
  with `shm_seal_ro` (syscall 47) before sending. The receiver maps the
  handle with `SHM_MAP_FLAG_READ_ONLY` (flags `1`), validates the bytes with
  the same parser, keeps the read-only mapping for the process life, and
  unmaps and closes the old object when generation or scale changes. A
  writable map of the sealed object returns `-3`; a write to the read-only
  mapping faults with `user-write-denied` and kills only that process.
- **FFICON2 layout.** Header 32 bytes: magic `FFICON2\0` (8 bytes), `version
  u8` (2), `icon_count u8`, `size_count u8`, `theme_count u8` (3),
  `glyph_count u16`, `reserved u16` (0), `total_bytes u32`, `sizes_offset
  u32` (32), `table_offset u32`, `body_offset u32`. Then `size_count`
  little-endian `u16` pixel sizes (ascending, 8..128). Then `glyph_count =
  icon_count * size_count * theme_count` entries of 12 bytes: `icon_id u8`,
  `size_index u8`, `theme u8` (0 dark, 1 light, 2 high contrast), `reserved
  u8` (0), `offset u32`, `length u32`; entries are in icon, size, theme
  order and the streams are contiguous from `body_offset`. Each stream is
  RLE pixels for one `size x size` glyph, row major: a run is `count u8`
  (1..254) + `value u32`, or `0xFF` + `count u16` (>=255) + `value u32`;
  `value = 0` or `(r << 24) | (g << 16) | (b << 8) | a` (straight,
  non-premultiplied channels). Theme 2 allows only alpha 0 or 255.
- **Log lines.** Compositor: `FORGEFRAME: m4v2 compositor ui-icons
  path=/disk/system/icons/forgeframe-icons-<S>.fficon scale=<S> status=ok
  reason=ok source=shm bytes=<n> icons=29 glyphs=<n> pages=<n>
  shm-handle=<h> seal=ok writable-map=unmapped load-us=<n>`, or `status=fallback
  reason=<code> source=embedded-ff1 ... seal=none`. App: `FORGEFRAME: m4v2
  ui-icons path=... scale=<S> status=ok reason=ok source=shm-ro bytes=<n>
  icons=<n> glyphs=<n> pages=<n> handle=<h>`, or `status=fallback
  reason=<code> source=embedded-ff1`.

### M4B input, focus and window buffer limits

All M4B input state is static and bounded. Interrupt handlers allocate nothing
and print nothing; the input ring is 512 events of 32 bytes.

- **Devices**: the PS/2 mouse is initialised on the i8042 aux port. ISA IRQ12
  is routed through the IOAPIC to vector 67 (applying MADT overrides) only for
  the desktop profile or the M4B gate. The non-desktop M3B path keeps its exact
  two routes (keyboard vector 65, COM1 vector 66); `fb_map` switches the
  keyboard to desktop event mode for the compositor. COM1 remains the serial
  shell and console.
- **Mouse decoding**: standard 3-byte packets with bit-3 sync checks; bytes
  that arrive out of sync are discarded and counted. The IRQ handler receives
  AUX bytes from the shared `i8042::drain()`, pushes decoded events into the
  bounded ring, wakes a blocked compositor reader, and the dispatcher sends EOI.
  Keyboard bytes found in the same drain are handed to the keyboard decoder,
  never discarded. If the IntelliMouse ID probe reports device ID 3 (wheel),
  4-byte packets decode the wheel as `INPUT_MOUSE_WHEEL`.
- **Input event layout** (little-endian, 32 bytes, shared by kernel and user):
  `kind u32@0`, `mods u32@4`, `code u32@8`, `value i32@12`, `dx i32@16`,
  `dy i32@20`, `reserved u64@24`. Kinds: `1` key down, `2` key up,
  `3` mouse move, `4` button down, `5` button up, `6` wheel. Modifier bits:
  Shift `1`, Ctrl `2`, Alt `4`, Win `8`. Key codes are set-1 base codes, with
  `0x100` set for E0-extended keys (for example Win = `0x15B`). Mouse `dx`/`dy`
  are screen coordinates (positive right/down; raw PS/2 Y is negated in the
  kernel); button value is `1` for left.
- **Compositor-only delivery**: `input_read` and `input_read_batch` return `-3`
  to every process that is not the compositor. Queued input events are copied
  before pending channel work is reported, so a client flooding buffer updates
  (for example Files reading a large file during a directory listing) cannot
  starve pointer and keyboard input. The compositor blocks in
  `ProcessState::BlockedInput` when no event or channel message is pending; an
  IRQ push or a channel send marks the compositor ready again. An optional
  `input_read` tick timeout (used for the 500-tick window close fallback) marks
  the compositor ready with return `2` at its deadline; `next_input_deadline()`
  feeds the tickless idle deadline, so it adds at most one timer IRQ while a
  close request is pending.   For a fast burst the compositor polls with
  `u64::MAX` (return `2` when empty) and drains up to 32 events per
  `input_read_batch` call, queueing routed events in a 512-entry pending input
  queue. After one quiet tick it flushes the queue to clients in order, waiting
  up to one tick when a client channel is full instead of dropping input. A
  client whose channel stays full for 20 ms is marked stalled: its queued events
  are dropped and reported through the normal `key-drop`/`key-drops` path, and
  other clients keep receiving input in order. The toolkit drains all pending
  client messages, applies them, redraws once and sends one merged damage
  rectangle; Files, Editor, Terminal and Settings use this loop. The M4A channel receive path is unchanged for
  clients. When the compositor exits or dies, desktop input mode is disabled
  and the ring is cleared.
- **Compositor behaviour**: a 12x18 software cursor is drawn and clamped to the
  screen with damage tracking of only the old and new cursor rectangles.
  Left click focuses and raises the window under the cursor; dragging the
  title bar moves the window; the focused window is drawn with a white border
  (`0x00FFFFFF`) instead of the unfocused orange. Alt+Tab cycles focus and
  raises the next window; Win+D toggles showing the desktop. The compositor
  keeps only its documented shortcuts: Alt+Tab, Win+D, Win+A, Win+N and the
  reserved `docs/design-language.md` shortcuts Win+E, Win+Left/Right,
  Win+Up/Down, Win+X and Win+L. Alt+T is removed (M4K): theme, accent and
  wallpaper change only through the Settings app (`MSG_SETTINGS_CHANGE`). No
  other undocumented shortcuts are claimed. All other Alt
  and Win key events, and the modifier state on
  other keys, go to the focused client. A modifier down is buffered until the
  chord is decided: a non-shortcut key flushes the modifier down and then the
  key; a modifier tap sends a balanced down/up pair; a shortcut consumes the
  modifier and logs `shortcut-mod ... action=consume`; and a focus change
  releases a delivered modifier with a synthetic up and a pending modifier
  with a balanced down/up pair, so clients never see unbalanced state.
  Keyboard events are sent as `MSG_INPUT` (`0x8003`) only to the focused
  window's client; a client never receives input for another window. Idle with
  a still cursor copies 0 pixels and the compositor blocks in `input_read`; its
  idle log carries a real cumulative `total-pixels` counter, and the M4B gate
  measures zero compositor frame copies in the idle window while no process is
  runnable and the CPU halts. The idle marker (`FORGEFRAME: m4a compositor idle
  frames=F total-pixels=P action=input-read-block`) is logged only after a
  bounded `input_read` grace wait (`IDLE_GRACE_TICKS`, 10 ticks) and a final
  nonblocking poll find the ring empty and no channel work queued. A client
  that was just sent input wakes the compositor through channel work during
  the grace, so its redraw is queued before the marker. The marker therefore
  means every damage rectangle queued for the last flushed frame has been
  copied and the compositor is about to block; the CPU halts during the grace,
  so disk I/O waits still idle-halt.
  Desktop gates (`scripts/screenshot.py`: `compositor_settled`,
  `wait_compositor_idle`, `capture_settled`) record the serial-log offset
  before the action that triggers the redraw, wait for the first idle marker at
  or after it whose `frames` equals the last logged frame, and only then take
  the QEMU screenshot, instead of sleeping for a fixed time.

The M4B verification gate (256 MiB and 512 MiB) drives QMP `input-send-event`
for mouse moves, clicks, title-bar drag, Alt+Tab, Win+D, Alt+F and keys, checks
focus, z-order and client receipt, pixel-checks the dragged screenshot, checks
sync-loss recovery, idle halting, a 1920x1080 buffer create/map, per-process
and system over-limit refusals and no leaks.

### M4D-core shared toolkit and window titles

- **Toolkit:** `user/src/ui/` is a `no_std` library linked by the compositor
  and toolkit apps. `ui::draw` provides bounds-checked fill, rounded rectangle,
  one-pixel borders, blit and clipping into a client shared buffer. `ui::font`
  parses the embedded `FFFONT1\0` Forgeframe Console blob as untrusted input
  (8x16, and 16x32 at 2x) and falls back to a built-in replacement glyph on any
  malformed header, table, offset or length. `ui::theme` holds light/dark colour,
  spacing, radius and typography tokens; `ui::widgets` provides label, button,
  text field, list and title bar; `ui::app` provides the window client and
  bounded damage list.
- **Window titles:** `MSG_WINDOW_SET_TITLE` (kind 9) carries up to 32 title
  bytes packed little-endian in `arg1..arg4`. The compositor renders the title
  with the toolkit `TitleBar` widget into a bounded scratch canvas and keeps a
  1-bit text mask per window; titles are right-aligned so legacy title-bar hit
  areas and pixel checks are unchanged.
- **Pointer events:** a window opts in with `MSG_FLAG_POINTER_EVENTS = 2` on
  `MSG_WINDOW_CREATE`. The compositor routes mouse move, button and wheel
  events as `MSG_INPUT` with window-content-local coordinates to the topmost
  opted-in window under the cursor; legacy windows do not set the flag and keep
  their M4A/M4B behaviour.
- **Idle:** toolkit apps block in `channel_recv`; the compositor blocks in
  `input_read`. The M4D gate measures zero compositor frame copies in the idle
  window while no process is runnable and the CPU halts.

### M4C desktop shell

- **Syscalls:** `getpid` (29) returns the caller pid; `wait_nohang` (30)
  polls one child without blocking, writes the exit status and reaps a zombie
  with reason `wait-nohang`. Both are scheduler-aware and return `-3` to an
  unscheduled caller.
- **Backend limits:** M4C originally set `MAX_HANDLES` and `MAX_SHM_MAPPINGS`
  to 20 per process and `MAX_SHM_OBJECTS` to 24 system-wide. M4E replaces these
  with a documented 64-window cap (`MAX_WINDOWS`), role-scaled compositor
  limits of 72 handles and 72 mappings (`MAX_WINDOWS + CHANNEL_CAPACITY`), and
  72 shared-memory objects system-wide. Ordinary processes still have 20
  handles and 20 mappings; the M4A probe still tests those ordinary-process
  limits. A single probe can hold at most 40 objects (20 mapped objects after
  closing their handles plus 20 open handles), so its final refusal is the
  20-handle table limit, not the 73rd system object; `MAX_SHM_OBJECTS = 72`
  is logged in the IPC init line but its 73rd-object refusal is not
  exercised by a gate. The per-process quota of 4096 shared-memory pages
  (16 MiB) is unchanged and still bounds total shared memory per process.
  M4A/M4B gate expectations and docs record the 72-object limit. The real
  Files app (M4E) replaces the M4C placeholder.
- **Window close (`MSG_WINDOW_CLOSE = 0x800C`):** compositor to client.
  `arg0` is the window id; `arg1`..`arg4`, `flags` and `handle` are 0, and
  `sender_pid` is the compositor pid (filled by the kernel on send). The client
  destroys the window with `MSG_WINDOW_DESTROY`. The compositor logs
  `window-action action=close close-request=sent` and sets a 500-tick deadline
  (5 s at the 100 Hz tick, `CLOSE_TIMEOUT_TICKS`, matching
  `WINDOW_CLOSE_TIMEOUT_TICKS` in `kernel/src/ipc.rs`). It waits for the
  deadline with the bounded `input_read` timeout. A client that needs user
  confirmation sends `MSG_WINDOW_CLOSE_ACK = 0x800D` (client to compositor;
  `arg0` is the window id; `arg1`..`arg4`, `flags` and `handle` are 0, and
  `sender_pid` is the client pid filled by the kernel) before prompting. The
  compositor clears that window's deadline and logs `close-request=deferred`;
  the client then owns the close and either destroys the window or keeps it
  open when the user cancels. If a window still exists when its deadline
  expires without an ACK or destroy, the compositor logs `close-request=timeout`
  and destroys the window itself (unmap buffer, forget focus, remove window,
  tell the shell); the client is not blocked and the compositor keeps serving
  other windows. If the client channel is full (`-4`), it logs
  `close-request=pending ret=-4` and still waits for the same timeout; any
  other queue error logs `close-request=failed ret=<code>` and uses the
  destroy path at once.
- **Shell messages (user-space protocol, kinds 10..14 and 0x8005..0x800B):**
  `MSG_WINDOW_ACTIVATE` (10), `MSG_WINDOW_MINIMIZE` (11), `MSG_SHELL_HELLO`
  (12), `MSG_TEST_NOTIFY` (13), `MSG_SHELL_READY` (14, shell to compositor);
  compositor-to-shell `MSG_SHELL_DISMISS` (`0x8005`), `MSG_SHELL_COMMAND`
  (`0x8006`), `MSG_SHELL_SCREEN` (`0x8007`), `MSG_SHELL_NOTIFY` (`0x8008`),
  `MSG_SHELL_REAP` (`0x8009`) and `MSG_SHELL_STATE_ACK` (`0x800B`). Shell
  surfaces use `MSG_FLAG_SHELL = 4`, `MSG_FLAG_SHELL_FLYOUT = 8` and
  `MSG_FLAG_INITIAL_HIDDEN = 16`.
- **Shell authorization:** the first `MSG_SHELL_HELLO` fixes the shell owner;
  later hellos from another process are rejected. Only the shell owner may
  create shell surfaces or send activate/minimize requests. `MSG_TEST_NOTIFY`
  is accepted only when the compositor was spawned in M4C gate test mode
  (case 1); normal desktop runs reject it. Keyboard modifier events follow
  flyout focus when a flyout is open instead of leaking to the app behind it.
- **Layering:** the compositor draws base app/desktop pixels first, then
  non-flyout shell surfaces (taskbar), then flyout surfaces with rounded clip
  checks, so Start, Quick Settings and Notifications sit above app windows.
### M4F tickless idle and display scale

- **Timer modes:** the local APIC timer starts periodic at boot so all earlier
  gates and the boot path are unchanged. `lapic::probe_one_shot()` checks that
  the LVT timer reads back vector 64 with the periodic and mask bits clear.
  When the probe passes, the timer switches to one-shot mode only when the
  scheduler has no ready process (`idle_wait()` after `pick_ready()` returns
  `None`) and logs
  `FORGEFRAME: m4f tickless mode=oneshot available=yes vector=64 tick-hz=100 fallback=periodic-if-unavailable`.
  Before a ready process runs, `arm_running_tick()` calls `enter_periodic_mode()`
  to restore the periodic LVT; the first shortened reload consumes the carried
  remainder and the next timer IRQ restores the full reload. When fewer than
  `PERIODIC_RELOAD / 16` counts remain to the next tick boundary, that tick is
  counted immediately and the periodic timer starts with the full reload: a
  periodic reload of a few counts fires at hundreds of kilohertz to megahertz
  rates, which starves QEMU TCG's timer/IO loop under parallel load and freezes
  the VM. The early tick is at most 1/16 of a tick (about 0.6 ms) and keeps
  sleep lateness inside the documented 2-tick tolerance. While two busy
  processes run, the timer stays periodic. A failed probe, or a build with the
  legacy PIT/8259 timer, keeps the periodic tick as the fallback.
- **Tick accounting:** periodic mode still counts one tick per timer interrupt.
  In one-shot mode the armed count is converted to elapsed APIC counts against
  the calibrated `PERIODIC_RELOAD` count, with the fractional remainder carried
  in `RESIDUAL_COUNTS`, so the tick count stays monotonic and does not lose or
  gain time across mode switches, long idle gaps or hardware interrupts.
  `sync_hardware_interrupt()` converts elapsed counts when the keyboard, COM1,
  PS/2 mouse or disk IRQ arrives, then immediately re-arms the next tracked
  one-tick count as a one-shot so a device IRQ never leaves the timer disarmed.
  A periodic-to-one-shot switch accounts a full `PERIODIC_RELOAD` period when
  the periodic current count reads zero.
- **Running processes:** `launch_slot()` calls `arm_running_tick()` before a
  ready process runs. It keeps the periodic 100 Hz tick, or restores it from
  one-shot idle mode, so the preemptive round-robin timeslice and fairness are
  unchanged. `idle_wait()` is the only caller of `arm_idle_until()`.
- **Idle:** when no process is ready, `idle_wait()` computes the earliest
  pending deadline across sleeping processes (`BlockedSleep.sleep_deadline`,
  which includes the shell's wake-on-channel clock minute sleep), blocked
  `wait_event` calls (`BlockedWaitEvent.wait_deadline` for tick timeouts and
  `BlockedWaitEvent.wait_deadline_ns` for nanosecond deadlines, which are zero
  for no timeout) and any scheduler stop deadline, then calls
  `arm_idle_until(deadline)`. One one-shot
  count covers the deadline (deadlines longer than the 32-bit counter are
  chained), so the CPU executes `hlt` once per gap instead of waking every 10 ms.
  With no deadline it loads the maximum count; the next hardware interrupt or
  far-future expiry converts elapsed counts into ticks and rearms. A deadline
  at or before the current tick returns `IdleArm::Expired` without halting (or
  the scheduler runs the ready work immediately); a deadline at or before now
  never arms a one-count halt.
- **Interrupt wake:** when a keyboard, mouse, COM1, input or virtio-blk IRQ
  readies a process, the handler notes the wake and the IRQ exit path reschedules
  at once. A running ring-3 process is saved and preempted into the scheduler
  like a timer tick; a wake during the scheduler idle halt returns to the loop,
  which runs the readied process before halting again. No process waits for the
  next periodic tick. The scheduler loop keeps IF=0 across the "nothing ready"
  check, rechecks `pick_ready()` with IF=0, and the halt is the atomic
  `sti; hlt; cli` pair, so a pending IRQ wakes the CPU instead of being
  delivered between the check and the halt.
- **Display scale:** `display::init(width, height)` chooses 100, 125, 150 or 200
  from the framebuffer width with the rule in [`specs/tokens.md`](specs/tokens.md)
  and accepts the boot option `forgeframe.scale=100|125|150|200`; invalid values
  are ignored with source `rule-invalid-cmdline-ignored`. The result is logged
  once, exposed as `SYSINFO.display_scale_percent` and `FbInfo.reserved`, and
  selects the framebuffer console font: 8x16 at 100/125/150 and 16x32 at 200.
  User programs set `ui::scale::percent()` at startup, scale layouts with
  `ui::scale::px`, select nearest-size icons and keep integer glyph scales
  (`ui::scale::font_scale_at`). The compositor logs
  `FORGEFRAME: m4f compositor scale=N percent`, sends the percentage to the shell
  in `MSG_SHELL_SCREEN.arg2`, and raises its shell surface caps to 1280x1024
  flyouts and 128 px taskbar height. Shell, Files and toolkit demo log their
  scaled layout and `clipped=no`.
- **Gate:** `scripts/m4f_test.py` builds or reuses the `m4f-gate-test` image,
  boots 1280x800 auto (100), 1600x1200 override 100, 1600x1200 auto (125),
  override 150 and override 200 at 256 MiB, plus scale-200 at 512 MiB, checks
  display/timer/layout logs and pixel samples, drives the shell flyouts over QMP
  at each scale, and requires the kernel `M4F PASS` log and QEMU exit status 85
  (0x2a). The kernel gate also checks the rule boundaries, a 10-second periodic
  baseline against the same 10-second tickless desktop idle window, clock wake
  at tick 6000 with the next deadline 12000, a 1-second (100-tick) sleep probe
  with a +2-tick tolerance, and uptime against elapsed time.

### Stabilisation: atomic idle, stress gate and per-run evidence

- `kernel/src/serial.rs`: `write_byte()` waits for LSR THR-empty for at most
  `MAX_TX_POLLS = 100,000` documented polls, then drops the byte and increments
  a dropped-byte `AtomicU64` counter. It is never an unbounded spin. The
  counter is reported as `serial-dropped=<n>` in the BOOT COMPLETE resource
  line and as `SysInfo.serial_dropped` through `SYS_SYSINFO` (and the shell
  `mem` command). Every gate fails when the value is non-zero; the dedicated
  `--serial-drop-test` image forces three drops through the same bounded wait
  and checks that the probe line, resource line and sysinfo all report 3.
- **No serial from IRQ handlers.** Keyboard, mouse, COM1, timer and disk IRQ
  handlers print nothing. Test builds (`qemu-test-exit`, except the
  `m1g-irq-alloc-test` negative control that deliberately prints its FATAL
  line from the timer handler) assert `!cpu::in_irq_handler()` inside
  `serial::write_byte`.
- **Interrupt windows.** Serial output never wraps a whole line in `cli`. The
  bounded THR wait opens an interrupt window only while it polls, and only when
  the caller runs with IF=0 outside interrupt/exception context after timer
  init has enabled interrupts; the window closes before the port write and IF
  is restored to disabled for the caller's critical section. The window covers
  no formatting or port access beyond the wait itself.
- **Harness serial path.** Output-only gates give QEMU a per-run file chardev
  (`-serial file:<run-dir>/<gate>.log`); `scripts/serial_tail.py` tails it in
  a reader thread, so QEMU can never block on a slow or full pipe/socket and
  QMP stays on its own socket. The M3B/M3D/M3E shell gates and `screenshot
  --send` must type into COM1, so they use a localhost serial socket that the
  same reader thread drains continuously into the per-run log; they also check
  `serial-dropped=0`. A missing marker, a timeout and a dropped-byte count above
  zero fail every gate, except the dedicated forced-drop gate.
- `kernel/src/timer.rs`: `IdleArm` reports whether an idle deadline is armed,
  expired or unsupported; `arm_idle_until()` returns `Expired` when the deadline
  is at or before `ticks()`; `enter_one_shot_mode()` accounts a full period when
  the periodic current count is zero; `sync_hardware_interrupt()` syncs elapsed
  counts and immediately re-arms the next tracked one-shot after every device
  IRQ. Timer IRQ handling re-arms after every delivery.
- `kernel/src/arch/x86_64/cpu.rs` / `kernel/src/sched.rs`:
  `wait_for_interrupt()` is `sti; hlt; cli` with a memory barrier; the
  scheduler keeps IF=0 across the "nothing ready" check, rechecks
  `pick_ready()` with IF=0 before halting and treats `Expired` as no halt;
  console, input and disk IRQ wakes all note a pending reschedule.
  `sched::stress_sleep_stats()` records per-sleep lateness for the stress gate.
- **Livelock detector (test builds).** In builds with `qemu-test-exit`,
  `kernel/src/sched.rs` tracks per process the syscalls and context switches
  in each 100-tick window (`LIVELOCK_WINDOW_TICKS`), the last syscall number and
  return value, and the gate progress-marker count (successful user `write`).
  When one process exceeds `LIVELOCK_SYSCALL_THRESHOLD = 2000` syscalls in a
  window while no progress marker advances, the scheduler path logs once per
  episode `FORGEFRAME: livelock pid=<p> name=<n> syscall=<nr> ret=<r>
  rate=<n>/window` and continues. The detector runs only from
  `scheduler_loop()`, never from interrupt context, and never stops the process.
- **M4F stress gate** (`--m4f-stress`, feature `m4f-stress-test`,
  `user/src/m4f_stress.rs`, `kernel/src/m4f_stress_tests.rs`,
  `scripts/m4f_stress_test.py`): one-shot tickless idle is on; 7 sleepers run
  1,429 one-tick sleeps each (10,003 sleep/wake cycles) while the host sends
  10,000 acknowledged QMP mouse events; the host then types 2,000 characters
  while moving the mouse. The kernel requires >=10,003 sleep wakes, no input
  drops/pending events, ticks advancing, and a documented lateness tolerance
  of **2 ticks** (`sleep-tolerance-ticks=2`). The user process reconstructs the
  exact 2,000-character text and the host compares it byte-for-byte. Passing
  runs show 10,003 sleep wakes, max lateness 0 ticks, 15,000 input events
  pushed (10,000 input-phase mouse events plus 5,000 typing-phase events),
  0 dropped, 0 pending, and exit status 0x2b (QEMU 87).
- **M2C wait-normal** (`user/src/m2c.rs`, `kernel/src/m2c_tests.rs`): the
  wait-normal child sleeps 3 ticks before exiting so the parent is already
  blocked in `wait`; the kernel requires `parent-wait-blocked=yes`. The
  immediate-exit path remains separately covered by wait-immediate.
- **Per-run evidence** (`scripts/evidence.py`, `scripts/test.sh`): each suite
  invocation creates `build/logs/run-<UTCstamp>-<pid>/` and exports
  `FORGEFRAME_RUN_DIR`; every gate serial log, all QMP logs (derived as
  `<serial-log-without-.log>-qmp.log`, or raw QMP logging in the M3B guest),
  screenshot, scratch/FAT image, FAT32 JSON report and resource report goes
  under that directory. Reruns never overwrite a failing run's evidence.
  Serial output is written by QEMU to a per-run file and tailed in a reader
  thread; no gate reads a pipe or socket in the QEMU IO path.

### M5B virtio-net, ARP and ICMP echo

- **virtio-net modern PCI driver.** Probes the modern virtio-net device
  (`0x1041`), negotiates `VIRTIO_F_VERSION_1` and `VIRTIO_NET_F_MAC`, reads
  the MAC from device config, sets up RX queue 0 and TX queue 1 (16 entries
  each) and owns 30 DMA frames: 6 ring frames (descriptor, avail and used for
  both queues), 16 RX buffers and 8 TX buffers. Every used-ring index,
  descriptor id and used length from the device is treated as untrusted and
  bounds-checked with checked arithmetic. Completion is interrupt driven: MSI-X
  vector 69 when available, otherwise the legacy INTx line routed through the
  IOAPIC, with polling only as a documented fallback. An absent device logs
  `FORGEFRAME: m5b virtio-net absent ... action=continue` and boot continues.
- **Interrupt path and scheduler processing.** The vector-69 handler only
  moves completed RX buffers into a bounded 8-slot static queue (1600 bytes
  per slot), records oversize/short records without copying, reposts the
  buffers, reaps TX completions and bumps a generation counter. It allocates
  nothing, takes no lock, parses nothing and prints nothing. Frame processing
  runs from `net::poll()` in the scheduler loop and gate waits with interrupts
  disabled, draining at most 8 records per call. When the RX queue is full the
  IRQ path drops the frame and counts it, so a frame flood cannot starve the
  scheduler.
- **Ethernet, ARP, IPv4, ICMP.** Static configuration is 10.0.2.15/24 with
  gateway 10.0.2.2 (QEMU user-mode networking). Every parser checks lengths
  against the received frame using checked arithmetic. ARP uses a bounded
  8-entry cache with a 200-tick (2 second) expiry, counts requests, replies,
  cache hits, misses and expiries, and replaces the soonest-expiring entry when
  full. IPv4 accepts version 4, header lengths 20..60, total length within the
  received frame and no fragments (MF or non-zero offset is refused cleanly and
  counted). ICMP echo requests addressed to this host are answered when the
  sender's MAC is in the ARP cache; echo replies to gate probes are matched and
  logged. Truncated headers, bad lengths, bad checksums, oversize frames and
  ARP with wrong hardware/protocol sizes are dropped and counted. Drop logs
  start with `FORGEFRAME:` and are capped so a flood cannot flood COM1.
- **Counters.** `SysInfo` fields 20..30 expose frames received/transmitted,
  frames dropped (processing drops plus bounded-queue full drops), bad
  checksum, malformed, ARP requests/replies/cache hits/cache misses/expiries
  and fragments refused. M5B-2 appends configuration fields 30..39; `SysInfo`
  is 320 bytes (40 fields).
- **Gate.** The `m5b-gate-test` image runs at 256 MiB and 512 MiB with user-mode
  slirp, a localhost socket peer on a hub and a pcap filter-dump on the device
  port: ARP resolves the gateway, ping to the gateway gets a reply, the kernel
  answers host ARP and echo requests, nine malformed fixtures and two
  bad-checksum fixtures are dropped/counted with no reply, the ARP entry expires
  during tickless idle (one timer IRQ over the wait), a 4000-frame bad-checksum
  flood overflows the bounded RX queue while a user process stays runnable and
  exits 0, idle after the flood stays tickless, frames/heap/process table return
  to baseline, and teardown returns all 30 DMA frames. A no-device boot logs the
  absent line and continues. Out of scope for this slice: DHCP, UDP, TCP,
  sockets, DNS and IPv6.

### M5B-2 DHCP, UDP, DNS and network tools

- **Configuration states.** `NetInfo.state` and `SysInfo.net_config_state`
  report `0` unconfigured, `1` discovering, `2` requesting, `3` bound, `4`
  renewing, `5` rebinding and `6` static fallback. Packed IPv4 fields store
  the first octet in bits 31..24, the second in 23..16, the third in 15..8 and
  the fourth in 7..0. The MAC field stores octet 0 in bits 7..0 through octet
  5 in bits 47..40.
- **DHCP client.** Starts when the virtio-net driver is ready and sends
  DISCOVER with a random 32-bit transaction ID from UDP port 68 to broadcast
  port 67. It completes DISCOVER/OFFER/REQUEST/ACK; OFFER and ACK must match
  the transaction ID and guest MAC. Replies are parsed as untrusted input:
  the message must be at least 300 bytes and at most 576 bytes (larger
  datagrams are counted `oversize`), the 236-byte fixed header plus magic
  cookie must fit, every option length is bounds-checked against the packet,
  option parsing stops at END (`255`), overruns, missing END, missing/invalid
  message type, truncated options and bad option lengths are dropped and
  counted (`dhcp_drops`, plus per-reason counters). Address, mask, gateway,
  DNS server, DHCP server and lease time are validated and applied. T1/T2
  default to lease/2 and 7/8 lease when the server omits options 58/59, and an
  invalid lease or timing is dropped as `bad-lease`. Lease timestamps record
  the boot wall-clock epoch at acquisition. At T1 the client enters renewing
  and sends a unicast REQUEST to the DHCP server; at T2 it enters rebinding
  and broadcasts the REQUEST; a NAK restarts discovery. At lease expiry
  (`lease_deadline`) it clears the address to `0.0.0.0`, gateway/DNS/server to
  zero and returns to `unconfigured`. Retries: DISCOVER every 40 ticks,
  REQUEST/lease retries every 25 ticks. If no lease is acquired within
  `LEASE_TIMEOUT_TICKS = 300` (3 seconds at 100 Hz), the kernel logs
  `FORGEFRAME: m5b dhcp fallback ip=10.0.2.15 netmask=255.255.255.0
  gateway=10.0.2.2 dns=10.0.2.3 reason=timeout ...`, sets the documented QEMU
  static configuration, state `6`, `dhcp_enabled = 0`, lease 0, and counts
  `dhcp_fallbacks`/`dhcp_timeouts`. All DHCP/lease/retry deadlines are
  included in tickless idle and in scheduler `net::next_deadline`, so an
  otherwise idle system wakes only at a DHCP deadline.
- **UDP.** Kernel-only (no sockets API). The port table holds up to 8 bound
  ports. Each port has a fixed FIFO queue of 8 datagrams of at most 1024
  payload bytes; a datagram larger than 1024 bytes or arriving when the queue
  is full is dropped and counted in `udp_queue_drops` and the port's own drop
  counter. Incoming datagrams are bounds-checked (length 8..=65535, header and
  payload fit the IPv4 payload, header length). A non-zero UDP checksum is
  validated over the IPv4 pseudo-header and UDP datagram and a mismatch is
  dropped and counted (`udp_bad_checksum`); checksum 0 is accepted as "no
  checksum" per IPv4 UDP. Outgoing datagrams compute and write the checksum
  (a computed 0 is transmitted as `0xffff`). A datagram addressed to an
  unbound port increments `udp_no_port` and sends ICMP destination
  unreachable, code 3 (port unreachable), using the cached next-hop MAC;
  `udp_unreachable_sent` counts the reply. Malformed UDP and transmit drops
  have separate counters. Queues and the port table are static, bounded and
  cleared when the driver shuts down.
- **DNS resolver and cache.** Sends standard recursive A queries over UDP to
  the configured DNS server address port 53 from an ephemeral port in
  49152..65535. Query names must be non-empty, at most 253 bytes after
  stripping one optional trailing dot, with labels 1..=63 bytes containing
  ASCII letters/digits/hyphen/underscore; letters are lower-cased for the
  cache key. A random 16-bit transaction ID is generated for each attempt;
  `timeout_ticks` is the overall bound and is split across `ATTEMPTS = 3`
  attempts (initial query plus two retries), each waiting up to
  `timeout_ticks / 3` ticks for a reply. ARP resolution is waited for before
  an attempt is counted, and retries are not delayed after a malformed reply.
  Only replies whose source IP is the configured DNS server and source port
  is 53 are accepted; wrong source and wrong ID are counted
  (`dns_bad_source`, `dns_bad_id`) and ignored. Responses are parsed as
  untrusted input: 12-byte header, QR response bit, opcode 0, TC clear,
  QDCOUNT <= 4, ANCOUNT <= 16, every name bounded by the packet, every
  label/RDATA length checked with checked arithmetic, compression pointers
  must point strictly backwards, pointer chains are limited to 16 jumps and
  loops are rejected, names over 255 wire bytes are rejected, and CNAME
  records in the answer section are limited to 8. A, CNAME and other answer
  types skip their RDATA with bounds checks; A records must have RDLENGTH 4.
  Up to 4 addresses are returned. NXDOMAIN (`rcode 3`) returns `-25`; other
  non-zero rcodes return `-26`. Format drops are counted in
  `dns_drops_format` and logged with reasons such as `pointer-loop`,
  `forward-pointer`, `truncated-answer`, `name-too-long`,
  `cname-chain-too-long`, `wrong-id` and `wrong-source`; log lines are
  capped. The cache holds 8 entries keyed by the lower-cased name with up to
  4 addresses each. TTL is the minimum TTL among accepted A records, capped at
  `TTL_CAP_SECONDS = 3600` (360000 ticks) and never stored for TTL 0. Finding
  an expired entry removes it and counts `dns_cache_expired`; inserting a new
  name when full evicts the entry that expires soonest and counts
  `dns_cache_evictions`. Hits, misses and current entry count are counted in
  `dns_cache_hits`, `dns_cache_misses` and `dns_cache_entries`. Cache expiry
  deadlines participate in tickless idle alongside DHCP deadlines. DNS client
  errors map to: `-20` no link, `-21` timeout (all attempts exhausted),
  `-23` unconfigured, `-24` invalid name or timeout argument, `-25` no data
  (NXDOMAIN), `-26` DNS server failure, `-27` send/bind failure, plus `-1`
  invalid syscall length and `-2` bad pointer.
- **`NetInfo` layout (536 bytes, 67 little-endian u64 fields, no padding).**
  `SYS_NET_INFO` returns a snapshot of this read-only layout; `NetInfo` is also
  the source of `SysInfo`'s M5B-2 fields and the tool output.

  | Offset | Field | Meaning |
  |---:|---|---|
  | 0 | `link` | 1 when virtio-net is initialized and link is up |
  | 8 | `state` | configuration state 0..6 (above) |
  | 16 | `mac` | 6-byte MAC, octet 0 in bits 7..0 |
  | 24 | `ipv4` | packed IPv4 address |
  | 32 | `netmask` | packed subnet mask |
  | 40 | `gateway` | packed default gateway |
  | 48 | `dns` | packed DNS server address |
  | 56 | `dhcp_server` | packed DHCP server address |
  | 64 | `dhcp_enabled` | 1 when configuration came from DHCP |
  | 72 | `lease_seconds` | configured lease length in seconds (0 when none) |
  | 80 | `lease_remaining_ticks` | ticks remaining in the current lease (0 when expired/fallback) |
  | 88 | `lease_t1_ticks` | T1 interval in ticks |
  | 96 | `lease_t2_ticks` | T2 interval in ticks |
  | 104 | `lease_start_epoch` | Unix epoch seconds when the lease was acquired |
  | 112 | `lease_expires_epoch` | Unix epoch seconds when the lease expires |
  | 120 | `rx_frames` | Ethernet frames received and polled |
  | 128 | `tx_frames` | Ethernet frames transmitted |
  | 136 | `rx_dropped` | frames dropped by frame/queue/processing paths |
  | 144 | `bad_checksum` | IPv4/ICMP/UDP checksum failures |
  | 152 | `malformed` | malformed frames/packets dropped |
  | 160 | `arp_requests` | ARP requests sent/received |
  | 168 | `arp_replies` | ARP replies sent/received |
  | 176 | `arp_cache_hits` | ARP cache hits |
  | 184 | `arp_cache_misses` | ARP cache misses |
  | 192 | `arp_expired` | ARP entries expired |
  | 200 | `fragments_refused` | fragmented IPv4 packets refused |
  | 208 | `dhcp_tx` | DHCP datagrams sent |
  | 216 | `dhcp_rx` | DHCP datagrams received on port 68 |
  | 224 | `dhcp_offers` | valid OFFERs accepted |
  | 232 | `dhcp_acks` | valid ACKs accepted |
  | 240 | `dhcp_naks` | NAKs received |
  | 248 | `dhcp_bad_xid` | replies dropped for wrong transaction ID |
  | 256 | `dhcp_bad_mac` | replies dropped for wrong MAC/client address |
  | 264 | `dhcp_bad_option` | replies dropped for bad/truncated options or bad lease |
  | 272 | `dhcp_oversize` | DHCP payloads over 576 bytes |
  | 280 | `dhcp_missing_end` | option lists without END |
  | 288 | `dhcp_bad_type` | DHCP message type option invalid |
  | 296 | `dhcp_drops` | total DHCP drops (sum of the drop reasons) |
  | 304 | `dhcp_timeouts` | acquisition timeouts leading to fallback |
  | 312 | `dhcp_fallbacks` | static fallbacks applied |
  | 320 | `dhcp_renewals` | T1 renewal transitions |
  | 328 | `dhcp_rebinds` | T2 rebind transitions |
  | 336 | `dhcp_expired` | leases that expired to unconfigured |
  | 344 | `udp_tx` | UDP datagrams sent |
  | 352 | `udp_rx` | UDP datagrams received (valid) |
  | 360 | `udp_bad_checksum` | UDP datagrams dropped for bad checksum |
  | 368 | `udp_queue_drops` | datagrams dropped because a port queue was full or oversize |
  | 376 | `udp_no_port` | datagrams to unbound ports |
  | 384 | `udp_unreachable_sent` | ICMP port-unreachable replies sent |
  | 392 | `udp_malformed` | malformed UDP datagrams |
  | 400 | `udp_tx_drops` | outgoing datagrams dropped at transmit |
  | 408 | `dns_queries` | DNS queries transmitted |
  | 416 | `dns_replies` | DNS replies received from the server |
  | 424 | `dns_retries` | DNS retry attempts beyond the first |
  | 432 | `dns_timeouts` | DNS resolves that returned timeout |
  | 440 | `dns_bad_id` | DNS replies dropped for wrong ID |
  | 448 | `dns_bad_source` | DNS replies dropped for wrong source IP/port |
  | 456 | `dns_drops_format` | DNS replies dropped by format/parser checks |
  | 464 | `dns_cache_hits` | cache hits |
  | 472 | `dns_cache_misses` | cache misses |
  | 480 | `dns_cache_expired` | expired entries removed on lookup |
  | 488 | `dns_cache_evictions` | entries evicted by the 8-entry bound |
  | 496 | `dns_cache_entries` | current live cache entries |
  | 504 | `icmp_echo_sent` | echo requests sent |
  | 512 | `icmp_echo_replies` | echo replies matched |
  | 520 | `icmp_unreachable_rx` | ICMP unreachable messages received |
  | 528 | `icmp_unreachable_sent` | ICMP destination-unreachable replies sent |

- **`SysInfo` extension.** `SysInfo` is now 320 bytes (40 u64 fields; fields
  0..29 are unchanged, M5B-2 appends fields 30..39): offset 240 `net_link_up`,
  248 `net_config_state`, 256 `net_ipv4`, 264 `net_netmask`, 272 `net_gateway`,
  280 `net_dns`, 288 `net_dhcp_server`, 296 `net_lease_seconds`, 304
  `net_lease_remaining_ticks`, 312 `net_dhcp_enabled`. **Compatibility
  (M4K):** `SYS_SYSINFO` accepts any buffer length from 104 bytes (the first
  released M3B 13-field size) upward, copies `min(len, struct size)` bytes and
  returns the bytes written, so 152-, 240-, current-size (320) and 512-byte
  buffers work (returning 152, 240, 320 and 320 after the M5B-2 growth) and
  callers can detect fields past a shorter kernel struct; lengths below 104
  return `-1` and invalid pointers `-2` without a partial copy. M4K Settings
  reads into a 512-byte buffer and checks the returned length.
- **Syscall error contract and limits.** `SYS_NET_INFO` (38) returns `-1`
  for `len < 536` and `-2` for an invalid or read-only output range, before
  any copy. `SYS_ICMP_ECHO` (39) rejects addresses above 32 bits, payloads over
  1400 bytes and timeouts of 0 or over 3000 ticks with `-1`; it returns `-20`
  when no link is up, `-23` before configuration, `-21` after the tick
  deadline, or the non-negative round-trip ticks. It has no pointers. Echo
  requests are retransmitted every 25 ticks (10 ticks while waiting for ARP)
  and only a reply matching the random ID, sequence and source address
  completes the call. `SYS_DNS_RESOLVE` (40) validates name length 1..=253
  with `-1`, validates the name pointer with `-2`, and validates the 16-byte
  output range with `-2` before any network activity or copy; a successful
  call copies only `count * 4` bytes and returns `count`. Invalid name
  characters/labels or a timeout of 0 or over 3000 ticks return `-24`;
  dotted-quad literals are parsed locally by `ping` and `nslookup` without a
  DNS query.
- **Command-line tools (`/disk/bin`).** Built user programs `ping`,
  `ipconfig`, `nslookup` and `hostname` are staged into `/disk/bin` (desktop
  and M5B-2 scratch disks) and named in the shared `shell_core` built-in
  `help`, which is used by both the serial shell and Terminal. They use only
  Forgeframe wording and normal command syntax/field names; no Microsoft
  branding or text appears. `ping <host|addr>` sends 32-byte echo payloads,
  four times by default one per second (100 ticks), supports `-n count`
  (1..=1000) and `-t` until Ctrl+C/kill, resolves host names through
  `dns_resolve`, prints `Pinging X with 32 bytes of data:`, `Reply from A:
  bytes=32 time=Nms TTL=64` (ticks * 10 ms; TTL fixed at 64, matching the
  kernel echo request TTL), `Request timed out.` on timeout, and packet and
  round-trip statistics (sent/received/lost, loss %, min/max/avg ms).
  `ipconfig` prints `Forgeframe IP Configuration`, `Ethernet adapter
  Forgeframe Ethernet:`, IPv4 address, subnet mask and default gateway;
  `ipconfig /all` adds host name `forgeframe`, description, physical address
  (AA-BB-...), DHCP Enabled, IPv4 `(Preferred)`, lease obtained/expiry as
  `YYYY-MM-DD HH:MM:SS` in local time from the RTC/timezone, DHCP server and
  DNS servers. `nslookup <name>` prints `Server:  forgeframe-dns`, `Address:
  <DNS server>`, then `Name:` and one or more `Address:` lines. `hostname`
  prints `forgeframe`. Each tool exits 0 on success and 1 with a usage/error
  line on bad arguments, no link/configuration, or lookup failure.
- **Verification.** `scripts/m5b2_test.py` boots the `m5b2-gate-test` image
  with pcap evidence at 256M and 512M in three modes: `online` (QEMU slirp:
  real DHCP lease, real DNS lookup, `net_info`, `icmp_echo`, sysinfo fields,
  tickless idle, leak/teardown checks), `peer` (socket-hub host peer DHCP/DNS
  fixture server: 7 malformed DHCP fixtures, T1 renewal with short lease, T2
  rebind and expiry to unconfigured, reacquire, 7 malformed DNS fixtures,
  TTL cap/expiry/cache bound, UDP bad checksum/closed-port unreachable/queue
  overflow, ICMP echo timeout/reply, 4000-frame flood with scheduler progress
  and no leak) and `fallback` (silent socket-only hub: 300-tick acquisition
  timeout, static configuration logged and exposed, 8 DISCOVER frames, no
  DHCP replies). `scripts/m5b2_shell_test.py` boots the normal image with a
  fresh scratch disk, user-mode networking and pcap, and checks `help`,
  `hostname`, `ipconfig`, `ipconfig /all`, `nslookup example.com`, `ping -n 2
  10.0.2.2` and `ping -n 1 example.com` output formats. Both scripts require
  no PANIC/FATAL/exception, no dropped serial bytes and no Microsoft wording.

### M5A clock and disk interrupts

- **CMOS RTC clock.** At boot the kernel reads the CMOS RTC with NMI masked:
  it waits for the update-in-progress flag to clear (bounded), takes two
  snapshots until they match, decodes BCD or binary hours and 12/24-hour mode,
  applies the century register, and validates the result as untrusted input
  (range 1970..2199, month/day bounds, leap years). Any timeout, unstable read,
  malformed value or impossible date is rejected and replaced by the fixed
  start time `2026-12-17T00:00:00Z` (epoch 20804 days); the boot log records
  `source=rtc valid=yes` or `source=fixed valid=no reason=<reason>`.
- **Wall time and fixed time zone.** Wall time is the RTC epoch plus elapsed
  ticks, exposed through `SYS_SYSINFO` as `wall_time_seconds`,
  `wall_time_fraction_ticks`, `timezone_offset_minutes` and
  `wall_time_rtc_valid`; the stabilisation change adds `serial_dropped` as
  field 19; M5B adds eleven network counters as fields 20..30 and M5B-2 adds
  ten configuration fields as fields 30..39 (320-byte struct, 40 `u64`
  fields, no padding). The
  boot option `forgeframe.tz=UTC|+HH:MM|-HH:MM` selects a fixed offset in
  -12:00..+14:00 (default +10:00 (AEST, Queensland; fixed offset, no daylight
  saving)); malformed or out-of-range values are logged as
  `invalid-cmdline-ignored` and leave the +10:00 default in force. The shell logs
  `clock source=rtc time=<HH:MM> date=<YYYY-MM-DD> tz=<+HH:MM>` (or
  `clock source=none` on the kernel fallback), sleeps with the wake-on-channel
  `SYS_SLEEP` flag until the next local minute boundary, logs
  `clock-update time=HH:MM`, and redraws the taskbar, date and calendar.
- **virtio-blk interrupt completion.** Driver init prefers MSI-X (one table
  entry for queue 0 on vector 68), otherwise routes the legacy PCI INTx line
  through the cached MADT/IOAPIC route to vector 68, otherwise keeps polling.
  The boot option `forgeframe.blk=poll` forces polling for the comparison gate.
  The IRQ handler only touches atomics and the device ISR/IRQ acknowledge; it
  allocates nothing, takes no lock and prints nothing. Teardown disables the
  interrupt and masks the INTx line.
- **Blocking disk waits and idle halts.** A syscall that waits on disk I/O
  (read/chdir/readdir/spawn under the filesystem lock) blocks the process in
  `BlockedDisk`, saves its kernel continuation (`rip`, `rsp`, `rbx`, `rbp`,
  `r12`..`r15`) and returns to the scheduler, which halts the CPU until the
  next interrupt or the 200-tick disk deadline. The completion IRQ readies
  the waiter directly in the IRQ path
  (`wake_disk_waiters_from_irq`) so it runs at once; the scheduler's deadline
  path still wakes it via `complete_disk_waits()`; the resume path
  restores the kernel GS state (`IA32_GS_BASE = syscall_state`,
  `IA32_KERNEL_GS_BASE = 0`) and the saved continuation. A timeout falls back
  to polling that request so a lost interrupt cannot hang the process, and
  logs the fallback counter. `m5a blk stats label=<...>` records IRQ counts,
  completion generation, blocked waits, IRQ/timeout wakeups, idle halts,
  polled ops, fallback polls, requests and sectors.
- **Bounded data caches and batch requests.** The runtime FAT32 layer keeps a
  single 32 KiB read-ahead cache and a single 64 KiB write-behind cache, both
  static (96 KiB total, no heap). The block driver chains up to eight 4 KiB
  data frames in one request (12 owned DMA frames total, 64 sectors / 32768
  bytes max), and `fsync`/clean unmount flush the data cache before metadata
  and FSInfo. Cache hits and buffered writes avoid per-4 KiB blocking waits,
  so interrupt throughput matches polling while `BlockedDisk` and idle halts
  still occur on cache refills and flushes. Namespace changes and failed
  flushes discard the caches; the M3C gate-only `SYS_BLOCK` syscall keeps its
  1..8-sector limit.
- **FAT32 unlink without a FAT scan (M5A Gate 2).** The mounted volume keeps
  an in-memory `free_clusters` count and `next_free_hint`, seeded by the single
  full FAT scan at mount. Every FAT transition (allocate/free/chain length)
  adjusts the count arithmetically and advances the hint; `unlink` frees a
  chain and updates the hint without scanning the FAT. FSInfo is written from
  the in-memory values at flush (file close), `fsync` and clean unmount. The
  M5A gate logs `fat-full-scans=1` (mount only) and the host `fat32_check.py`
  confirms FSInfo equals the actual free cluster count after the 200-file
  benchmark; on the 256M run the deletion took 407 ticks before this change
  and 284-296 ticks after.
- **Files copy gate.** `scripts/m4e_test.py` streams a large copy in Files,
  checks that `idle-wait-halts` and `blocked-waits` increase while I/O is in
  flight and that progress reaches 65536 bytes, then cancels and checks clean
  teardown. With `--compare-poll` it builds a second image with
  `forgeframe.blk=poll` and re-runs the full M4E flow, requiring the
  interrupt run's 65536-byte milestone tick to be no worse than polling. Each
  elapsed tick count is quantised by up to one 100 Hz tick, so two independent
  boots get a two-tick quantisation bound; a real interrupt-path slowdown is
  still rejected.
- **Per-run staging directories.** When `FORGEFRAME_RUN_DIR` is set by
  `scripts/test.sh`, `scripts/build-user.sh` writes the M3E, M4C and M4E
  fixture staging trees inside that unique run directory, and the matching
  gates read the same paths. Standalone builds keep `build/user/<name>`.
  Fixture generators refuse an existing staging directory instead of deleting
  it, so an overlapping build fails clearly rather than racing a cleanup.

### M5P Windows-parity kernel items (timestamps, shutdown/restart, process list and wait_event)

**FAT32 timestamps.** New files and directories use live wall time from the
RTC (`rtc::wall_time`) converted to DOS local time using the configured fixed
timezone offset (default `+10:00`, `DEFAULT_TIMEZONE_MINUTES = 600`). FAT stores
local time at 2-second resolution; years are clamped to 1980..2107 (earlier ->
1980-01-01 00:00:00, later -> 2107-12-31 23:59:58). If the RTC was invalid at
boot, timestamps fall back to the fixed 1980-01-01 00:00:00 value and log
`m5c fat timestamp source=fixed reason=rtc-invalid` once. Create, mkdir,
write, truncate, and rename set the dates: created (short entry offset 14 time,
16 date, tenths kept 0), access date (18, date only), modified (22 time, 24
date). Rename preserves the original created fields and updates modified and
access; writes/truncates update modified/access and keep created. Host-made
entries are read with their on-disk dates unchanged.

**`VfsStat` (64 bytes, little-endian u64 fields, SYS_STAT).**

| Offset | Field | Meaning |
|---:|---|---|
| 0 | `size` | file size in bytes (0 for directories) |
| 8 | `kind` | `1` file, `2` directory |
| 16 | `attributes` | FAT short-entry attribute byte (0x20 archive, 0x10 directory, etc.) |
| 24 | `created_dos` | `(create_date << 16) | create_time` |
| 32 | `modified_dos` | `(write_date << 16) | write_time` |
| 40 | `accessed_dos` | `access_date << 16` |
| 48 | `first_cluster` | first FAT cluster (0 for empty files) |
| 56 | `reserved` | 0 |

**readdir metadata trailer.** `readdir_fd` keeps its NUL-terminated name and
return length. If the caller's buffer has room for 8 bytes after the NUL, the
kernel appends: `u32 LE modified_dos`, `u8 attributes`, then 3 zero reserved
bytes. Callers with small buffers receive only the name and are unaffected.

**ACPI tables larger than 4 KiB and shutdown/restart.** `acpi::discover` parses
the FADT (`FACP`) as untrusted input: signature, declared length, minimum
length, checksum, bounds-checked PM1a/PM1b control-block fields, PM1 control
length, reset Generic Address (space 0/1, address below 64 KiB for I/O), reset
value, and the 32-bit DSDT / 64-bit X_DSDT address. Malformed FADT tables are
logged and ignored (`fadt-invalid ... action=qemu-fallback source=qemu-fallback`).
Every ACPI table goes through the same bounded loader: it reads the 36-byte
header first, validates the declared length (at least 36 bytes, at most the
documented `MAX_ACPI_TABLE_BYTES = 1 MiB`), checks that `[physical, physical +
length)` stays inside the 4 GiB mapped physical window, then maps and reads
the full declared length through a bounded scratch window and verifies the
checksum over every table byte. Bad lengths are rejected with
`sdt-bad-length`, `sdt-too-large` or `sdt-past-mapped-memory`; truncated tables
and checksum failures return `sdt-truncated` / `sdt-bad-checksum`; mapping and
scratch exhaustion return `acpi-map-failed` / `acpi-scratch-exhausted`. No
unmapped byte is dereferenced and malformed tables never fault. The live QEMU
DSDT (8474 bytes, above the old 4 KiB limit) is accepted and checksummed.

`_S5` parsing treats the DSDT AML as untrusted bytes with no AML interpreter:
scan for the `_S5_` NameSeg (a preceding NameOp and optional root/parent prefix
identify the candidate), require the PackageOp `0x12`, decode its AML
PkgLength (1..4 bytes) and check the package end against the table length,
require NumElements >= 2, then decode `SLP_TYPa` and `SLP_TYPb` from Zero/One/
Byte/Word/DWord integer opcodes with every read bounded by the package end and
the value limited to 16 bits. Failures return reason codes `s5-absent`,
`s5-package-missing`, `s5-truncated`, `s5-package-short`, `s5-element` or
`s5-value-range`. Answers are logged as `s5=parsed s5-reason=ok` or
`dsdt-invalid reason=<reason> action=fallback`.

Power off uses the DSDT value: writes `(SLP_TYPa << 10) | SLP_EN` to PM1a
control and `(SLP_TYPb << 10) | SLP_EN` to PM1b when present, logging
`FORGEFRAME: m5c shutdown acpi path=pm1 source=dsdt-s5 port-a=... value-a=...`.
If the FADT or `_S5` is unusable, the documented QEMU port `0x604` value
`0x2000` remains as a clearly labelled fallback, logging
`path=qemu-fallback source=qemu-fallback reason=<reason> port=0x604
value=0x2000`. Restart writes the FADT reset register first (QEMU: port
`0xCF9`, value `0x0F`), then falls back to the 8042 keyboard-controller reset
(`0x64 <- 0xFE`) and finally PCI reset control (`0xCF9 <- 0x06`). The M5C gate
keeps the live QEMU restart, clean FAT32 power-off and the six FADT fixtures.
The M5P gate runs seven DSDT fixtures at 256M and 512M: a 200 KiB DSDT with
`_S5` near the end is accepted (values 5 and 7); no `_S5` falls back with
`s5-absent`; a truncated package returns `s5-truncated`; a bad checksum returns
`sdt-bad-checksum`; an overlong length returns `sdt-too-large`; a short length
returns `sdt-bad-length`; and a span past mapped memory returns
`sdt-past-mapped-memory`. All reject or fall back without a fault.

**`wait_event` (SYS_WAIT_EVENT = 37).** The call is available to every
process. Readiness covers a queued compositor message plus up to four pipe
descriptors; each descriptor is validated before blocking and before any
message is consumed. A read end is ready with bytes or with every writer
closed (EOF); a write end is ready with free ring space or with every reader
closed (broken pipe). `msg_ptr = 0` peeks a queued message without consuming
it; `msg_ptr != 0` copies and consumes one message and requires an open
compositor channel (`-3` otherwise). Errors: `-1` invalid argument or fd, `-2`
bad pointer, `-3` no compositor channel when `msg_ptr != 0`; errors never
consume a message or fault. After validation the kernel evaluates readiness
once and returns immediately if any bit is set or `timeout_ticks = 0`. Else it
saves the arguments and tick deadline (`0` means no timeout for `u64::MAX`,
otherwise `now + timeout_ticks`) and blocks in `BlockedWaitEvent` (state 13).
The final readiness check runs with interrupts disabled immediately before
the state change, so a wake-up cannot be lost between check and block. Channel
send, pipe write, close, exit, fault and kill wake a matching waiter; the
scheduler re-evaluates outside interrupt context and either returns every
ready bit (message copied/consumed once) or re-blocks until the deadline. The
deadline participates in tickless idle through `next_wait_event_deadline` like
sleep. The M5P gate verifies poll/peek, both-ready, blocked message and pipe
wakes, timeout, EOF, broken pipe, kill while blocked (state 13), 12,288 bytes
of child output with 30 messages, 10,000 wait/wake cycles and a tickless
timeout at 256M and 512M, with no frame, heap, fd or pipe leaks.

**`wait_event_ns` (SYS_WAIT_EVENT_NS = 46).** M4V adds a new syscall instead
of extending syscall 37's register use. It takes the same five arguments as
`wait_event`, with `r8` an absolute monotonic-nanosecond deadline from
`clock_ns()` (`0` polls, `u64::MAX` waits without a timeout), and reads no
`r9`. Readiness, message peek/consume, pipe validation, errors and blocking
are the same as syscall 37. The deadline participates in tickless idle through
the same nanosecond deadline path as `sleep` bit 62, so a blocked wait wakes
at the sub-tick deadline with the invariant TSC source or at the next tick
boundary with the tick-derived source. The `m4v-pace` probe checks that
syscall 37 ignores garbage in `r9` and that syscall 46 wakes at a 20 ms
deadline.

**`ProcessEntry` (64 bytes, SYS_PROCESS_LIST).**

| Offset | Field | Meaning |
|---:|---|---|
| 0 | `pid` | process id |
| 8 | `parent` | parent pid (0 for supervisor-spawned processes) |
| 16 | `state` | 1 ready, 2 running, 3 generic blocked, 4 blocked-console, 5 blocked-fs-lock, 6 blocked-channel, 7 blocked-sleep, 8 blocked-input, 9 blocked-disk, 10 blocked-pipe-read, 11 blocked-pipe-write, 12 zombie, 13 blocked-wait-event; 0 is never returned |
| 24 | `pages` | owned memory pages (user frames + kernel stack + page-table frames) |
| 32 | `cpu_ticks` | scheduler run ticks (`run_ticks`) |
| 40 | `name` | 24-byte NUL-padded UTF-8 name |

**Process roles and kill/shutdown policy.**

| Caller | May kill | May shut down/restart |
|---|---|---|
| Supervisor (kernel boot role) | not a syscall caller | no (not a process) |
| Shell role (`shell`, `desktop-shell`, gate driver via `spawn_shell`) | any direct child, and any non-system process | yes (`mode` 1/2) |
| Compositor | direct children only; kill of system targets is refused | no (`-3`) |
| Ordinary process | direct children only | no (`-3`) |

System processes are the compositor (`is_compositor`), any shell-role process
(`is_shell`), and any process named `supervisor`. The shell role cannot kill
itself, the compositor, another shell-role process, or the supervisor; these
return `-3` with reason `system-process`. Non-shell callers keep the M5A
parent-only rule. `shutdown(mode)` checks the shell role before touching FAT32
or ACPI; refusal logs `m5c shutdown refused ... ret=-3`. The clean shutdown
sequence calls FAT32 flush, clean unmount (both FAT copies clean bit set and
FSInfo persisted), stops the compositor cleanly, logs the prepared summary,
and only then writes the ACPI/QEMU port.

## Fault containment proof

M2 is complete only when a user program can be made to fail in each of these
ways and only that process dies, with a reason printed:

1. write to an unmapped address,
2. jump to a kernel address,
3. divide by zero,
4. exhaust its own stack into the guard page.

The kernel prints the fault kind, address, and process id, marks only that
process a killed zombie, and keeps running. M2B re-verifies all four cases from
the embedded ELF, plus a `.rodata` write and a jump into `.data`. M2C proves
that a divide-by-zero process crashes while another process continues running
and exits normally, and that the crash status is returned to a waiting parent
as `0x4000000000000007`.

## What M0 and M1 must preserve

- Kernel code and data stay in the higher half so user space can occupy the
  lower half. Kernel stacks, the kernel heap, and kernel MMIO are in the higher
  half too: the 64 KiB kernel stack is at `0xffffffff90000000` with a guard
  page below it, the local APIC page is at `0xffffffffa0000000`, not identity
  mapped (M1F), and the 16 MiB kernel heap window is
  `0xffffffffb0000000..0xffffffffb1000000` with an unmapped guard page at
  `0xffffffffaffff000..0xffffffffb0000000` (M1G). No kernel mapping may return
  to the lower half.
- Syscall entry must be able to run without relying on the user stack.
- A ring-0 fault still halts with the existing diagnostic report. A ring-3
  fault kills only the faulting process; M2C turns it into a zombie with a crash
  status and defers its teardown to the scheduler loop outside interrupt
  context.
