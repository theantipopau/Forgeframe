# Milestone 2C: preemptive scheduler and multiple live processes

Status: implemented and verified at 256 MiB and 512 MiB. **M2 is complete.**
The preceding Gate 1 commit is M2B at
`89142965140b0d725d6161a03b5968e3599ae4b0` (`feat(kernel): add M2B static ELF64
loader`).

M2C adds a single-core, preemptive round-robin scheduler, a bounded static
process table, per-process saved register and FPU/SSE contexts, `yield` and
`wait`, zombie/orphan reaping, and an idle `hlt` task. Every process is still
created by the M2B static ELF64 loader path; there is no other creation path.
SMP, priorities, tickless idle, filesystem, keyboard, shell, sleep/timer
syscalls, signals and fork remain out of scope.

## Changed files

| file | change |
| --- | --- |
| `kernel/src/fpu.rs` | new (M2C work): 512-byte 16-byte-aligned `FpuState` with `FXSAVE`/`FXRSTOR`; clean state = zeroed area with `FCW=0x037F`, `FTW=0`, `MXCSR=0x1F80`; constant check |
| `kernel/src/sched.rs` | new: bounded table (`MAX_PROCESSES=8`), PCB fields, preemptive round robin (`TIME_SLICE_TICKS=2`), context-switch assembly, timer hook, `yield`/`wait`/exit/fault hooks, deferred reaping, orphan reaping, scheduler-owned idle `hlt` loop (`idle_forever` + bounded gate observer), gate helper `run_until_live_at_most`, stats history |
| `kernel/src/m2c_tests.rs` | new: M2C gate waves (fairness, fault containment, wait normal/crash/non-child/bad-pointer, FPU isolation, syscall stack safety, table-full refusal, orphan reaping, explicit yield, immediate wait on a zombie with a spawn during its lifetime, idle hlt, wave and final no-leak checks) |
| `kernel/src/process.rs` | shared `create_process_image` and `ProcessResources` teardown used by the legacy runner and scheduler; per-slot guarded kernel stacks in PML4 index 510; `SyscallState` per process through GS; root-aware validated copy-out; `yield`/`wait`/exit/fault scheduler hooks; crash status encoding; fix copy-out page offset; preserve legacy M2A/M2B logs and pid sequence |
| `kernel/src/arch/x86_64/idt.rs` | `TrapFrame` (176 bytes) as the saved user context; `irq_common` passes the frame pointer to the dispatcher |
| `kernel/src/arch/x86_64/cpu.rs` | `IA32_GS_BASE` and `IA32_KERNEL_GS_BASE` MSR constants |
| `kernel/src/timer.rs` | `forgeframe_irq_dispatch(frame)` reads the vector from the trap frame; tick path calls `sched::on_timer_tick` after EOI; `ticks()` visible to the M2C gate |
| `kernel/src/arch/x86_64/mod.rs` | `QEMU_M2C_EXIT_CODE = 0x1D` (QEMU status 59) |
| `kernel/src/main.rs`, `kernel/Cargo.toml` | M2C feature `m2c-gate-test`, `fpu`/`sched`/`m2c_tests` modules, scheduler init and gate wiring, normal-boot `finish()` enters `sched::idle_forever()`, single-test-image assertion updated |
| `user/src/m2c.rs` | new: one static ELF64 test program with busy, crash, wait (blocked and delayed immediate), yield, FPU (XMM0..15 + MXCSR), deep-stack writer and orphan cases |
| `user/src/sys.rs`, `user/Cargo.toml` | `SYS_YIELD=3`, `SYS_WAIT=4`, `yield_now`/`wait` helpers; `forgeframe-m2c` binary |
| `scripts/m2c_test.py` | new: QEMU gate runner plus serial assertions and host `rustc --print cfg` no-SSE target check |
| `scripts/build-user.sh`, `scripts/build.sh`, `scripts/test.sh` | build/embed `m2c.elf`; `--m2c-gate` image; M2C gate at 256/512 MiB in the full suite |
| `docs/milestone-2c.md`, `docs/process-model.md`, `docs/roadmap.md`, `docs/milestone-2b.md`, `README.md` | status, design, commands, evidence and next-slice recommendation |

## Process table and PCB

`MAX_PROCESSES = 8`. The table is a static array of PCBs; no heap is used for
process creation, scheduling or reaping. Each PCB holds:

- `state`: `Empty`, `Ready`, `Running`, `Blocked`, or `Zombie`;
- `pid` and `parent_pid`;
- page-table root (`CR3`), guarded kernel stack top, and the slot's kernel stack
  frames/resources (user frames, kernel-stack frames, page-table frames);
- saved user register context (`TrapFrame`, all 15 general registers, vector,
  error code, RIP, CS, RFLAGS, RSP and SS);
- saved FPU/SSE area (`FpuState`);
- per-process `SyscallState { user_rsp, kernel_rsp }`;
- `exit_status`, `killed`, `kill_reason`, `waiting_pid`, `waiting_status_ptr`
  and `pending_wait_child`;
- statistics used by the gate (`slices`, `run_ticks`, `preemptions`, `yields`,
  `wait_blocks`, `syscalls`).

`allocate_pid` takes a monotonic non-zero counter and skips any pid still in
the table, including a `Zombie` slot (`pid_in_use` scans every non-empty slot),
so a pid is never reused while a zombie with that pid exists. The gate proves
this at runtime: it pauses the scheduler at `live<=1` while the immediate-wait
child is a zombie, spawns a new process during that zombie's lifetime, and
checks that the new pid is distinct from both the zombie and its parent.
Creating a process with all eight slots occupied is refused before ELF
validation or any allocation with `m2c create refused reason=table-full`;
frames and heap are unchanged.

Every process has its own guarded kernel stack in PML4 index 510:
`slot * 0x1_0000` stride, one unmapped guard page, then four RW NX supervisor
pages (16 KiB). Slot 0 is byte-for-byte the M2A/M2B stack window
(`0xffffff0000000000` guard, `0xffffff0000001000..0xffffff0000005000`), and
`create_process_image` is shared by the legacy runner and the scheduler.

## Scheduling and context switching

- Driven by the APIC timer on vector 64 at the configured nominal 100 Hz.
  `TIME_SLICE_TICKS = 2`, about 20 ms per slice. The handler increments the
  tick atomic, sends EOI to the APIC, then calls `sched::on_timer_tick`. The
  timer handler allocates nothing and prints nothing.
- On the second tick of a running user process, the handler copies the
  interrupted `TrapFrame`, executes `FXSAVE` into that PCB's own `FpuState`,
  marks the process `Ready`, clears `slice_used`, increments `preemptions`,
  leaves the heap's interrupt-context flag, and switches to the scheduler on
  the main kernel stack with the kernel CR3. This is never done inside the
  timer handler for reaping: the handler only saves and switches.
- The scheduler loop runs outside interrupt context with IF=0. It completes
  pending waits, reaps orphaned/deferred zombies, selects the next `Ready` slot
  in round-robin order starting after the last slot, and launches it. When no
  live process remains it resets the round-robin cursor. If only blocked
  processes remain it executes `hlt` with IF enabled until the next interrupt.
- Launch switches **CR3, the process kernel stack and TSS.rsp0 together** with
  IF=0: the selected kernel stack top is written to TSS.rsp0 and read back, the
  per-process GS syscall state is loaded, the process root is loaded, RSP is
  set to that process's kernel stack top, the saved 176-byte `TrapFrame` is
  copied onto it, all registers are popped, and `iretq` enters ring 3 with the
  saved RFLAGS (IF=1).
- The scheduler's own stack and callee-saved registers are saved once in
  `forgeframe_run_scheduled_context`; `forgeframe_enter_scheduler` restores the
  main kernel stack, switches to the kernel CR3, and returns the deferred event.
  The kernel root is restored before any reaping or frame free.

## FPU/SSE state and kernel non-use of SSE

- Choice: **FXSAVE/FXRSTOR** with a 512-byte, 16-byte-aligned area per PCB, not
  XSAVE. The build target reports `fxsr`.
- Clean FPU state for every new process: all 512 bytes zero, x87 control word
  `FCW=0x037F` (all exceptions masked, 64-bit precision), x87 tag word `FTW=0`
  (all registers empty), and `MXCSR=0x1F80` (all SSE exceptions masked, round
  to nearest). Every XMM register starts as zero.
- `save` runs in the timer hook and on spawning syscalls; `restore` runs on
  launch in `sched::launch_slot` before `iretq`. The kernel target
  `x86_64-unknown-none` reports only `target_feature="fxsr"`; it reports no
  `sse` and no `sse2`. Therefore the Rust kernel cannot be compiled with SSE
  instructions. Boot clears `CR0.EM`/`CR0.TS` and sets `CR4.OSFXSR` /
  `CR4.OSXMMEXCPT` so user SSE and FXSAVE/FXRSTOR work, and runs `fninit`.
- Confirmation recorded from the host build target:

```text
$ rustc --print cfg --target x86_64-unknown-none
target_arch="x86_64"
target_feature="fxsr"
target_os="none"
```

- Additional disassembly check of the built M2C kernel (`llvm-objdump -d kernel/target/x86_64-unknown-none/release/forgeframe-kernel`, saved as `build/logs/m2c-kernel-disasm.txt`): zero `movaps/movups/movdqa/movdqu/addps/mulps/xorps/pxor/ldmxcsr/stmxcsr/movss/movsd` instructions, and four `fxsave64`/`fxrstor64` state instructions only.

## Syscall user stack and interrupt policy

- The single global saved user RSP is gone. Each PCB owns
  `SyscallState { user_rsp, kernel_rsp }` (offsets 0 and 8).
- Before every ring-3 launch, `IA32_GS_BASE = 0` and
  `IA32_KERNEL_GS_BASE = &pcb.syscall_state`. On `SYSCALL`, `swapgs` exposes the
  current process's state through GS; the stub stores the user RSP at `gs:0`,
  loads the process kernel RSP from `gs:8` before touching any stack, and the
  return path loads the user RSP from `gs:0` and runs `swapgs; sysretq`. Thus a
  timer preemption or switch can never observe or overwrite another process's
  user RSP.
- The exact interrupt point: **interrupts are never re-enabled inside a
  syscall.** `IA32_FMASK = 0x0004_0700` clears IF, DF, TF and AC on SYSCALL
  entry; every handler keeps IF clear, including blocking `wait`, `yield`, exit
  and the non-canonical-return kill path. A switched-out process resumes when
  its saved `TrapFrame` is loaded by `iretq`, which restores its saved RFLAGS
  with IF=1. The idle loop sets IF only around `hlt`; the scheduler loop runs
  with IF=0 and is entered from the timer handler after the handler's interrupt
  gate already cleared IF.

## Lifecycle, wait and reaping

- `exit(status)`: the current process becomes a `Zombie` with its status kept;
  the scheduler switches away. It never frees its own running kernel stack.
- Ring-3 fault: logs the existing fault line, maps the reason to
  `CRASH_STATUS_BASE | code` (`CRASH_STATUS_BASE = 0x4000_0000_0000_0000`;
  divide-error = 7), marks the process a killed zombie with that status, and
  switches away. Ring-0 faults still halt.
- `yield()`: saves the syscall context with RAX=0, marks the process `Ready`,
  clears the slice, increments `yields`, and switches to the scheduler. The
  gate runs two processes that each call `yield()` four times, verify the
  syscall returns 0 in user space, write their completion marker and exit 0;
  each has `yields=4`, `slices=5` and no kill.
- `wait(pid, status_ptr)`:
  - if the pid is not a child of the caller (or is the caller), returns
    `E_NOT_PERMITTED = -3` immediately without blocking;
  - validates `status_ptr` as an 8-byte writable user range in the caller's
    page tables; a bad pointer returns `E_BAD_POINTER = -2` immediately;
  - if the child is already a zombie, copies status out through
    `copy_to_user_in_root` (walked through the parent root, written via the
    HHDM physical alias), reaps the child, and returns the status without
    blocking (`path=immediate`, `parent-wait-blocked=no`); the gate exercises
    this by letting the parent busy-delay until the child exits first, pausing
    to observe and spawn during the zombie, then letting the parent call wait;
  - otherwise saves the parent context, marks it `Blocked` with
    `waiting_pid`/`waiting_status_ptr`, and switches away. When the child exits
    or crashes, `mark_zombie` wakes the parent (`pending_wait_child`, `Ready`).
    The scheduler loop copies the status into the parent's saved RAX, reaps the
    child, and later relaunches the parent; the syscall returns the status.
- Reaping (`record_and_reap`) runs only outside interrupt context, on the
  kernel page-table root, with the target slot not `Running`/current. The timer
  handler never frees frames, page tables, kernel stacks or heap. Every process
  page, page-table page and kernel-stack frame returns to the frame allocator;
  teardown frees without zeroing (allocation zeroes before mapping).
- Orphans: when a process exits, its children's `parent_pid` is set to 0. In
  each scheduler iteration, any zombie whose parent is 0 or no longer alive is
  reaped by the kernel as `reason=orphan`. When a process exits, any zombie
  child whose parent died is also reaped. No zombie remains after the gate.
- The heap rule is unchanged: no allocation in interrupt context. M2C process
  creation/scheduling/reaping uses static PCBs and static buffers (only logging
  uses serial), so heap in-use stays at baseline (0 bytes) throughout the gate.

## Syscalls added

| Number | Call | Result / errors |
| --- | --- | --- |
| 0 | `exit(status)` | terminates process; status kept in zombie for `wait` |
| 1 | `write(fd, buf, len)` | existing M2A/M2B call; validated copy-in; serial only for fd 1 |
| 3 | `yield()` | returns 0 after giving up the rest of the slice |
| 4 | `wait(pid, status_ptr)` | returns child status; `-2` bad status pointer, `-3` not permitted/non-child |

## Idle task

- The scheduler owns the idle halt helper `idle_halt_once()`: with interrupts
  disabled it enables IF only around `hlt`, executes `hlt`, then disables IF
  again. In `run_until_no_live`, if no slot is `Ready` but a process is still
  blocked, the scheduler executes this halt, then re-checks. A system with only
  blocked work sleeps instead of spinning.
- With no live processes, a normal boot's `finish()` enters the scheduler-owned
  `idle_forever()` loop, which repeats `idle_halt_once()` forever; the CPU does
  not spin and timer ticks keep advancing. The M2C gate needs control back for
  its final checks, so after every live process is gone it runs the bounded
  observer `idle_task_until_ticks(5)` on the same `idle_halt_once()` path. In
  both runs, ticks advanced by 5 with 5 `hlt` executions and no live process,
  zombie or occupied table slot. `run_until_no_live` itself returns to the gate
  only after the table is empty (or, with `stop_live_at_most` in the gate-only
  zombie test, at the requested live count).

## Verification

Commands (both RAM sizes):

```bash
./scripts/build.sh --m2c-gate
python scripts/m2c_test.py --image build/forgeframe-test-m2c-gate.img \
    --log build/logs/m2c-gate-256M.log --memory 256M --timeout 120
python scripts/m2c_test.py --image build/forgeframe-test-m2c-gate.img \
    --log build/logs/m2c-gate-512M.log --memory 512M --timeout 120

# Full regression M0 through M2C (includes x2APIC -cpu max):
./scripts/test.sh > build/logs/m2c-final-test.log 2>&1
```

The gate image exits with QEMU status 59 (`0x1D`), and `scripts/m2c_test.py`
checks every serial assertion plus the host target cfg (fxsr present, sse/sse2
absent). Each run reported `M2C PASS checks=95/95 processes=31` (plus the
normal-boot hello process, pid 1). The final full-suite run exited 0 and wrote
the 256 MiB and 512 MiB gate serial logs to `build/logs/m2c-gate-256M.log` and
`build/logs/m2c-gate-512M.log`; the excerpts and figures below are from those
final-run logs. Counts vary slightly between runs with host load, always inside
the documented tolerance.

### Real serial excerpts (256 MiB gate log)

```text
FORGEFRAME: m2c scheduler init max-processes=8 time-slice-ticks=2 policy=preemptive-round-robin timer=apic-vector-64 fpu=fxsave fpu-area-bytes=512 fpu-clean=fwc=0x037f,mxcsr=0x1f80 fpu-clean-ok=yes kernel-sse=not-used target=x86_64-unknown-none syscall-rsp=per-process-gs reaping=outside-interrupt
FORGEFRAME: m2c gate baseline free-frames=51248 heap-in-use-bytes=0 frames-allocated=45 max-processes=8 time-slice-ticks=2 policy=preemptive-round-robin
FORGEFRAME: m2c fairness busy-a-pid=2 busy-b-pid=3 a-slices=73 b-slices=73 slice-diff=0 a-run-ticks=145 b-run-ticks=145 tick-diff=0 a-preemptions=72 b-preemptions=72 a-yields=0 b-yields=0 tolerance-slices=2 tolerance-ticks=6 non-yielding=yes both-progressed=yes fair=yes
FORGEFRAME: m2c fault-containment survivor-pid=4 survivor-status=0 survivor-killed=no survivor-run-ticks=111 crasher-pid=5 crasher-status=0x4000000000000007 crasher-killed=yes reason=divide-error kernel-alive=yes survivor-continued=yes pass=yes
FORGEFRAME: m2c wait complete parent=6 child=7 status=0x7 result=0x7 ptr=0x00000000007fffc8 path=blocked copy=ok
FORGEFRAME: m2c wait-normal parent-pid=6 parent-status=0 child-pid=7 child-status=7 child-reaped=wait parent-wait-blocked=yes pass=yes
FORGEFRAME: m2c wait complete parent=8 child=9 status=0x4000000000000007 result=0x4000000000000007 ptr=0x00000000007fffc8 path=blocked copy=ok
FORGEFRAME: m2c wait-crash parent-pid=8 parent-status=0 child-pid=9 child-status=0x4000000000000007 expected=0x4000000000000007 child-reason=divide-error child-reaped=wait parent-wait-blocked=yes pass=yes
FORGEFRAME: m2c wait refused parent=10 target=11 reason=unmapped-range ret=-2 immediate=yes
FORGEFRAME: m2c wait-bad-pointer parent-pid=10 parent-status=0 child-pid=11 child-status=9 child-reaped=orphan wait-result=-2 immediate=yes pass=yes
FORGEFRAME: m2c wait refused parent=13 target=12 reason=not-child ret=-3 immediate=yes
FORGEFRAME: m2c wait-nonchild waiter-pid=13 waiter-status=0 target-pid=12 target-status=0 wait-result=-3 immediate=yes waiter-blocked=no pass=yes
FORGEFRAME: m2c fpu-isolation fpu-a-pid=14 fpu-b-pid=15 a-status=0 b-status=0 a-preemptions=10 b-preemptions=9 a-slices=11 b-slices=10 xmm-registers=16 mxcsr-distinct=yes mismatch=0 many-switches=yes pass=yes
FORGEFRAME: m2c syscall-stack-safety a-pid=16 b-pid=17 a-status=0 b-status=0 a-syscalls=8002 b-syscalls=8002 a-preemptions=19 b-preemptions=18 a-slices=20 b-slices=19 depths=8,3 canaries=ok wrong-rsp=no pass=yes
FORGEFRAME: m2c table-full max-processes=8 spawned=8 occupied=8 refused=yes reason=table-full free-frames-before=51120 free-frames-after-refusal=51120 frames-unchanged=yes heap-in-use-before=0 heap-in-use-after-refusal=0 heap-unchanged=yes pass=yes
FORGEFRAME: m2c orphan parent-pid=26 parent-status=3 parent-reaped=orphan child-pid=27 child-status=5 child-reaped=orphan zombies-left=0 live-left=0 pass=yes
FORGEFRAME: m2c yield-proof yield-a-pid=28 yield-b-pid=29 a-status=0 b-status=0 a-yields=4 b-yields=4 a-slices=5 b-slices=5 round=4 pass=yes
FORGEFRAME: m2c wait complete parent=30 child=31 status=0x7 result=0x7 ptr=0x00000000007fffc8 path=immediate copy=ok
FORGEFRAME: m2c wait-immediate parent-pid=30 parent-status=0 child-pid=31 child-status=7 child-reaped=wait parent-wait-blocked=no path=immediate spawn-while-zombie-pid=32 spawn-pid-unique=yes zombies-before-spawn=1 pass=yes
FORGEFRAME: m2c idle-task live=0 zombies=0 table-occupied=0 ticks-before=746 ticks-after=751 delta=5 min-ticks=5 halts=5 instructed=hlt ticks-advanced=yes pass=yes
FORGEFRAME: m2c NO-LEAK free-frames-before=51248 free-frames-after=51248 free-frames-equal=yes frames-allocated-before=45 frames-allocated-after=45 heap-in-use-before=0 heap-in-use-after=0 heap-in-use-equal=yes table-occupied=0 live=0 zombies=0
FORGEFRAME: M2C PASS checks=95/95 processes=31 hello=yes fairness=yes non-yielding=yes fault-containment=yes wait-normal=yes wait-crash=yes wait-nonchild=yes wait-bad-pointer=yes wait-immediate=yes yield=yes fpu-isolation=yes syscall-stack-safety=yes table-full=yes orphan=yes idle-hlt=yes no-leaks=yes max-processes=8 time-slice-ticks=2 total-switches=405
```

512 MiB excerpts:

```text
FORGEFRAME: m2c gate baseline free-frames=116780 heap-in-use-bytes=0 frames-allocated=45 max-processes=8 time-slice-ticks=2 policy=preemptive-round-robin
FORGEFRAME: m2c fairness busy-a-pid=2 busy-b-pid=3 a-slices=74 b-slices=73 slice-diff=1 a-run-ticks=147 b-run-ticks=144 tick-diff=3 a-preemptions=73 b-preemptions=72 a-yields=0 b-yields=0 tolerance-slices=2 tolerance-ticks=6 non-yielding=yes both-progressed=yes fair=yes
FORGEFRAME: m2c fpu-isolation fpu-a-pid=14 fpu-b-pid=15 a-status=0 b-status=0 a-preemptions=10 b-preemptions=9 a-slices=11 b-slices=10 xmm-registers=16 mxcsr-distinct=yes mismatch=0 many-switches=yes pass=yes
FORGEFRAME: m2c syscall-stack-safety a-pid=16 b-pid=17 a-status=0 b-status=0 a-syscalls=8002 b-syscalls=8002 a-preemptions=18 b-preemptions=19 a-slices=19 b-slices=20 depths=8,3 canaries=ok wrong-rsp=no pass=yes
FORGEFRAME: m2c table-full max-processes=8 spawned=8 occupied=8 refused=yes reason=table-full free-frames-before=116652 free-frames-after-refusal=116652 frames-unchanged=yes heap-in-use-before=0 heap-in-use-after-refusal=0 heap-unchanged=yes pass=yes
FORGEFRAME: m2c orphan parent-pid=26 parent-status=3 parent-reaped=orphan child-pid=27 child-status=5 child-reaped=orphan zombies-left=0 live-left=0 pass=yes
FORGEFRAME: m2c yield-proof yield-a-pid=28 yield-b-pid=29 a-status=0 b-status=0 a-yields=4 b-yields=4 a-slices=5 b-slices=5 round=4 pass=yes
FORGEFRAME: m2c wait-immediate parent-pid=30 parent-status=0 child-pid=31 child-status=7 child-reaped=wait parent-wait-blocked=no path=immediate spawn-while-zombie-pid=32 spawn-pid-unique=yes zombies-before-spawn=1 pass=yes
FORGEFRAME: m2c idle-task live=0 zombies=0 table-occupied=0 ticks-before=744 ticks-after=749 delta=5 min-ticks=5 halts=5 instructed=hlt ticks-advanced=yes pass=yes
FORGEFRAME: m2c NO-LEAK free-frames-before=116780 free-frames-after=116780 free-frames-equal=yes frames-allocated-before=45 frames-allocated-after=45 heap-in-use-before=0 heap-in-use-after=0 heap-in-use-equal=yes table-occupied=0 live=0 zombies=0
FORGEFRAME: M2C PASS checks=95/95 processes=31 hello=yes fairness=yes non-yielding=yes fault-containment=yes wait-normal=yes wait-crash=yes wait-nonchild=yes wait-bad-pointer=yes wait-immediate=yes yield=yes fpu-isolation=yes syscall-stack-safety=yes table-full=yes orphan=yes idle-hlt=yes no-leaks=yes max-processes=8 time-slice-ticks=2 total-switches=405
```

### Fairness figures

Fairness was later hardened after one M2C 512 MiB run failed under host load
with slices 85/81 (diff 4) and ticks 168/160 (diff 8). Under QEMU TCG the
APIC timer follows host time while the guest instruction rate changes with
host load, so the old fixed tolerances (2 slices / 6 ticks) were too tight.
The gate now uses a proportional tolerance: slice and run-tick differences
must be at most **10%** of the longer run, with floors of **4 slices** and
**8 ticks** (`FAIRNESS_PERCENT=10`, `FAIRNESS_SLICE_FLOOR=4`,
`FAIRNESS_TICK_FLOOR=8`). Both busy processes are identical non-yielding
workloads (`yields=0`) and both make progress (two completion markers in the
serial log). The fairness line now reports `tolerance-slices`,
`tolerance-ticks` and `tolerance-percent=10`; the host checks the formula and
the bounds.

Ten consecutive 512 MiB runs all passed: slices 68-71 per process, slice diff
0-2 (limit 6-7), run ticks 134-140, tick diff 0-3 (limit 13-14). A
negative-control wave (`fairness-negative-control`) runs the same busy pair
with a deliberately unfair scheduler mode (4-tick slices for `unfair-a` and
1-tick slices for `unfair-b`). In all ten runs the fairness predicate rejected
it: slices 34-35 vs 136-140, diff 102-106 > limit 13-14, `fair=no
rejected=yes`, and the gate reported `M2C PASS checks=101/101 processes=33`.

Original M2C excerpts below use the older fixed-tolerance log format; the
measured slice and tick figures are unchanged by the tolerance formula.

| RAM | busy-a slices / ticks / preemptions | busy-b slices / ticks / preemptions | slice diff | tick diff | result |
| --- | --- | --- | --- | --- | --- |
| 256 MiB | 73 / 145 / 72 | 73 / 145 / 72 | 0 | 0 | PASS |
| 512 MiB | 74 / 147 / 73 | 73 / 144 / 72 | 1 | 3 | PASS |

Other measured gate figures (final full-suite run):

| check | 256 MiB | 512 MiB |
| --- | --- | --- |
| FPU XMM0..15 + MXCSR preemptions (A/B), mismatch | 10/9, 0 | 10/9, 0 |
| Stack writers syscalls (A/B), preemptions (A/B) | 8002/8002, 19/18 | 8002/8002, 18/19 |
| Table full free frames before/after refusal | 51120/51120 | 116652/116652 |
| Idle ticks delta / hlt count | 5 / 5 | 5 / 5 |
| Total context switches | 405 | 405 |

### Frame and heap counts

| RAM | free frames before first process | free frames after every wave/reap | allocated before/after | heap in-use before/after | frames total |
| --- | --- | --- | --- | --- | --- |
| 256 MiB | 51248 | 51248 | 45 / 45 | 0 / 0 | 56446 |
| 512 MiB | 116780 | 116780 | 45 / 45 | 0 / 0 | 121982 |

Every teardown logged `failed=0`; every reap logged `outside-interrupt=yes`
with `failed=0`. Hello (pid 1) uses 4 user frames, 4 kernel-stack frames and 8
page-table frames. Every `m2c.elf` process (pids 2..32) uses 3 ELF pages + 1
stack page = 4 user frames, 4 kernel-stack frames and 8 page-table frames,
freeing 16 frames total (hello 16 + 31 x 16 = 512 frame frees across the gate),
returning exactly to the pre-process baseline after every wave and at the end.
All twelve waves reported `free-equal=yes`, `heap-equal=yes`, `live=0`,
`zombies=0`, `table-occupied=0`, `pass=yes`.

### Gate results

| gate | status | evidence |
| --- | --- | --- |
| Gate 1: M2B entry-reason split, fixture table and zeroing doc | PASS | `entry-outside-segments` / `entry-not-executable` separate codes; `docs/milestone-2b.md` states allocation zeroes, teardown frees only; 33 fixtures pass |
| Gate 1: `scripts/test.sh` before M2B commit, 0 warnings | PASS | `build/logs/m2b-commit-test.log` |
| Gate 1: local M2B commit | PASS | `89142965140b0d725d6161a03b5968e3599ae4b0` `feat(kernel): add M2B static ELF64 loader`; nothing pushed |
| M2C build with 0 warnings | PASS | `./scripts/build.sh --m2c-gate`, `build/logs/m2c-build.log` |
| Fairness and non-yielding progress | PASS | 256 MiB diff 0 slices / 0 ticks; 512 MiB diff 1 slice / 3 ticks; both yields=0; both completion markers |
| Fault containment | PASS | survivor status 0, killed=no; crasher ring-3 divide-error killed, crash status `0x4000000000000007`; kernel alive |
| wait normal | PASS | parent-bound child status 7, blocked path copy=ok, child reaped=wait, parent status 0 |
| wait crash | PASS | child status `0x4000000000000007`, parent status 0, blocked path copy=ok, child reaped=wait |
| wait non-child | PASS | `reason=not-child ret=-3 immediate=yes`, waiter-blocked=no, waiter/target status 0 |
| wait bad pointer | PASS | `reason=unmapped-range ret=-2 immediate=yes`; child later orphan-reaped, parent status 0 |
| wait immediate zombie | PASS | child status 7 copied out with `path=immediate`, parent not blocked, child reaped=wait; spawn during zombie got distinct pid 32 |
| explicit yield | PASS | both yield processes returned 0, `yields=4`, `slices=5`, round=4, both exited 0 |
| FPU/SSE isolation | PASS | 16 XMM registers and distinct MXCSR preserved across 10/9 (256) and 10/9 (512) preemptions, mismatch=0 |
| Syscall stack safety | PASS | 8002 write calls each, 19/18 and 18/19 preemptions, depths 8/3, canaries ok, wrong-rsp=no |
| Table full | PASS | 8 spawned, occupied=8, 9th refused `reason=table-full`, frames/heap unchanged |
| Orphan reaping | PASS | parent status 3, child status 5, both reaped=orphan, zombies-left=0, live-left=0 |
| Idle hlt | PASS | live=0 zombies=0, 5 ticks advanced across 5 hlt executions at both sizes |
| No frame/heap leaks | PASS | 256 MiB 51248->51248, 512 MiB 116780->116780; heap 0->0; allocated 45->45 |
| M2C gate at 256 MiB | PASS | `M2C PASS checks=95/95 processes=31`, QEMU exit 59, `build/logs/m2c-gate-256M.log`, assertions in `build/logs/m2c-final-test.log` |
| M2C gate at 512 MiB | PASS | `M2C PASS checks=95/95 processes=31`, QEMU exit 59, `build/logs/m2c-gate-512M.log`, assertions in `build/logs/m2c-final-test.log` |
| Host target no-SSE check | PASS | `rustc --print cfg --target x86_64-unknown-none`: only `fxsr`; disassembly check 0 SSE data instructions, 4 FXSAVE/FXRSTOR |
| M0, M1A, M1B, M1C, M1D, M1E, M1F, M1G gates | PASS | full `scripts/test.sh` exited 0, log `build/logs/m2c-final-test.log` |
| M2A gate and negative controls | PASS | full `scripts/test.sh` exited 0, 256/512 MiB and both negative controls |
| M2B gate and host negative controls | PASS | full `scripts/test.sh` exited 0, 256/512 MiB and both host-checker controls |
| x2APIC `-cpu max` gate | PASS | full `scripts/test.sh` exited 0, log `build/logs/m2c-final-test.log` |
| Full suite zero warnings | PASS | `grep -c 'warning:' build/logs/m2c-final-test.log` = 0; TEST_EXIT=0 |
| Commit M2C | PASS | committed locally as `57891c7`; nothing pushed |
| Push | NOT RUN | not performed |

## Is M2 complete?

Yes. M2A (first isolated user process, committed `8a53b36`), M2B (static ELF64
loader, committed locally `8914296`) and M2C (preemptive round-robin scheduler,
multiple live processes, `yield`, `wait`, FPU isolation, lifecycle/reaping and
idle hlt, verified at 256 and 512 MiB) are implemented and verified. The
remaining syscall surface planned for later milestones (`read`, anonymous
mapping) is not part of the three M2 gates and remains out of scope for M2C.

## Recommended first M3 slice

**M3A: RAM-backed read-only filesystem with `open`, `read` and `close`.** Keep
the M2B ELF loader as the only creation path and embed a small read-only file
image (manifest + bytes) in the kernel; add a validated user buffer copy-out
for `read` and a user test program that lists/reads several files, checks
unmapped/invalid file descriptor errors, and proves no frame or heap leaks.
This gives the shell and future program loader a real file interface without
adding a keyboard driver, writable disk, shell or new process-creation path
yet. Follow it with a keyboard/serial input and shell slice, then loading user
ELFs from the filesystem once `exec`/argument pages are designed.
