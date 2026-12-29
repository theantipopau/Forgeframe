# NVMe, read-only GPT and mount write protection

Status: implemented and QEMU-verified with the pinned OVMF and Limine at 256
and 512 MiB. Real NVMe hardware is unverified. AHCI/SATA is implemented and
QEMU-verified separately; VirtualBox and VMware are untested, see
[`docs/virtualbox.md`](virtualbox.md).

## Scope

The storage stack has a shared block layer (`kernel/src/block.rs`), the modern
virtio-blk driver and an NVMe driver (`kernel/src/nvme.rs`). Modern virtio-blk
is preferred when both devices are present; NVMe is the fallback. Both expose
the same sector interface and `BlkError` values.

On an NVMe-only boot the kernel:

1. Binds PCI function class `01/08/02` (mass storage, NVM, NVMe).
2. Resets the controller, sets up admin and one I/O queue pair of depth 16,
   and identifies the namespace and controller.
3. Reads the partition table read-only and validates the FAT32 volume.
4. Decides writability and applies physical-disk write protection before any
   possible metadata write.
5. Mounts the volume read-only or read-write and logs the decision.

When no NVMe controller is present the boot continues normally and logs
`nvme absent reason=no-device`.

## Driver limits and behaviour

| Item | Behaviour |
| --- | --- |
| Controllers / namespaces | One controller, one active namespace |
| Queue depth | Admin 16, I/O 16 |
| Logical block size | 512 bytes; any other LBA format is refused with `unsupported-lba-format` |
| Maximum request | 4096 bytes (eight sectors) |
| DMA ownership | Five 4 KiB frames allocated at init, all freed at teardown |
| Completion | MSI-X or INTx with a single vector; polling with `forgeframe.blk=poll` |
| PRP | `plan_prp(prp1, bytes)`: one page uses PRP1 only, a two-page request puts the next page in PRP2, longer requests return `prp-list-required`, misaligned PRP1 returns `misaligned-prp1` |
| Serial | Identify Controller (CNS 1), bytes 4..24, trailing spaces/NULs trimmed; printable ASCII only, otherwise reported empty |
| Errors | CQE phase, CID and status and controller status are checked; every command is bounded by a timeout |
| Timeout | Marks the driver faulted, refuses later requests with `NotReady` until reset and reinit; teardown resets the controller and frees all frames |
| Flush | NVMe Flush command; `block::flush()` is a no-op success for virtio-blk |

The hardware I/O path uses a page-aligned 4096-byte data frame, so all
hardware requests are one PRP entry. The PRP planner is still exercised by
five host-independent fixtures: `single-page`, `partial-page`, `two-page`,
`prp-list-required` and `misaligned-prp1`.

## Read-only GPT parsing

The GPT parser (`kernel/src/fat32.rs`) treats the disk as untrusted input and
never writes it. A protective MBR partition type `0xEE` selects the GPT path.
The primary GPT header and entry array are validated for signature, revision,
header size, CRCs, reserved field, current/backup LBAs, usable range, entry
LBA, entry count, entry size and partition range. Partition attribute bit 60
marks the partition read-only.

Only a partition with the Forgeframe type GUID is mounted. Every other type
is ignored: an EFI System Partition on the release disk, and Windows-style
EFI System, Microsoft Reserved, Microsoft basic-data/NTFS and Recovery
partitions on a real PC. If no entry has the Forgeframe GUID, nothing is
mounted and the boot logs `reason=gpt-no-forgeframe-partition`. A disk never
mounts a partition only because it is the single "data" entry. More than one
Forgeframe partition is refused with `gpt-multiple-partitions`.

| Type | GUID (mixed endian text form) | On-disk bytes 0..16 |
| --- | --- | --- |
| Forgeframe data | `F08E6A52-4B1D-4C8E-9A37-6D2F1C5B8E40` | `52 6a 8e f0 1d 4b 8e 4c 9a 37 6d 2f 1c 5b 8e 40` |

The GPT probe reports `forgeframe_type` only for the Forgeframe GUID. An MBR
partition with type `0x0B` or `0x0C` remains supported on virtio-blk.

`scripts/fat32_image.py --gpt` writes a Forgeframe-GUID partition;
`--gpt-windows-layout` writes a Windows-style layout (ESP, MSR, NTFS basic
data, recovery) with no Forgeframe partition; `--gpt-read-only` sets the GPT
read-only attribute bit.

## Mount rules

Writability is decided before any write and protection is applied once. The
block layer refuses every NVMe write outside the active partition window or
when the mount is read-only with `WriteProtected`, before a device command is
issued. A read-only mount writes nothing at all: not the FAT clean/dirty bit,
not FSInfo, not directory data; the image is byte-identical after the mount
and a full directory walk.

The rules are evaluated in this order:

| Order | Condition | Result | `reason=` |
| --- | --- | --- | --- |
| 1 | Fixture validation, not the runtime mount | Read-only | `fixture` |
| 2 | Volume dirty (FAT clean-shutdown bit clear) | Read-only | `dirty-volume` |
| 3 | GPT read-only attribute bit 60 set | Read-only | `read-only-attribute` |
| 4 | Protected-backend mount is not a Forgeframe-GUID GPT partition (for example an MBR or whole-disk mount) | Read-only | `partition-type-not-forgeframe` |
| 5 | NVMe and `forgeframe.nvme_write=` is absent or empty | Read-only | `serial-option-absent` |
| 6 | NVMe and option serial does not match the controller serial byte for byte | Read-only | `serial-mismatch` |
| 7 | NVMe, Forgeframe GUID and exact serial match | Read-write | `serial-match` |
| 8 | Virtio-blk, clean volume | Read-write | `virtio-blk` |

For NVMe read-write mounts, the mount clears the FAT clean-shutdown bit in both
FAT copies and logs `dirty-bit=set clean-before=no`. Clean shutdown sets the
bit in both copies, updates FSInfo and logs `dirty-bit-cleared=yes`. If the
dirty-bit write fails, the mount restores read-only and fails; it never relaxes
protection around the mount.

`forgeframe.nvme_write=<serial>` is a boot command-line option whose value is
compared byte for byte with the trimmed Identify Controller serial (for
example `forgeframe.nvme_write=FFNVME01` for the QEMU test disk). Without that
exact option match, every NVMe volume mounts read-only.

The kernel logs the decision once on an NVMe mount:

```text
FORGEFRAME: nvme mount-rule source=gpt partition-lba=2048 partition-sectors=128991 forgeframe-guid=yes serial=FFNVME01 option=present serial-match=yes write-protect=no action=read-write reason=serial-match
```

Read-only mounts also log the reduced gate path and `NVME RO PASS checks=3/3`.

## Gate

`scripts/build.sh --nvme-gate` builds the `qemu-test-exit,nvme-gate-test`
kernel and `scripts/nvme_test.py` boots it with a fresh 64 MiB GPT FAT32
scratch disk attached as a QEMU NVMe device (`serial=FFNVME01`). The gate runs
at 256 and 512 MiB of guest RAM:

- **Cold and warm read-write boots** with `forgeframe.nvme_write=FFNVME01`:
  mount, dirty-bit set, 20 GPT fixtures, 5 CQE fixtures, 5 PRP fixtures,
  past-end/zero-length/misaligned/too-large refusals, last sector and last
  4096-byte block reads, write protection outside the partition, raw 512-byte
  and 4096-byte write/read/flush/restore inside the partition, timeout
  fail-closed and reset/reinit recovery, user VFS file create/fsync/readback
  (cold) and persistence check (warm), clean unmount, teardown, no leaks.
- **Polled boot** with `forgeframe.blk=poll
  forgeframe.nvme_write=FFNVME01`.
- **Read-only boots:** GPT read-only attribute (matching serial) and
  mismatched serial (`forgeframe.nvme_write=FFNVME99`). Each proves the
  read-only mount rule, full directory walk, writes refused inside and outside
  the partition, and a byte-identical scratch image on the host after the
  boot.
- **Windows-style layout boot:** a GPT disk with EFI System, Microsoft
  Reserved, NTFS basic data and Recovery entries and no Forgeframe partition.
  Nothing mounts, the boot logs `reason=gpt-no-forgeframe-partition`, every
  write is refused and the scratch image stays byte-identical.
- **Absent-device boot:** no controller, no driver init or teardown, gate exits
  with the absent code.

The host harness independently checks the scratch image outside the partition
and reads the FAT clean-shutdown bit in both copies after cold, warm and
read-only boots. Reported checks: `NVME PASS checks=36/36` for cold and warm
(`35/35` polled, which omits the interrupt check) and `NVME RO PASS checks=3/3`
for each read-only boot. The Windows-style layout boot logs
`nvme gate unmounted ... pass=yes` and exits with the gate status.

Run the gate directly:

```bash
./scripts/build.sh --nvme-gate
./scripts/build-user.sh
python scripts/nvme_test.py \
    --image build/forgeframe-test-nvme-gate.img \
    --log-prefix build/logs/nvme-gate-256M \
    --memory 256M --timeout 120
python scripts/nvme_test.py \
    --image build/forgeframe-test-nvme-gate.img \
    --log-prefix build/logs/nvme-gate-512M \
    --memory 512M --timeout 120
```

Or run it as part of the suite with `bash scripts/test.sh --only NVME`.
