# Milestone 2A: first isolated user process

Historical note: M2B replaced the flat-binary path with the static ELF64 loader
and removed `scripts/flat_binary.py`. See `docs/milestone-2b.md`.

Status: implemented, verified at 256 MiB and 512 MiB, and committed locally by
Gate 1 as `26982da43ce5811c468df2f23e481d3e6ece1deb`; nothing was pushed. M2A is
single-core, one process at a time, with no scheduler. The full
`scripts/test.sh` suite passed with exit status 0 and zero compiler warnings
(`build/logs/m2a-gate-precommit.log`), including all M0/M1 gates and the M1D
x2APIC gate on `-cpu max`.

M2A adds the first ring-3 execution context, a separate address space per
process, the two initial syscalls (`exit` and `write`), and fault containment.
The user program is a tiny `no_std` flat binary built in this repository and
embedded in the kernel. There is no ELF loader yet; that is M2B.

## Changed files

| file | change |
| --- | --- |
| `user/Cargo.toml`, `user/.cargo/config.toml`, `user/rust-toolchain.toml`, `user/linker.ld`, `user/src/main.rs` | new: tiny `no_std` user test program linked at `0x400000` |
| `scripts/build-user.sh`, `scripts/flat_binary.py` | new: build the user program and extract a validated flat binary (`build/user/user.bin`) |
| `kernel/src/process.rs` | new: per-process address space, ring-3 entry/exit stubs, syscall dispatch, user pointer validation and copies, ring-3 fault kill, teardown, hello run |
| `kernel/src/m2a_tests.rs` | new: M2A gate sequence, no-leak check, and the two negative-control images |
| `kernel/src/arch/x86_64/paging.rs` | `ProcessTables`: fresh process root sharing the supervisor kernel higher half, lower-half user mappings, W^X refusal, invariant walker, lower-page count, table-frame tracking |
| `kernel/src/arch/x86_64/cpu.rs` | CR4 read/write, CPUID SMEP/SMAP detection, `enable_smep_smap`, `smap_enabled`, `stac`/`clac`, `EFER_SCE` |
| `kernel/src/arch/x86_64/gdt.rs` | user data/code descriptors in SYSRET order, TSS selector moved to `0x28`, `set_rsp0`/`rsp0` |
| `kernel/src/arch/x86_64/exceptions.rs` | ring-3 exceptions dispatch to `process::handle_user_fault`; ring-0 path unchanged |
| `kernel/src/arch/x86_64/mod.rs`, `kernel/Cargo.toml`, `kernel/src/timer.rs` | M2A exit code `0x1B` (QEMU status 55), three M2A features, timer ticks available to the gate |
| `kernel/src/main.rs` | process init, embedded hello on every boot before `BOOT COMPLETE`, gate/negative dispatch |
| `scripts/build.sh`, `scripts/m2a_test.py`, `scripts/test.sh` | M2A image flags, gate/negative assertions, 256 MiB and 512 MiB runs |
| `scripts/qemu.py`, `scripts/run.sh` | test/run CPU requested as `qemu64,+smep,+smap`; x2APIC gate still uses `-cpu max` |
| `docs/process-model.md`, `docs/roadmap.md`, `README.md`, this file | design, status, commands, and evidence |

## Address space

One `CR3` root per process, allocated from M1B frames and tracked without the
heap. It copies only the kernel higher-half PML4 entries (256..511) from the
M1C kernel root as supervisor-only entries. The lower half is empty until the
process mappings are added. PML4 index 510 is reserved for the private process
kernel stack; the kernel root leaves it absent.

| virtual range | mapping | permissions |
| --- | --- | --- |
| `0x0000000000400000..0x0000000000402000` | embedded code (4309 bytes, 2 pages) | RX, user |
| `0x00000000007ff000..0x0000000000800000` | user stack, 1 page | RW NX, user |
| `0x00000000007fe000..0x00000000007ff000` | user stack guard | never mapped |
| `0xffffff0000000000..0xffffff0000001000` | process kernel stack guard | never mapped |
| `0xffffff0000001000..0xffffff0000005000` | process kernel stack, 4 pages | RW NX, supervisor |

`ProcessTables::map_4k` refuses writable+executable mappings and rejects a
supervisor mapping in the lower half or in a shared kernel PML4 slot. The
invariant walker checks every present lower-half entry at every level has the
user bit, every present upper-half entry is supervisor-only, and no leaf is
writable and executable. Both guard pages are walked and proved absent. A
process allocates 15 frames in total: 3 user frames (2 code + 1 stack), 4 kernel
stack frames, and 8 page-table frames. Teardown returns all 15 frames.

## Ring 3 boundary

GDT order after the null descriptor: kernel code `0x08`, kernel data `0x10`,
user data `0x18`, user code `0x20`, TSS `0x28`/`0x30`.

- `IA32_STAR = 0x0010000800000000`: kernel CS `0x08` in bits 47:32; SYSRET
  base `0x10` in bits 63:48 loads SS `0x18|3 = 0x1b` and CS `0x20|3 = 0x23`.
- `IA32_LSTAR` = address of `forgeframe_syscall_entry` (read back and logged).
- `IA32_FMASK = 0x00040700`: clears IF (bit 9), DF (bit 10), TF (bit 8), and
  AC (bit 18) on SYSCALL entry.
- `EFER.SCE` is set and read back.

`forgeframe_enter_user` saves the callee-saved kernel registers and the main
kernel RSP, builds an `iretq` frame with user CS `0x23`, SS `0x1b`, RFLAGS
`0x202`, and the user entry and stack, and returns to `forgeframe_resume_kernel`
after the process exits or dies.

The SYSCALL stub runs with interrupts disabled from `FMASK`. Its first
instruction is `xchg rsp, [FORGEFRAME_SYSCALL_KERNEL_RSP]`: on a single core
this saves the user RSP into the static word and loads the pre-set process
kernel stack top before any other state is touched. No interrupt can observe
the word because IF is clear for the whole handler. Before `sysretq` the same
exchange restores the user RSP and puts the kernel stack top back.

Before SYSRET the dispatcher checks that saved RCX is canonical and below
`USER_ADDRESS_LIMIT` (`0x0000800000000000`). If not, it never executes SYSRET:
it prints the refusal, kills the process, and returns to the kernel. Intel
specifies SYSRET with a non-canonical RCX as `#GP` in ring 0, which would fault
the kernel instead of returning to ring 3.

`TSS.rsp0` is set to the process kernel stack top
(`0xffffff0000005000`) for the life of the process, so a timer interrupt or
fault in ring 3 lands on the guarded process kernel stack. It is cleared after
the process returns and the kernel `CR3` is restored.

## Syscalls and pointer validation

| number | call | result |
| --- | --- | --- |
| 0 | `exit(status)` | terminates the process; never returns to user mode |
| 1 | `write(fd, buf, len)` | writes `len` bytes to COM1 when `fd == 1` |
| other | unknown | `-1` invalid argument |

Error codes are `-1` (`E_INVALID_ARGUMENT`), `-2` (`E_BAD_POINTER`), and `-3`
(`E_NOT_PERMITTED`). `write` uses a fixed 256-byte kernel buffer. `len > 256`
returns `-1`; `fd != 1` returns `-3`. Before copying, every page in
`buf..buf+len` is validated against the current process root. Validation
rejects kernel addresses (`>= 0x0000800000000000`), pointer/length addition
overflow, non-canonical addresses, ranges leaving the lower half, unmapped
pages, and supervisor pages, returning `-2` with a logged reason. Copies run
only through `copy_from_user` and `copy_to_user`; no syscall dereferences a raw
user pointer.

## SMEP, SMAP, and fault containment

`process::init` enables SMEP and fails closed if the CPU does not support it.
SMAP is enabled when CPUID reports it; all kernel reads/writes of user memory
go through `copy_from_user`/`copy_to_user`, bracketed by `STAC`/`CLAC`. If a
CPU lacks SMAP, the kernel logs a note and keeps those copy helpers; the test
CPU supports both. The test and run scripts request
`-cpu qemu64,+smep,+smap`; the M1D x2APIC gate still passes `-cpu max`.

A fault whose saved CS is ring 3 calls `process::handle_user_fault`. It logs
the kind, vector, error code, RIP, address and source, reason, CS, and process
id, records the kill reason, and resumes the saved kernel continuation. The
process root is then abandoned, the kernel `CR3` is restored, and teardown
returns every user, kernel-stack, and page-table frame. A ring-0 fault keeps
the existing diagnostic halt path.

## Verification

Each gate is a real QEMU/OVMF boot. Commands:

```bash
./scripts/build.sh --m2a-gate
python scripts/m2a_test.py --kind gate \
    --image build/forgeframe-test-m2a-gate.img \
    --log build/logs/m2a-gate-256M.log --memory 256M --timeout 120
python scripts/m2a_test.py --kind gate \
    --image build/forgeframe-test-m2a-gate.img \
    --log build/logs/m2a-gate-512M.log --memory 512M --timeout 120

./scripts/build.sh --m2a-neg-user-bit
python scripts/m2a_test.py --kind neg-user-bit \
    --image build/forgeframe-test-m2a-neg-user-bit.img \
    --log build/logs/m2a-neg-user-bit-256M.log --memory 256M --timeout 45
python scripts/m2a_test.py --kind neg-user-bit \
    --image build/forgeframe-test-m2a-neg-user-bit.img \
    --log build/logs/m2a-neg-user-bit-512M.log --memory 512M --timeout 45

./scripts/build.sh --m2a-neg-kernel-user-bit
python scripts/m2a_test.py --kind neg-kernel-user-bit \
    --image build/forgeframe-test-m2a-neg-kernel-user-bit.img \
    --log build/logs/m2a-neg-kernel-user-bit-256M.log --memory 256M --timeout 45
python scripts/m2a_test.py --kind neg-kernel-user-bit \
    --image build/forgeframe-test-m2a-neg-kernel-user-bit.img \
    --log build/logs/m2a-neg-kernel-user-bit-512M.log --memory 512M --timeout 45

./scripts/test.sh
```

The gate boots hello, then seven more processes in one boot: four isolation
cases, bad pointers plus an unknown syscall, the forced non-canonical return,
and the timer loop. Each isolation process is killed with its reason and the
next process starts. Frame and heap counts are checked before hello and after
the last teardown.

| check | 256 MiB | 512 MiB |
| --- | --- | --- |
| M2A gate | PASS (exit 55, 9/9 kernel checks) | PASS (exit 55, 9/9 kernel checks) |
| negative user page without user bit | PASS (clear FATAL, no timeout) | PASS |
| negative kernel page with user bit | PASS (clear FATAL, no timeout) | PASS |
| M0/M1 existing gates including x2APIC `-cpu max` | PASS | PASS |

Real serial excerpts from the 256 MiB gate run:

```text
FORGEFRAME: m2a cpu smep-supported=yes smep-enabled=yes smap-supported=yes smap-enabled=yes copy-helpers=explicit
FORGEFRAME: m2a syscall msr star=0x0010000800000000 lstar=0xffffffff80008e01 fmask=0x00040700 clears=IF,DF,TF,AC efer-sce=yes readback=yes
FORGEFRAME: m2a gate baseline free-frames=51361 heap-in-use-bytes=0 next-process=hello
FORGEFRAME: m2a user hello
FORGEFRAME: m2a hello PASS pid=1 name=hello status=0 continued-to-kernel=yes
FORGEFRAME: m2a user fault pid=2 kind=page-fault vector=14 error=0x0000000000000006 rip=0x00000000004000a3 address=0x0000000010000000 address-source=cr2 reason=unmapped-write cs=0x0023
FORGEFRAME: m2a isolation case=unmapped-write pid=2 result=killed reason=unmapped-write expected=unmapped-write kernel-continues=yes pass=yes
FORGEFRAME: m2a user fault pid=3 kind=page-fault vector=14 error=0x0000000000000015 rip=0xffffffff80000000 address=0xffffffff80000000 address-source=cr2 reason=kernel-address cs=0x0023
FORGEFRAME: m2a isolation case=kernel-address-jump pid=3 result=killed reason=kernel-address expected=kernel-address kernel-continues=yes pass=yes
FORGEFRAME: m2a user fault pid=4 kind=divide-error vector=0 error=0x0000000000000000 rip=0x00000000004000c7 address=0x00000000004000c7 address-source=rip reason=divide-error cs=0x0023
FORGEFRAME: m2a isolation case=divide-zero pid=4 result=killed reason=divide-error expected=divide-error kernel-continues=yes pass=yes
FORGEFRAME: m2a user fault pid=5 kind=page-fault vector=14 error=0x0000000000000006 rip=0x000000000040001a address=0x00000000007feff8 address-source=cr2 reason=user-stack-guard cs=0x0023
FORGEFRAME: m2a isolation case=stack-guard-overflow pid=5 result=killed reason=user-stack-guard expected=user-stack-guard kernel-continues=yes pass=yes
FORGEFRAME: m2a syscall write refused pid=6 reason=kernel-address ptr=0xffffffff80000000 len=4 ret=-2
FORGEFRAME: m2a syscall write refused pid=6 reason=unmapped-range ptr=0x0000000010000000 len=4 ret=-2
FORGEFRAME: m2a syscall write refused pid=6 reason=pointer-overflow ptr=0xfffffffffffffff8 len=16 ret=-2
FORGEFRAME: m2a syscall unknown pid=6 number=99 ret=-1
FORGEFRAME: m2a bad-pointer case pid=6 result=exited status=0 kernel-fault=no pass=yes
FORGEFRAME: m2a SYSRET refused pid=7 rc=0x0000800000000000 canonical=no user-half=no action=kill-process reason=noncanonical-return (Intel SYSRET would raise #GP in ring 0)
FORGEFRAME: m2a noncanonical case pid=7 result=killed reason=noncanonical-return ring0-fault=no pass=yes
FORGEFRAME: m2a process teardown pid=8 freed-frames=15 user-frames=3 kernel-stack-frames=4 table-frames=8 failed=0 frames-free=51361
FORGEFRAME: m2a timer-in-ring3 pid=8 ticks-before=1 ticks-after=122 delta=121 min=2 exited-status=0 pass=yes
FORGEFRAME: M2A NO-LEAK free-frames-before=51361 free-frames-after=51361 free-frames-equal=yes heap-in-use-before=0 heap-in-use-after=0 heap-in-use-equal=yes frames-allocated-after=45
FORGEFRAME: M2A PASS checks=9/9 processes=8 hello=yes isolation=4 unmapped-write=yes kernel-address=yes divide-zero=yes stack-guard=yes bad-pointers=yes noncanonical-handled=yes timer-in-ring3=yes no-leaks=yes smep=yes
FORGEFRAME: resources at-boot-complete frames-allocated=45 frames-free=51361 frames-total=56446 consistent=yes heap-mapped-bytes=0 heap-in-use-bytes=0 source=m1b-allocator+m1g-heap
FORGEFRAME: BOOT COMPLETE
```

Frame and heap counts:

| RAM | free frames before first process | free frames after last teardown | heap in-use before | heap in-use after | frames allocated at BOOT COMPLETE |
| --- | --- | --- | --- | --- | --- |
| 256 MiB | 51361 | 51361 | 0 | 0 | 45 |
| 512 MiB | 116893 | 116893 | 0 | 0 | 45 |

Real serial excerpt from each negative control (256 MiB):

```text
FORGEFRAME: m2a negative control begin violation=user-page-without-user-bit
FORGEFRAME: FATAL: m2a negative control caught violation=user-page-without-user-bit expected=user-page-without-user-bit (gate fails clearly as required)

FORGEFRAME: m2a negative control begin violation=kernel-page-with-user-bit
FORGEFRAME: FATAL: m2a negative control caught violation=kernel-page-with-user-bit expected=kernel-page-with-user-bit (gate fails clearly as required)
```

## Limits and next step

Out of scope for M2A and still absent: scheduler, multiple live processes, ELF
loader, filesystem, `read`, `wait`, `map`, `yield`, SMP, x2APIC timer, and
desktop. The user test program is one embedded flat binary selected by a case
number passed in RDI.

Recommended next M2 slice: **M2B static ELF loader**. Parse an ELF64 image for
`x86_64`, validate its program headers, map `PT_LOAD` segments into the same
process address-space builder with W^X, set the entry from `e_entry`, and
still run one process at a time. That replaces the flat-binary hard-coding
without needing a scheduler or filesystem yet, and gives later slices a real
executable format to load.
