# Forgeframe OS

**Familiar on the surface. Built differently underneath.**

![ForgeFrame OS banner](imgs/hero_banner_ondark.png)

Forgeframe is an independent desktop operating system. It boots its own kernel
and will run its own user processes, services, and desktop shell. It is not a
Linux distribution, not a Windows shell replacement, and not a mock-up.

The product charter and resource targets (all unverified) are in
[`docs/charter.md`](docs/charter.md).

## Milestones 0 through 2C

This tree builds a UEFI-bootable disk image that contains Limine and a
freestanding x86_64 kernel written in this repository. On boot, the kernel:

- takes control from the firmware and initialises COM1 as its own serial driver
  (with a loopback self-test),
- confirms that the bootloader honoured the requested Limine protocol base
  revision,
- installs its own GDT, TSS, and IDT, with a dedicated 16 KiB IST stack for the
  double fault and a separate 16 KiB IST stack for NMI (vector 2), each with
  its own unmapped guard page, and verifies the tables by reading them back,
- reports the bootloader memory map: 34 entries and 202 MiB usable in the
  recorded 1A run (the entry count moves with the image size), labelled as
  bootloader data and reported before the frame allocator is built,
- builds a 4 KiB physical frame allocator from `USABLE` ranges only, reserves
  frame 0 and all memory below 1 MiB, places its bitmaps above 1 MiB, and
  checks the kernel image, tables, stacks, page tables and framebuffer frame by
  frame before it is published,
- builds its own page tables from those frames, maps the kernel by section with
  `NX` permissions, maps the direct map without the kernel image, maps the
  512 KiB boot stack and the framebuffer, leaves an unmapped guard page below
  each IST stack, claims its page-table frames as kernel-owned, enables
  `CR0.WP`, and switches `CR3` after every mapping is verified,
- allocates a 64 KiB kernel stack from those frames and maps it RW NX in the
  higher half at `0xffffffff90000000`, with an unmapped guard page directly
  below it, and proves both through the page-table walker,
- maps the local APIC page in the higher-half MMIO window at
  `0xffffffffa0000000` (physical base from `IA32_APIC_BASE`, here `0xfee00000`)
  with PCD+PWT and NX, proves the lower-half identity mapping is gone, keeps the
  APIC globally enabled, enables it in software through the spurious-interrupt
  vector register, and calibrates its timer against PIT channel 2 (measured
  count `631712` per 10 ms window here),
- moves RSP from the Limine boot stack to the kernel stack through a trampoline
  that never returns to code still using the boot stack, before any timer or
  interrupt is enabled, and logs the old and new RSP,
- verifies and publishes the kernel heap: a fixed 16 MiB higher-half window at
  `0xffffffffb0000000..0xffffffffb1000000` with an unmapped guard page directly
  below it (`0xffffffffaffff000..0xffffffffb0000000`), pages mapped RW NX on
  demand from M1B frames and claimed as kernel-owned, in-tree size classes from
  16 bytes to 2 KiB and whole pages for larger allocations, alignment up to
  4096, clean refusal above 4096, refused allocation from interrupt context,
  test-only poisoned freed memory, and a hard 16 MiB cap (normal boot reports
  `heap-mapped-bytes=0 heap-in-use-bytes=0` at `BOOT COMPLETE`),
- remaps the 8259 PICs to vectors 32..47 and masks every line, then runs a
  periodic tick on vector 64 and sends EOI to the APIC; the handler only
  increments an atomic and writes the EOI register,
- draws an original Forgeframe boot screen into the bootloader framebuffer,
  honouring the reported pitch and channel masks,
- enables SMEP (and SMAP when the CPU supports it), programs
  `IA32_STAR`/`LSTAR`/`FMASK` and `EFER.SCE` with read-back, builds a fresh
  process page table that shares the supervisor kernel higher half and maps
  only the ELF `PT_LOAD` pages (R, R+X or R+W) plus one RW NX user stack page
  at `0x7ff000` with an unmapped guard page below it and a guarded process
  kernel stack in PML4 slot 510, then enters ring 3 through `iretq`,
- validates embedded static, non-PIE ELF64 `ET_EXEC` x86_64 user programs as
  untrusted input before allocating a frame or page table: ELF64 header
  identity and sizes, program-header table bounds and checked arithmetic,
  `PT_LOAD` file range, user-half and overflow checks, `p_filesz <= p_memsz`,
  alignment, page overlap, W^X, no `PT_INTERP`/`PT_DYNAMIC`, executable entry,
  and documented limits (32 program headers, 8 `PT_LOAD` segments, 64 mapped
  pages / 256 KiB), each refusal with a stable reason code,
- maps each `PT_LOAD` page as R, R+X or R+W through the process page-table
  builder, zeroes every user, page-table, user-stack and kernel-stack frame
  before mapping, copies `p_filesz` bytes, and leaves the rest of `p_memsz`
  and any partial page zero; teardown frees frames without zeroing them again,
- loads and runs the embedded static ELF64 `hello.elf` in ring 3: the program
  calls `write(1, ...)` through `SYSCALL` with the entry stub switching to the
  process kernel stack, prints `FORGEFRAME: m2a user hello`, calls `exit(0)`,
  and the kernel logs the exit status, tears down all 16 process frames
  (4 user, 4 kernel stack, 8 page-table), and continues boot,
- runs the M2A gate image before `BOOT COMPLETE` with every case loaded from
  the embedded ELF: four isolation cases (unmapped write, jump to a kernel
  address, divide by zero, user stack guard overflow) each kill only their
  process with a logged reason, bad write pointers and an unknown syscall
  return errors without a kernel fault, a forced non-canonical RCX is refused
  before `SYSRET`, a ring-3 busy loop advances timer ticks and exits 0, and
  free frames plus heap in-use bytes return to the pre-process baseline,
- runs the M2B gate image before `BOOT COMPLETE`: 33 malformed ELFs are refused
  with their expected reason codes while frames and heap stay unchanged; all
  M2A cases pass from ELF; a `.text`/`.rodata`/`.data`/`.bss` program checks
  its data, zero BSS and whole zero stack; a `.rodata` write and a jump into
  `.data` each kill only that process; a marker fill process is followed by a
  scan process that finds zero markers in the same reused physical frames;
  and an independent host ELF parser checks the kernel's logged segment
  addresses, sizes and permissions,
- runs the M2C gate image before `BOOT COMPLETE`: a single-core preemptive
  round-robin scheduler with a bounded eight-entry process table, two-tick
  slices on the APIC timer, per-process guarded kernel stacks, saved register
  frames and FXSAVE/FXRSTOR FPU/SSE state (clean new-process state; kernel
  target has `fxsr` and no SSE), per-process syscall user RSP through GS and
  `swapgs`, and CR3/kernel-stack/TSS.rsp0 switched together; `yield` and
  `wait(pid, status_ptr)` with validated copy-out and documented errors;
  zombie status kept until `wait`, kernel reaping of orphans, and all frame,
  page-table and kernel-stack frees outside interrupt context; the gate proves
  fair progress for two non-yielding busy processes, fault containment, wait
  normal/crash/non-child/bad-pointer, XMM0..15 + MXCSR isolation across many
  preemptions, 8002 write syscalls from two deep-stack writers with intact
  canaries, table-full refusal with no leak, orphan reaping, idle `hlt` with
  ticks advancing, and no frame/heap leaks,
- prints `FORGEFRAME: BOOT COMPLETE` and sleeps in `hlt` until the next timer
  tick.

A ring-3 fault now prints its kind, vector, error code, RIP, address and
source, reason, CS, and process id, kills only that process, frees its address
space, kernel stack, and page-table frames, and returns to the kernel so boot
continues. A ring-0 page fault, general protection fault, or double fault still
prints the vector, error code, faulting RIP, handler stack, and (for #PF) CR2 to
COM1, then stops the CPU; that diagnostic stop is unchanged. A headless test
boots each ring-0 fault in its own image and asserts those values. An
allocation that reaches the cap or runs out of memory returns null, prints a
heap-specific `heap out of memory: allocation size=... returned null ...`
report, and raises a clear panic over serial (`FORGEFRAME: PANIC`, `memory
allocation of N bytes failed`) instead of corrupting memory or silently
resetting.

A headless smoke test boots the image through OVMF, captures the serial log,
enforces a timeout, and requires the kernel markers plus a deliberate kernel
exit. Its negative control is part of the test run: the same boot with one
impossible marker must fail.

Status and evidence: [`docs/milestone-0.md`](docs/milestone-0.md),
[`docs/milestone-1a.md`](docs/milestone-1a.md),
[`docs/milestone-1b.md`](docs/milestone-1b.md),
[`docs/milestone-1c.md`](docs/milestone-1c.md),
[`docs/milestone-1d.md`](docs/milestone-1d.md),
[`docs/milestone-1e.md`](docs/milestone-1e.md),
[`docs/milestone-1f.md`](docs/milestone-1f.md),
[`docs/milestone-1g.md`](docs/milestone-1g.md),
[`docs/milestone-2a.md`](docs/milestone-2a.md),
[`docs/milestone-2b.md`](docs/milestone-2b.md), and
[`docs/milestone-2c.md`](docs/milestone-2c.md).

## Prerequisites

The scripts are written for a Windows 10/11 x86_64 host with Git Bash.

- Git Bash (provides `bash`, `curl`, `unzip`, `sha256sum`).
- Python 3.10 or newer (`python` on `PATH`). No Python packages are needed.
- 7-Zip (`C:\Program Files\7-Zip\7z.exe`, or set `SEVENZIP`). Used only to
  unpack the QEMU installer and the OVMF archive.
- rustup. `kernel/rust-toolchain.toml` pins Rust 1.100.0 with the
  `x86_64-unknown-none` target, so the first build downloads it if needed.
- About 1.5 GB of free disk for `tools/`, and a network connection for the first
  `fetch-deps.sh` run.

No administrator rights are needed. Nothing is installed system-wide: the pinned
QEMU build is extracted into `tools/qemu/`, Limine and OVMF into `tools/`. All of
`tools/`, `build/`, and `kernel/target/` are gitignored.

## Commands

```bash
# 1. Fetch the pinned tools (Limine 12.11.3, OVMF edk2-stable202611-r1, QEMU 10.2.0)
scripts/fetch-deps.sh

# 2. Build the kernel and the bootable image -> build/forgeframe.img
scripts/build.sh

# 3. Boot it in QEMU (a window; serial also goes to the terminal)
scripts/run.sh

# 3b. Same, without a window
scripts/run.sh --headless

# 4. Acceptance test: M0 smoke test and negative control, then one real #PF,
#    #GP, #DF, and #UD image with per-vector assertions, then the M1B frame
#    allocator gate at 256 MiB and 512 MiB, then the M1D timer gate at both
#    sizes and its IRQ0-masked negative control
scripts/test.sh

# 4b. Build and boot a single exception test image (pf, gp, df, or rsp)
scripts/build.sh --exception pf
python scripts/exception_test.py --kind pf --image build/forgeframe-test-pf.img \
    --log build/logs/exception-pf.log

# 4c. Frame allocator gate only, at one RAM size
scripts/build.sh --frame
python scripts/frame_test.py --image build/forgeframe-test-frame.img \
    --log build/logs/frames-256M.log --memory 256M

# 4d. Timer gate only, and its negative control
scripts/build.sh --timer
python scripts/timer_test.py --image build/forgeframe-test-timer.img \
    --log build/logs/timer-256M.log --memory 256M
scripts/build.sh --timer-masked
python scripts/timer_test.py --image build/forgeframe-test-timer-masked.img \
    --log build/logs/timer-masked.log --timeout 30 --expect-timeout

# 4e. APIC timer gate only, and its negative control
scripts/build.sh --apic-timer
python scripts/apic_timer_test.py --image build/forgeframe-test-apic-timer.img \
    --log build/logs/apic-timer-256M.log --memory 256M
scripts/build.sh --apic-masked
python scripts/apic_timer_test.py --image build/forgeframe-test-apic-masked.img \
    --log build/logs/apic-timer-masked.log --timeout 30 --expect-timeout

# 4f. M1F stack gates: overflow must be labelled, deep legal load must pass
scripts/build.sh --stack-overflow
python scripts/stack_test.py --kind overflow \
    --image build/forgeframe-test-stack-overflow.img \
    --log build/logs/m1f-overflow.log
scripts/build.sh --stack-load
python scripts/stack_test.py --kind load \
    --image build/forgeframe-test-stack-load.img \
    --log build/logs/m1f-load-256M.log --memory 256M

# 4g. M1G heap gate and its negative controls
scripts/build.sh --heap
python scripts/heap_test.py --kind functional \
    --image build/forgeframe-test-heap.img \
    --log build/logs/heap-256M.log --memory 256M
scripts/build.sh --heap-irq-alloc
python scripts/heap_test.py --kind irq-alloc \
    --image build/forgeframe-test-heap-irq-alloc.img \
    --log build/logs/heap-irq-alloc.log --timeout 45
scripts/build.sh --heap-uaf
python scripts/heap_test.py --kind uaf \
    --image build/forgeframe-test-heap-uaf.img \
    --log build/logs/heap-uaf.log --timeout 45
scripts/build.sh --heap-oom-panic
python scripts/heap_test.py --kind oom-panic \
    --image build/forgeframe-test-heap-oom-panic.img \
    --log build/logs/heap-oom-panic.log --timeout 45

# 4h. M2A isolated user-process gate and its negative controls
scripts/build.sh --m2a-gate
python scripts/m2a_test.py --kind gate \
    --image build/forgeframe-test-m2a-gate.img \
    --log build/logs/m2a-gate-256M.log --memory 256M --timeout 120
scripts/build.sh --m2a-neg-user-bit
python scripts/m2a_test.py --kind neg-user-bit \
    --image build/forgeframe-test-m2a-neg-user-bit.img \
    --log build/logs/m2a-neg-user-bit-256M.log --memory 256M --timeout 45
scripts/build.sh --m2a-neg-kernel-user-bit
python scripts/m2a_test.py --kind neg-kernel-user-bit \
    --image build/forgeframe-test-m2a-neg-kernel-user-bit.img \
    --log build/logs/m2a-neg-kernel-user-bit-256M.log --memory 256M --timeout 45

# 4i. M2B static ELF64 loader gate at one RAM size, then host ELF check
scripts/build.sh --m2b-gate
python scripts/m2b_test.py --kind gate \
    --image build/forgeframe-test-m2b-gate.img \
    --log build/logs/m2b-gate-256M.log --memory 256M --timeout 120
python scripts/elf_check.py --log build/logs/m2b-gate-256M.log \
    --elf hello.elf=build/user/hello.elf --elf user.elf=build/user/user.elf

# 4j. M2C preemptive scheduler and multi-process gate
scripts/build.sh --m2c-gate
python scripts/m2c_test.py \
    --image build/forgeframe-test-m2c-gate.img \
    --log build/logs/m2c-gate-256M.log --memory 256M --timeout 120

# 5. Capture the boot screen as PNG (QEMU screendump, no display needed)
python scripts/screenshot.py --image build/forgeframe.img --png build/boot-screen.png
```

`scripts/build.sh` prints the image size and the three files it contains.
`scripts/test.sh` writes `build/logs/smoke.log`, `build/logs/negative-control.log`,
and builds `build/forgeframe-test.img` (same sources, kernel compiled with the
test-only `qemu-test-exit` feature).

Optional local speed-up: `ACCEL=whpx scripts/run.sh` (or
`python scripts/smoke_test.py --accel whpx ...`). The recorded results use the
portable TCG baseline. The test and run VM request `-cpu qemu64,+smep,+smap`
because the plain `qemu64` model hides SMEP/SMAP and M2A fails closed without
SMEP; the x2APIC gate still passes `-cpu max` explicitly.

## What the test enforces

A pass requires all of:

1. every expected marker present in the serial log,
2. no `FORGEFRAME: PANIC` and no `FORGEFRAME: FATAL` line,
3. QEMU exiting by itself with status 33, which only happens because the kernel
   wrote to the test-only `isa-debug-exit` port,
4. all of the above within the timeout. A VM still running at the timeout fails.

Then `scripts/test.sh` runs the same image again with one extra marker that can
never appear and requires the harness to fail, while checking that the same log
shows a real boot to `BOOT COMPLETE`. That is the negative control for the
marker check itself.

Finally it builds one image per exception test. Each image boots normally, then
faults on purpose. `scripts/exception_test.py` asserts the vector, the error
code, the faulting RIP, the handler stack region, and, for #PF, that CR2 equals
the address the kernel verified unmapped. The `rsp` image faults with a known,
deliberately unaligned RSP and requires the handler's value to equal the one the
fault site recorded immediately before the fault. A fault with the wrong vector
or an unexpected exit status fails the run.

Then it builds the M1B frame image and boots it at 256 MiB and 512 MiB.
`scripts/frame_test.py` re-reads the raw memory map from the serial log and
recomputes the eligible frame count itself, intersects it with the kernel's
reserved ranges, and compares every number with the kernel's report. It also
requires 32 aligned unique allocations, an HHDM write that the page-table walk
verified first, reserved frames refused by `free`, invalid frees with no state
change, an exact count recovery, an unchanged `CR3`, and a bounded 64-frame
fixture. An off-by-one count or an available protected frame fails the gate.

Last it boots the M1D timer image at both sizes. `scripts/timer_test.py`
requires the PIC remap, the IRQ0-only mask, the PIT divisor, the APIC hand-off
and `IF=1` before `INTERRUPT READY`, then the wait line and a pass line whose
delta is at least the requested 100 ticks, whose samples never went backwards,
and whose `hlt` calls actually returned. It reports an approximate achieved
rate from the host wall clock and says it is approximate. A second image runs
the same wait with IRQ0 masked and must fail by timeout, not pass.

Then it boots the M1E APIC timer image at both sizes. `scripts/apic_timer_test.py`
requires the APIC IDT gates, the software enable through SVR, the higher-half
PCD+PWT+NX page mapping with the identity mapping absent, the PIT calibration,
a periodic vector above 32, and `IF=1` before `INTERRUPT READY`; it then
requires the wait and pass lines, a delta of at least 100 ticks, monotonic
samples, at least one `hlt` return, both 8259 masks at `0xff`, and no stray PIC
vector. A second image runs with the APIC timer LVT masked and must fail by
timeout. The measured count, the reload and the achieved rate are reported as
approximate under TCG.

Then it boots the two M1F images. `scripts/stack_test.py --kind overflow`
requires the recursive stack overflow to arrive as #DF on IST1, labelled
`"kernel stack overflow"` only when CR2 is inside the guard page **and** the
saved RSP is inside `guard-base .. stack-base + 64 bytes`, with both conditions
reported separately, the fault address (CR2) inside the guard, and exit status
35. The M1A #DF image runs in the same suite and must keep
`kernel-stack-overflow=no`. `--kind load` requires the deep legal stack use to
span 5 APIC ticks with at least 16 KiB of headroom above the guard, no fault,
and exit status 51, at 256 MiB and 512 MiB. The normal boot must show the switch
from the Limine boot stack to the kernel stack, and the APIC walk must show the
higher-half page with PCD+PWT+NX and `identity-mapped=no`.

Then it boots the M1G heap image at 256 MiB and 512 MiB. `scripts/heap_test.py`
requires the walked-absent guard page, the 16 MiB window and cap, on-demand
mapped bytes, `Box`/`Vec` growth/`String`/`format!`, 8 cycles of 64 blocks in
every size class from 16 to 2048 bytes, whole-page allocations mapped RW NX,
all alignments 1..4096, clean refusal at 8192 with unchanged state, a layout
above 16 MiB refused with a heap out-of-memory report, in-use returning to its
starting zero, exhaustion to the cap with a clean null, and allocation working
again after everything is freed. Three negative controls must stop clearly
before timeout: an allocation from the timer handler refused with
`reason=interrupt-context`, a deliberate use-after-free caught by the poison
check (`reason=poison-corrupted`), and `Box::new` at the cap printing a
heap-specific out-of-memory report and clear `PANIC` (`memory allocation of N
bytes failed`).

Then it boots the M2A user-process image at 256 MiB and 512 MiB with every
case loaded from the embedded ELF. `scripts/m2a_test.py` requires SMEP and SMAP
enabled with explicit copy helpers, the documented `STAR`/`LSTAR`/`FMASK`
read-back, hello's serial write and status 0 before `BOOT COMPLETE`, four
isolation processes killed with the right fault kind, address, and reason while
the kernel continues, rejected bad write pointers and an unknown syscall with
no kernel fault, a forced non-canonical RCX refused before `SYSRET` without a
ring-0 fault, a ring-3 busy loop with ticks advancing and exit 0, all eight
processes tearing down with `failed=0`, free frames and heap in-use bytes equal
to the pre-process baseline, and no ring-0 `EXCEPTION!`, `PANIC`, or `FATAL`
line. Two negative controls at both sizes break the address-space invariants on
purpose (a user page without the user bit, and a kernel page with the user
bit); each must print a clear `FATAL` line before the timeout and must not
print `M2A PASS`.

It also boots the M2B static ELF64 loader image and the M2C scheduler image at
256 MiB and 512 MiB.
`scripts/m2b_test.py` requires the embedded ELF files and malformed pack to be
parsed independently by `scripts/elf_check.py`, every load and segment log to
match the parsed ELF entry, file size, page count, extent, sizes, flags and
permissions, all 33 malformed fixtures to be refused with their expected stable
reason codes while free frames and heap in-use bytes stay unchanged, hello and
all M2A cases from ELF, the `.text`/`.rodata`/`.data`/`.bss` data/BSS/whole-stack
zero check, `.rodata` write and `.data` jump faults that kill only their
process, the marker fill/scan zeroing pair proving zero matches in the same
reused physical frames, all 13 processes
tearing down with `failed=0`, and free frames and heap in-use bytes returning to
the pre-process baseline. Two host-check negative controls mutate a real gate
log (a wrong segment permission, then a wrong segment page address) and require
`scripts/elf_check.py` to fail. The flat-binary script and path are removed;
no flat path remains in the kernel or build scripts.

Every run also records a resource baseline in `build/logs/resources.txt`: the
kernel ELF (test build) and test image sizes in bytes, the bytes of the files
on the ESP, the size of a separate stripped release kernel ELF (no test
features), the frames allocated at `BOOT COMPLETE` from the M1B allocator,
`heap-mapped-bytes` and `heap-in-use-bytes` from the M1G heap, and the
approximate host times of the `kernel entry` and `BOOT COMPLETE` serial markers
under QEMU TCG. The suite records these values and does not gate on them; a
missing input becomes `unknown`.

## Boot flow

1. OVMF reads the MBR, finds the EFI System Partition (type `0xEF`), and loads
   `\EFI\BOOT\BOOTX64.EFI` (Limine) through the UEFI loader.
2. Limine reads `\EFI\BOOT\limine.conf`, loads `\FORGE\KERNEL.ELF`, fills in the
   requested protocol structures, exits boot services, and jumps to `_start`.
3. `_start` enables SSE, aligns the stack, and calls `kernel_main` (Rust).
4. `kernel_main` installs the GDT, TSS, and IDT, reads them back, verifies the
   double-fault and NMI stacks, reports the memory map, builds the physical
   frame allocator and proves its exclusions, builds kernel page tables and
   switches `CR3`, allocates and maps the guarded kernel stack and the
   higher-half APIC page, and then moves RSP to the kernel stack through a
   trampoline that never returns to the Limine stack. The continuation verifies
   the heap guard and window and publishes the M1G kernel heap, starts the local
   APIC timer (or the legacy 8259/PIT path when built with `legacy-pic-timer`),
   enables interrupts, draws the boot screen, enables SMEP/SMAP and the M2A
   syscall MSRs, validates and loads the embedded static ELF64 `hello.elf` into
   ring 3, tears it down, prints `BOOT COMPLETE`, and enters the scheduler idle
   task (`hlt` with interrupts enabled until the next tick) in a normal boot, or
   asks QEMU to exit in a test build. The M2A, M2B and M2C gate images run their
   extra cases before `BOOT COMPLETE`; the M2C image initialises the scheduler
   and drives preemptive multi-process waves.

The image is built by `scripts/mkimage.py`: a raw 33 MiB disk with an MBR and a
FAT16 EFI System Partition. It is written directly because `xorriso` and
`mtools` are not available on the host and no ISO is needed.

## Repository layout

```
README.md
imgs/                   brand assets (banner, marks, wordmark, app icon)
kernel/                 freestanding kernel crate (no_std, Rust alloc on in-tree heap)
  Cargo.toml            one binary; test-only features (test exit, one per M1A,
                        M1C, M1F, M1G, M2A, M2B or M2C test, one for the
                        M1B/M1E gates); at most one test per image
  rust-toolchain.toml   Rust 1.100.0 + x86_64-unknown-none
  linker.ld             higher-half layout, .limine_requests section
  .cargo/config.toml    target flags (static, kernel code model, link script)
  src/main.rs           entry trampoline, boot sequence
  src/limine.rs         Limine protocol structures and accessors
  src/memory.rs         memory map reporting and the frame allocator module
  src/memory/frames.rs  4 KiB physical frame allocator (M1B)
  src/heap.rs           M1G kernel heap: window, guard, classes, pages, poison
  src/framebuffer.rs    boot screen, 5x7 glyph data defined here
  src/serial.rs         16550 COM1 driver and kprint!/kprintln!
  src/panic_handler.rs  panic marker and halt
  src/exception_tests.rs  M1A fault-injection tests (test images only)
  src/frame_tests.rs    M1B fixture and real-map gate (test image only)
  src/m1c_tests.rs      M1C permission and IST guard tests (test images only)
  src/m1d_tests.rs      M1D tick gate and its masked negative control
  src/m1e_tests.rs      M1E APIC tick gate and its masked negative control
  src/m1f_tests.rs      M1F stack overflow and deep legal load tests
  src/m1g_tests.rs      M1G heap gate and negative controls
  src/elf.rs            M2B untrusted static ELF64 validator and PT_LOAD loader
  src/process.rs        M2A/M2B/M2C address space, guarded stacks, ring-3 boundary,
                        syscalls (GS/RSP state, yield, wait), teardown
  src/fpu.rs            M2C FXSAVE/FXRSTOR area and documented clean FPU state
  src/sched.rs          M2C bounded process table, preemptive round robin,
                        context-switch asm, zombie/orphan reaping, idle hlt
  src/m2a_tests.rs      M2A isolation gate and invariant negative controls
  src/m2b_tests.rs      M2B ELF loader gate: malformed suite, ELF cases, zeroing, no-leak
  src/m2c_tests.rs      M2C scheduler/multi-process gate waves and no-leak checks
  src/timer.rs          tick source selection, IRQ dispatch, EOI, sti,
                        scheduler tick hook with trap frame
user/                   static non-PIE ELF64 ET_EXEC programs built at fixed 0x400000
                        (hello.elf, user.elf and m2c.elf, no_std, in-repo)
  src/arch/x86_64/      port I/O, hlt/sti, test exit, GDT/TSS/IDT, fault reports,
                        page-table walk, builder and CR3 switch, guard stack,
                        8259, PIT and the local APIC timer
boot/limine.conf        bootloader configuration
scripts/
  fetch-deps.sh         download and verify pinned tools
  build.sh              cargo build + image build
  test.sh               acceptance test with negative control
  run.sh                launch QEMU (window or --headless)
  smoke_test.py         headless boot harness (markers, timeout, exit status)
  exception_test.py     per-vector assertions on one exception test log
  frame_test.py         allocator gate: recomputes counts from the raw map
  timer_test.py         PIC timer gate: ticks across hlt, and a masked negative control
  apic_timer_test.py    APIC timer gate: calibration, EOI, masks, and the masked control
  stack_test.py         M1F gates: stack overflow report and deep legal stack load
  heap_test.py          M1G heap gate and negative controls
  m2a_test.py           M2A user-process gate and mapping negative controls
  m2b_test.py           M2B static ELF64 loader gate and host-check assertions
  m2b_fixtures.py       generate the 33 malformed ELF fixtures and embedded pack
  m2c_test.py           M2C scheduler gate, serial assertions and no-SSE target check
  elf_check.py          independent host ELF64 parser and segment-log checker
  build-user.sh         build hello.elf, user.elf and m2c.elf, then the malformed fixtures
  x2apic_test.py        x2APIC to disabled transition on an x2APIC CPU model
  mkimage.py            MBR + FAT16 + long-filename image writer
  screenshot.py         QEMU screendump to PNG
  qemu.py               the one definition of the test VM (machine, firmware, disk)
  ovmf.py               OVMF code/vars selection and per-run NVRAM reset
docs/
  architecture-decision-0001.md
  limine-boot-protocol.md
  dependencies.md
  app-strategy.md       Rust std target, winit/softbuffer, curated app suite (plan)
  appsuite_plan.md      longer app-suite and licensing draft (plan)
  process-model.md      process model and M2A/M2B/M2C design; after-M2 plan
  hardware-observability.md  what "better" means for devices and timing (M5, not built)
  milestone-0.md
  milestone-1a.md       exception handling: design, gates, real fault output
  milestone-1b.md       physical frame allocator: design, gates, frame counts
  milestone-1c.md       kernel page tables: mappings, CR3 switch, fault gates
  milestone-1d.md       timer: PIC remap, PIT rate, handler contract, tick gate
  milestone-1e.md       local APIC timer: SVR enable, calibration, tick gate
  milestone-1f.md       guarded kernel stack, NMI IST, higher-half APIC mapping
  milestone-1g.md       kernel heap: window, classes, poison, interrupt rules
  milestone-2a.md       first isolated ring-3 process, syscalls, fault containment
  milestone-2b.md       static ELF64 loader, validation, zeroing, ELF gates
  milestone-2c.md       preemptive scheduler, multiple live processes, yield/wait,
                        FPU/SSE isolation, lifecycle, idle hlt, fairness gates
  roadmap.md
```

## Limitations

- **No hardware support is claimed.** Everything is verified in QEMU with virtual
  devices only. There is no bare-metal boot, no physical device support, and no
  GPU acceleration. The framebuffer is a linear pixel buffer, not a display
  driver.
- **UEFI only.** No BIOS/legacy boot, no Secure Boot support, no ISO image.
- **Physical frames, page tables, and heap.** M1B allocates 4 KiB frames from
  Limine `USABLE` ranges. Frame 0 and the first 1 MiB are reserved for a future
  AP start trampoline, not for general allocation. M1C owns the page tables and
  direct-map layout. M1G provides a fixed 16 MiB guarded kernel heap at
  `0xffffffffb0000000..0xffffffffb1000000` with RW NX pages mapped on demand
  and frames claimed as kernel-owned. Heap pages are never returned to the
  frame allocator and slab pages stay with their size class, so mapped bytes do
  not shrink after first use. There is still no reclaim of bootloader or ACPI
  memory; the HHDM offset and the memory map are still Limine's. There is no
  per-user allocation, per-CPU cache, or SMP support; out-of-memory is a panic
  stop.
- **Single-core scheduler and timer interrupts.** The default build takes the
  tick from the local APIC timer on vector 64; the 8259/PIT path is kept behind
  `legacy-pic-timer`. M2C adds a single-core preemptive round-robin scheduler
  with a documented bounded table of 8 PCBs and a two-tick slice (about 20 ms at
  nominal 100 Hz). Each process has its own page-table root, guarded 16 KiB
  kernel stack, saved trap frame, FXSAVE/FXRSTOR FPU/SSE area and per-process
  GS syscall state; CR3, kernel stack and TSS.rsp0 switch together. `yield`
  gives up the rest of a slice; `wait(pid, status_ptr)` blocks for a child and
  reaps it (with documented `-2`/`-3` errors); exit/fault becomes a zombie whose
  cleanup happens outside interrupt context; orphans are reaped by the kernel.
  The scheduler idle task halts in `hlt` with interrupts enabled when nothing is
  runnable and timer ticks still advance. Normal M2A/M2B gate images still load
  their embedded static ELF64 programs one at a time and M2C gates drive the
  concurrent waves. There is still no SMP, priority scheduling, tickless idle,
  filesystem, persistence, keyboard/input, shell, sleep/timer syscall, signal,
  fork, dynamic linking, PIE, ASLR or networking. One CPU only.
- **Ring-0 exceptions are diagnostic only.** A ring-0 #PF, #GP, or #DF reports
  and stops the CPU. M2B ring-3 faults kill only the process and return to the
  kernel; a scheduled M2C ring-3 fault becomes a zombie with a crash status
  (`0x4000_0000_0000_0000 | reason`) and is reaped by the scheduler outside
  interrupt context. The kernel runs on a 64 KiB guarded kernel stack in the higher half;
  #DF and NMI have their own 16 KiB IST stacks with guard pages; a double fault
  is labelled "kernel stack overflow" only when CR2 is in the kernel-stack
  guard page and the saved RSP is in `guard-base .. stack-base + 64 bytes`.
  The Limine boot stack is no longer used but is not reclaimed.
- **The windowed path was started, not seen.** In the Milestone 1A session
  `scripts/run.sh` booted to `BOOT COMPLETE` with no SDL or video error, but no
  window was observed. Do not read this README as evidence that the GUI window
  appears.
- **Windows-hosted scripts.** `fetch-deps.sh` uses the 7-Zip path and the Windows
  QEMU build. The Rust, image, and Python steps are portable, but the fetch and
  launch scripts assume this host layout.
- **Test builds are not hardware builds.** `qemu-test-exit` enables a QEMU-only
  I/O port; never use that image outside the harness.

## Brand assets

The brand set is in [`imgs/`](imgs). The lockup pairs the colour mark with a
white wordmark; the standalone white mark is white; the large wordmark is white
with a blue `OS`. Use the white artwork on a dark background. The colour mark
works on light and dark backgrounds.

The text name is `Forgeframe` everywhere in this project. The artwork spells it
`ForgeFrame`. That is a known difference in the art, not a rename: prose, code,
and file names keep `Forgeframe`.

Every transparent file keeps a clear margin around the artwork, so nothing is
cut at the canvas edge and each one can be placed directly.

| File | Size | Use |
| --- | --- | --- |
| `hero_banner_ondark.png` | 1672x501 | README, slides, dark backgrounds |
| `img_suite.png` | 1672x941 | One-page reference sheet: icon, marks, lockup |
| `lockup_horizontal_transparent.png` | 497x112 | Mark plus wordmark, dark backgrounds |
| `mark_colour_transparent.png` | 227x242 | Colour mark, 12 px transparent margin |
| `mark_white_transparent.png` | 208x238 | White mark, 12 px transparent margin |
| `mark_large_ondark.png` | 299x315 | Mark on its dark tile |
| `wordmark_large_transparent.png` | 1064x163 | White wordmark with blue `OS`, 12 px transparent margin |
| `app_icon_512.png` | 512x512 | Application icon, transparent corners |
| `forgeframe.ico` | 16-256 | Windows icon bundle |

No build step reads these files. They are project artwork, not runtime data.

## Third-party components

Pinned versions, hashes, licences, and the two environment problems that shaped
the setup are in [`docs/dependencies.md`](docs/dependencies.md). Short version:
Limine 12.11.3 (BSD-2-Clause), OVMF `edk2-stable202611-r1`
(BSD-2-Clause-Patent), QEMU 10.2.0 (GPL-2.0), Rust 1.100.0 (MIT OR Apache-2.0).
The kernel links no external crates.

## Roadmap

M1A (exception handling) is committed as `eec3719`. M1B (4 KiB physical frames)
is committed as `795f28f`. M1C (kernel page tables) is committed as `4ff0397`.
M1D (the 8259/PIT timer) is committed as `5b50380`. M1E (the local APIC timer)
is committed as `1c8c37c`. M1F (guarded kernel stack and higher-half APIC
mapping) is committed as `5157253`. M1G (the kernel heap) is committed as
`175bec7` and M1 is complete. M2A (first isolated user process) is committed as
`26982da`. M2B (static ELF64 loader) is committed locally as `8c63981` after
its Gate 1 fixes. M2C (preemptive scheduler and multiple live processes) is
implemented and verified at 256 MiB and 512 MiB. **M2 is complete.** The app
strategy is in
[`docs/app-strategy.md`](docs/app-strategy.md); the product charter is in
[`docs/charter.md`](docs/charter.md); the rest of M1-M6 is in
[`docs/roadmap.md`](docs/roadmap.md). The recommended first M3 slice is M3A: a
RAM-backed read-only filesystem with `open`, `read` and `close`.
