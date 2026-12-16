# What the bootloader provides to the Forgeframe kernel

Pinned Limine: **12.11.3**. Protocol: **Limine boot protocol, base revision 6**
(`limine-protocol` header from the same release series). Limine is a bootloader;
it is not part of the kernel. This document records the exact handoff contract
the kernel relies on.

## Boot path

1. UEFI firmware (OVMF) reads the MBR, finds the EFI System Partition (type
   `0xEF`), loads `\EFI\BOOT\BOOTX64.EFI` (Limine) through the UEFI loader.
2. Limine reads `\EFI\BOOT\limine.conf`, selects the first entry, and loads
   `\FORGE\KERNEL.ELF` (ELF64, static, linked at `0xffffffff80000000`).
3. Limine fills in the response pointers of every request it finds between the
   request markers, builds page tables, exits boot services, and jumps to the
   ELF entry point (`_start`).

The image is built by `scripts/mkimage.py`; the layout is listed in the README.

## Request mechanism

- A request is a `repr(C)` structure starting with a 4-word ID, a revision, and
  a response pointer. Limine scans the loaded image for IDs.
- Requests must be 8-byte aligned and lie between
  `.limine_requests_start` and `.limine_requests_end`. The linker script keeps
  that area in a writable `PT_LOAD` segment because Limine writes the response
  pointer into each request at load time.
- Every request ID may appear only once; Limine refuses to boot otherwise.
- Requests used in M0: base revision tag, framebuffer, memory map, HHDM,
  stack size (512 KiB).

Base revision compliance: Limine sets the third word of the base revision tag to
0 when it supports the requested revision, and to the revision it used
otherwise. `kernel/src/limine.rs` reads this back and stops with a `FATAL` line
if it is not 0, as the protocol requires. The value in that line is the revision
word; the tag's two magic words are fixed constants and say nothing about the
bootloader.

## Entry state (x86_64, base revision 6)

- Ring 0, long mode, paging on (4-level unless 5-level was requested; this
  kernel does not request 5-level).
- `CS = 0x28`, `DS/ES/SS/FS/GS = 0x30`, flat segments.
- `RFLAGS = 0x2`: interrupts, virtual-8086, and direction flag clear.
- `CR0`: PE, ET, WP, PG set; every other bit clear, so **SSE is not enabled**
  by the bootloader. `CR4`: PAE set, all other bits clear, so `OSFXSR` and
  `OSXMMEXCPT` are clear. `EFER`: LME, LMA, NX set.
- `IDT` is empty (base 0, limit 0); there is no TSS and no LDT.
- The stack exists (see below) but the kernel must not assume anything else
  about the previous contents of registers or memory.
- Legacy PIC IRQs are masked; the local APIC is in a defined state; VT-d/AMD-Vi
  are disabled.

The kernel's entry trampoline therefore clears `CR0.EM`/`CR0.TS`, sets
`CR0.MP`, sets `CR4.OSFXSR|CR4.OSXMMEXCPT`, runs `fninit`, and aligns the stack
to 16 bytes before calling Rust. This is the only place M0 touches control
registers.

## What Limine provides

| Feature | What the kernel gets | Notes |
| --- | --- | --- |
| Higher-half direct map | Offset, reported by the HHDM request (observed `0xffff800000000000` in QEMU) | All pointer fields in responses already have the offset added |
| Memory map | `entry_count` and an array of pointers to `{base, length, type}` | Types are translated from the firmware map; `usable` excludes reserved regions |
| Framebuffer | Address, width, height, pitch in bytes, bits per pixel, memory model, channel masks, EDID, rotation | Optional; Limine provides a response only if it has one |
| Stack | Limine allocates the stack; size set by the stack-size request | 512 KiB requested in M0 |
| Kernel image | ELF segments loaded at their link addresses | The image is static (`relocation-model=static`), no slide |
| Command line | Not used in M0 | `boot():/FORGE/KERNEL.ELF`, `cmdline: forgeframe.milestone=0 ...` |

## What Limine does not provide

- No physical page allocator, no heap, no allocator at all.
- No interrupt handlers, no timer, no scheduler.
- No device drivers (serial is driven by the kernel's own port I/O).
- No user mode, no address spaces, no syscall interface.
- No filesystem access from the kernel. Limine reads the files; the kernel gets
  memory and a framebuffer.

The kernel prints the memory map as **bootloader-provided data** before it
builds the frame allocator, so the map numbers are not read as the allocator's
view of memory. The allocator's own counts are printed later, on separate
lines.

## Observed QEMU values (M0 verification)

With `-m 256M`, one vCPU, VGA:

```
FORGEFRAME: hhdm offset=0xffff800000000000
FORGEFRAME: memmap entries=32
FORGEFRAME: memmap usable=202 MiB (212533248 bytes)
FORGEFRAME: framebuffer 1280x800 pitch=5120 bpp=32 memory_model=1 r:8@16 g:8@8 b:8@0
FORGEFRAME: framebuffer rotation=0
```

The rotation line is printed only when the framebuffer response revision is 2 or
higher, because `upright_rotation` is a response-revision-2 field and reading it
from an older response would read past the structure.

These are QEMU/OVMF values. They say nothing about any physical machine.
