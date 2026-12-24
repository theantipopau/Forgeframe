# Milestone 3E: exec from disk

Status: implemented, verified at 256 MiB and 512 MiB, and committed. M3 is
complete.

M3E adds syscall 17, `spawn(path, len, argv_ptr, argc)`. It reads one ELF64
image from `/disk` into a bounded kernel buffer, reuses the M2B validator and
loader, builds an argument page, and creates the new program as a child of the
caller. There is no `fork`, no dynamic linking, no PIE, no environment
variables, no pipes or redirection, no `PATH` search, no permissions and no
SMP work in this slice.

## Syscall 17: spawn

- Number: `17` (`SYS_SPAWN`). Arguments: `rdi` = path pointer, `rsi` = path
  length, `rdx` = argv pointer, `r10` = argc. Return: the new child pid, or a
  negative error code.
- The path is copied through the validated user-copy helper and normalized with
  the same rules as the M3D VFS (`1..128` bytes, UTF-8, no NUL, relative paths
  against the caller's `cwd`, `.`/`..` and repeated/trailing slashes
  normalized). The normalized path must resolve under `/disk`; `/`, `/ram` and
  every other location are refused with `-3` (`not-disk-path`). `/ram` is not
  an execution location in M3E.
- The file is resolved only inside `/disk`. `/disk` and any directory return
  `-9`, a missing path returns `-5`, an empty, over-128-byte or invalid path
  returns `-1`, and an invalid path pointer returns `-2`.
- The file size is checked before reading: files above `262144` bytes (256 KiB)
  return `-12` (`file-too-large`) without reading the file into the buffer.
- A valid-size file is read through the M3D FAT32 read path into a static
bounded kernel buffer of `262144` bytes. The bytes go directly to the
  existing M2B `elf::validate` and `elf::load_into` path; there is no second
  ELF parser. Non-ELF and malformed ELF files return `-1` with the stable M2B
  reason code (`bad-magic`, `bad-class`, `bad-machine`, `bad-type`,
  `file-too-small`, `segment-wx`, `pt-dynamic`, `overlaps-user-stack`, and so
  on), leave frames and heap unchanged, and never fault the kernel.
- The reserved ELF window starts at `USER_ARG_BASE` (`0x7ee000`), covering
  the argument page, the 4 KiB stack guard and the 64 KiB user stack, so a
  segment that would overlap any of them is refused with the existing
  `overlaps-user-stack` reason.
- A full process table (`MAX_PROCESSES = 8`) is refused with `-11`
  (`table-full`) after the read but before any frame allocation, with no frame
  or heap leak. An allocation failure during loading also returns `-11` after
  freeing every frame already acquired. A disk I/O error returns `-14`.
- The child has the caller as `parent_pid`; `wait(pid, status_ptr)` works
  exactly as in M2C, including the blocked-parent and immediate-zombie paths
  and crash statuses. No `fork` exists. Spawned disk programs receive the
  argument page base in `RDI` and argc in `RSI`; internal embedded-ELF spawns
  keep their existing `RDI = case` convention.
- Spawn uses only static kernel storage on the syscall path: a bounded ELF
  buffer, an argument-page buffer and a static `ProcessImage` scratch result.
  The builder writes directly into the caller's `ProcessImage` to keep the
  syscall call chain well inside the 16 KiB per-process kernel stack. No heap
  allocation occurs during spawn.

### Error summary

| Condition | Return |
| --- | --- |
| empty, over-128-byte or invalid path name/encoding | `-1` |
| bad path, argv-array or argument-string user pointer | `-2` |
| path outside `/disk` (including `/ram` and `/`) | `-3` |
| missing file | `-5` |
| `/disk`, a directory or a path naming a directory | `-9` |
| non-ELF or malformed ELF (with M2B reason code) | `-1` |
| file larger than 262144 bytes | `-12` |
| argc greater than 8, or argument bytes over 2048 | `-12` |
| full process table or out of frames | `-11` |
| disk read or I/O failure | `-14` |

## Argument page

Spawn builds one 4 KiB argument page and maps it read-only, non-executable,
user-accessible at:

| Range | Mapping |
| --- | --- |
| `0x00000000007ee000..0x00000000007ef000` | argument page: R, NX, user |
| `0x00000000007ef000..0x00000000007f0000` | user stack guard: never mapped |
| `0x00000000007f0000..0x0000000000800000` | 64 KiB user stack: 16 pages, RW, NX, user |

The page layout is little-endian:

| Offset | Size | Field |
| --- | --- | --- |
| `0` | 8 | magic `FFARGV1\0` |
| `8` | 8 | argc (`u64`) |
| `16` | 8 | entries offset (`u64`, always `24`) |
| `24` | `argc * 16` | entries `{ ptr: u64, len: u64 }` |
| `24 + argc * 16` | variable | packed NUL-terminated string bytes |

Each entry's `ptr` is the absolute user address of the string inside the
argument page, and `len` excludes the terminating NUL. Strings are packed with
one NUL after each string. The whole page is zeroed before use.

- `MAX_SPAWN_ARGC = 8`; `argc = 0` is allowed and the argv pointer is then
  ignored (the page has zero entries).
- `MAX_SPAWN_ARG_BYTES = 2048` counts every argument byte plus its terminating
  NUL, so the packed strings must fit in 2048 bytes. The limit is checked before
  a byte is written past the buffer; exceeding it returns `-12`.
- The argv pointer array is copied from user memory with validated helpers in
  one bounded read of up to `8 * 8` bytes; each argument string is then copied
  one bounded byte at a time from the caller's address space until its NUL,
  enforcing the shared byte budget. An unmapped or non-user address returns
  `-2`. Every kernel copy uses `copy_from_user_in_root` against the caller's
  page-table root; no raw user pointer is dereferenced.
- The page is mapped into the child address space only after it has been
  filled, is never writable by the child, and is freed with the child on
  reaping. The child sees `RDI = 0x7ee000` and `RSI = argc`.

## Host-staged disk programs

`scripts/m3e_fixtures.py` stages `build/user/m3e-disk/bin/`:

- `args` (built from `user/src/m3e_args.rs`): prints its arguments as
  `FORGEFRAME: m3e user args argc=<n> argv=<...>` and supports `exit=<n>`,
  `yield=<n>` and `crash` (deliberate divide error).
- `readfile` (built from `user/src/m3e_read.rs`): takes a file path in argv[1],
  opens and reads it through the M3D syscalls, prints the bytes, and exits 0 on
  success, 2 when the path argument is missing, 3 when `open` fails with the
  code printed, and 4 on a read error.
- `readme.txt`: 29 bytes, `forgeframe m3e readme payload`.
- Nine malformed ELF fixtures: `bad-magic.elf` (`bad-magic`), `bad-class.elf`
  (`bad-class`), `bad-machine.elf` (`bad-machine`), `bad-type-pie.elf`
  (`bad-type`), `file-too-small.elf` (`file-too-small`), `segment-wx.elf`
  (`segment-wx`), `pt-dynamic.elf` (`pt-dynamic`),
  `segment-overlaps-stack.elf` (`overlaps-user-stack`) and
  `segment-overlaps-arg.elf` (`overlaps-user-stack`; its first executable
  `PT_LOAD` segment is placed at `0x7ee000`, on the argument page).
- `oversize.elf`: 262145 bytes, one byte above the spawn limit.

`scripts/fat32_image.py --add-dir build/user/m3e-disk` merges that directory
into the fresh 64 MiB scratch image under `/disk/bin`; the manifest is written
next to the staged files. `args` and `readfile` use the shared user library in
`user/src/args.rs` to validate the argument page before use.

## Shell search rule

The M3B shell keeps its built-ins. If the first token is not a built-in, the shell executes only `/disk/bin/<command>`:

- The path is always absolute, regardless of the current directory and
  regardless of slashes typed in the command name. A command token with a `..`
  path component is refused before spawn as `error: invalid command name:
  <name> (parent-directory component not allowed)`, so it cannot escape
  `/disk/bin`. There is no `PATH`, no extension search and no fallback to
  `/ram`.
- Tokens are separated by spaces (there is no quoting in M3E). At most 8 tokens
  are accepted, including argv[0]. The shell packs them NUL-terminated into its
  local buffer; exceeding 8 tokens prints `error: too many arguments (max 8
  tokens)` and exceeding the shell's 80-byte packed argument buffer prints
  `error: arguments too long`. Command names longer than the 128-byte path
  limit print `error: command name too long`.
- The child is started with `SYS_SPAWN`, the shell waits for it, and a non-zero
  normal exit status is printed as `exit status <decimal>`. A killed status
  (bit 62 set; encoding in [`process-model.md`](process-model.md)) is decoded
  and printed as `killed: <reason>`, for example `killed: divide-error`; an
  unknown code prints `killed: unknown`. A zero status prints nothing. A
  missing `/disk/bin` file prints `error: unknown command: <name> (error -5)`
  and the built-in help hint.
- A crashing disk program kills only itself. The shell survives, waits for the
  child, prints `killed: <reason>`, and the supervisor records no restart.

## Static ELFs, GOT and status output

- **GOT decision:** `user/.cargo/config.toml` already sets
  `-C relocation-model=static` (with `code-model=small`), so every user image
  is a static non-PIE `ET_EXEC`. Adding `-C link-arg=-static`,
  `-C link-arg=-Bsymbolic` or `-C link-arg=-z -C link-arg=norelro` did not
  remove `.got`: LLVM still emits GOT-indirect calls to the precompiled
  `compiler_builtins` helpers (`memcpy`, `memset`, `memcmp`) and LLD
  synthesizes a `.got` output section. Removing the `.got` rule from
  `user/linker.ld` fails the link because LLD places the synthetic `.got` at
  `0x400000`, overlapping `.text` (for `forgeframe-m3b`: `.text range is
  [0x400000, 0x40510E]` and `.got range is [0x400000, 0x40002F]`). Therefore
  `.got` stays in `user/linker.ld`, mapped into the read-only `PT_LOAD`
  segment (`:rodata`, flags `R`, never writable or executable). The linker
  marks its synthetic `.got` section header writable, but the kernel loads
  permissions from the `PT_LOAD` program header, which is read-only.
- **Host check:** `scripts/elf_check.py --static-elf <path>` (run by
  `scripts/test.sh` over every `build/user/*.elf`) rejects any user ELF with a
  `PT_DYNAMIC` program header or any dynamic/relocation section, requires
  `.got` (when present) to be a positive multiple of 8 bytes wholly inside a
  read-only, non-executable file-backed `PT_LOAD` segment, and requires every
  8-byte little-endian GOT entry to be non-zero and inside
  `[p_vaddr, p_vaddr + p_memsz)` of some mapped `PT_LOAD` segment of the same
  ELF. The full-suite run checked 10 ELFs and 29 GOT entries across 8 ELFs;
  `hello.elf` and `m3e.elf` need no `.got`.
- **Status output:** `wait` still returns the raw status word
  (`0x4000000000000007` for a divide-error kill; see the full encoding table
  in [`process-model.md`](process-model.md)). The shell decodes a status with
  bit 62 set into a readable line: `args crash` prints `killed:
  divide-error`. Normal non-zero exits still print `exit status <decimal>`
  (for example `exit status 7`), and zero prints nothing. The M3E shell
  assertion checks the readable line and that no hex exit status is printed.

## Verification

`scripts/m3e_test.py` gates both modes:

- Gate mode boots `forgeframe-test-m3e-gate.img` at 256 MiB and again at 512 MiB
  with a fresh 64 MiB scratch image each time and requires exit code `0x23`
  through the QEMU exit device. The kernel driver runs five waves (errors, args,
  read, concurrent, crash) and checks 24 user-driver checks plus no-leak
  equality for frames, heap, live processes and the process table after every
  wave. The host harness checks 64 conditions: argument-page mapping and layout
  at argc 0/4/8, two concurrent live disk programs, an occupied table of 8
  before the table-full refusal, all nine malformed fixtures plus a non-ELF
  text file with their M2B reason codes, the oversize ELF, every path/limit
  error, restart-free crash containment, and final baseline equality. Before
  building a scratch image it verifies the staged files against
  `manifest.txt` (names, sizes, FNV-1a 64 hashes and reason labels) and
  requires no extra files.
- Shell mode boots the normal image with the same fresh scratch image, drives
  the real shell over COM1, runs `args` and `readfile` with arguments and
  statuses, tests `ls /disk/bin`, missing commands, `cd /disk/bin`, a crashing
  disk program and a following program, requires no supervisor restart,
  checks that a `../args` command token is refused before spawn, and checks
  the `mem` baseline is unchanged. It writes the host marker times for
  `FORGEFRAME: kernel entry` and `FORGEFRAME: m3b shell ready`, which
  `scripts/resources.py --update-shell-timestamps` records as
  `kernel-entry-to-shell-seconds` in `build/logs/resources.txt`.
- The normal-build full suite in `scripts/test.sh` runs the static-ELF host
  check over every `build/user/*.elf` (no dynamic relocations, mapped
  read-only GOT entries), then runs M3E after all earlier M0..M3D gates,
  including the x2APIC `-cpu max` gate, and keeps the M3B `help`/built-in and
  `syscheck` contracts intact.

Observed: the M3E gate passed `64/64` checks at 256 MiB and at 512 MiB, the
normal-build shell gate passed `22/22` checks, and the host static-ELF check
passed for 10 ELFs (29 GOT entries, none dynamic). Kernel summary:
`FORGEFRAME: M3E PASS checks=24/24 waves=5 ... no-leaks=yes`. The full
`scripts/test.sh` run exited 0 with all M0..M3E gates passing (including the
x2APIC `-cpu max` gate) and 0 compiler warnings. `build/logs/resources.txt`
records `kernel-entry-to-shell-seconds=0.265 approximate-under-qemu-tcg=yes`
from the normal image shell check.
