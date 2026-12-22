# Milestone 3B - Interrupt routing, console input and built-in shell

Status: M3B is committed as `163e11d` (interrupt routing, console input and
shell), after M3A `4bed792` (read-only RAM filesystem). The real-logo boot screen
is committed as a separate Gate 2 change; see `docs/boot-screen.md`. M3 remains
in progress: M3C (PCI enumeration and modern virtio-blk, `975bfa6`) is
committed, and M3D (VFS and FAT32 on virtio-blk) is committed as `e09a672`
after verification at 256 MiB and 512 MiB (see
`docs/milestone-3d.md`). M3D mounts the RAM files at `/ram` and adds shell file
commands for `/disk`; M3B gate paths were updated to `/ram`. M2B's static
ELF64 loader remains the only process-creation path.

## What M3B adds

- ACPI discovery through the Limine RSDP request: RSDP v1/v2, XSDT (or RSDT
  when XSDT is absent) and MADT are treated as untrusted bytes, copied through a
  bounded higher-half scratch mapping, and checked for signatures, lengths,
  checksums and entry bounds before use.
- Every local APIC entry, every IOAPIC (id, address, GSI base) and every
  interrupt source override is recorded and logged. Malformed tables are refused
  with stable reason codes; the MADT requires at least one IOAPIC and every
  override GSI must be covered by an IOAPIC redirection window.
- Every IOAPIC page from the MADT is mapped in the higher-half MMIO window at
  `0xffff_ffff_a100_0000 + index * 4096` with PCD+PWT (uncached), NX and
  supervisor-only permissions, then verified by the page walker.
- All redirection entries are masked first; ISA IRQ1 (keyboard) and IRQ4 (COM1)
  are programmed to vectors 65 and 66 on the boot CPU APIC id, applying any
  source override for GSI, polarity and trigger mode, with write/read-back
  verification. Every other entry remains masked and verified.
- COM1 receive interrupts (IRQ4) and a PS/2 keyboard driver (IRQ1). The driver
  decodes scan code set 1 (the 8042 controller translates the keyboard's default
  set 2 to set 1 on port `0x60`) with a US layout, Shift, Caps Lock, Ctrl and
  Backspace. Both devices push raw bytes into one fixed 32-byte ring.
- The IRQ path only reads the device, pushes bytes into the ring, counts
  overflow, wakes a blocked reader and returns; the dispatcher sends the LAPIC
  EOI. There is no allocation, no lock the reader can hold and no printing in
  the handler path.
- `read(fd=0)` returns raw console bytes and blocks the caller in a new
  scheduler state (`BlockedConsole`) without spinning until an IRQ wakes it;
  the scheduler completes the validated copy-out. Line editing is entirely in
  user space.
- Two small syscalls: `readdir(index, buf, len)` (7) for the RAM filesystem and
  `sysinfo(ptr, len)` (8) for read-only memory, uptime and console figures.
  Every user pointer is validated before any copy.
- A static ELF64 user-space shell, `user/src/m3b.rs` -> `build/user/m3b.elf`,
  loaded through the M2B loader. It runs built-in commands only.
- A kernel-side shell supervisor. On exit or crash it logs the reason, checks
  that frames and heap return to baseline, and launches a fresh shell. The
  documented limit is `MAX_SHELL_RESTARTS = 3` (initial shell plus three
  restarts = four terminations); the fourth termination stops the loop.
  This is the first step towards the server edition's service supervisor.

## ACPI and IOAPIC facts from the QEMU gate log

The M3B gate prints the parsed facts and the walker result. On the pinned QEMU
PC machine (256 MiB and 512 MiB) the log shows:

- Limine RSDP response: raw `0xffff80000fe6b014`, resolved physical
  `0x0fe6b014` (the HHDM pointer form is accepted as well as a physical value).
- RSDP revision 2, XSDT at `0xfe6a0e8` (76 bytes), MADT at `0xfe65000`
  (120 bytes), all checksums valid.
- MADT: 1 local APIC (processor 0, APIC id 0, enabled), 1 IOAPIC (id 0,
  address `0xfec00000`, GSI base 0), 5 interrupt source overrides:
  - source 0 -> GSI 2, flags `0x0000` (conforms active-high/edge)
  - source 5 -> GSI 5, flags `0x000d` (active-high, level)
  - source 9 -> GSI 9, flags `0x000d` (active-high, level)
  - source 10 -> GSI 10, flags `0x000d` (active-high, level)
  - source 11 -> GSI 11, flags `0x000d` (active-high, level)
- IOAPIC mapping: physical `0xfec00000` -> virtual `0xffffffffa1000000`,
  `walked=yes mapped=yes physical-match=yes writable=yes pcd=yes pwt=yes nx=yes
  user=no uncached=yes verified=yes`.
- IOAPIC hardware: id 0, version `0x20`, 24 redirection entries, GSI base 0.
- Routes: IRQ1 -> GSI 1 -> vector 65 (active-high, edge, override=0, boot APIC
  id 0, read-back yes); IRQ4 -> GSI 4 -> vector 66 (same, override=0 because
  this MADT has no override for IRQ1 or IRQ4). Total 24 entries: 22 masked,
  2 unmasked, all verified.

## ACPI table fixtures

The gate runs ten fixtures (eight refusal controls and two positive controls)
without a kernel fault:

1. `bad-rsdp-checksum` -> `rsdp-bad-checksum`
2. `valid-v1-rsdp` -> `ok`: a 20-byte revision 1 RSDP with RSDT address `0x1000`
   and no XSDT parses.
3. `sdt-entry-decode` -> `ok`: 4-byte RSDT and 8-byte XSDT pointers decode at
   offset 36 and out-of-bounds entries return `None`.
4. `bad-madt-checksum` -> `madt-bad-checksum`
5. `truncated-table` -> `madt-truncated`
6. `entry-past-end` -> `madt-entry-past-end`
7. `zero-ioapics` -> `madt-no-ioapics`
8. `override-missing-irq` -> `madt-override-missing-irq`
9. `valid-control` -> `ok`
10. `override-applies` -> `ok`: a synthetic IRQ4 override to GSI 7 with
    `flags=0x000f` produces a route with GSI 7, active-low and level-triggered,
    and `redirection_low_word` sets vector 66, polarity bit 13, trigger bit 15
    and the mask bit only when masked.

## Console and scheduler

- Ring: 32 bytes, raw, single owner on one core; `push_byte` is called only
  with IF=0 from IRQ handlers (and the gate probe), `pop_into` only with IF=0
  from syscall/scheduler context. Overflow increments an atomic and drops the
  new byte without touching the ring indices.
- A deterministic gate probe pushes a 40-byte burst into the same ring with
  IF=0 and no reader: 32 bytes are accepted in order, 8 are counted in
  `console-overflow`, the 32 retained bytes read back intact and the ring is
  empty after draining. The host harness also sends a 200-byte serial burst
  during `help` output, confirms the line is refused with the 64-byte limit,
  memory figures are unchanged and no fault occurs.
- `BlockedConsole` is added to the scheduler state set. `read(0)` copies bytes
  immediately when the ring is non-empty; otherwise it saves the syscall
  context, marks the process `BlockedConsole`, increments `console-blocks` and
  enters the scheduler. The console IRQ marks the reader `Ready`; the scheduler
  loop copies out the bytes with user-pointer validation and resumes it.
- The idle loop uses `hlt` with IF enabled. The gate observes ticks advancing
  while no input arrives and `idle-halts` and `console-blocks` increasing.
- Keyboard input is tested through the QEMU monitor (`sendkey`): Shift+K ->
  `Key`, Backspace edits `echo x` to `echo ok`, Caps Lock + Shift produces `aB`,
  and Ctrl+C cancels the line with `^C` and leaves the shell running.

## Syscall additions

Numbers in `rax`; arguments in `rdi`, `rsi`, `rdx`; return value in `rax`.
Existing calls keep their numbers; planned `map` stays at number 9, and
test-only syscalls live in the reserved range `0x7F00..=0x7FFF` (see
[`process-model.md`](process-model.md)).

| Number | Call | Arguments | Success | Documented errors |
| --- | --- | --- | --- | --- |
| 2 | `read(fd, buf, len)` | fd 0 raw console; fds 3..10 RAM files | bytes copied (0 EOF) | `-1` bad/closed fd, bad length or `len > 4096`; `-2` bad buffer pointer |
| 7 | `readdir(index, buf, len)` | `rdi` index, `rsi` user buffer, `rdx` length (`1..4096`) | name length in bytes, `0` at end; NUL-terminated name copied | `-1` bad length or buffer too small; `-2` bad buffer pointer |
| 8 | `sysinfo(ptr, len)` | `rdi` user buffer, `rsi` length | `0`; 104 bytes copied | `-1` length below 104; `-2` bad buffer pointer |

`SysInfo` is 13 little-endian `u64` fields in this order (M4F adds
`display_scale_percent` as field 14 and M5A adds wall time and time zone as
fields 15..18, and stabilisation adds `serial_dropped` as field 19, making the
struct 152 bytes; the original M3B layout was 104 bytes): `free_frames`,
`total_frames`, `allocated_frames`, `heap_in_use_bytes`, `heap_mapped_bytes`,
`ticks`, `tick_hz`, `idle_halts`, `console_blocks`, `console_overflow`,
`shell_restarts`, `max_shell_restarts`, `console_pushed`. The gate's hidden
`syscheck` command exercises EOF, zero/small lengths and bad user pointers for
`readdir`, `sysinfo` and console `read` through ring 3 and checks the documented
negative errors (`0`, `-1`, `-2`) before a valid `sysinfo` succeeds (the M3B
success return was `0`; the M4K compatibility contract returns the bytes
copied, see [`process-model.md`](process-model.md)).

## User-space shell

- Prompt: `forgeframe> ` (12 bytes). Maximum line: 64 bytes. Input bytes are
  read raw with `read(0)`; the shell echoes printable bytes, handles Backspace
  (`0x08`/`0x7f`) with `\b \b`, Ctrl+C (`0x03`) as `^C` plus cancel, and Enter
  (`\r` or `\n`). Tab is ignored. Bytes outside printable ASCII are ignored.
- Overlong input prints `error: line too long (max 64) - line refused` once and
  ignores the rest of the line until Enter; the line is not executed.
- Built-in commands (Windows-style and Unix-style aliases):

| Command | Behaviour |
| --- | --- |
| `help` | list built-in commands and the 64-byte line limit |
| `ver` / `uname` | print `Forgeframe version 0.3 (M3B) x86_64` / `Forgeframe uname: Forgeframe 0.3 M3B x86_64` |
| `echo <text>` | print text |
| `dir` / `ls` | `SYS_READDIR` listing, one RAM file name per line |
| `type` / `cat <file>` | open/read/close a RAM file; relative names get a leading `/`; missing file prints `<cmd>: <path>: not found (error -5)` |
| `cls` / `clear` | emit `ESC[2J ESC[H` |
| `mem` | `SYS_SYSINFO`: `mem free-frames=... total-frames=... allocated-frames=... heap-in-use=... heap-mapped=...` |
| `uptime` | `SYS_SYSINFO`: ticks, approximate seconds, idle halts, console blocks, console overflow, pushed bytes, shell restarts and the limit |
| `exit` | `SYS_EXIT(0)`; supervisor logs the exit and restarts the shell |
| `crash` | hidden gate-only fault hook: a real ring-3 divide error; not listed in `help` |
| `syscheck` | hidden gate-only syscall error-contract hook for `readdir`, `sysinfo` and console `read`; not listed in `help` |

Unknown commands print `error: unknown command: <name>` and a hint to run
`help`. Built-ins only: there is no `exec`, no program loading from the
filesystem, no pipes, no redirection and no environment variables.

## Supervisor and restart limit

`kernel/src/supervisor.rs` runs on the kernel main stack, not as a user
process, and uses no heap allocation. Before the first launch it records
`free_frames`, `allocated_frames` and `heap_in_use_bytes`. For each launch:

1. `sched::spawn("shell", process::SHELL_ELF, "m3b.elf", 0, 0)` uses the M2B
   loader; the boot path logs `m3b shell launch n=<1..4>`.
2. `run_until_no_live()` runs the scheduler until the shell exits or faults and
   the kernel has reaped it outside interrupt context.
3. The kernel logs `m3b shell ended shell=<n> ... killed=<yes|no>
   reason=<exit|divide-error|...>` and `m3b shell NO-LEAK after=termination-<n>
   ... pass=<yes|no>`, comparing frames, allocated count, heap in use, live
   processes, zombies and table slots with the baseline.
4. If `restarts >= 3` it logs `m3b shell restart-limit reached ... action=stop`
   and returns to the caller; otherwise it increments the restart counter and
   launches a fresh shell.

In a normal build the supervisor runs after `BOOT COMPLETE`; after the limit it
stops and the kernel idles in `hlt`. In the gate image the harness exits the
shell once and crashes it three times. Each of the four terminations is
restarted/logged as above and all four return frames and heap to baseline; the
fourth crash stops the loop and the gate exits through the QEMU test port
(`0x1f` -> host exit status 63). Because this loop is the first small service
supervisor, `docs/process-model.md` and `docs/roadmap.md` record the server
edition direction: later M6 work will generalise it to named services with
restart policy and policy limits.

## Verification

Build and gate commands (run from the repository root):

```bash
./scripts/build.sh --m3b-gate
python scripts/m3b_test.py --image build/forgeframe-test-m3b-gate.img \
    --log build/logs/m3b-gate-256M.log --memory 256M --timeout 120
python scripts/m3b_test.py --image build/forgeframe-test-m3b-gate.img \
    --log build/logs/m3b-gate-512M.log --memory 512M --timeout 120
./scripts/test.sh
```

The host harness (`scripts/m3b_test.py`) launches QEMU with COM1 on a localhost
TCP socket and QMP enabled. It types every command (both names for every alias)
into COM1, sends keyboard events through QEMU's monitor `sendkey`, checks idle
ticks/halts, runs the hidden `syscheck` syscall error-contract hook, sends a
200-byte serial burst during `help` output, and asserts the kernel's 40-byte
ring overflow probe, the restart/no-leak/limit sequence and exit status 63. The
gate passes 63/63 host assertions at 256 MiB and 512 MiB, with 0 compiler
warnings.

## Out of scope

`exec`, pipes, redirection, a writable filesystem, environment variables,
non-US keyboard layouts, USB keyboards, SMP, MSI, PCI interrupt routing and AML
parsing.

## Next slice

**M3C: virtio-blk block device and a writable filesystem slice.** Add a
virtio-blk driver on the PCI bus, read/write sector access with explicit
request/queue limits, and a small persistent filesystem image with named files
and fsck-style validation, while keeping the M3A RAM image as an immutable
seed. Do not add `exec` or a program loader yet; that needs a separate
argument-page/fork design.
