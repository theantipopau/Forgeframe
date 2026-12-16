# Milestone 1A verification record: x86_64 exception handling

Date: 2026-12-14. Host: Windows 11 x86_64, Git Bash. Guest: QEMU 10.2.0 (TCG),
OVMF `edk2-stable202611-r1`, one vCPU, 256 MiB. No physical hardware was used.

Scope: fault delivery only. No frame allocator, no kernel page tables, no timer,
no scheduler, no user mode, no host change, no commit.

## Baseline before any edit

`scripts/test.sh` on `9399074` passed with a clean tree: positive control 6/6
markers and QEMU exit 33, negative control rejected a marker that cannot appear
while the same serial log reached `BOOT COMPLETE`. The run is in
`build/logs/m0-baseline.txt` (gitignored, not part of the record).

## What was added

| File | Purpose |
| --- | --- |
| `kernel/src/arch/x86_64/gdt.rs` | kernel-owned GDT, 64-bit TSS, 16 KiB IST1 stack, read-back and write probe |
| `kernel/src/arch/x86_64/idt.rs` | 256-entry IDT, 32 exception stubs, uniform frame construction |
| `kernel/src/arch/x86_64/exceptions.rs` | the only fault-reporting path: formats and halts or exits |
| `kernel/src/arch/x86_64/cpu.rs` | `CR2`/`CR3`, `sgdt`/`sidt`/`str` reads, `lgdt`/`lidt`/`ltr` loads |
| `kernel/src/arch/x86_64/paging.rs` | read-only page-table walk over the current tables |
| `kernel/src/exception_tests.rs` | the four fault-injection tests, compiled only into test images |
| `scripts/exception_test.py` | per-vector assertions on the serial log |
| `scripts/smoke_test.py` | added `--exit-code` (default still 33) |
| `scripts/build.sh` | added `--exception pf|gp|df|rsp` |
| `scripts/test.sh` | runs the four exception gates and four value negative controls after the two M0 controls |

## CPU state installed at boot

The GDT is replaced before any bootloader pointer is dereferenced, so a bad
pointer later in boot produces a report rather than a triple fault and a reset.

| index | selector | descriptor |
| --- | --- | --- |
| 0 | 0x00 | null |
| 1 | 0x08 | kernel code, 64-bit, DPL0 |
| 2 | 0x10 | kernel data, DPL0 |
| 3-4 | 0x18 | 64-bit TSS (type 9, two slots) |

There is no CPL3 descriptor and no user mode. `rsp0` is therefore unused and is
left at 0; the log says `rsp0=0 (no user mode)`. The TSS sets only `ist[0]`
(IST1). The task register reads back as `0x18`.

The IDT has 256 entries. Vectors 0..31 are present as DPL0 interrupt gates
(`0x8e`), which clear `IF` on entry; vector 8 uses IST1 and every other vector
uses the stack it interrupted. Vectors 32..255 are not present: this kernel
enables no hardware interrupt, so a stray software vector becomes a #GP and is
reported.

Both tables are verified by reading the active registers back with `sgdt`,
`sidt`, and `str`, not by trusting the calls that wrote them:

```
FORGEFRAME: gdt installed (5 descriptors) read-back base=0xffffffff80009070 limit=0x27 match=yes
FORGEFRAME: tss installed task-register=0x0018 expected=0x0018 match=yes rsp0=0 (no user mode) ist1=0xffffffff8000d0a0
FORGEFRAME: idt installed read-back base=0xffffffff8000d0a0 limit=0xfff match=yes
```

The readiness marker is printed only after those read-backs:

```
FORGEFRAME: EXCEPTION READY (vectors 0..31, double fault on ist1, interrupts disabled)
```

## Double-fault stack

16 KiB, 16-byte aligned, inside the kernel `.bss`, with its top written into
TSS `ist[0]`.

```
FORGEFRAME: ist stack base=0xffffffff800090a0 top=0xffffffff8000d0a0 bytes=16384 aligned16=yes guard=none
FORGEFRAME: ist stack probe write-read-back=ok
FORGEFRAME: ist stack page-tables base=0xffffffff800090a0 walked=yes mapped=yes writable=yes user=no nx=no page-size=4096 phys=0xbc260a0
```

Two independent checks say it is mapped and writable under the current
bootloader mappings: a volatile write and read-back at the first and last 8
bytes, and a read-only walk of the active page tables. The walk also runs at
boot in normal images, and a contradiction between the two stops the boot,
because the exception tests trust the walker for "this address is unmapped".

**There is no guard page.** The stack sits in a writable `.bss`, and the page
directly below it is mapped, so an overflow corrupts other kernel data instead
of faulting. A guard page needs kernel-owned page tables and is not part of
this milestone. The log prints `guard=none` so no reader can infer otherwise.

The boot stack is still the one Limine allocates: the interrupted stack pointer
in the #PF report (`0xffff80000bc17e20`) is a higher-half direct-map address,
not a kernel `.bss` address.

## Exception frame

Intel SDM Vol 3A, section 6.14 ("64-Bit Mode Stack Frame"), states that in
64-bit mode the processor pushes `SS:RSP` **unconditionally**, that legacy mode
is where that push depends on a CPL change, and that "the alignment of interrupt
stack frame is different". Both facts were measured here rather than assumed. In
the saved-RSP image the fault was taken with RSP `0xffffffff8000f038` (8 mod 16);
the CPU pushed from the aligned base `0xffffffff8000f030` and put the original
`0xffffffff8000f038` in the saved slot.

The stubs therefore leave one uniform **56-byte** frame:

| offset | value | written by |
| --- | --- | --- |
| 0 | vector | stub |
| 8 | error code | CPU, or 0 pushed by the stub for vectors without one |
| 16 | RIP | CPU |
| 24 | CS | CPU |
| 32 | RFLAGS | CPU |
| 40 | saved RSP | CPU, always in 64-bit mode |
| 48 | saved SS | CPU, always in 64-bit mode |

x86 pushes an error code for vectors 8, 10, 11, 12, 13, 14, 17, 21, 29, 30 and
none for the other exception vectors. The CPU therefore pushes 48 bytes and the
stub 8 for the first group, and 40 plus 16 for the second: always 56, so one
`repr(C)` struct describes every frame.

`frame + 40` is the **address of the slot**, not the RSP value. The interrupted
RSP is the qword stored there. An earlier revision of this document labelled
`frame + 40` as the interrupted RSP and derived the value from it; the
saved-RSP regression showed that was wrong by the 16 bytes of `SS:RSP`. In the
recorded run the fault site stored `0xffffffff8000f038`, the old derivation
would have reported `0xffffffff8000f020`, and the handler now reports the stored
value. The label is `source=saved-rsp-slot`.

For a same-privilege fault the report checks the documented alignment rule
before presenting the value: `frame + 56` must equal `saved RSP & !15`. Every
recorded run prints `frame-check=consistent`. A mismatch prints
`interrupted_rsp=unavailable reason=frame-inconsistent` and fails the `rsp`
gate, so a future frame-layout change cannot silently yield a confident wrong
number. The kernel never rebuilds the interrupted RSP from the handler stack
pointer: `handler_stack` is captured separately by the stub and reported on its
own line.

A #DF runs on IST1. In this run the handler entered with the stack pointer 48
bytes below the IST top (`0xffffffff8000f070` against top `0xffffffff8000f0a0`),
which matches a 48-byte CPU frame plus the 8-byte vector. The CPU still saves an
RSP slot, but a double fault may be raised by a fault during delivery, so the
report says `interrupted_rsp=unavailable`, prints the saved value only inside a
"not trusted" reason, and labels the frame untrusted.

`CR2` is read in the first instruction of the #PF stub, before any push, and
passed in a register. It is reported only for vector 14. Every other vector,
including #DF, prints `cr2=not-read`.

The stubs align `RSP` to 16 bytes before calling Rust, because the interrupted
stack alignment is unknown. The dispatcher never returns.

## What each report contains

Stable keys, one line each:

```
EXCEPTION! name=<name> vector=<n> error=0x<16 hex>
EXCEPTION rip=0x<16 hex> cs=0x<4 hex> rflags=0x<16 hex>
EXCEPTION frame=0x<16 hex> saved-ss=0x<4 hex> label=exception-frame
EXCEPTION interrupted_rsp=<0x...|unavailable> source=<saved-rsp-slot|...>
EXCEPTION handler_stack=0x<16 hex> label=handler-entry-stack region=<ist-stack|other-stack>
EXCEPTION ist=0x<base>..0x<top> contains_handler_stack=<yes|no>
EXCEPTION ist-switch=<observed|NOT-OBSERVED>        (#DF only)
EXCEPTION df-frame=saved-cpu-frame-untrusted          (#DF only)
EXCEPTION cr2=0x<16 hex> meaning=faulting-virtual-address captured=at-stub-entry
EXCEPTION cr2=not-read reason=vector-<n>-has-no-cr2-meaning
EXCEPTION pf-error present=.. write=.. user=.. reserved=.. fetch=.. pkey=.. shadow-stack=..
EXCEPTION handler-complete
```

`handler_stack` is the `RSP` the first stub instruction saw, after the CPU built
its frame and before the stub pushed anything. It is labelled separately from
the interrupted `RSP` on purpose: for #PF and #GP it is a different value
(`interrupted - 56` in both recorded runs), and for #DF it is the IST address
that proves the switch.

No handler allocates, takes a lock, or enables interrupts. Serial output goes
through the same polling writer as the boot log, which gives up after a bounded
number of spins per byte instead of hanging. A test image exits through the QEMU
port with status 35; a normal image halts with `IF` clear.

## Verification

| Gate | Status | Evidence |
| --- | --- | --- |
| M0 baseline passed before edits | **PASS** | `scripts/test.sh` exit 0 at `9399074` |
| All six feature sets build with no warnings | **PASS** | normal, `qemu-test-exit`, and each `m1a-{pf,gp,df,rsp}-test` |
| Normal boot keeps the M0 markers and exits 33 | **PASS** | `RESULT: PASS`; 6/6 markers in the M0 control |
| Readiness marker follows active GDT/TSS/IDT | **PASS** | `sgdt`/`sidt`/`str` read-backs printed before `EXCEPTION READY` |
| IST stack mapped and writable | **PASS** | write/read-back probe plus page-table walk, `present+writable` |
| No guard page claimed | **PASS** | `guard=none` printed; none installed |
| #PF: vector, error, CR2, RIP, stack | **PASS** | real read of `0x00007f0000000000`, verified unmapped first |
| #GP: vector, error, RIP, stack | **PASS** | real `mov ds` load of selector `0x28`, outside the GDT limit |
| #DF: vector 8 and IST containment | **PASS** | real `ud2` with `RSP` on a verified-unmapped page; handler stack inside IST |
| Saved RSP equals the pre-fault RSP | **PASS** | `m1a-rsp-test`: fault at `0xffffffff8000f038` (8 mod 16) on a 16 KiB static stack, no call or adjustment between the store and `ud2`; `recorded == reported`, `match=yes` |
| Frame satisfies the 64-bit alignment rule | **PASS** | `frame + 56 == RSP & !15` and `source=saved-rsp-slot` in all four exception runs |
| Negative control: missing marker | **PASS** | harness `RESULT: FAIL`, same log reaches `BOOT COMPLETE` |
| Negative control: wrong kind of log | **PASS** | GP checker on the #PF log: `EXCEPTION GP: FAIL` |
| Negative control: altered CR2 (every run) | **PASS** | `scripts/test.sh` adds 0x1000 to the CR2 in a copy of the log; the `CR2 equals...` assertion fails |
| Negative control: altered #DF stack (every run) | **PASS** | `scripts/test.sh` moves the handler stack outside the IST; the containment assertion fails |
| Negative control: altered saved RSP (every run) | **PASS** | `scripts/test.sh` adds 16 to the reported RSP; the regression gate fails |
| Negative control: wrong exit status | **PASS** | normal image against the #DF gate: `[BAD EXIT] expected 35, got 33` |
| Negative control: no clean exit | **PASS** | hardware image with `--timeout 12`: `[TIMEOUT]`, state FAIL |
| Windowed launcher ran once | **PASS (ran)** | `scripts/run.sh` booted to `BOOT COMPLETE`, no display error, stopped by the 30 s limit |
| Window seen by a person | **NOT VERIFIED** | the session cannot see the host screen |
| Physical hardware | **NOT RUN** | out of scope |

The harness fails on a missing marker, a forbidden `PANIC`/`FATAL` line, QEMU
still running at the timeout, or any exit status other than the one requested.
A silent reset produces a wrong or absent exit status and therefore fails.

### Actual serial output

Page fault in `build/logs/exception-pf.log` (full log gitignored). Kernel
addresses move when the code changes; these are from the final recorded build.

```
FORGEFRAME: m1a pf target=0x00007f0000000000 walk=not-present fault-site=0xffffffff8000467a
FORGEFRAME: EXCEPTION! name=page-fault vector=14 error=0x0000000000000000
FORGEFRAME: EXCEPTION rip=0xffffffff80004680 cs=0x0008 rflags=0x0000000000010046
FORGEFRAME: EXCEPTION frame=0xffff80000bc17df8 saved-ss=0x0010 label=exception-frame (uniform 56-byte frame on the handler stack)
FORGEFRAME: EXCEPTION interrupted_rsp=0xffff80000bc17e38 source=saved-rsp-slot (64-bit mode pushes SS:RSP unconditionally) frame-check=consistent
FORGEFRAME: EXCEPTION handler_stack=0xffff80000bc17e00 label=handler-entry-stack region=other-stack
FORGEFRAME: EXCEPTION cr2=0x00007f0000000000 meaning=faulting-virtual-address captured=at-stub-entry
FORGEFRAME: EXCEPTION pf-error present=0 write=0 user=0 reserved=0 fetch=0 pkey=0 shadow-stack=0
```

The RIP equals the address of the faulting `mov al, byte ptr [rdi]`, and CR2
equals the address the walker verified unmapped. In the #GP run the RIP sits 4
bytes after the declared site, which is the `mov ax, 0x28` ahead of the
faulting `mov ds, ax`; the gate accepts a RIP inside the first 16 bytes of the
site.

General protection fault:

```
FORGEFRAME: m1a gp condition=load-ds-with-selector-outside-gdt-limit selector=0x0028 fault-site=0xffffffff800039fd
FORGEFRAME: EXCEPTION! name=general-protection vector=13 error=0x0000000000000028
FORGEFRAME: EXCEPTION rip=0xffffffff80003b39 cs=0x0008 rflags=0x0000000000010046
FORGEFRAME: EXCEPTION frame=0xffff80000bc17e68 saved-ss=0x0010 label=exception-frame (uniform 56-byte frame on the handler stack)
FORGEFRAME: EXCEPTION interrupted_rsp=0xffff80000bc17ea8 source=saved-rsp-slot (64-bit mode pushes SS:RSP unconditionally) frame-check=consistent
FORGEFRAME: EXCEPTION handler_stack=0xffff80000bc17e70 label=handler-entry-stack region=other-stack
FORGEFRAME: EXCEPTION cr2=not-read reason=vector-13-has-no-cr2-meaning
```

`0x28` is selector index 5 with TI=0 and EXT=0: the load failed the GDT limit
check, which also proves this kernel's GDT is the active one.

Double fault:

```
FORGEFRAME: m1a df scenario=ud2-with-rsp-on-verified-unmapped-page bad-rsp=0x00007f0000000000 walk=not-present
FORGEFRAME: EXCEPTION! name=double-fault vector=8 error=0x0000000000000000
FORGEFRAME: EXCEPTION frame=0xffffffff8000f068 saved-ss=0x0010 label=exception-frame (uniform 56-byte frame on the handler stack)
FORGEFRAME: EXCEPTION interrupted_rsp=unavailable reason=stack-switch (frame+40 holds the saved RSP 0x00007f0000000000, but a double fault frame is not trusted)
FORGEFRAME: EXCEPTION handler_stack=0xffffffff8000f070 label=handler-entry-stack region=ist-stack
FORGEFRAME: EXCEPTION ist=0xffffffff8000b0a0..0xffffffff8000f0a0 contains_handler_stack=yes
FORGEFRAME: EXCEPTION ist-switch=observed (vector 8 must run on the dedicated stack)
FORGEFRAME: EXCEPTION df-frame=saved-cpu-frame-untrusted (a double fault may not name the original fault)
FORGEFRAME: EXCEPTION cr2=not-read reason=vector-8-has-no-cr2-meaning
```

The handler stack lies inside the printed IST range, so the switch is observed,
not assumed. The saved `RIP`/`CS`/`RFLAGS` are printed but labelled untrusted:
a double fault may be raised by a fault during delivery, and the frame then
describes the second delivery attempt, not the original bug.

Saved-RSP regression:

```
FORGEFRAME: m1a rsp test-stack=0xffffffff8000b070..0xffffffff8000f070 expected=0xffffffff8000f038 aligned16=no
FORGEFRAME: m1a rsp fault-site=0xffffffff8000401d
FORGEFRAME: EXCEPTION! name=invalid-opcode vector=6 error=0x0000000000000000
FORGEFRAME: EXCEPTION rip=0xffffffff80004023 cs=0x0008 rflags=0x0000000000010046
FORGEFRAME: EXCEPTION frame=0xffffffff8000eff8 saved-ss=0x0010 label=exception-frame (uniform 56-byte frame on the handler stack)
FORGEFRAME: EXCEPTION handler_stack=0xffffffff8000f008 label=handler-entry-stack region=other-stack
FORGEFRAME: EXCEPTION interrupted_rsp=0xffffffff8000f038 source=saved-rsp-slot (64-bit mode pushes SS:RSP unconditionally) frame-check=consistent
FORGEFRAME: EXCEPTION rsp-regression recorded=0xffffffff8000f038 reported=0xffffffff8000f038 match=yes
```

`frame + 56` is `0xffffffff8000f030`, the aligned push base; the saved slot
holds the unaligned `0xffffffff8000f038`. The fault site stores RSP and then
runs `ud2` with no call or stack adjustment, so the recorded value is the exact
pre-fault RSP, and the expected value is printed by the test before the fault.

Exception exit in a test image: `FORGEFRAME: EXCEPTION exit via port 0xf4 (test
image, code 0x11)`, QEMU status 35.

## Negative-control transcripts

The first two controls run inside `scripts/test.sh` on every acceptance run; the
last two were also exercised by hand with the flags shown.

Wrong kind (GP checker against the #PF log):

```
exception assertions: gp
  [FAIL] fault site reported
EXCEPTION GP: FAIL (1 assertion(s))
```

Altered CR2 (`scripts/test.sh` adds 0x1000 to the value in a copy of the #PF log):

```
  [FAIL] CR2 equals the verified-unmapped target: 0x7f0000001000 (expected 0x7f0000000000)
EXCEPTION PF: FAIL (1 assertion(s))
```

Altered #DF handler stack (`scripts/test.sh` adds 0x1000, which moves it past
the IST top):

```
  [FAIL] handler stack 0xffffffff80010070 is inside IST [0xffffffff8000b0a0, 0xffffffff8000f0a0)
EXCEPTION DF: FAIL (1 assertion(s))
```

Wrong exit status:

```
  qemu exit status 33
  [MISSING] FORGEFRAME: EXCEPTION! name=double-fault
  [BAD EXIT] expected 35, got 33
```

No clean exit:

```
  qemu exit status 1
  [TIMEOUT] no clean exit within 12s
```

## Windowed launcher

`scripts/run.sh` (no `--headless`) was started once under a 30 s limit. QEMU
opened its display path without an SDL or video error, OVMF booted, and the
kernel printed the full report through `BOOT COMPLETE` before the limit stopped
the VM. No display or SDL error line appears in `build/logs/windowed-attempt.txt`.
This proves the launcher and the windowed QEMU path start; it does not prove a
window was visible, because this session cannot see the host screen.

## What still depends on Limine

- **Page tables.** `CR3` is still Limine's. The kernel only reads them. The IST
  stack, the GDT, the IDT, and every static live in pages that Limine mapped.
- **The direct map.** The page-table walker reads page tables through the HHDM
  offset Limine reports. Without it, the walker reports `walked=no` and the
  exception tests refuse to pick a target.
- **The kernel stack.** Still the 512 KiB stack requested from Limine; the
  interrupted stack pointer in #PF/#GP reports is a direct-map address.
- **No guard page.** Nothing separates the IST stack from the data below it.
- **`NX`.** Limine maps the kernel's data segment executable in this
  configuration (`nx=no` for `.bss`); the walker reports that, it does not fix it.
- **5-level paging.** The walker implements 4-level translation only. A 5-level
  boot would make it report `walked=no` instead of guessing.

## Not verified

- What the saved #DF frame really describes. It is printed and labelled
  untrusted; no test claims it names the original fault.
- Exception vectors other than #PF, #GP, #DF, and #UD. They have stubs and
  report the same fields, but no test drives them. #NMI and #MC are not hardened
  and would run on the interrupted stack.
- The `frame-check` rule for a privilege change. No CPL3 code exists, so the
  only same-privilege path is exercised; the `CS.RPL != 0` branch is written but
  untested.
- A #DF caused by a genuine stack overflow of the boot stack, as opposed to a
  deliberately unmapped `RSP`.
- Stack overflow detection of any kind: there is no guard page and no canary.
- Bare metal, Secure Boot, multiple CPUs, and the visual window.

## Later status (M1C, 2026-12-14, committed `388dc74`)

This record describes the M1A commit. M1C has since moved the IST stack into its
own page-aligned `.ist_stack` region and left the page directly below it
unmapped. The guard-page statements above were true for M1A and are superseded
by [`milestone-1c.md`](milestone-1c.md); they are not rewritten, so the M1A
evidence stays readable as recorded.
