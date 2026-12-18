# Milestone 3C - PCI enumeration and modern virtio-blk

Status: M3C is implemented and verified at 256 MiB and 512 MiB and committed as
`975bfa67d4dcb8153e203605842741180a4a98a2`. M3A (`4bed792`), M3B (`163e11d`)
and the Gate 2 real-logo boot screen (`df4cd19`) are committed before it. M3C
kept a disk driver only; M3D now adds the VFS and FAT32 on top of it and is
committed as `e09a672` after verification at 256 MiB and 512 MiB
(see `docs/milestone-3d.md`). M3C itself has no MSI-X, no multiple queues, no
AHCI, no NVMe, no USB and no SMP.

## What M3C adds

- **ACPI MCFG parsing (untrusted input).** `kernel/src/acpi.rs` now scans every
  SDT entry for an `MCFG` table in addition to MADT and parses it with the same
  bounded scratch copy. `parse_mcfg` checks the signature, declared length,
  checksum, reserved header bytes, 16-byte allocation stride, bounded
  allocation count (`MAX_MCFG_ALLOCATIONS = 8`), zero allocation reserved
  dwords, non-zero page-aligned ECAM bases, ordered bus ranges, 52-bit physical
  address bounds and address overflow. A missing or invalid table logs the
  reason and falls back to legacy PCI configuration ports `0xCF8`/`0xCFC`.
- **PCI enumeration.** `kernel/src/pci.rs` uses ECAM when a valid segment-0 MCFG
  window is present (mapped as 2 MiB pages at `0xffffffffd0000000` with
  PCD+PWT uncached, NX, supervisor-only and page-walk verification), otherwise
  legacy mechanism #1. Every function from bus 0..255 is scanned. Every device
  is logged with segment:bus:device.function, vendor, device, subsystem,
  class/subclass/prog-if, header type, state, driver and a stable reason
  (`no-driver`, probe failure code, or `ok`). The device table holds up to 64
  devices and logs skipped overflow.
- **Modern virtio-blk (virtio 1.x PCI transport).** `kernel/src/virtio_blk.rs`
  binds vendor `0x1af4` device `0x1042` (`disable-legacy=on`). It walks the
  bounded PCI capability list for common cfg (type 1), notify cfg (type 2 with
  notify multiplier) and device cfg (type 4), ignores unrelated vendor
  capabilities such as PCI_CFG (type 5), maps only the referenced BAR pages at
  `0xffffffffc0000000 + bar * 16 MiB` with 4 KiB uncached/NX supervisor pages
  verified by the page walker, and enables memory space plus bus mastering with
  read-back.
- **Feature negotiation and one queue (polled in M3C).** Only `VIRTIO_F_VERSION_1`
  (bit 32) is accepted. Queue 0 is selected, sized to `min(device max, 16)` and
  requires a power-of-two size >= 4. M3C completion was **polled** (no
  interrupts, no MSI-X); M5A replaces this with MSI-X preference, INTx through
  the IOAPIC, and polling only as fallback. The bounded 5,000,000-spin timeout
  remains on the polling path; the notify offset is checked
  against the mapped notify capability length. A timeout, device status
  failure, bad used index/descriptor id, or wrong used length marks the driver
  faulted and logs a stable reason; all further requests return `NotReady`
  until teardown resets the device and frees its frames.
- **DMA ownership and untrusted-device bounds checks.** Twelve frames per device
  (descriptor table, avail ring, used ring, control/header/status and eight data
  frames) are allocated from M1B frames, recorded in the driver's `frames[]` and
  `owned_count`, zeroed, and only their physical addresses are given to the
  device. A request chains the header, up to eight data descriptors and the
  status descriptor, so it may carry up to 64 sectors / 32768 bytes; the
  avail and used ring indices stay inside `queue_size`; the driver checks used
  index == target, descriptor id == 0, used length == expected completion
  length (data + status for reads, status only for writes) and block status ==
  0 before copying data. Teardown resets the device (status 0), disables the
  queue, frees all twelve frames and logs `frames-freed=12 owned-remaining=0`.
- **Documented request errors.** `BlkError` refuses not-ready, zero length,
  misaligned buffer, too-large, past-end (including LBA overflow), device
  error/status failure, bad device response and timeout. The test-only syscall
  maps them to stable negative values; the userspace copy checks add
  `E_BAD_POINTER = -2`.

| Error condition | Kernel error | `SYS_BLOCK` return |
| --- | --- | --- |
| LBA at/after capacity or LBA+count overflow | `PastEnd` | `-4` |
| Zero sectors / zero-byte buffer | `ZeroLength` | `-5` |
| Buffer pointer or length not 512-byte aligned | `MisalignedBuffer` | `-6` |
| Device status failure or dishonest used entry | `DeviceError` / `BadDeviceResponse` | `-7` |
| Completion timeout | `Timeout` | `-8` |
| Driver not initialised or faulted | `NotReady` | `-9` |
| More than 8 sectors on `SYS_BLOCK`, or more than 64 sectors / 32768 bytes in the driver | `TooLarge` | `-10` |
| User buffer outside the mapped user range | syscall copy check | `-2` |

- **Gate-only sector syscall.** `SYS_BLOCK = 0x7F00` lives in the reserved
  test range `0x7F00..=0x7FFF` and is compiled only with the `m3c-gate-test`
  feature. Normal and all older test images do not compile the dispatch arm or
  the constants, so normal processes cannot access the raw disk. The gate
  variant accepts `op=0` read or `op=1` write, an LBA, a sector count 1..8 and a
  512-byte-aligned user pointer. It copies through a 512-aligned kernel stack
  buffer and validates the user range before copying. Kernel callers of
  `read_sectors`/`write_sectors` get the same documented errors. On a normal
  build the hidden `syscheck` shell hook calls both the old number 9 and the
  new test-range number `0x7F00`; both return `-1` invalid argument and the
  normal kernel has no `syscall_block`/`BlockBuffer` symbol.
- **User gate program and harness.** `user/src/m3c.rs` (`m3c.elf`) writes pattern
  A at LBA 16 (8 sectors), pattern B at LBA 24 (1 sector) and a marker at LBA
  128 (1 sector), reads each back and compares it, then exits 0. On a reboot
  with the same scratch disk it sees the non-zero marker, verifies it and both
  patterns, and reports `state=warm persisted=yes`. It also exercises every
  documented bad request through `SYS_BLOCK`. `scripts/m3c_test.py` creates a
  fresh zeroed 4 MiB scratch image in a temporary directory for each invocation
  and boots three times: cold with the scratch disk, warm reboot with the same
  scratch disk, and absent with no virtio-blk device. It hashes the boot image
  before and after all boots (must be unchanged), checks the scratch hash
  changed only on the cold boot, and never opens a host disk or the boot image
  for writing.

## QEMU facts from the gate logs

Pinned QEMU machine `pc` (i440fx), 256 MiB and 512 MiB, `-cpu qemu64,+smep,+smap`,
TCG, boot image on IDE index 0, scratch image attached only as
`virtio-blk-pci,disable-legacy=on`. The `pc` machine has no MCFG table, so the
normal gate boots exercise the legacy fallback:

- `FORGEFRAME: m3c acpi mcfg=absent action=legacy-fallback`
- `FORGEFRAME: m3c pci enumerate source=legacy bus-scan=0..255`
- PCI devices (7):
  - `0000:00:00.0` `8086:1237` class `06.00` host bridge, `driver=none reason=no-driver`
  - `0000:00:01.0` `8086:7000` class `06.01` ISA bridge, `driver=none reason=no-driver`
  - `0000:00:01.1` `8086:7010` class `01.01` IDE, `driver=none reason=no-driver`
  - `0000:00:01.3` `8086:7113` class `06.80` ACPI bridge, `driver=none reason=no-driver`
  - `0000:00:02.0` `1234:1111` class `03.00` VGA, `driver=none reason=no-driver`
  - `0000:00:03.0` `8086:100e` class `02.00` NIC, `driver=none reason=no-driver`
  - `0000:00:04.0` `1af4:1042` class `01.00` virtio-blk, `state=bound driver=virtio-blk reason=ok`
- The absent boot has the same 6 non-virtio devices and logs
  `FORGEFRAME: m3c virtio-blk absent reason=no-device driver=none-first-probe source=legacy`
  followed by the gate's `action=skip-tests` and a PASS summary with
  `virtio-blk=absent ... no-leaks=yes`.
- The bound device logs:
  `m3c mmio device=0000:00:04.0 bar=4 phys=0x8000000000 virt=0xffffffffc4000000 pages=4 pcd=yes pwt=yes nx=yes user=no uncached=yes verified=yes`,
  `m3c pci command ... memory=yes bus-master=yes readback=yes`,
  `device-features=0x0000010130006e54 guest-features=0x0000000100000000 feature-version-1=yes queue=0 queue-size=16`,
  twelve DMA frames (`desc=0x134000 avail=0x135000 used=0x136000 control=0x137000 data=0x138000`, followed by seven more data frames),
  `capacity-sectors=8192 completion=polled polled=yes dma-frames=12 owned=yes`
  (M5A logs additional `irq=`, `irq-vector=68`, `fallback-reason=` and
  `msix-entries=` fields, and `completion=msix|intx` when an interrupt is bound).
- Teardown: `reset=yes device-status=0 frames-freed=12 owned-remaining=0 pass=yes`.
- No-leak: `free-frames-before=51018 free-frames-after=51018 free-frames-equal=yes ... heap-in-use-before=0 heap-in-use-after=0 heap-in-use-equal=yes table-occupied=0 live=0 zombies=0 pass=yes`
  (256 MiB; the corresponding 512 MiB values are equal to its own baseline).

The 256 MiB **q35** boot (`--machine q35`) exercises the MCFG/ECAM path:

- `m3c acpi mcfg-address=0xfe63000 mcfg-length=60 allocations=1 checksums=ok`,
  allocation `base=0xe0000000 segment=0 start-bus=0 end-bus=255`.
- `m3c pci ecam map base=0xe0000000 virt=0xffffffffd0000000 bytes=268435456 pages-2m=128 segment=0 bus-range=0..=255 pcd=yes pwt=yes nx=yes user=no walker=verified`.
- `m3c pci enumerate source=ecam bus-scan=0..255` with 7 devices; the virtio
  device is `0000:00:03.0` and is bound to virtio-blk; cold, warm and absent
  boots all exit 65 with the PASS summary and no leaks.

## MCFG fixtures

`kernel/src/m3c_tests.rs` runs 13 MCFG fixtures as untrusted input without a
fault (each must return the exact stable reason):

1. `bad-signature` -> `mcfg-bad-signature`
2. `bad-checksum` -> `mcfg-bad-checksum`
3. `truncated` (40-byte slice) -> `mcfg-truncated`
4. `bad-length` (declared length past slice) -> `mcfg-truncated`
5. `bad-reserved` (non-zero header reserved bytes) -> `mcfg-bad-reserved`
6. `misaligned-base` (`0xb0000100`) -> `mcfg-misaligned-base`
7. `zero-base` -> `mcfg-bad-base`
8. `bad-bus-range` (start 5 > end 4) -> `mcfg-bad-bus-range`
9. `bad-allocation-reserved` (non-zero allocation reserved dword) ->
   `mcfg-bad-allocation-reserved`
10. `bad-allocation-size` (length 45) -> `mcfg-bad-allocation-size`
11. `no-allocations` (length 44) -> `mcfg-no-allocations`
12. `too-many-allocations` (9 entries) -> `mcfg-too-many-allocations`
13. `valid` (one segment-0 window, buses 0..255) -> `ok`

## Verification

Commands run from the repository root:

```bash
./scripts/build.sh --m3c-gate
python scripts/m3c_test.py --image build/forgeframe-test-m3c-gate.img \
    --log-prefix build/logs/m3c-256M --memory 256M --timeout 120
python scripts/m3c_test.py --image build/forgeframe-test-m3c-gate.img \
    --log-prefix build/logs/m3c-512M --memory 512M --timeout 120
python scripts/m3c_test.py --image build/forgeframe-test-m3c-gate.img \
    --log-prefix build/logs/m3c-q35 --memory 256M --machine q35 --timeout 120
./scripts/test.sh
```

`scripts/m3c_test.py` asserts the boot markers, all 13 MCFG fixtures, every PCI
device record, the ECAM/legacy source, BAR walker attributes, command register
read-back, feature negotiation, queue size, five DMA frame addresses, driver
error contract, user patterns/persistence/error returns, teardown reset/free,
NO-LEAK baseline equality, one PASS summary and exit status 65, with no PANIC,
FATAL or ring-0 exception. It prints the PCI device list and the boot-image
SHA-256 before/after equality. The gate is part of `scripts/test.sh` (256 MiB and
512 MiB plus the 256 MiB q35 ECAM boot), so every M0-M3B test and the x2APIC
`-cpu max` gate runs again before M3C.

## Next slice

**M3D: VFS and FAT32 on virtio-blk (committed as `e09a672`).**
This was the M3C handoff plan; the completed slice is documented in
`docs/milestone-3d.md`. It uses the M3C `read_sectors`/`write_sectors` driver
and adds `/`, `/ram` and `/disk`, FAT32 mount/file create/read/write, directory
entries, untrusted-volume validation, clean unmount, fixed timestamps, syscalls
10..16 and shell file commands. Raw disk access stays behind kernel filesystem
syscalls; normal processes see only filesystem syscalls. Multiple virtio
queues, MSI-X, AHCI, NVMe, USB and SMP remain out of scope. **Next: M3E, exec
from disk.**
