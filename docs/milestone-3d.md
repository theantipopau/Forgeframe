# Milestone 3D - VFS and FAT32 on virtio-blk

Status: M3D is implemented, verified at 256 MiB and 512 MiB (q35), and
committed as `e09a672`. M3A (`4bed792`), M3B (`163e11d`), the Gate 2
boot screen (`df4cd19`) and M3C (`975bfa67d4dcb8153e203605842741180a4a98a2`) are
committed before it. M3E (exec from disk) is the next slice.

## What M3D adds

- A kernel VFS in `kernel/src/vfs.rs` with mounts at `/`, `/ram` (M3A RAM files,
  read-only) and `/disk` (FAT32 on the M3C modern virtio-blk device, read-write
  when clean). `/disk` is absent from lookups when no valid volume is mounted.
- A FAT32 volume driver in `kernel/src/fat32.rs` built on the existing
  `read_sectors`/`write_sectors` block layer (polled in M3D; M5A adds
  interrupt completion with blocking waits and polling fallback). It implements directory entries,
  VFAT long file names (LFN), 8.3 short names with `~N` collision suffixes,
  file create/read/write/append/truncate, `mkdir`, `rmdir`, `unlink`, rename
  within a volume, `fsync`, clean unmount and dirty-volume read-only mount.
  M5A adds a 32 KiB read-ahead cache (single-cluster and contiguous-chain
  requests up to 32 KiB) and a 64 KiB write-behind cache flushed in bounded
  chunks on capacity pressure, `fsync`, or clean unmount; namespace changes
  discard the caches, and the FAT/directory metadata write-back caches are
  flushed before the data cache's directory entry can be observed.
- Syscalls 10..16 from the single table in
  [`process-model.md`](process-model.md), plus M3D behavior for `open`,
  `read`, `write`, `close`, per-process `cwd`, path normalization, case
  handling, validation and errors.
- A self-contained gate image (`./scripts/build.sh --m3d-gate`) with
  `user/src/m3d.rs`, `kernel/src/m3d_tests.rs` and 34 malformed/positive FAT
  fixture images. A host harness `scripts/m3d_test.py` runs cold, warm, dirty
  and optional normal-shell checks.
- Shell commands in `user/src/m3b.rs`: `dir`/`ls`, `type`/`cat`,
  `copy`/`cp`, `del`/`rm`, `md`/`mkdir`, `rd`/`rmdir`, `ren`/`mv`, `write`,
  `cd`. The shell line limit remains 64 bytes; two-path commands split at the
  first space and skip extra spaces after it.

## Documented scratch disk and limits

| Item | Value |
| --- | --- |
| Scratch image size | **64 MiB** (`67,108,864` bytes) |
| Layout | MBR, one partition type `0x0C` (FAT32 LBA), partition start LBA 2048, 129,024 sectors; whole-disk FAT32 is also accepted |
| Bytes per sector | 512 |
| Sectors per cluster | 1 (512-byte clusters) |
| Cluster count | 126,976 |
| Reserved sectors / FAT size | 32 / 1,008 sectors, 2 mirrored FAT copies |
| Data start LBA | 4096 |
| Root cluster | 2 |
| Free clusters at creation | 1,024 (`filler.bin` leaves exactly 1,024 free clusters so disk-full can be exercised quickly) |
| Fixed timestamp for every FAT entry | **1980-01-01 00:00:00** (DOS date `0x0021`, time `0x0000`) |
| Maximum file size | 64 MiB (`67,108,864` bytes) |
| Maximum path | 128 bytes |
| Maximum name component | 63 UTF-16 code units (at most 5 LFN entries per name) |
| Maximum directory depth | 16 |
| Maximum descriptors | 8 at fd 3..10 |
| Maximum single I/O | 4,096 bytes |
| Supported cluster count bound | FAT32 minimum 65,525 clusters; kernel bound 524,286 |

`scripts/fat32_image.py` creates the fresh 64 MiB image (and malformed fixtures
pack) deterministically. `--dirty` clears the clean-shutdown bit for the
read-only mount probe. The documented host workflow is:

```bash
python scripts/fat32_image.py --out build/m3d-scratch.img
python scripts/m3d_test.py \
    --image build/forgeframe-test-m3d-gate.img \
    --log-prefix build/logs/m3d-gate-256M \
    --memory 256M \
    --scratch build/m3d-scratch.img
```

After the cold and warm boots the script leaves `build/m3d-scratch.img` in
place; it can be inspected on Windows with 7-Zip:

```bash
"C:/Program Files/7-Zip/7z.exe" l -slt build/m3d-scratch.img
```

7-Zip lists every host, created and persisted entry with
`Modified = 1980-01-01 00:00:00`.

## FAT32 rules and untrusted-volume validation

`fat32.rs` treats the disk as untrusted input. Mount validation checks the
MBR/whole-disk layout, MBR partition type `0x0B` or `0x0C`, read-only GPT with
a protective MBR `0xEE` partition and a Forgeframe type GUID (all other GPT
types refused with nothing mounted), BPB signature/geometry, FAT32 minimum cluster count, two FAT
copies, root cluster, FSInfo signatures/hints, directory entry bounds, LFN
ordering/checksums, short-name validity, cluster-chain loops and bounds,
cross-linked chains, lost clusters, and `.`/`..` cluster references. FSInfo
free/next hints are treated as hints only and ignored when they disagree with
the FAT; the mount logs `hints=untrusted-hints-only`.

The 34 fixtures in the gate pack (names and expected results in
`build/user/fat32_bad_manifest.txt`) are:

- `bad-boot-signature` -> `bad-boot-signature`
- `bad-bpb-sector-size` -> `unsupported-sector-size`
- `bad-bpb-sectors-per-cluster` -> `bad-sectors-per-cluster`
- `bad-bpb-reserved-zero` -> `bad-reserved-sectors`
- `bad-bpb-num-fats` -> `bad-num-fats`
- `bad-bpb-root-entries` -> `bad-root-entries`
- `bad-bpb-total16` -> `bad-total16`
- `bad-bpb-fat16-size` -> `bad-fat16-size`
- `bad-bpb-fat32-size-zero` -> `bad-fat-size`
- `bad-bpb-fs-version` -> `bad-fs-version`
- `bad-bpb-fsinfo-sector` -> `bad-fsinfo-sector`
- `bad-bpb-root-cluster` -> `bad-root-cluster`
- `bad-bpb-total-exceeds-disk` -> `total-exceeds-disk`
- `bad-bpb-ext-flags-mirroring` -> `unsupported-mirroring-disabled`
- `too-few-clusters` -> `not-fat32-clusters`
- `bad-fsinfo-signature` -> `bad-fsinfo-signature`
- `fsinfo-lies` -> `ok` (hints ignored, mounted read-only)
- `bad-lfn-checksum` -> `bad-lfn-checksum`
- `bad-lfn-order` -> `bad-lfn-entry`
- `chain-loop` -> `cluster-loop`
- `chain-out-of-range` -> `cluster-out-of-range`
- `chain-to-free` -> `chain-not-allocated`
- `cross-linked` -> `cross-linked-clusters`
- `dirent-cluster-out-of-range` -> `dirent-cluster-out-of-range`
- `dirent-zero-cluster-nonzero-size` -> `file-zero-cluster-nonzero-size`
- `dirent-high-cluster-out-of-range` -> `dirent-cluster-out-of-range`
- `directory-loop` -> `cluster-loop`
- `dotdot-cluster-out-of-range` -> `dirent-cluster-out-of-range`
- `gpt-disk` -> `bad-gpt-revision` (GPT headers are parsed read-only since the NVMe work; see `docs/nvme.md`)
- `mbr-bad-type` -> `unsupported-partition-type`
- `mbr-multiple-partitions` -> `mbr-multiple-partitions`
- `valid-mbr-type-0b` -> `ok` (mounted read-only in the fixture harness)
- `valid-whole-disk` -> `ok` (mounted read-only in the fixture harness)
- `valid-dirty-volume` -> `ok` (dirty=yes, mounted read-only)

All malformed fixtures are refused without a kernel fault and logged with
`expected=<reason> actual=<reason> pass=yes`.

## Paths, names and case

- Per-process `cwd` starts at `/` in each PCB. `chdir` changes it after
  validation. Relative paths resolve against `cwd`; `.` and `..` collapse;
  repeated slashes collapse; trailing slash is removed except for `/`.
- Paths must be non-empty, at most 128 bytes, valid UTF-8, contain no NUL, and
  every component must pass the shared name validator. Name rules reject
  forbidden characters (`< > : " / \ | ? *` and control bytes), trailing dots
  or spaces, path separators in a component, reserved DOS device names
  (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`, with or without
  an extension), and components over 63 UTF-16 units.
- Names are **case-insensitive but case-preserving**: lookups match ASCII and
  Unicode case-folded names, and directory listings return the stored spelling
  (for example `Mixed Case File.txt` and `ReadMe-Long-File-Name-2026.txt`).
- LFN entries carry VFAT checksums; short names are valid 8.3 with `~N`
  collision suffixes when the long name does not fit or collides.

## Syscalls and errors (numbers from the single table)

M3D uses the assigned rows 1, 2, 5, 6 and 10..16 in
[`process-model.md`](process-model.md):

| Number | Call | M3D behavior |
| --- | --- | --- |
| 1 | `write(fd, buf, len)` | RAM/console descriptors as before; `/disk` files write at the descriptor offset (or append) in up to 4,096-byte calls |
| 2 | `read(fd, buf, len)` | `/ram`, root, `/disk` directories and `/disk` files; directories return `-9`; up to 4,096 bytes |
| 5 | `open(path, len, flags)` | flags in `rdx`: `1` read, `2` write, `4` create, `8` truncate, `16` append, `32` directory; flags `0` means read-only; invalid combinations/flags return `-1`; write/create/truncate/append on `/ram` or a read-only volume return `-3` |
| 6 | `close(fd)` | closes any open descriptor; bad/closed fd returns `-1`; exit/fault closes all open descriptors |
| 10 | `unlink(path, len, 0)` | removes a non-directory file, frees its chain, refuses directories with `-9`; missing path `-5` |
| 11 | `mkdir(path, len, 0)` | creates one directory (`.` and `..` populated), parent must exist; existing name `-7`; missing parent `-5`; read-only/`/ram` `-3`; depth beyond 16 `-12` |
| 12 | `rmdir(path, len, 0)` | removes an empty directory only; non-empty `-10`, file `-8`, root/mount `-3`/`-1` |
| 13 | `rename(old, old_len, new, new_len)` | same-volume rename of files or directories; updates `..` on moved directories; cross-volume and `/ram` moves return `-3`; existing target/file-dir mismatch refused; moving a directory beyond depth 16 `-12` |
| 14 | `fsync(fd)` | flushes a writable disk file's data/FAT/directory state and FSInfo free count/hint to the device; bad/closed/directory fd `-1`, RAM file or read-only descriptor/volume `-3` |
| 15 | `chdir(path, len, 0)` | sets the per-process absolute cwd to a validated existing directory; missing `-5`, file `-8` |
| 16 | `readdir_fd(fd, index, buf, len)` | reads entry `index` from an open directory descriptor into a length-prefixed name buffer; EOF returns `0`; buffer too small `-1`; bad index/fd/pointer validated |

Documented negative errors: `-1` invalid argument, `-2` bad pointer, `-3` not
permitted (read-only filesystem/volume or write on a read-only descriptor),
`-5` not found, `-6` descriptor table full, `-7` already exists, `-8` not a
directory, `-9` is a directory, `-10` directory not empty, `-11` no space,
`-12` too large (including directory depth beyond 16), `-14` I/O error. User pointers are validated before any copy;
none of these errors faults the kernel.

## Write safety, locking, clean unmount and dirty volumes

- **Dirty bit and mount mode.** A read-write mount clears the FAT clean-shutdown
  bit (`0x0800_0000` in entry 1 of both FAT copies) before serving writes. A
  volume whose clean bit is clear at mount is mounted **read-only**
  (`write-protect=yes`, `action=read-only`) without any fsck or repair, and its
  bytes are never modified (verified by whole-image SHA-256 equality).
- **Ordered writes.** File data clusters are written first, then both FAT
  copies are updated, then the directory entry is updated. Truncate updates
  the directory size/chain order consistently. Deletion marks the directory
  entry deleted first, then frees the chain in both FAT copies. Both FAT copies
  are kept mirrored and checked (`copies-match=yes` at the end of every gate
  run).
- **Disk full.** Cluster allocation checks both FATs and the real free count;
  running out returns `-11` (`E_NO_SPACE`) without corrupting existing data.
  Deleting the full file makes the space available again and a rewrite
  succeeds (tested with 512-byte writes until full: `fill-bytes=521216
  error=-11`).
- **fsync.** Syscall 14 rejects bad/closed/directory descriptors with `-1`
  and RAM files or read-only disk descriptors/volumes with `-3`. For a writable
  disk file it forces the file's data/FAT/directory updates to the block device
  and rewrites FSInfo's real free count and next-free hint in both FSInfo
  sectors without changing the clean bit. Clean unmount also flushes both FAT
  copies and FSInfo. The depth limit of 16 is enforced on `mkdir` and on
  directory `rename` (including the moved subtree's height), returning `-12`.
- **Clean unmount.** The gate calls `fat32::unmount_clean()`: it writes the
  clean bit to both FAT copies, persists FSInfo, logs
  `clean-bit=set clean-copies=2 ... dirty=no`, and then the host verifies the
  image with 7-Zip and the independent FAT checker.
- **Kernel filesystem lock.** One kernel filesystem lock serialises VFS/FAT
  operations. A process that finds the lock held blocks in the scheduler in
  state `blocked-fs-lock` with its request recorded; it does not spin and does
  not hold the lock across a return to user mode. When the holder releases the
  lock the waiter resumes and completes (the gate holds the lock from the
  kernel, spawns a waiter, proves it blocked with `spinning=no`, then releases
  it; the waiter's `mkdir` succeeds and cleans up). No allocation happens in
  interrupt context; virtio-blk is synchronous to the syscall caller (M3D
  polled it; M5A blocks in `BlockedDisk` for an MSI-X/INTx completion or the
  bounded polling fallback).

## Shell commands

`user/src/m3b.rs` adds the M3D commands while keeping the 64-byte line limit:

| Command | Aliases | Arguments | Behavior |
| --- | --- | --- | --- |
| `dir` | `ls` | `[path]` | list a directory (default current directory) |
| `type` | `cat` | `<file>` | print a file |
| `copy` | `cp` | `<src> <dst>` | copy a file through 4 KiB user buffers (creates/truncates destination) |
| `del` | `rm` | `<file>` | delete a file |
| `md` | `mkdir` | `<dir>` | create a directory |
| `rd` | `rmdir` | `<dir>` | remove an empty directory |
| `ren` | `mv` | `<old> <new>` | rename on the same volume |
| `write` | - | `<file> <text>` | create/truncate a file and write the remaining text bytes (no newline added) |
| `cd` | - | `[path]` | change the current directory; no argument returns to `/` |

The two-path commands split at the first space and skip extra spaces after it.
The normal shell is tested by `scripts/m3d_test.py --shell-image` over `/ram`
and `/disk` with a fresh scratch image, including error messages, case
preservation, relative paths after `cd`, and a host-visible result file.

## Verification

- `./scripts/build.sh --m3d-gate` builds the gate image; the normal
  `./scripts/build.sh` builds the shell image. Builds have zero warnings.
- `python scripts/m3d_test.py --image build/forgeframe-test-m3d-gate.img
  --log-prefix build/logs/m3d-gate-256M --memory 256M --scratch
  build/m3d-scratch.img` runs cold boot (exit 67 = `(0x21<<1)|1`), host 7-Zip
  and FAT audits, warm boot on the same image (exit 67), dirty read-only boot
  (exit 69 = `(0x22<<1)|1`), and with `--shell-image` the normal shell session.
- Gate log contracts include: `FORGEFRAME: M3D PASS checks=46/46
  fixtures=34/34 ... state=cold|warm ...`, `m3d fat fixture` lines for all 34
  fixtures, `m3d fs-lock` blocked/completed probe, `m3d wave` baseline checks
  (frame/heap equal, `live=0 zombies=0 table-occupied=0`), `NO-LEAK`,
  `m3d fat unmount clean-bit=set ...`, and `m3d gate exit via port 0xf4
  code=0x21` (or `0x22` for the dirty probe). Cold/warm persist
  `Forgeframe Created.txt`, `Forgeframe Long Directory Name 2026/Persisted Long
  File Name 2026.txt`, `Parallel Alpha.bin`, `Parallel Beta.bin` and
  `Fault Open File.txt`; the user checks cover case/forbidden/reserved/path
  limits, open flags/errors, pointers/lengths/fds, `fsync` contracts
  (bad/closed/directory `-1`, RAM/read-only `-3`, writable disk success), the
  16-level depth limit on `mkdir` and directory rename (including moved subtrees),
  self/descendant directory rename refusal with `-1` and an unchanged volume,
  read-only and cross-volume rules, cwd/relative/dotdot, truncate/rename/delete/mkdir/rmdir, disk full,
  two concurrent writers, a divide-error fault with an open fd (closed
  automatically) and mandatory clean unmount.
- Host checks (`scripts/m3d_test.py`) verify all 9 seeded files by FNV-1a 64
  hashes after extraction, every new/persisted file's exact content, exact
  directory sets (no leftovers), the fixed timestamp in 7-Zip's `-slt` output,
  both FAT copies equal, clean bit set, FSInfo free count matching the FAT
  count and next-free hint valid, every allocated cluster reachable from the
  root (no lost/cross-linked clusters), and that a dirty mount leaves the
  whole image byte-identical. It also runs the standalone independent checker
  `python scripts/fat32_check.py build/m3d-scratch.img` (BPB/FAT/chain/LFN and
  timestamp audit, run at the end of each cold/warm phase). The harness also
  checks M3A/M3B/M3C gates remain green: M3A paths were moved under `/ram` and
  updated for the unified VFS path rules (128-byte limit, relative paths and
  `..` normalization); M3B shell tests use `/ram` paths.
- Full `scripts/test.sh` result for M3D: every gate M0..M3D passes
  at 256 and 512 MiB with zero compiler warnings; the M3D host harness reports
  109/109 checks per memory size (cold+warm+host+dirty) and 138/138 with the
  normal-shell check, while the kernel gate reports 46/46 checks, 34/34
  fixtures and 7 process waves.

## Out of scope

M3D deliberately does not implement: FAT12/FAT16, exFAT, NTFS, GPT or
partition-table editing (read-only GPT parsing was added with the NVMe work;
see `docs/nvme.md`), `mkfs`/format, fsck repair (malformed volumes are
refused; dirty volumes are mounted read-only with no automatic repair),
journaling, file attributes/timestamps other than the fixed 1980-01-01
timestamp, permissions/ACLs, symbolic or hard links, sparse files, multiple
disk devices or multiple FAT volumes, dynamic mount/unmount syscalls, raw block
access for normal processes, `exec`/argument pages, pipes, redirection,
environment variables, a GUI file manager/desktop, interrupt-driven virtio-blk
completion (MSI-X/IOAPIC), multiple virtqueues, AHCI, USB, MSI-X, or SMP.
NVMe, read-only GPT and mount write rules are covered by `docs/nvme.md`.
`C:\` drive letters and Windows backslash/drive mapping are **planned only and
not implemented**; the native namespace is `/`, `/ram` and `/disk`.

M3D is committed as `e09a672` and pushed to `origin/main`.
