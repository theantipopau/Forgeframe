# Milestone 1E: the local APIC timer

Status: committed as `a0596d6`. M1F later moved the APIC page to the higher
half; see `docs/milestone-1f.md`.

M1D took its tick from the 8259 PIC and the PIT. M1E moves the tick to the
local APIC timer, which is what a multiprocessor kernel and per-CPU timekeeping
need later. The PIC path stays behind the `legacy-pic-timer` feature and its
gate still passes.

## What changed

| file | change |
| --- | --- |
| `kernel/src/arch/x86_64/lapic.rs` | new: MMIO access, SVR enable, PIT calibration, periodic start, EOI |
| `kernel/src/arch/x86_64/paging.rs` | maps the APIC page identity, uncached and NX, at the `IA32_APIC_BASE` address |
| `kernel/src/memory/frames.rs` | reserves the APIC frame when it falls inside the managed window |
| `kernel/src/arch/x86_64/idt.rs` | stubs and gates for vectors 64 and 255 |
| `kernel/src/arch/x86_64/pit.rs` | channel-2 one-shot window for calibration |
| `kernel/src/arch/x86_64/cpu.rs` | `IA32_APIC_BASE` state, base accessor, enable helper |
| `kernel/src/timer.rs` | two tick sources; APIC dispatch and EOI; PIC path behind a feature |
| `kernel/src/m1e_tests.rs` | new: tick gate and its masked negative control |
| `kernel/src/main.rs`, `kernel/Cargo.toml` | source selection by feature, new test features |
| `scripts/apic_timer_test.py`, `scripts/build.sh`, `scripts/test.sh` | new gate, `--apic-timer`, `--apic-masked` |

## Why the APIC is not disabled

The M1D audit (`docs/milestone-1d.md`) found that a global disable resets SVR,
TPR, every LVT entry and the timer state, and that the only legal way out of
x2APIC is **one** write that clears EXTD and EN. Both make a
"disable, then re-enable" cycle unnecessary and risky.

OVMF hands over with `IA32_APIC_BASE.EN` already set. M1E keeps it set and
enables the APIC in software by setting bit 8 of the spurious-interrupt vector
register and programming `0x1FF` (vector 255, enabled). The serial log records
which path ran:

```
FORGEFRAME: m1e apic global-enable=already-set action=keep reason=disable-resets-svr-lvt-tpr-and-timer
```

If a firmware left the APIC off, the kernel sets EN with one write from
`0,0` to `1,0` and then programs SVR; it never writes `EN=1,EXTD=0` while EXTD
is set. If a firmware hands over in x2APIC mode, the MMIO page does not exist;
the kernel keeps x2APIC and uses the x2APIC MSRs (`0x800 + offset/16`, EOI MSR
`0x80B`) for SVR, TPR, EOI, the LVT timer, the initial count and the divide
register. It never attempts the illegal x2APIC to xAPIC transition. OVMF on
this machine does not leave x2APIC on; the `m1e-x2apic-test` gate simulates
that handover with `-cpu max,x2apic=on` before timer init.

```
FORGEFRAME: m1e x2apic handover=forced extd=yes en=yes reason=gate-simulates-firmware-x2apic base=0xfee00000
FORGEFRAME: m1e apic mode=x2apic base=0xfee00000 id=0x00 svr=0x1ff ... access=msr eoi-msr=0x80b mmio=unused
FORGEFRAME: m1e apic x2apic handover=firmware registers=msr verified=yes
```

## The MMIO page

> M1F removed the lower-half identity mapping described in this section and
> mapped the page at `0xffffffffa0000000`; see `docs/milestone-1f.md`.

The base comes from `IA32_APIC_BASE`, not a constant; it is `0xfee00000` here.
M1C maps the page identity at that address with `PCD` and `PWT` (uncached) and
`NX`, then checks the result through the new root:

```
FORGEFRAME: m1e apic mmio virt=0xfee00000 phys=0xfee00000 pages=1 writable=yes nx=yes cache=uncached verified=yes
```

The frame is reserved in `frames::init` before anything is admitted, so the
allocator can never return it. In QEMU the address is above the managed window
at 256 MiB and 512 MiB, so the window already excludes it and the log says so;
when it is inside the window, `add_reservation("apic", ...)` marks it used.

`lapic::init` walks the page again before the first MMIO read and fails the boot
if it is not present, writable, uncached and NX.

## Calibration

The APIC timer is measured against PIT channel 2. The window is one requested
tick period:

- PIT channel 2, mode 0 (one-shot), divisor `1193182 / 100 = 11931` (10 ms);
- APIC timer one-shot, LVT masked, divide-by-16, initial count `0xffffffff`;
- read the current count when the window starts and when the channel-2 output
  goes high;
- the difference is the periodic reload.

Measured on this machine, 256 MiB:

```
FORGEFRAME: m1e calibrated window-us=10000 apic-counts=628213 start=4294966627 end=4294338414 divider=16 approx-hz=62821300 source=pit-channel-2 note=qemu-tcg-approximate
FORGEFRAME: m1e periodic vector=64 initial=628213 divider=16 mode=periodic lvt=unmasked eoi=apic
```

The count is **approximate**. QEMU TCG advances the APIC timer by its own
virtual clock, not by a real 100 MHz APIC bus, and the poll loop and PIT add
jitter. The gate checks that the count is non-zero, that the count went down,
that the divider is 16, that the reload equals the measured count, and that the
value is in a sane range. It does not claim a real-time frequency.

Because both the calibration and the guest see the same TCG clock, the guest
tick rate in host wall-clock time is lower than 100 Hz. The gate reports the
measured rate and labels it approximate; two runs measured 63.4 Hz and 64.6 Hz,
close to the 64-65 Hz the M1D PIT gate measured.

## Vectors and EOI

- Tick: vector 64, periodic, above 32 so it can never be an exception.
- Spurious: vector 255, the SVR vector. Its handler sends **no** EOI: there is
  no in-service state to clear, and an EOI would clear a real interrupt.
- EOI goes to the APIC's EOI register (offset `0xB0`), not to the 8259.

The handler rules from M1D still hold. The tick path touches one atomic and the
EOI register, takes no lock, does not allocate and does not print.

## The 8259

Both controllers are still remapped to `0x20..0x2f`, so a stray 8259 vector can
never land on an exception vector, and every line is masked:

```
FORGEFRAME: m1e pic remapped primary=0x20..0x27 secondary=0x28..0x2f masks primary=0xff secondary=0xff all-masked=yes
```

If a 32..47 vector arrives anyway, the dispatcher counts it in `PIC_STRAY` and
acknowledges it so the controller cannot stay stuck. The gate requires
`pic-strays=0` and both masks to read back `0xff`.

## Two builds

| build | tick source | gate |
| --- | --- | --- |
| default | local APIC timer, vector 64 | `scripts/apic_timer_test.py` |
| `legacy-pic-timer` | 8259 + PIT, vector 32 | `scripts/timer_test.py` (M1D) |
| `m1e-x2apic-test` | x2APIC MSRs after simulated firmware handover, vector 64 | `scripts/apic_timer_test.py --x2apic --cpu max,x2apic=on` |

`m1d-timer-test` and `m1d-masked-test` imply `legacy-pic-timer`, so the M1D gate
keeps testing the path it was written for. A const assertion rejects a build
that combines an M1E image with the legacy feature.

## Tests

| gate | 256 MiB | 512 MiB |
| --- | --- | --- |
| M0/M1A smoke, exception tests (all eight kinds) | PASS | PASS |
| M1B frame allocator | PASS | PASS |
| M1D PIC timer (legacy feature) | PASS | PASS |
| M1D masked negative control | PASS (timeout) | - |
| M1D x2APIC transition (`-cpu max`) | PASS | - |
| M1E APIC timer | PASS | PASS |
| M1E masked negative control | PASS (timeout) | - |
| M1E x2APIC timer (`-cpu max,x2apic=on`) | PASS | PASS |

Positive serial excerpt, 256 MiB:

```
FORGEFRAME: m1e apic mode=xapic base=0xfee00000 id=0x00 svr=0x1ff spurious-vector=255 enabled=yes tpr=0
FORGEFRAME: m1e interrupts enabled if=yes tick-vector=64 source=local-apic-timer mode=periodic rate-hz=100-approximate eoi=apic
FORGEFRAME: INTERRUPT READY (vector 64 = local APIC timer, periodic, EOI to the APIC, handler lock-free and silent)
FORGEFRAME: M1E TIMER WAIT start=0 requested=100 mode=hlt masked=no
FORGEFRAME: M1E TIMER PASS start=0 end=100 delta=100 requested=100 monotonic=yes halts=100 spurious=0 unexpected=0 pic-strays=0 imr-primary=0xff imr-secondary=0xff if=yes eoi=apic vector=64
```

Masked serial excerpt:

```
FORGEFRAME: m1e periodic vector=64 initial=628213 divider=16 mode=periodic lvt=masked eoi=apic
FORGEFRAME: M1E TIMER WAIT start=0 requested=100 mode=hlt masked=yes
FORGEFRAME: M1E TIMER EXPECT TIMEOUT lvt-masked=yes gate-must-fail=yes ticks=0 spurious=0
```

The masked image is killed at 30 s with no `PASS` line, which is the expected
result.

## Limits

- x2APIC mode is selected once at init from `IA32_APIC_BASE`; the periodic
  and one-shot tickless paths are gated at 256 and 512 MiB under
  `-cpu max,x2apic=on` with a simulated firmware handover. A real firmware
  handover on the test PC is unverified. The legacy xAPIC and PIT paths stay.
- One CPU. Nothing here is per-CPU yet.
- No IOAPIC, ACPI/MADT parsing, TSC deadline mode, or scheduling.
- The calibration is a one-shot measurement, not a periodic correction. A
  drift-correcting clock belongs with the scheduler.
- The handler runs on the interrupted stack. A guarded kernel stack for
  interrupts is still open (see the handoff).
- The spurious vector sends no EOI by construction, and the dispatcher counts
  it, but no image can provoke a real spurious APIC interrupt on demand. That
  path is verified by inspection only.
