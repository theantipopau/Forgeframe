# Milestone 3A - Read-only RAM filesystem

Status: M3A is implemented and verified at 256 MiB and 512 MiB and committed as
`4bed792`. M3 remains **in progress**: M3B adds keyboard/serial console input
and a built-in shell (committed as `163e11d`; see `docs/milestone-3b.md`),
M3C adds PCI enumeration and modern virtio-blk (committed as `975bfa6`; see
`docs/milestone-3c.md`), and M3D adds the VFS and FAT32 on virtio-blk
(implemented and verified, left uncommitted; see `docs/milestone-3d.md`). M3D
mounts the RAM files at `/ram` and applies the unified 128-byte path rules
(relative paths and `.`/`..` normalization); the M3A gate tests were updated for
those rules. M2B's static ELF64 loader remains the only process-creation path.

## What M3A adds

- A small read-only file image, `FFRAMFS1`, generated on the host by
  `scripts/ramfs_image.py` from the four files in `user/ramfs/` and embedded in
  the kernel with `include_bytes!`.
- Kernel validation of that image at boot as untrusted input. Nothing in the
  image is trusted until every header, entry, name and data range has been
  checked. A malformed embedded image prints a `FATAL` line and stops the boot.
- A test-only pack of 21 deliberately malformed images. The M3A gate validates
  each one at boot and requires the matching stable refusal reason, with no
  kernel fault.
- Three syscalls: `open(path, len)`, `read(fd, buf, len)` and `close(fd)`.
- A bounded per-process file-descriptor table with automatic close on normal
  exit and on a fault.
- No write or create path. The filesystem is read-only.

No keyboard driver, writable disk, shell, fork, or new process-creation path is
added in this slice.

## Syscall ABI

Numbers in `rax`; arguments in `rdi`, `rsi`, `rdx`; return value in `rax`.
Success returns a non-negative value; errors return a negative code.

| Number | Call | Arguments | Success | Documented errors |
| --- | --- | --- | --- | --- |
| 2 | `read(fd, buf, len)` | `rdi` fd, `rsi` user buffer, `rdx` length | bytes copied (`0` at EOF) | `-1` invalid/closed fd or `len > 4096`; `-2` bad buffer pointer |
| 5 | `open(path, len)` | `rdi` user path pointer, `rsi` byte length | fd in `3..10` | `-1` bad path; `-2` bad path pointer; `-5` not found; `-6` fd table full |
| 6 | `close(fd)` | `rdi` fd | `0` | `-1` invalid or already-closed fd |

Existing syscalls keep their numbers (`exit=0`, `write=1`, `yield=3`,
`wait=4`). A planned `map` syscall moves to number 9 (M3B adds `readdir=7` and
`sysinfo=8`). `write` to any descriptor
other than serial fd 1 returns `-3` (`E_NOT_PERMITTED`), including a write to an
open file descriptor. Unknown syscall numbers still return `-1`.

`read` and `open` are available only to scheduled processes. `hello` (the
pre-scheduler M2A process) gets `-3` from them.

## Image format

All integers are little-endian. The image is embedded in the kernel and its
length is `total_size`.

Header, 32 bytes at offset 0:

| Offset | Size | Field | Value |
| --- | --- | --- | --- |
| 0 | 8 | `magic` | `FFRAMFS1` |
| 8 | 4 | `version` | `1` |
| 12 | 4 | `file_count` | `1..32` |
| 16 | 4 | `entries_offset` | `32` |
| 20 | 4 | `data_offset` | aligned start of file data |
| 24 | 4 | `total_size` | exact image length in bytes |
| 28 | 4 | `reserved` | `0` |

File entry, 24 bytes each, starting at offset 32:

| Offset in entry | Size | Field | Rule |
| --- | --- | --- | --- |
| 0 | 4 | `name_offset` | inside the names area |
| 4 | 2 | `name_len` | `1..64` |
| 6 | 2 | `flags` | `0` (read-only, no other bits) |
| 8 | 4 | `data_offset` | at or after `data_offset`, inside image |
| 12 | 4 | `data_len` | file length in bytes |
| 16 | 8 | `reserved` | `0` |

The names area follows the entries and ends at or before `data_offset`. Data
ranges must be inside the image and must not overlap each other (zero-length
files may share a boundary). Names must be valid UTF-8, contain no `/`, NUL or
`..`, and be unique.

The embedded image is 717 bytes and contains four root-level files:

| Name | Bytes | FNV-1a 64 |
| --- | --- | --- |
| `hello.txt` | 52 | `0xd3db6f9fa28f3f66` |
| `notes.txt` | 221 | `0x96288bdc501a2f92` |
| `data.bin` | 272 | `0x4df3064b243362fd` |
| `empty.txt` | 0 | `0xcbf29ce484222325` (empty hash) |

### Boot validation

`ramfs::validate_image` checks, in order: header length, magic, version, header
reserved, `entries_offset`, file count, entry table bounds, `data_offset`,
`total_size`, each entry's reserved field, flags, name length and range, data
range, UTF-8, `/`, NUL, `..`, duplicate names and data overlap. Every index
calculation is checked or bounded. `parse_image` runs only after validation
passes.

The 21 malformed fixtures in `build/user/ramfs_bad.pack` are:
`bad-magic`, `bad-version`, `truncated-header`, `reserved-nonzero`,
`bad-entries-offset`, `bad-file-count`, `bad-data-offset`, `bad-total-size`,
`entry-reserved-nonzero`, `flags-nonzero`, `name-empty`, `name-too-long`,
`name-out-of-range`, `data-before-area`, `data-out-of-range`,
`name-invalid-utf8`, `name-slash`, `name-dotdot`, `name-duplicate`,
`data-overlap` and `name-nul`. All 21 are refused with their expected reason
and no fault.

## Path rules

`syscall_open_current` rejects before copying if the length is zero or above
`MAX_PATH_BYTES = 64`. The path is then copied in with `copy_from_user` into a
fixed 64-byte kernel buffer (a bad pointer returns `-2`). `validate_path`
requires:

- non-empty;
- at most 64 bytes (including the leading `/`);
- valid UTF-8;
- no NUL byte;
- starts with `/`;
- no `..` substring anywhere;
- the name after the leading `/` is non-empty.

The leading `/` is stripped and the remainder is matched exactly,
case-sensitively, against root-level file names. There are no subdirectories,
no relative paths and no trailing slash handling. `..` is refused with `-1`.
A `.` component is not resolved either: `/./hello.txt` is treated as the
literal name `./hello.txt`, finds no file, and returns `-5`. A path such as
`hello.txt` (no leading `/`) is refused with `-1`; an unknown root name such
as `/missing.txt` returns `-5`.

### Windows-style paths (planned mapping, not implemented)

The planned user-space Windows compatibility subsystem (M8, ADR-0002) will
translate Windows paths before calling this native surface. The kernel keeps
its strict rules; no Windows syntax is accepted today.

- **Backslashes:** the compatibility layer converts `\` to `/` and rejects
  escape attempts while normalising.
- **Drive letters:** a drive such as `C:` maps through a compatibility-layer
  mount table to a native namespace root. That root will need a
  directory-capable filesystem, because M3A only has root-level files.
- **Case rules:** Windows lookups are case-insensitive and case-preserving. The
  compatibility layer will resolve names case-insensitively within a mapped
  directory and then pass the exact native case to Forgeframe; NTFS handling is
  planned for M8.
- **Reserved characters and device names:** `CON`, `PRN`, `AUX`, `NUL`, `COM1`
  and similar names, plus forbidden characters, will be handled in the
  compatibility layer, not in the kernel.

None of this mapping exists in M3A.

## Per-process descriptor table

- `MAX_FDS = 8`, fd numbers `3..10`, base `FD_BASE = 3`. Fd 1 is the existing
  serial write channel; other low numbers are not opened by this slice.
- Each PCB stores `[FdEntry; 8]` with `file: u16`, `offset: u32` and
  `open: bool`. A descriptor table is per process: two processes opening the
  same file get fd 3 in their own tables with independent offsets.
- `open` chooses the lowest free slot. If all eight are open it returns `-6`
  and changes nothing. Opening a missing file returns `-5`; a bad path returns
  `-1`; a bad path pointer returns `-2`.
- `read` checks the descriptor number and open flag, limits the length to 4096
  bytes, validates the user destination as writable before copying, copies out
  through `copy_to_user_in_root`, and advances only that descriptor's offset.
  It returns `0` at end of file. The copy length is capped at
  `file.len - offset`, so it never exposes bytes before or beyond the file.
- `close` clears one entry. Invalid fds and double close return `-1`.
- On normal exit and on a ring-3 fault, `mark_zombie` calls
  `close_open_fds`, logs `fds-closed pid=... open=... reason=exit|fault`, and
  clears every entry. The reap path has a defensive clear as a second line of
  defence. Auto-close uses no allocation and frees no frames.
- Open descriptors use no heap and no frames; the image itself is static
  read-only data.

## Verification

Host commands:

```bash
./scripts/build.sh --m3a-gate
python scripts/m3a_test.py --image build/forgeframe-test-m3a-gate.img \
    --log build/logs/m3a-gate-256M.log --memory 256M --timeout 120
python scripts/m3a_test.py --image build/forgeframe-test-m3a-gate.img \
    --log build/logs/m3a-gate-512M.log --memory 512M --timeout 120
./scripts/test.sh
```

The gate uses QEMU exit code 61 (`0x1E` via `isa-debug-exit`). `scripts/m3a_test.py`
checks the real serial log and the host files in `user/ramfs/`:

- embedded image validated at boot, 4 files, 717 bytes; all 21 malformed
  fixtures refused before any user process starts, expected reason codes
  matched, no ring-0 exception;
- hello plus seven `m3a.elf` processes created through the M2B ELF loader and
  reaped outside interrupt context, with `failed=0` teardowns;
- `hello.txt`, `notes.txt`, `data.bin` and `empty.txt` read whole (64-byte
  buffer) and in 7-byte chunks; byte counts and FNV-1a 64 hashes equal the host
  files;
- independent readers A and B both open `/data.bin`, read 8 bytes, yield, then
  read the next 8 bytes; both log the expected first and second chunk hashes;
- bad path, too-long path, invalid UTF-8, `..`, missing file, relative path, NUL,
  bad open pointer, bad read pointer, invalid fd for `read` and `close`, closed
  fd, double close and write to a file return the documented values in the user
  log, with the kernel refusal lines and no fault;
- eight opens fill fds 3..10, the ninth returns `-6` with
  `reason=fd-table-full`, all eight close cleanly;
- fault-open opens `/notes.txt` then executes a divide-by-zero fault; the
  kernel logs `fds-closed ... open=1 reason=fault`, kills only that process and
  reaps it;
- exit-open opens `/notes.txt` then exits 0 without closing; the kernel logs
  `fds-closed ... open=1 reason=exit`;
- all six waves and the final state return free frames, allocated frames and
  heap in-use bytes to baseline with zero live processes, zero zombies and an
  empty process table.

Real serial excerpts from the 256 MiB run:

```text
FORGEFRAME: m3a ramfs image format=fframfs1 bytes=717 files=4 validated=yes max-path-bytes=64 max-fds=8 fd-base=3 max-read-bytes=4096
FORGEFRAME: m3a bad-images passed=21 total=21 all-refused=yes
FORGEFRAME: m3a file name=hello.txt whole-bytes=52 whole-hash=0xd3db6f9fa28f3f66 chunk-bytes=52 chunk-hash=0xd3db6f9fa28f3f66 chunk-size=7
FORGEFRAME: m3a file name=data.bin whole-bytes=272 whole-hash=0x4df3064b243362fd chunk-bytes=272 chunk-hash=0x4df3064b243362fd chunk-size=7
FORGEFRAME: m3a independent tag=a first-bytes=8 first-hash=0x593c2a4dd0080bfd second-bytes=8 second-hash=0xc1648d42b7546d65
FORGEFRAME: m3a errors empty=-1 long=-1 utf8=-1 dotdot=-1 missing=-5 not-absolute=-1 nul=-1 badptr-open=-2 badptr-read=-2 badfd=-1 close-badfd=-1 close=0 read-closed=-1 double-close=-1 write-file=-3 pass=yes
FORGEFRAME: m3a full-table opened=8 ninth=-6 closed=8 pass=yes
FORGEFRAME: m3a fault-open fd=3 ready=yes
FORGEFRAME: m3a fds-closed pid=7 open=1 reason=fault
FORGEFRAME: m3a exit-open fd=3 leaving-open=yes
FORGEFRAME: m3a fds-closed pid=8 open=1 reason=exit
FORGEFRAME: m3a NO-LEAK free-frames-before=51168 free-frames-after=51168 free-frames-equal=yes frames-allocated-before=45 frames-allocated-after=45 heap-in-use-before=0 heap-in-use-after=0 heap-in-use-equal=yes table-occupied=0 live=0 zombies=0
FORGEFRAME: M3A PASS checks=40/40 processes=7 hello=yes read-files=yes independent-offsets=yes errors=yes full-table=yes fault-open=no-leak=yes exit-open=yes bad-images-refused=21 no-leaks=yes max-fds=8 fd-base=3 max-path-bytes=64 image-bytes=717
FORGEFRAME: m3a gate exit via port 0xf4 (test image, code 0x1e)
```

At 512 MiB the same 40/40 checks pass, with baseline free frames 116700 and
45 allocated frames, heap 0 bytes. `scripts/test.sh` runs the M3A gate at both
sizes after all M0, M1 and M2 gates (including x2APIC on `-cpu max`) and records
the final result.

## Files in this slice

- `user/ramfs/{hello.txt,notes.txt,data.bin,empty.txt}`: source files.
- `scripts/ramfs_image.py`: host image builder, host hashes, malformed pack and
  manifest.
- `kernel/src/ramfs.rs`: image validation, file table, path validation,
  lookup and bad-image validation.
- `kernel/src/process.rs`: syscall numbers/constants, M3A ELF embedding,
  dispatch and shared copy-in visibility.
- `kernel/src/sched.rs`: per-process fd table, open/read/close handlers and
  automatic close on exit/fault.
- `kernel/src/m3a_tests.rs`: M3A gate waves and summary.
- `kernel/src/main.rs`, `kernel/src/fpu.rs`, `kernel/src/arch/x86_64/mod.rs`,
  `kernel/Cargo.toml`: wiring, feature, exit code and warning cfg.
- `user/src/m3a.rs`, `user/src/sys.rs`, `user/Cargo.toml`,
  `scripts/build-user.sh`: user test program, syscall wrappers and build.
- `scripts/build.sh`, `scripts/test.sh`, `scripts/m3a_test.py`: build flag,
  suite integration and host gate.
- `docs/milestone-3a.md`, `docs/process-model.md`, `docs/roadmap.md`, `README.md`:
  this record and updated status.

## What comes next

The recommended next M3 slice is **M3B: keyboard/serial console input and a
simple user-space shell**. It builds on the file interface by letting a user
process read input and open/read files for commands, without adding a writable
disk or a new process-creation path. Loading ELF programs from the RAM
filesystem should follow only after an `exec`/argument-page design is ready;
M3A deliberately kept the M2B embedded ELF loader as the only creation path.
