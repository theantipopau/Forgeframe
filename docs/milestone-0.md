# Milestone 0 verification record

Date: 2026-12-14. Host: Windows 11 (10.0.26300) x86_64, Git Bash. No physical
hardware, physical disk, or boot media was used or touched.

## What was run

| Step | Command | Result |
| --- | --- | --- |
| Fetch pinned tools | `scripts/fetch-deps.sh` | Limine 12.11.3, OVMF edk2-stable202611-r1, QEMU 10.2.0 in `tools/`, hashes checked |
| Build | `scripts/build.sh` | `build/forgeframe.img`, 34,603,008 bytes |
| Test build | `scripts/build.sh --test` | `build/forgeframe-test.img` (same image, kernel built with `qemu-test-exit`) |
| Acceptance | `scripts/test.sh` | positive control PASS, negative control PASS (i.e. the harness failed as required) |
| Visual | `scripts/screenshot.py --image build/forgeframe.img --png build/boot-screen.png` | 1280x800 PNG captured from QEMU's display device and inspected |

No transcript is committed: images and logs are gitignored. To keep one, run
`scripts/test.sh > build/logs/acceptance.txt 2>&1`; the script also writes
`build/logs/smoke.log` and `build/logs/negative-control.log` itself.

## Actual serial output

The serial port also carries OVMF's own console output (escape sequences and
`BdsDxe:` lines) before the kernel starts. From `build/logs/smoke.log`, with the
interleaved bootloader lines removed for readability:

```
FORGEFRAME: BOOT BEGIN
FORGEFRAME: kernel entry at limine handoff
FORGEFRAME: serial COM1 initialised (loopback self-test ok)
FORGEFRAME: limine base revision 6 requested, honoured
FORGEFRAME: hhdm offset=0xffff800000000000
FORGEFRAME: memmap source=bootloader (limine memmap response, revision 0)
FORGEFRAME: memmap [0] usable 0x000000000000..0x000000087000 540 KiB
...
FORGEFRAME: memmap [30] reserved 0x0000ffc00000..0x000100000000 4096 KiB
FORGEFRAME: memmap [31] reserved 0x00fd00000000..0x010000000000 12582912 KiB
FORGEFRAME: memmap entries=32
FORGEFRAME: memmap usable=202 MiB (212533248 bytes)
FORGEFRAME: memmap bootloader_reclaimable=48212 KiB kernel_image=24 KiB framebuffer_region=4000 KiB
FORGEFRAME: memmap note=bootloader-provided; no physical allocator exists yet
FORGEFRAME: framebuffer 1280x800 pitch=5120 bpp=32 memory_model=1 r:8@16 g:8@8 b:8@0
FORGEFRAME: framebuffer rotation=0
FORGEFRAME: boot screen rendered (serial claim only; visual proof is a screenshot)
FORGEFRAME: BOOT COMPLETE
FORGEFRAME: test exit via port 0xf4
```

These values come from the recorded build. The kernel's loaded size changes when
the code changes, so `kernel_image=` and the byte count move; the entry count and
the usable total depend on the firmware and the QEMU memory size.

`202 MiB` of the 256 MiB configured in QEMU is usable. The rest is firmware
memory, ACPI NVS, the framebuffer region, the 4 MiB flash window, reserved and
bootloader-reclaimable memory. Entry 31 is QEMU's 64-bit PCI MMIO window, not
physical RAM.

## Test harness output

Positive control (from a `scripts/test.sh` run):

```
== positive control: real boot must pass ==
  qemu exit status 33 (kernel requested the test exit)
  [found  ] FORGEFRAME: BOOT BEGIN
  [found  ] FORGEFRAME: kernel entry
  [found  ] FORGEFRAME: limine base revision 6 requested, honoured
  [found  ] FORGEFRAME: memmap entries=
  [found  ] FORGEFRAME: memmap usable=
  [found  ] FORGEFRAME: BOOT COMPLETE
RESULT: PASS
```

One run takes about 4 to 5 seconds of wall clock on this host, measured from
QEMU start to exit and dominated by OVMF under TCG. That number is not a
performance claim; it moves with host load and is not recorded as a benchmark.

Negative control, same image, one extra marker that can never appear:

```
== negative control: absent marker must fail ==
  qemu exit status 33 (kernel requested the test exit)
  [found  ] FORGEFRAME: BOOT BEGIN
  ...
  [MISSING] FORGEFRAME: NEGATIVE CONTROL MARKER THAT CANNOT APPEAR
RESULT: FAIL
NEGATIVE CONTROL: PASS (harness rejected the missing marker, and the
                        same log shows a real boot to BOOT COMPLETE)
```

The second run booted the same kernel to `BOOT COMPLETE` and still failed, which
is the point: the harness fails on a missing marker, not only because a VM died.
A VM that is still running at the timeout also fails ([TIMEOUT]), and a QEMU
exit status other than the expected 33 fails.

## Framebuffer verification

A screenshot was captured from QEMU's emulated VGA device with
`scripts/screenshot.py` (QMP `screendump`, 1280x800) and inspected. It shows the
Forgeframe boot screen: ember diamond, `FORGEFRAME` wordmark, the
`MILESTONE 0 / FIRST BOOT` subtitle, and the four information lines including
`MEMORY 202 MIB USABLE - BOOTLOADER DATA`. The kernel writes through the
reported pitch (5120 bytes for 1280 pixels at 32 bits per pixel) and the 8:8:8
RGB masks. The image is not committed; regenerate it with the command in the
table above.

## Acceptance gate

| Requirement | Status | Evidence |
| --- | --- | --- |
| Build command produces the documented bootable image | **PASS** | `build/forgeframe.img`, 34,603,008 bytes, MBR + FAT16 ESP; `mkimage.py` output lists all three files |
| QEMU boots the image through OVMF and reaches the kernel | **PASS** | `FORGEFRAME: kernel entry at limine handoff` in the serial log; QEMU exit status 33 from the kernel's test exit |
| Serial output proves kernel entry and reports the boot memory map | **PASS** | 32 entries, 202 MiB usable, labelled bootloader-provided |
| Smoke test passes on a real boot | **PASS** | `RESULT: PASS`, 6/6 markers, exit status 33 |
| Smoke test fails its negative control | **PASS** | `RESULT: FAIL` on a missing marker while the same boot reached `BOOT COMPLETE` |
| README states exact commands, prerequisites, limitations | **PASS** | `README.md` |
| Framebuffer output verified by inspection | **PASS** | 1280x800 screenshot captured and viewed |

Additional checks run during review: a boot with `-vga none` (the kernel logs
that no framebuffer was provided, continues on serial, and still reaches
`BOOT COMPLETE`), and a boot with a truncated image (no markers, `[TIMEOUT]`,
harness exits 1, no false pass).

## Not verified

- **The windowed run path.** `scripts/run.sh` launches a QEMU window; this
  session ran the same arguments headless (`--headless`) and did not open or
  look at a window.
- **Any physical machine.** No bare-metal boot, no device support, no claim of
  Radeon or Ryzen support. UEFI framebuffer output is not GPU acceleration.
- **Multiple CPUs.** `-smp 1` only; the kernel does not start application
  processors.
- **Memory above the reported map, BIOS boot, Secure Boot, networking, storage
  beyond loading the kernel image.**

## Risks

The most important unresolved risk is that the kernel has no fault handling and
no page tables of its own. Any bug that faults the CPU (bad pointer, stack
overflow, unsupported instruction) becomes a silent triple fault and a VM reset
with no diagnostic output, and the kernel is still running on page tables that
the bootloader built. That is acceptable for one boot path but it must not
survive M1, because every later subsystem depends on being able to see and
survive faults.
