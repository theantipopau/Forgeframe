# Milestone 1D verification record: the first hardware interrupts

Date: 2026-12-14. Host: Windows 11 x86_64, Git Bash. Guest: QEMU 10.2.0 (TCG),
OVMF `edk2-stable202611-r1`, one vCPU, **256 MiB and 512 MiB**. No physical
hardware was used.

Scope: legacy 8259 PIC remap, PIT channel 0, IRQ0 on vector 32, a monotonic tick
counter, and an `hlt` idle loop. There is no LAPIC timer, IOAPIC, HPET, ACPI
parsing, scheduler, sleep API, heap, or user mode. This slice is now
committed as `a7137c8` and was not pushed.

## What changed

| File | Purpose |
| --- | --- |
| `kernel/src/arch/x86_64/pic.rs` | 8259 remap, mask read-back, in-service read, EOI |
| `kernel/src/arch/x86_64/pit.rs` | PIT channel 0, mode 2, divisor 11931, configured rate |
| `kernel/src/timer.rs` | atomic tick, IRQ dispatch, spurious rules, `sti` gate |
| `kernel/src/arch/x86_64/idt.rs` | 16 IRQ stubs, register save/restore, `iretq`, gates 32..47 |
| `kernel/src/arch/x86_64/cpu.rs` | `cli`/`sti`/`hlt`, `IF` read-back, APIC disable and read-back |
| `kernel/src/arch/x86_64/mod.rs` | `halt_forever` now clears `IF`; new `idle_forever` |
| `kernel/src/m1d_tests.rs` | tick gate across `hlt`, the IRQ0-masked image, and the x2APIC transition image |
| `kernel/src/main.rs`, `kernel/Cargo.toml` | timer start after the `CR3` switch, two test features |
| `scripts/timer_test.py` | timer gate: values, monotonicity, exit status, masked timeout |
| `scripts/x2apic_test.py` | x2APIC transition gate on an x2APIC-capable CPU model |
| `scripts/build.sh`, `scripts/test.sh` | `--timer`, `--timer-masked`, `--x2apic`, all gates in the suite |

## Interrupt topology

Vectors 0..31 stay the architectural exceptions. The PICs move to `0x20..0x2F`,
so no IRQ can be decoded as a fault:

| Lines | Vector range | Mask | State |
| --- | --- | --- | --- |
| IRQ0 (PIT) | 32 | open | the only line this slice uses |
| IRQ1..IRQ7 | 33..39 | masked | spurious IRQ7 is handled without EOI |
| IRQ8..IRQ15 | 40..47 | masked | spurious IRQ15 EOIs the primary only |

Serial evidence from the 256 MiB run:

```
FORGEFRAME: m1d idt gates vectors=32..47 present=16 handler-match=16 selector=0x0008 ist=0 base=0xffffffff80014550
FORGEFRAME: m1d pic remapped primary=0x20..0x27 secondary=0x28..0x2f icw4=8086
FORGEFRAME: m1d pic masks primary=0xfe secondary=0xff irq0-open=yes all-others-masked=yes match=yes
FORGEFRAME: m1d pit channel=0 mode=2 input-hz=1193182 divisor=11931 nominal-milli-hz=100006 configured-not-measured=yes
FORGEFRAME: m1d apic present=yes disabled=yes base=0xfee00000 mode=legacy-pic
FORGEFRAME: m1d interrupts enabled if=yes tick-vector=32 source=pit rate-hz=100-approximate
FORGEFRAME: INTERRUPT READY (vector 32 = IRQ0, PIT 100 Hz configured, handler lock-free and silent)
```

The mask is read back from the controllers, not assumed. The IDT gates are read
back and their handler addresses compared with the stub table.

## PIT rate

Channel 0 runs in mode 2 (rate generator, binary, low byte then high byte) with
a divisor of `11931` from the `1.193182 MHz` input:

```text
divisor = round(1_193_182 / 100) = 11931
rate    = 1_193_182 / 11931    = 100.0069 Hz
```

`100.0069 Hz` is the **configured** rate. It is not a real-time guarantee. QEMU
TCG advances the PIT by instruction count, so the guest does not see wall-clock
100 Hz: the gate measured **64.0 Hz** at 256 MiB and **64.7 Hz** at 512 MiB
(host wall clock between the wait and pass lines, 20 ms poll, 100 ticks). Those
figures are approximate and say nothing about bare metal.

## Why the APIC is disabled

The first run hung with `start=0`: the wait never saw a tick. The PIC state,
read from the QEMU monitor, was the decisive evidence:

```
pic0: irr=01 imr=fe isr=00 hprio=0 irq_base=20
```

The request was pending (`irr=01`), the line was open (`imr=fe`), and it had not
been serviced (`isr=00`). The CPU was halted with interrupts enabled
(`RFL=00000297`, `IF=1`, `HLT=1`). The local APIC explained why:

```
SPIV  0x000001ff APIC enabled, ...
LVT0  0x00010700 active-hi edge  masked  ExtINT (vec 0)
```

OVMF enables the local APIC and leaves LINT0 masked when it exits boot
services. While the APIC is enabled, the 8259's output reaches the CPU only
through LINT0 in ExtINT mode, so the pending request waited forever. M1D clears
`IA32_APIC_BASE.EN` (MSR `0x1B`, bit 11) and reads it back. With the APIC
disabled the PIC drives `INTR` directly, which is the legacy path this slice
uses. A build with an unmaskable APIC fails the boot instead of hanging.

## x2APIC transition audit

The x2APIC specification, Section 2.7 ("x2APIC state transitions"), gives three
valid states for `IA32_APIC_BASE`:

| EN (bit 11) | EXTD (bit 10) | State |
| --- | --- | --- |
| 0 | 0 | disabled |
| 1 | 0 | xAPIC |
| 1 | 1 | x2APIC |

`EN=0,EXTD=1` is invalid. Two writes are illegal: one that would take x2APIC to
xAPIC (`EN=1,EXTD=0` while EXTD is set) raises #GP, and one that clears EN while
EXTD stays set would enter the invalid state, also #GP. So the only legal way
from x2APIC to disabled is **one** write that clears both bits.

The first version of this code cleared EXTD first and EN second. QEMU accepted
it, but it is the illegal x2APIC-to-xAPIC step. The code now computes
`base & !(EXTD | EN)` and writes that once. From xAPIC the same write is the
ordinary disable. No path writes `EN=1,EXTD=0` from x2APIC.

The same rules govern entry. From disabled, x2APIC is two writes: enable
(`0,0 -> 1,0`), then set EXTD (`1,0 -> 1,1`). A direct `0,0 -> 1,1` write
passes through the invalid `EN=0,EXTD=1` state. The first version of the test
did that under `-cpu max`; QEMU delivered a real #GP at the WRMSR and the
exception handler stopped the image. That is direct evidence that QEMU models
the restriction, not just the spec text.

Verified under TCG with `-cpu max`, which reports x2APIC. The default `qemu64`
model has no x2APIC, so on that model the path is **NOT VERIFIED**, not passed:

```
FORGEFRAME: M1D X2APIC entered extd=yes en=yes
FORGEFRAME: M1D X2APIC after-disable extd=no en=no base=0xfee00000
FORGEFRAME: M1D X2APIC PASS transition=x2apic-to-disabled one-write=yes extd=0 en=0
```

`scripts/build.sh --x2apic` and `scripts/x2apic_test.py --cpu max` are the gate.
On a model without x2APIC the image prints `NOT VERIFIED` and exits with its own
status, so the harness cannot count it as a pass.

**Re-enabling after a global disable.** The APIC register state is at its reset
values when `EN` returns to 1: the spurious-interrupt vector register has its
software-enable bit clear, every LVT entry is masked, TPR is 0, and the timer is
stopped. Software must program SVR and the LVT again before it can take an
interrupt. No CPU class this kernel supports needs a system reset for the
transition; it is a software sequence of WRMSR writes. Only Intel-shaped QEMU
CPUs are tested here, so no AMD or bare-metal claim is made.

This is the only APIC access in the slice. It turns the APIC off; it does not
program it. The planned LAPIC timer will re-enable it and must program SVR and
the LVT itself.

## Handler contract

`forgeframe_irq_dispatch` runs on the stack of whatever it interrupted, so it:

* takes no lock, and therefore cannot deadlock against interrupted code,
* allocates nothing,
* prints nothing, so a tick storm cannot flood COM1,
* only increments an atomic, reads the PIC in-service register for the two
  spurious vectors, and writes EOI.

The stub saves all 15 general-purpose registers, calls the dispatcher, restores
them and executes `iretq`. Interrupt gates clear `IF`, so the handler never
nests.

The spurious rules follow the 8259:

* IRQ7: if the primary in-service bit 7 is clear, the edge was spurious and the
  primary gets **no** EOI.
* IRQ15: if the secondary in-service bit 7 is clear, the secondary gets no EOI,
  but the primary's cascade line did see the edge, so the primary gets one.

## Boot order

1. IDT gates 32..47 are installed and read back.
2. The PICs are remapped and masked (`0xFE`/`0xFF`).
3. PIT channel 0 is programmed.
4. The masks are read back and compared with the request.
5. The local APIC is disabled and read back.
6. `sti` runs, then `IF` is read back. Nothing before step 6 can receive a
   hardware interrupt.
7. The boot screen is drawn and `BOOT COMPLETE` is printed.
8. A normal image enters `idle_forever`, which halts until the next tick.

## Gates

`scripts/timer_test.py` checks values, not markers alone:

* the setup lines above, in boot order, with `sti` last and before the wait;
* the spurious rule table: nine cases covering IRQ7 real and spurious, IRQ15
  real and spurious, and the masked-line fallbacks;
* the x2APIC transition on a CPU model that reports x2APIC: enter, then one
  write to disabled, with both read-backs;
* `delta >= requested` (100), `end == start + delta`, every sample monotonic;
* `halts >= 1`, so at least one sleep ended on a hardware interrupt;
* `IF=1` after the wait, no spurious or unexpected delivery;
* QEMU exit status 39, which only this image requests.

256 MiB:

```
FORGEFRAME: M1D TIMER WAIT start=0 requested=100 mode=hlt masked=no
FORGEFRAME: M1D TIMER PASS start=0 end=100 delta=100 requested=100 monotonic=yes halts=100 spurious=0 unexpected=0 if=yes
```

512 MiB:

```
FORGEFRAME: M1D TIMER PASS start=0 end=100 delta=100 requested=100 monotonic=yes halts=100 spurious=0 unexpected=0 if=yes
```

`halts=100` for `delta=100` in the recorded runs (99 in one re-run): a single
`hlt` can return after more than one tick, so `halts` is normally close to
`delta`, not equal to it. Any value of at least one proves that a sleep ended on
a hardware interrupt, which is the property this gate needs.

The negative control is a separate image (`m1d-masked-test`) built with
`primary=0xff`. It reaches the wait with `ticks=0`, prints no `PASS`, declares
no fault, and is still halted when the 30 s timeout kills the VM. The gate
passes only because it timed out; an image that exits or advances fails the
negative control as invalid.

All earlier gates still pass with interrupts enabled: the M0 smoke test at 256
and 512 MiB, the eight exception kinds (four of them at both RAM sizes), and the
frame allocator gate at both sizes.

## Limits and risks

* **Not real time.** The configured rate is 100 Hz; the measured guest rate is
  about 64 Hz under TCG. No sleep API exists, so no code depends on a duration
  yet.
* **No interrupt stack.** The handler runs on the interrupted stack, which is
  the 512 KiB boot stack. Its own frame is small, but there is no guard page
  under that stack.
* **No nesting.** Interrupt gates clear `IF` for the whole handler. That is
  deliberate: the handler is short and has no reason to nest.
* **One core.** No locking is needed because the counter is atomic and the
  controller is only touched by boot code and the handler.
* **The APIC stays off** until a later slice re-enables it. Anything that
  assumes an APIC (per-CPU timers, IPIs) cannot work in this state.
* **A lost EOI would stop ticks silently.** The counter makes it visible to a
  caller, and the gate would time out, but nothing recovers at run time.
* **Serial output is not re-entrant.** The handler never prints, so the boot
  logger cannot be interrupted mid-line by a tick. That invariant must hold for
  every future handler.

## Not done

LAPIC timer, IOAPIC, HPET, ACPI parsing, preemption, a sleep or deadline API,
per-CPU state, and interrupt-driven devices. The LAPIC timer is the planned
successor: it removes the APIC-off compromise, gives a per-CPU tick, and can be
calibrated against the PIT.
