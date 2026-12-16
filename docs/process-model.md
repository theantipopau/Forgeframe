# Process and syscall plan

M2A is implemented and verified (uncommitted): one isolated ring-3 process at a
time, per-process page tables, a guarded user stack and process kernel stack,
the `exit` and `write` syscalls, SMEP/SMAP, and ring-3 fault containment.
Details and evidence are in `docs/milestone-2a.md`. The remaining M2 items
(ELF loader, the rest of the syscall surface, scheduler, and process lifecycle)
are still a plan, not implemented code. The plan exists so later M2 work keeps
the same boundaries.

## Address spaces

- One 4-level page table per process, owned by the kernel.
- The kernel is mapped in the higher half and shared by every address space;
  user mappings live in the lower half only.
- User pages are never writable and executable at the same time.
- A guard page sits below each user stack so overflow faults instead of
  corrupting adjacent memory.
- `SMEP` is enabled in M2A before the first process; `SMAP` is enabled when the
  CPU supports it. The kernel never dereferences a user pointer directly: it
  validates every pointer by walking the user map and copies through bounded
  kernel buffers with explicit copy-in/copy-out helpers (`STAC`/`CLAC`).

## Process lifecycle

1. `create`: load a static ELF from the RAM filesystem (M3) into a fresh address
   space, map stack and argument page, and mark runnable.
2. `run`: the scheduler switches CR3 and the kernel stack.
3. `block`: waiting for input, a timer, or a child.
4. `exit`: the process closes its address space; the exit status is kept for the
   parent.
5. `reap`: the parent collects the status; an orphan is reaped by the shell.

M2 uses one thread per process. Kernel threads are not exposed. This is a
deliberate limit, recorded so it is not mistaken for an oversight.

## Syscall ABI (first version)

- x86_64 `syscall`/`sysret`, with the kernel swapping to a per-process kernel
  stack from the TSS.
- Number in `rax`, arguments in `rdi`, `rsi`, `rdx`, `r10`, `r8`, `r9`.
- Return value in `rax`: non-negative result, or a negative error code from a
  small fixed set (`-1` invalid argument, `-2` bad pointer, `-3` not permitted,
  `-4` would block).
- No user pointer is dereferenced before validation. Copy-in and copy-out happen
  through kernel buffers.

Initial surface, deliberately small:

| Number | Call | Purpose |
| --- | --- | --- |
| 0 | `exit(status)` | Terminate the calling process |
| 1 | `write(fd, buf, len)` | Write to stdout or a handle |
| 2 | `read(fd, buf, len)` | Read from stdin or a handle |
| 3 | `yield()` | Give up the CPU |
| 4 | `wait(pid, status)` | Reap a child |
| 5 | `map(size, prot)` | Anonymous private mapping |

Anything else waits until a real user needs it. The shell, the file manager, and
the compositor use this same surface; none of them gets a privileged shortcut.

## Isolation proof

M2 is complete only when a user program can be made to fail in each of these
ways and only that process dies, with a reason printed:

1. write to an unmapped address,
2. jump to a kernel address,
3. divide by zero,
4. exhaust its own stack into the guard page.

The kernel prints the fault kind, the address, and the process id, then reaps
the process and keeps running.

## What M0 and M1 must preserve

- Kernel code and data stay in the higher half so user space can occupy the
  lower half. Kernel stacks, the kernel heap, and kernel MMIO are in the higher
  half too: the 64 KiB kernel stack is at `0xffffffff90000000` with a guard
  page below it, the local APIC page is at `0xffffffffa0000000`, not identity
  mapped (M1F), and the 16 MiB kernel heap window is
  `0xffffffffb0000000..0xffffffffb1000000` with an unmapped guard page at
  `0xffffffffaffff000..0xffffffffb0000000` (M1G). The heap is kernel-only; user
  allocation is out of scope for M1G. No kernel mapping may return to the lower
  half.
- Syscall entry must be able to run without relying on the user stack.
- The exception path reports a fault and halts (M1A, done). M2A adds the
  ring-3 recovery path: a fault whose saved CS is ring 3 kills only that
  process, tears down its address space, and returns to the kernel. A ring-0
  fault still halts with the existing report.
