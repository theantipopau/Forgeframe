# M6 USB (xHCI) input

Forgeframe drives USB keyboards and mice through its own xHCI controller driver
in `kernel/src/usb/`. The driver uses no new crates and no new syscalls; USB
input produces the same `InputEvent` records in the shared input ring as PS/2
input, so the desktop compositor and its shortcuts work unchanged.

**Testing status:** the driver has only been tested against QEMU's emulated
`qemu-xhci` controller, with keyboards and mice directly on root ports and
behind QEMU's `usb-hub` (USB 2.0) device. It has not been tested on real
hardware. QEMU has no USB 3.x hub device model: the USB 3.x hub descriptor,
port status, change bits and SET_HUB_DEPTH path is covered by in-kernel
fixtures and shares the control-transfer, power, reset and enumeration code
with the gated USB 2.0 path, but it is unverified on real hardware.

## Scope

- Controller: PCI class `0C/03/30` (xHCI). The BAR is mapped in the higher-half
  MMIO window, uncached and NX, and verified by a page walk. Firmware ownership
  is taken with the USB Legacy Support handoff before the controller reset.
- Root ports and hubs: each attached root-port device is reset, given a slot,
  addressed, configured, and bound to a boot-protocol HID or hub driver.
- Hubs: class 9, subclass 0, with an interrupt IN endpoint. USB 2.0 (type
  `0x29`) and USB 3.x (type `0x2A`) hub descriptors are parsed as untrusted
  input; the port count is limited to 1..15 so a port fits an xHCI route
  nibble and a two-byte interrupt bitmap. On setup every port is powered with
  `SET_FEATURE(PORT_POWER)` and the hub interrupt bitmap triggers a bounded
  scan: `GET_STATUS`, clear the reported change bits (`C_PORT_*`), reset a
  newly connected port (`SET_FEATURE(PORT_RESET)`), and enumerate the child on
  the reset port. USB 3.x hubs get `SET_HUB_DEPTH`, port power bit 9 and the
  SuperSpeed change-bit set. Hub interrupt transfers use the hub's own
  interrupt endpoint; polling in `service()` is not used.
- Hub topology: children carry an xHCI route string, parent hub slot and port;
  full/low-speed devices behind a high-speed hub get the parent TT hub slot
  and port in their Slot Context. Hub depth is bounded to four tiers below a
  root port (`MAX_HUB_DEPTH = 4`), and the whole device table is bounded to
  eight entries (`MAX_DEVICES = 8`). A hub disconnect tears down its children
  first, deepest first. A malformed descriptor, bad port count, depth limit or
  port error is rejected or logged and leaves the rest of the tree working.
- Keyboard: boot protocol (class 3, subclass 1, protocol 1), 8-byte reports,
  key down/up, modifiers, Caps Lock/Num Lock LEDs through `SET_REPORT`, and
  typematic repeat driven by tick deadlines (also while the system is tickless).
- Mouse: boot protocol (class 3, subclass 1, protocol 2), buttons, dx, dy and
  the wheel when the report carries it.
- Removal and re-insertion: a port disconnect tears down the slot, disables
  it, frees the device's DMA frames and removes the device from the table; the
  remaining device keeps working. The controller and the other device are not
  reset.
- USB mass storage, audio, gamepads, non-boot HID report parsing and hot-plug
  of controllers are out of scope.

## DMA, rings and interrupts

Controller rings use driver-owned DMA frames: DCBAA, command ring, ERST and one
event ring (4 frames). Each device, including each hub, owns 5 frames for its
input/output contexts, EP0 ring, interrupt-IN ring and report/control buffers.
Every field written by the controller (completion codes, slot IDs, endpoint IDs,
lengths, pointers) is checked before use, and both rings are bounded. A ring
that runs out of slots fills the tail with No-Op TRBs and follows a Link TRB
with toggle-cycle; a control transfer that stalls reports on its setup TRB and
is treated as an error, not a timeout.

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

Every controller, hub and device is logged with vendor, product, class and the
bound driver or the reason there is none:

- `FORGEFRAME: m6 usb mmio ... walk=verified`
- `FORGEFRAME: m6 usb controller ... class=0x0c/0x03/0x30 ... irq=msix|msi|intx vector=70 dma-frames=4 bound=xhci`
- `FORGEFRAME: m6 usb device port=N route=0x... depth=N parent-slot=N parent-port=N slot=N speed=... vendor=... product=... class=... interface=... endpoint=... dci=N mps=... interval=... driver=usb-kbd|usb-mouse|usb-hub|none reason=...`
- `FORGEFRAME: m6 usb hub port=N slot=N speed=... vendor=... product=... ports=N superspeed=yes|no characteristics=0x... power-on-good-ms=N current-ma=N driver=usb-hub reason=ok`
- `FORGEFRAME: m6 usb hub-init port=N slot=N ports=N powered=N power-set=yes superspeed=... power-on-good-ms=N status=ok`
- `FORGEFRAME: m6 usb hub-port hub-slot=N port=N action=reset|power|reject status=ok|failed ...`
- `FORGEFRAME: m6 usb hub-error hub-slot=N port=N reason=... action=rescan-root-port`
- `FORGEFRAME: m6 usb device-removed port=N slot=N driver=... reason=... frames-freed=5 slot-disabled=yes`

An absent controller is logged (`FORGEFRAME: m6 usb controller absent ...`) and
boot continues.

## Test-only descriptor injector

The `m6-usb-gate-test` image runs 18 malformed and valid fixtures through a
test-only descriptor/event injector built into the driver's fixture path.
Truncated descriptors, lengths past the end, zero-length descriptors, oversize
`wTotalLength`, bad completion codes, bad slot IDs, unexpected event pointers
and endpoint descriptors with a wrong address are rejected or ignored without a
fault, allocation or leak. Hub fixtures check the class 9 configuration
interface (with and without an interrupt IN endpoint), valid USB 2.0 and USB 3.x
hub descriptors, wrong type, short length, zero and 16-port counts, a length
past the reply, USB 2.0 speeds and change bits, USB 3.x port power and change
mask, truncated port status, route strings, TT fields and the hub depth limit.

## Gate

`scripts/m6_test.py` runs:

- `gate`: the `m6-usb-gate-test` image on QEMU q35 (`usb=off`) with `qemu-xhci`,
  a 4-port `usb-hub` on root port 1, and `usb-kbd` on hub port 1 and
  `usb-mouse` on hub port 2, at 256 MiB and 512 MiB. It checks the hub
  descriptor, `SET_FEATURE(PORT_POWER)` on all four ports, port reset and change
  clearing, route strings (`0x1`, `0x2`) and TT fields. QMP types 2,000
  characters while the mouse moves, checks Caps Lock LED updates, typematic
  repeat, desktop focus/drag/right-click and Shift/Ctrl/Alt/Win shortcuts,
  runtime keyboard and mouse `device_del`/`device_add` behind the hub (three
  removals and re-enumerations with hub port resets), tickless idle and
  frame/heap/DMA leak checks.
- `desktop-ps2` and `desktop-usb`: the desktop image boots to a working desktop
  on a PS/2-only machine and on a USB-only machine with `i8042=off`.
