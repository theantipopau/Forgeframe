# M6 USB (xHCI) input

Forgeframe drives USB keyboards and mice through its own xHCI controller driver
in `kernel/src/usb/`. The driver uses no new crates and no new syscalls; USB
input produces the same `InputEvent` records in the shared input ring as PS/2
input, so the desktop compositor and its shortcuts work unchanged.

**Testing status:** the driver has only been tested against QEMU's emulated
`qemu-xhci` controller. It has not been tested on real hardware. USB hub
support is required before the first bare-metal boot (see `docs/roadmap.md`).

## Scope

- Controller: PCI class `0C/03/30` (xHCI). The BAR is mapped in the higher-half
  MMIO window, uncached and NX, and verified by a page walk. Firmware ownership
  is taken with the USB Legacy Support handoff before the controller reset.
- Root ports only: each attached root-port device is reset, given a slot,
  addressed, configured, and bound to a boot-protocol HID driver.
- **Hubs are out of scope.** Only root ports are enumerated; a hub is logged as
  an unsupported device and is not driven. USB mass storage, audio, gamepads,
  non-boot HID report parsing and hot-plug of controllers are also out of scope.
- Keyboard: boot protocol (class 3, subclass 1, protocol 1), 8-byte reports,
  key down/up, modifiers, Caps Lock/Num Lock LEDs through `SET_REPORT`, and
  typematic repeat driven by tick deadlines (also while the system is tickless).
- Mouse: boot protocol (class 3, subclass 1, protocol 2), buttons, dx, dy and
  the wheel when the report carries it.
- Removal and re-insertion: a port disconnect tears down the slot, disables
  it, frees the device's DMA frames and removes the device from the table; the
  remaining device keeps working. The controller and the other device are not
  reset.

## DMA, rings and interrupts

Controller rings use driver-owned DMA frames: DCBAA, command ring, ERST and one
event ring (4 frames). Each device owns 5 frames for its input/output contexts,
EP0 ring, interrupt-IN ring and report/control buffers. Every field written by
the controller (completion codes, slot IDs, endpoint IDs, lengths, pointers) is
checked before use, and both rings are bounded.

Completion uses MSI-X when the controller exposes it, otherwise MSI or the
legacy line through the IOAPIC. The handler only acknowledges the controller
and notes a wake; all ring processing and event decoding run in the scheduler
loop. Vector 70 is reserved for xHCI completion.

## Real hardware: i8042 probe

Many PCs have no i8042 PS/2 controller. At boot the kernel probes it with a
bounded timeout (controller self-test `0xAA`). If it is absent or silent the
kernel logs

`FORGEFRAME: m3b i8042 probe present=no reason=absent|silent action=continue-usb-only`

and continues with USB input only. It never waits forever for the i8042, and
the boot still reaches the desktop when USB devices are attached.

## Logs

Every controller and device is logged with vendor, product, class and the bound
driver or the reason there is none:

- `FORGEFRAME: m6 usb mmio ... walk=verified`
- `FORGEFRAME: m6 usb controller ... class=0x0c/0x03/0x30 ... irq=msix|msi|intx vector=70 dma-frames=4 bound=xhci`
- `FORGEFRAME: m6 usb device port=N slot=N speed=... vendor=... product=... class=... interface=... endpoint=... dci=N mps=... interval=... driver=usb-kbd|usb-mouse|none reason=...`
- `FORGEFRAME: m6 usb device-removed port=N slot=N driver=... reason=disconnected frames-freed=5 slot-disabled=yes`

An absent controller is logged (`FORGEFRAME: m6 usb controller absent ...`) and
boot continues.

## Test-only descriptor injector

The `m6-usb-gate-test` image runs malformed fixtures through a test-only
descriptor/event injector built into the driver's fixture path. Truncated
descriptors, lengths past the end, zero-length descriptors, oversize
`wTotalLength`, bad completion codes, bad slot IDs, unexpected event pointers
and endpoint descriptors with a wrong address are rejected or ignored without a
fault, allocation or leak.

## Gate

`scripts/m6_test.py` runs:

- `gate`: the `m6-usb-gate-test` image on QEMU q35 (`usb=off`) with `qemu-xhci`,
  `usb-kbd` and `usb-mouse` at 256 MiB and 512 MiB. QMP types 2,000 characters
  while the mouse moves, checks Caps Lock LED updates, typematic repeat, desktop
  focus/drag/right-click and Shift/Ctrl/Alt/Win shortcuts, runtime keyboard and
  mouse `device_del`/`device_add`, tickless idle and frame/heap/DMA leak checks.
- `desktop-ps2` and `desktop-usb`: the desktop image boots to a working desktop
  on a PS/2-only machine and on a USB-only machine with `i8042=off`.
