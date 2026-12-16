# Milestone 1F: guarded kernel stack and higher-half APIC mapping

Status: implemented and verified in the working tree. Not committed.

M1E let the local APIC timer interrupt whatever code was running on the Limine
boot stack. A fault in that code built its frame below the current RSP with no
guard page, and a second fault during delivery had to run on the same stack.
M1F moves kernel execution to a stack the kernel owns, adds a guard page, and
gives NMI its own IST stack. It also moves the APIC MMIO page out of the lower
half, which `docs/process-model.md` reserves for user space.

## What changed

| file | change |
| --- | --- |
| `kernel/src/arch/x86_64/stack.rs` | new: kernel stack allocation, mapping, switch trampoline, switch report |
| `kernel/src/arch/x86_64/paging.rs` | maps the kernel stack, higher-half APIC page, NMI guard; proves the APIC identity page absent |
| `kernel/src/arch/x86_64/gdt.rs` | NMI IST2 stack and guard, layout checks, probes |
| `kernel/src/arch/x86_64/idt.rs` | vector 2 on IST2; #DF stub captures CR2 |
| `kernel/src/arch/x86_64/exceptions.rs` | labels a #DF in the kernel-stack guard "kernel stack overflow"; reports both IST stacks |
| `kernel/src/arch/x86_64/lapic.rs` | uses the higher-half virtual base and verifies PCD+PWT+NX and no identity alias |
| `kernel/src/memory/frames.rs` | verifies the NMI stack frames as a protected object |
| `kernel/src/main.rs` | switches stack after the CR3 switch and continues in a new `-> !` entry |
| `kernel/src/m1f_tests.rs` | new: overflow and deep legal load tests |
| `kernel/linker.ld` | NMI guard and `.nmi_stack` region |
| `scripts/stack_test.py`, `scripts/build.sh`, `scripts/test.sh` | new gates, `--stack-overflow`, `--stack-load` |
| `scripts/exception_test.py`, `scripts/apic_timer_test.py` | #DF CR2 expectations; higher-half APIC assertions |

## Kernel stack

The kernel stack is one fixed higher-half window. No other object may use these
pages, and the builder fails the boot if any page of the window was already
mapped.

| virtual range | bytes | use |
| --- | --- | --- |
| `0xffff_ffff_8fff_f000..0xffff_ffff_9000_0000` | 4096 | guard, never mapped |
| `0xffff_ffff_9000_0000..0xffff_ffff_9001_0000` | 65536 | stack, 16 frames, RW NX |

The 16 frames come from the M1B allocator. They need not be physically
contiguous because every page is mapped on its own. Each frame is claimed with
`claim_frame`, so `free` rejects it even if a caller knows the physical
address, and the stack log prints every frame with `owned=yes`. The frames are
zeroed through the direct map before use. The mapping is walked through the new
root before `CR3` switches, and through the active root after the switch. The
guard is proved absent in both walks. The M1B gate reads the 16 printed frame
addresses, requires them to be distinct, page aligned and inside its host-side
free set, and adds them to the page-table frames as the only allocations at the
end of boot.

256 MiB boot excerpt:

```
FORGEFRAME: m1f kernel stack begin virt=0xffffffff90000000..0xffffffff90010000 bytes=65536 guard=0xffffffff8ffff000..0xffffffff90000000
FORGEFRAME: m1f kernel stack prepare frames=16 virt=0xffffffff90000000..0xffffffff90010000 bytes=65536 rw=yes nx=yes walked=yes guard=0xffffffff8ffff000..0xffffffff90000000 guard-present=no first-phys=0x10f000 last-phys=0x11e000 contiguous=yes owned=16
```

## The switch

`kernel_main` still runs its early boot on the Limine stack: serial, GDT/TSS/IDT,
the memory map, the frame allocator, and the page-table build. Immediately after
`CR3` switches to the kernel tables, and before any timer or interrupt is
enabled, it calls `stack::switch()`.

The trampoline in `stack.rs` is small and does not return:

```asm
forgeframe_stack_switch:
        mov rax, rdi        /* new stack top, 16-byte aligned */
        mov rcx, rsp        /* old boot-stack RSP, for the report */
        mov rsp, rax
        xor ebp, ebp        /* no frame-pointer chain into the boot stack */
        mov rdi, rcx        /* first argument: old RSP */
        lea rsi, [rax - 8]  /* second argument: RSP after `call` pushes RIP */
        call kernel_main_after_stack_switch
1:      cli
        hlt
        jmp 1b
```

`kernel_main_after_stack_switch` is the only continuation. It takes the old RSP
and the entry RSP as its two arguments, reports them, and runs the rest of the
boot: the timer, the boot screen, `BOOT COMPLETE`, and the tests. It is `-> !`,
so nothing returns to the abandoned `kernel_main` frame on the boot stack.

RSP is set to the 16-byte-aligned stack top before the `call`. The `call` pushes
8 bytes, so the entry RSP is `top - 8` and the Rust entry sees `RSP + 8` aligned,
which is the System V x86_64 requirement. The trampoline passes that entry value
to Rust; the report checks it equals `top - 8` and is 8 mod 16, and checks that
both the entry RSP and the RSP read after the Rust prologue are inside the stack
and more than 8 KiB above the guard. The prologue value is reported but never
used to prove alignment, because it moves with the compiler's frame layout.

Normal boot excerpt:

```
FORGEFRAME: m1f stack switch old-rsp=0xffff800009a27f78 entry-rsp=0xffffffff9000fff8 new-rsp=0xffffffff9000fde0 new-top=0xffffffff90010000 stack=0xffffffff90000000..0xffffffff90010000 bytes=65536 guard=0xffffffff8ffff000..0xffffffff90000000 guard-present=no abi-entry-aligned=yes new-in-stack=yes old-region=limine-boot-stack new-region=kernel-stack
```

## IST stacks and nesting

| vector | stack | size |
| --- | --- | --- |
| 2 (NMI) | IST2, `.nmi_stack` | 16 KiB, own guard page |
| 8 (#DF) | IST1, `.ist_stack` | 16 KiB, own guard page |

Each stack is page aligned at both ends and lives in its own linker input
section. The page directly below each one is a linker hole, and M1C leaves both
holes unmapped. The walker proves both absent.

No IRQ vector uses an IST slot: vectors 32..47, 64 and 255 all use the stack
they interrupted (`ist=0` in the IDT gates). The M1D and M1E gate read-backs
count `ist-zero=16/16` and `ist-zero=2/2` from the live IDT entries, so this is
measured, not a label. The reason is IST reuse on nesting.
An IST entry is a single stack pointer: if a maskable interrupt used IST2 and a
second interrupt or fault arrived while the first handler ran, the CPU would
push the second frame on the same IST stack, below the first frame. Interrupt
gates clear `IF`, but NMI and a fault in the handler are not maskable, so the
first frame can be overwritten. NMI and #DF are the two cases that must run on a
known-good stack whatever the interrupted RSP is; everything else runs on the
current kernel stack, which now has a guard page and a #DF escape.

NMI has its own stack rather than sharing IST1 so a nested NMI cannot overwrite
a #DF frame, and a #DF caused by a bad NMI delivery cannot loop on the stack it
needs. The IDT gate log shows the assignment:

```
FORGEFRAME: idt gates vectors 0..31 present (vector 2 uses ist2, vector 8 uses ist1), other vectors absent until a milestone installs them (M1D: 32..47, M1E: 64 and 255); interrupt gates clear IF on entry
FORGEFRAME: nmi ist stack base=0xffffffff80020000 top=0xffffffff80024000 bytes=16384 aligned4096=yes guard=0xffffffff8001f000 guard-bytes=4096 layout=ok vector=2
FORGEFRAME: m1f guards ist=0xffffffff8001a000 nmi=0xffffffff8001f000 bytes=4096 walked=yes present=no source=linker-hole
```

No test fires a real NMI. The IST2 stack is verified by layout, write probe and
page walk, and the gate checks that it is a different page from the #DF stack.
The TSS IST pointers and the two IDT gate IST fields are read back from the live
tables, so a wrong selector or slot fails the boot:

```
FORGEFRAME: tss installed task-register=0x0018 expected=0x0018 match=yes rsp0=0 (no user mode) ist1=0xffffffff8001f000 ist2=0xffffffff80024000 read-back=yes
FORGEFRAME: idt ist gates read-back vector=2 ist=2 vector=8 ist=1 expected=ist2,ist1 match=yes
```

The NMI handler path shares the exception reporter with the other vectors and is
not exercised by a probe.

## Overflow delivery: #PF, then #DF

The overflow image recurses with a 256-byte array per frame until a push crosses
the stack base. That push faults with `#PF` (present=0, write=1) at an address in
the guard page. The `#PF` gate has `ist=0`, so the CPU tries to build the `#PF`
frame on the same exhausted kernel stack; that push also hits the guard, and the
second fault during delivery escalates to `#DF`. `#DF` uses IST1, so its frame is
built on a good stack and the handler runs.

So the overflow is delivered as **#DF on IST1**, not as a bare #PF report. The
#DF stub now captures CR2 as well. CR2 still holds the last page-fault address
(inside the guard), and the saved RSP in the #DF frame can be in the guard or
just above the stack base. CR2 alone is not enough: it can hold a stale address
from an earlier unrelated page fault. The report is labelled `"kernel stack
overflow"` only when **both** conditions hold:

- `cr2-in-guard=yes`: CR2 is inside `KERNEL_STACK_GUARD_START..KERNEL_STACK_GUARD_END`;
- `saved-rsp-in-overflow-range=yes`: the saved RSP is inside
  `guard-base .. stack-base + 64 bytes` (`0xffffffff8ffff000..0xffffffff90000040`).

Each condition is reported separately, and neither one alone earns the label.
The M1A double-fault test keeps its own behaviour: its CR2 is the deliberately
unmapped test address, not inside the guard, and its saved RSP is not in the
overflow range, so it reports `kernel-stack-overflow=no` with
`cr2-in-guard=no saved-rsp-in-overflow-range=no`. The M1A gate boots that image
at both RAM sizes and requires the unchanged label and both conditions.

Real overflow excerpt:

```
FORGEFRAME: m1f overflow test begin stack=0xffffffff90000000..0xffffffff90010000 guard=0xffffffff8ffff000..0xffffffff90000000 timer=running
FORGEFRAME: EXCEPTION! name=double-fault vector=8 error=0x0000000000000000
FORGEFRAME: EXCEPTION handler_stack=0xffffffff8001efd0 label=handler-entry-stack region=ist-stack
FORGEFRAME: EXCEPTION ist=0xffffffff8001b000..0xffffffff8001f000 contains_handler_stack=yes
FORGEFRAME: EXCEPTION nmi-ist=0xffffffff80020000..0xffffffff80024000 contains_handler_stack=no
FORGEFRAME: EXCEPTION interrupted_rsp=unavailable reason=stack-switch (frame+40 holds the saved RSP 0xffffffff90000000, but a double fault frame is not trusted)
FORGEFRAME: EXCEPTION cr2=0xffffffff8ffffff8 meaning=last-page-fault captured=at-stub-entry
FORGEFRAME: EXCEPTION kernel-stack-overflow=yes guard=0xffffffff8ffff000..0xffffffff90000000 cr2-in-guard=yes saved-rsp-in-overflow-range=yes overflow-rsp-range=0xffffffff8ffff000..0xffffffff90000040
FORGEFRAME: EXCEPTION label="kernel stack overflow" fault-address=0xffffffff8ffffff8 address-in-guard=yes stack=0xffffffff90000000..0xffffffff90010000
FORGEFRAME: EXCEPTION handler-complete
```

The image exits through the exception test port with status 35. A reset, a
timeout, or a pass line without the label fails the gate.

## Deep legal stack load

The load image recurses with the same 256-byte frame until the lowest RSP is
about 16 KiB above the stack base, returns, and repeats until the APIC timer has
advanced by 5 ticks. It reports the depth of the deepest call, the lowest RSP,
and the headroom above the guard. The gate requires the lowest RSP inside the
kernel stack, at least 16 KiB of headroom, `guard-hit=no`, ticks advancing, and
no fault. It runs at 256 MiB and 512 MiB.

```
FORGEFRAME: m1f stack load begin stack=0xffffffff90000000..0xffffffff90010000 guard=0xffffffff8ffff000 requested-ticks=5 headroom-bytes=16384
FORGEFRAME: M1F STACK LOAD PASS ticks-start=0 ticks-end=5 delta=5 requested=5 rounds=6819 depth=139 min-rsp=0xffffffff90004f00 stack-base=0xffffffff90000000 headroom-bytes=20224 guard=0xffffffff8ffff000 guard-hit=no
```

## Higher-half APIC mapping

The xAPIC page used to be identity mapped at `0xfee00000`, inside the lower
half. M1F maps it at a fixed higher-half window:

| virtual | physical | permissions |
| --- | --- | --- |
| `0xffff_ffff_a000_0000` (+ page offset) | page from `IA32_APIC_BASE` (`0xfee00000` here) | RW, NX, PCD+PWT |

The physical base is still read from `IA32_APIC_BASE`; only the page offset is
added to the window base. After mapping, the builder checks through the new root
that the virtual page is present, maps the expected physical page, is writable,
has both PCD and PWT set, has NX set, and that the lower-half identity address
is walked and **not** present. `lapic::init` repeats the walk through the active
root before the first MMIO read and refuses to continue if any of those checks
fails.

```
FORGEFRAME: m1f apic mmio virt=0xffffffffa0000000 phys=0xfee00000 pages=1 writable=yes pcd=yes pwt=yes nx=yes walker=verified identity-mapped=no
FORGEFRAME: m1f apic mmio virt=0xffffffffa0000000 phys=0xfee00000 page=4k walked=yes writable=yes pcd=yes pwt=yes nx=yes identity-mapped=no verified=yes
```

The frame reservation in `frames::init` is unchanged: the APIC frame can never
be handed out even when it falls inside the managed window.

## Can the Limine boot stack be reclaimed?

**Not in M1F, and not safely yet.** After the switch nothing uses the boot stack
as a stack, but four things still tie it down:

1. Its 512 KiB window is mapped RW NX in the kernel page tables, and the M1C
   build proves every page of that window is mapped and not free.
2. Its frames are inside a Limine `bootloader-reclaimable` entry. The M1B
   allocator never admits any frame from that entry, and the entry also holds
   Limine's own data. The boot log shows the 512 KiB stack window
   (`0x99a8000..0x9a28000` in the final 256 MiB run) is a subset of a single
   larger entry (`0x99a8000..0x9b6c000`), and the kernel still reads Limine
   response structures (memory map, framebuffer, HHDM) from that region for its
   whole lifetime today.
3. The direct map (HHDM) still covers the physical frames, because they lie
   inside the managed window below `managed_end`. Unmapping the higher-half
   window alone would leave a writable alias.
4. There is no per-page release path. The allocator works at whole-entry
   granularity through map eligibility, and freeing individual frames from a
   `bootloader-reclaimable` entry is not implemented.

So reclamation is possible in principle, but only after the kernel copies the
few response fields it still needs into kernel-owned memory, stops reading the
bootloader structures, unmaps the boot stack window and the live-data pages,
removes the direct-map alias, and the allocator gains a way to admit the stack's
frames without admitting the rest of the entry. M1F does none of this. The boot
stack stays mapped, reserved, and unreclaimed.

## Tests

| gate | 256 MiB | 512 MiB |
| --- | --- | --- |
| M0 smoke + positive/negative controls | PASS | PASS |
| M1A/M1C exception tests (all eight kinds) | PASS | PASS |
| M1B frame allocator | PASS | PASS |
| M1D PIC timer (legacy) | PASS | PASS |
| M1D masked negative control | PASS (timeout) | - |
| M1D x2APIC transition (`-cpu max`) | PASS | - |
| M1E APIC timer | PASS | PASS |
| M1E masked negative control | PASS (timeout) | - |
| M1F stack overflow (#DF on IST1, label, guard address) | PASS | - |
| M1F negative control (wrong overflow label) | PASS | - |
| M1F deep legal stack load with ticks | PASS | PASS |

The x2APIC image still passes under `-cpu max`. `scripts/test.sh` runs the whole
table and exits 0. It also has a negative control for the M1F overflow gate:
it mutates the label in a copy of the overflow log to `unrelated overflow` and
requires `stack_test.py --kind overflow --log-only` to fail.

## Limits

- One CPU. The kernel stack is a single global stack; per-CPU stacks come later.
- No NMI test. The NMI stack and gate are built and verified structurally, but
  no image raises an NMI.
- No recoverable stack overflow: the #DF handler reports and stops the CPU.
- The boot stack, its direct-map alias, and the Limine data pages are not
  reclaimed.
- xAPIC only; a firmware that hands over in x2APIC still fails closed (M1E).
- No heap, scheduler, or user mode yet.
