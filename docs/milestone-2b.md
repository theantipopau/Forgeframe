# Milestone 2B: static ELF64 loader

Status: implemented, verified at 256 MiB and 512 MiB, and committed locally as
`89142965140b0d725d6161a03b5968e3599ae4b0` (`feat(kernel): add M2B static ELF64
loader`) after the Gate 1 fixes below. Nothing was pushed. M2B is single-core,
one process at a time, with no scheduler (M2C adds the scheduler on top; see
`docs/milestone-2c.md`). Gate 1 (M2A) is committed as
`8a53b369418b04f5c5033af39fb27d485f6720af`. The full `scripts/test.sh` suite
before the M2B commit passed with zero compiler warnings
(`build/logs/m2b-commit-test.log`).

## Gate 1 fixes in the M2B commit

- The ELF entry rule is split into two stable reason codes:
  `entry-outside-segments` when `e_entry` is outside every `PT_LOAD`'s
  `p_vaddr..p_vaddr+p_memsz`, and `entry-not-executable` when it lies inside a
  `PT_LOAD` but none containing it has `PF_X`. Validation checks containment
  first, the fixture table expects both codes, and the malformed suite still
  has 33 fixtures.
- Zeroing policy is explicit in this document and in code: allocation zeroes
  every mapped frame before use; **teardown only frees frames and does not
  zero them again**.
- `scripts/test.sh` passed with zero warnings and M2B was committed locally as
  one commit (`8914296`); nothing was pushed.

M2B replaces the flat-binary path with a loader for static, non-PIE ELF64
`ET_EXEC` x86_64 user programs at the fixed lower-half address `0x400000`.
Both user programs and a malformed-file fixture pack are embedded in the
kernel. No external crates were added to the kernel. The old
`scripts/flat_binary.py` and flat-binary build/kernel path are removed.

## Changed files

| file | change |
| --- | --- |
| `user/Cargo.toml`, `user/.cargo/config.toml`, `user/linker.ld` | build two static `ET_EXEC` x86_64 ELF64 binaries linked at `0x400000`; linker script gives three page-aligned `PT_LOAD` segments: RX text, R rodata and RW data (holding data + BSS) |
| `user/src/main.rs`, `user/src/hello.rs`, `user/src/sys.rs` | `no_std` ELF test programs: hello, all M2A cases, `.data`/`.bss`/whole-stack zero checks, `.rodata` write, `.data` jump, marker fill/scan and syscall helpers |
| `scripts/build-user.sh` | builds `build/user/hello.elf` and `build/user/user.elf`, then runs the malformed fixture generator; removes the flat-binary step |
| `scripts/m2b_fixtures.py` | new: generates 33 malformed ELFs in `build/user/malformed/` and the embedded record pack `build/user/malformed.pack` |
| `scripts/flat_binary.py` | deleted; flat path retired |
| `kernel/src/elf.rs` | new: untrusted ELF64 validator and loader; `checked_bytes` bounds-checked raw reads, stable reason codes, limits, zero-before-map frame allocation, PT_LOAD mapping and copy |
| `kernel/src/process.rs` | embedded `hello.elf` and `user.elf`; validates the whole image before allocating frames; maps ELF segments plus the M2A user stack, guard and guarded kernel stack; logs `m2b load` and `m2b segment`; teardown unchanged in accounting and frees without zeroing |
| `kernel/src/m2b_tests.rs` | new: M2B gate (malformed pack, all M2A cases from ELF, data/BSS/stack, W^X isolation, zeroing fill/scan, no-leak check) |
| `kernel/src/arch/x86_64/paging.rs` | `MAX_PROCESS_TABLES = 400` documented worst-case bound (raised with the 128-page ELF cap in M4G; was 208); zero-before-map / teardown-no-zero policy documented |
| `kernel/src/main.rs`, `kernel/Cargo.toml`, `kernel/src/arch/x86_64/mod.rs`, `kernel/src/timer.rs`, `kernel/src/m2a_tests.rs` | M2B feature and gate/exit wiring (`QEMU_M2B_EXIT_CODE = 0x1C`, QEMU status 57), tick visibility, and test literal after removing flat-base constant |
| `scripts/elf_check.py` | new: independent host ELF64 parser and checker for kernel-logged entry, file size, page count, segment range, sizes, flags and permissions; CLI for negative controls |
| `scripts/m2b_test.py` | new: gate harness and all assertions; checks embedded pack, host ELF parse, M2A cases from ELF, malformed table, host negative controls, zeroing and no-leak |
| `scripts/build.sh`, `scripts/test.sh` | `--m2b-gate` image flag; M2B gate at 256/512 MiB and two host-checker negative controls in the full suite; M2A comment adjusted for ELF loading |
| `README.md`, `docs/process-model.md`, `docs/roadmap.md`, `docs/milestone-2a.md`, this file | status, design, limits, commands, evidence and M2C recommendation |

## Embedded ELF layout

Both programs are static, non-PIE ELF64 little-endian x86_64 `ET_EXEC`, entry
`0x400000`, with three page-aligned `PT_LOAD` segments and a guarded one-page
stack supplied by the kernel.

| ELF | file bytes | segment | flags / perms | vaddr range | file offset | filesz / memsz | pages |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `hello.elf` | 12648 | 0 | `0x5` / `r-x` | `0x400000..0x401000` | `0x1000` | 61 / 61 | 1 |
| | | 1 | `0x4` / `r--` | `0x401000..0x402000` | `0x2000` | 27 / 27 | 1 |
| | | 2 | `0x6` / `rw-` | `0x402000..0x403000` | `0x3000` | 8 / 8 | 1 |
| `user.elf` | 12744 | 0 | `0x5` / `r-x` | `0x400000..0x401000` | `0x1000` | 1641 / 1641 | 1 |
| | | 1 | `0x4` / `r--` | `0x401000..0x402000` | `0x2000` | 554 / 554 | 1 |
| | | 2 | `0x6` / `rw-` | `0x402000..0x405000` | `0x3000` | 32 / 8224 | 3 |

`user.elf` has distinct non-empty `.text`, `.rodata`, `.data` and `.bss`
sections. Its last RW segment has 32 file bytes and 8224 memory bytes across
three pages, so the BSS tail and the partial final page are zero-filled by the
loader. `.bss` is 8192 bytes; the user checks every BSS byte, every data and
rodata value, every byte of the RW page past `p_memsz`, and every byte of the
whole 64 KiB stack at entry.

## Validation: every ELF is untrusted input

`elf::validate` runs before the caller allocates a process page table, user
frame or kernel-stack frame. Raw file bytes are read only through
`checked_bytes` in `kernel/src/elf.rs`; each read first checks
`offset + len` with overflow protection against the image length. Every offset,
count and size calculation uses checked arithmetic. `process.rs` never indexes
the image; it passes the embedded slice to the loader and logs only returned
metadata.

Supported input: little-endian ELF64 (`EI_CLASS=2`, `EI_DATA=1`), x86_64
(`e_machine=62`), `ET_EXEC` only (`e_type=2`), no interpreter or dynamic
segment, fixed lower-half addresses. `e_version`, `EI_VERSION`, `e_ehsize`,
`e_phentsize`, and `e_shentsize` must match ELF64; when `e_shnum == 0` (no
section header table), `e_shentsize` may be 0 or the ELF64 size of 64. An image
is refused with one of these stable reason codes:

| rule | stable reason code(s) |
| --- | --- |
| file shorter than 64-byte ELF header | `file-too-small` |
| bad magic, class, data encoding, ident/file version, machine, non-`ET_EXEC` type | `bad-magic`, `bad-class`, `bad-data`, `bad-version`, `bad-machine`, `bad-type` |
| ELF64 header sizes (`e_ehsize`, `e_phentsize`, `e_shentsize`; 0 or 64 accepted for `e_shentsize` when `e_shnum == 0`) | `bad-ehsize`, `bad-phentsize`, `bad-shentsize` |
| too many program headers (over 32) | `too-many-program-headers` |
| program-header table offset/count/size overflow | `phdr-table-overflow` |
| program-header table outside the file | `phdr-table-out-of-file` |
| no `PT_LOAD` segment | `no-load-segments` |
| more than 8 `PT_LOAD` segments | `too-many-segments` |
| `PT_INTERP` or `PT_DYNAMIC` present | `pt-interp`, `pt-dynamic` |
| writable and executable segment | `segment-wx` |
| flags not exactly R, R+X or R+W | `segment-invalid-flags` |
| empty segment (`p_memsz == 0`) | `segment-empty` |
| `p_filesz > p_memsz` | `segment-filesz-gt-memsz` |
| `p_offset + p_filesz` overflow | `segment-offset-overflow` |
| `p_offset + p_filesz` outside the file | `segment-outside-file` |
| `p_vaddr + p_memsz` overflow | `segment-vaddr-overflow` |
| segment starts or ends outside the lower user half | `segment-outside-user-half` |
| invalid `p_align` (not a power of two, or `p_vaddr % p_align != p_offset % p_align`) | `segment-bad-alignment` |
| segment pages overlap another segment's pages | `segment-overlap` |
| segment pages overlap the user guard/stack window | `overlaps-user-stack` |
| total mapped pages over 128 (512 KiB) | `too-many-total-bytes` |
| entry outside every `PT_LOAD` (`p_vaddr <= e_entry < p_vaddr + p_memsz`) | `entry-outside-segments` |
| entry inside a `PT_LOAD`, but none containing it is executable | `entry-not-executable` |

`p_align` 0 or 1 is accepted as no alignment constraint; any larger value must
be a power of two and satisfy the ELF congruence rule. Overlap is checked at
page granularity including partial pages. The user stack guard and stack
(`0x7ef000..0x800000`, with the argument page below from `0x7ee000`) are
reserved; an ELF segment may not map that window.

Documented limits:

| limit | value |
| --- | --- |
| program headers per image | 32 (`MAX_PROGRAM_HEADERS`) |
| `PT_LOAD` segments per image | 8 (`MAX_LOAD_SEGMENTS`) |
| mapped ELF pages per image | 128 = 512 KiB (`MAX_LOAD_PAGES`, `MAX_LOAD_BYTES`; raised from 64 pages in M4G for the compositor's static caches, see `docs/process-model.md`) |
| user frames per process | 145 (`MAX_USER_FRAMES` = 128 ELF pages + 16 stack pages + 1 argument page) |
| process page-table frames tracked | 400 (`MAX_PROCESS_TABLES`, worst-case bound with headroom) |

## Mapping and zeroing policy

The loader maps only pages covered by validated `PT_LOAD` segments plus the
existing M2A layout:

| range | mapping |
| --- | --- |
| ELF `PT_LOAD` page ranges (`<= 512 KiB`) | per segment R, R+X or R+W; user |
| `0x00000000007f0000..0x0000000000800000` | 16-page (64 KiB) user stack, RW NX, user |
| `0x00000000007ef000..0x00000000007f0000` | user stack guard, unmapped |
| `0xffffff0000000000..0xffffff0000001000` | process kernel stack guard, unmapped |
| `0xffffff0000001000..0xffffff0000005000` | 4-page process kernel stack, RW NX, supervisor |

For each `PT_LOAD` page, `elf::load_into` allocates a frame, zeroes the whole
4 KiB frame through the HHDM **before** mapping it, maps it with the segment's
permissions through `ProcessTables::map_4k` (which refuses W^X), then copies
only the `p_filesz` byte range that falls in that page, using another
`checked_bytes` bounds check before the copy. The rest of `p_memsz` and every
partial-page tail therefore remain zero. On any mapping or copy failure, frames
already allocated by the load are released before returning an error.

The user stack, process kernel stack and every page-table frame are also
allocated zeroed before mapping (`alloc_zeroed_frame`, `allocate_table`,
`new_process`). **Teardown only frees frames; it does not zero them again.**
The next allocation zeroes a frame before using or mapping it, so no data from
a previous process or kernel memory can leak. This policy is documented in
`elf.rs`, `process.rs` and `paging.rs` and is covered by the marker fill/scan
test. The gate also compares the filler's and scanner's physical user-frame
lists and requires the scanner to reuse the same six frames (five ELF pages and
the stack), so the zero-match result proves zero-before-map on reused physical
frames rather than only on fresh frames.

## Verification

Each gate is a real QEMU/OVMF boot; the gate image exits with QEMU status 57
(`QEMU_M2B_EXIT_CODE = 0x1C`). Commands:

```bash
./scripts/build.sh --m2b-gate
python scripts/m2b_test.py --kind gate \
    --image build/forgeframe-test-m2b-gate.img \
    --log build/logs/m2b-gate-256M.log --memory 256M --timeout 120
python scripts/m2b_test.py --kind gate \
    --image build/forgeframe-test-m2b-gate.img \
    --log build/logs/m2b-gate-512M.log --memory 512M --timeout 120

python scripts/elf_check.py \
    --log build/logs/m2b-gate-256M.log \
    --elf hello.elf=build/user/hello.elf --elf user.elf=build/user/user.elf

# M2A gate is now loaded from ELF too:
./scripts/build.sh --m2a-gate
python scripts/m2a_test.py --kind gate \
    --image build/forgeframe-test-m2a-gate.img \
    --log build/logs/m2a-gate-256M.log --memory 256M --timeout 120

# Full regression (M0 through M2B, including negative controls and x2APIC):
./scripts/test.sh
```

The full suite runs the M2B gate at 256 and 512 MiB and then runs two
host-check negative controls: a copy of the 256 MiB log with one segment's
`perms=r-x` mutated to `perms=rw-`, and a copy with one segment's `vaddr`
mutated. `scripts/elf_check.py` must reject both with `HOST ELF CHECK: FAIL`.
This proves the host comparison is live rather than comparing values with
themselves.

### Gate results

| gate | status | evidence |
| --- | --- | --- |
| Gate 1: M2A `scripts/test.sh` and local commit | PASS | commit `8a53b369418b04f5c5033af39fb27d485f6720af`, full suite log `build/logs/m2a-commit-test.log`, 0 warnings |
| M2B build with 0 warnings | PASS | `scripts/build.sh --m2b-gate`, full suite log `build/logs/m2b-commit-test.log` |
| M2B gate at 256 MiB | PASS | `M2B PASS checks=16/16`, exit 57, log `build/logs/m2b-gate-256M.log` |
| M2B gate at 512 MiB | PASS | `M2B PASS checks=16/16`, exit 57, log `build/logs/m2b-gate-512M.log` |
| Host ELF check, both embedded ELFs | PASS | independently parsed 2 ELFs; 13 loads, 39 segments matched at both sizes (`HOST ELF CHECK: PASS`) |
| Malformed-file set | PASS | 33/33 fixtures refused with expected codes, frames and heap unchanged |
| Zeroing fill/scan | PASS | fill pid 12 marker `0xa5`; scan pid 13 found 0 matches in the same 6 reused physical user frames and whole stack |
| Data/BSS/stack and W^X isolation | PASS | data/bss/stack passed; `.rodata` write and `.data` jump killed only their process |
| No leaks | PASS | free frames and heap in-use bytes equal before first and after last process at 256 and 512 MiB |
| Flat path retired | PASS | `scripts/flat_binary.py` deleted; no flat-binary code or build path remains |
| M0/M1/M2A regression gates, including x2APIC `-cpu max` | PASS | full `scripts/test.sh`, log `build/logs/m2b-final-test.log` |
| Full suite zero warnings | PASS | `grep -c 'warning:' build/logs/m2b-final-test.log` = 0 |
| Commit M2B | PASS | local commit `89142965140b0d725d6161a03b5968e3599ae4b0` `feat(kernel): add M2B static ELF64 loader`; nothing pushed |
| Push | NOT RUN | not performed |

### Real serial excerpts (256 MiB gate log)

```text
FORGEFRAME: m2b gate baseline free-frames=51124 heap-in-use-bytes=0 next-process=hello
FORGEFRAME: m2a process create pid=1 name=hello case=0 elf=hello.elf
FORGEFRAME: m2b load pid=1 name=hello elf=hello.elf entry=0x0000000000400000 bytes=12648 segments=3 pages=3
FORGEFRAME: m2b segment pid=1 elf=hello.elf index=0 flags=0x5 perms=r-x offset=0x1000 vaddr=0x0000000000400000 map-start=0x0000000000400000 map-end=0x0000000000401000 filesz=61 memsz=61 pages=1
FORGEFRAME: m2b segment pid=1 elf=hello.elf index=1 flags=0x4 perms=r-- offset=0x2000 vaddr=0x0000000000401000 map-start=0x0000000000401000 map-end=0x0000000000402000 filesz=27 memsz=27 pages=1
FORGEFRAME: m2b segment pid=1 elf=hello.elf index=2 flags=0x6 perms=rw- offset=0x3000 vaddr=0x0000000000402000 map-start=0x0000000000402000 map-end=0x0000000000403000 filesz=8 memsz=8 pages=1
FORGEFRAME: m2a user hello
FORGEFRAME: m2a process exit pid=1 name=hello status=0
FORGEFRAME: m2a process teardown pid=1 freed-frames=16 user-frames=4 kernel-stack-frames=4 table-frames=8 failed=0 frames-free=51124
FORGEFRAME: m2a hello PASS pid=1 name=hello status=0 continued-to-kernel=yes
FORGEFRAME: m2b malformed index=0 name=bad-magic expected=bad-magic got=bad-magic refused=yes frames-before=51124 frames-after=51124 frames-unchanged=yes heap-before=0 heap-after=0 heap-unchanged=yes
FORGEFRAME: m2b malformed PASS fixtures=33 all-refused=yes all-codes-match=yes frames-unchanged=yes heap-unchanged=yes
FORGEFRAME: m2b isolation case=unmapped-write pid=2 result=killed reason=unmapped-write expected=unmapped-write kernel-continues=yes pass=yes
FORGEFRAME: m2b isolation case=kernel-address-jump pid=3 result=killed reason=kernel-address expected=kernel-address kernel-continues=yes pass=yes
FORGEFRAME: m2b isolation case=divide-zero pid=4 result=killed reason=divide-error expected=divide-error kernel-continues=yes pass=yes
FORGEFRAME: m2b isolation case=stack-guard-overflow pid=5 result=killed reason=user-stack-guard expected=user-stack-guard kernel-continues=yes pass=yes
FORGEFRAME: m2b load pid=9 name=data-bss-stack elf=user.elf entry=0x0000000000400000 bytes=12744 segments=3 pages=5
FORGEFRAME: m2b segment pid=9 elf=user.elf index=0 flags=0x5 perms=r-x offset=0x1000 vaddr=0x0000000000400000 map-start=0x0000000000400000 map-end=0x0000000000401000 filesz=1641 memsz=1641 pages=1
FORGEFRAME: m2b segment pid=9 elf=user.elf index=1 flags=0x4 perms=r-- offset=0x2000 vaddr=0x0000000000401000 map-start=0x0000000000401000 map-end=0x0000000000402000 filesz=554 memsz=554 pages=1
FORGEFRAME: m2b segment pid=9 elf=user.elf index=2 flags=0x6 perms=rw- offset=0x3000 vaddr=0x0000000000402000 map-start=0x0000000000402000 map-end=0x0000000000405000 filesz=32 memsz=8224 pages=3
FORGEFRAME: m2b user data-bss-stack PASS
FORGEFRAME: m2b data-bss-stack pid=9 result=exited status=0 sections=text,rodata,data,bss data-values=yes bss-zero=yes stack-zero=yes pass=yes
FORGEFRAME: m2a user fault pid=10 kind=page-fault vector=14 error=0x0000000000000007 rip=0x00000000004004d4 address=0x0000000000401068 address-source=cr2 reason=user-write-denied cs=0x0023
FORGEFRAME: m2b rodata-write pid=10 result=killed reason=user-write-denied kernel-continues=yes pass=yes
FORGEFRAME: m2a user fault pid=11 kind=page-fault vector=14 error=0x0000000000000015 rip=0x0000000000402000 address=0x0000000000402000 address-source=cr2 reason=user-fetch-denied cs=0x0023
FORGEFRAME: m2b data-jump pid=11 result=killed reason=user-fetch-denied kernel-continues=yes pass=yes
FORGEFRAME: m2b zeroing phase=fill pid=12 marker=0xa5 result=exited status=0 pass=yes
FORGEFRAME: m2b user zero-scan matches=0
FORGEFRAME: m2b zeroing phase=scan pid=13 marker=0xa5 matches=0 result=exited status=0 previous-pid=12 reused-frames=yes fill-user-frames=6 scan-user-frames=6 pass=yes
FORGEFRAME: m2b NO-LEAK free-frames-before=51124 free-frames-after=51124 free-frames-equal=yes heap-in-use-before=0 heap-in-use-after=0 heap-in-use-equal=yes frames-allocated-after=44
FORGEFRAME: M2B PASS checks=16/16 processes=13 hello=yes m2a-cases=yes isolation=4 bad-pointers=yes noncanonical=yes timer-in-ring3=yes data-bss-stack=yes rodata-write=yes data-jump=yes zeroing=yes malformed-fixtures=33 no-leaks=yes smep=yes
FORGEFRAME: resources at-boot-complete frames-allocated=44 frames-free=51124 frames-total=56446 consistent=yes heap-mapped-bytes=0 heap-in-use-bytes=0 source=m1b-allocator+m1g-heap
FORGEFRAME: BOOT COMPLETE
FORGEFRAME: m2b gate exit via port 0xf4 (test image, code 0x1c)
```

The 512 MiB gate produced the same pass with its own baseline:

```text
FORGEFRAME: m2b gate baseline free-frames=116656 heap-in-use-bytes=0 next-process=hello
FORGEFRAME: m2b NO-LEAK free-frames-before=116656 free-frames-after=116656 free-frames-equal=yes heap-in-use-before=0 heap-in-use-after=0 heap-in-use-equal=yes frames-allocated-after=44
FORGEFRAME: M2B PASS checks=16/16 processes=13 hello=yes m2a-cases=yes isolation=4 bad-pointers=yes noncanonical=yes timer-in-ring3=yes data-bss-stack=yes rodata-write=yes data-jump=yes zeroing=yes malformed-fixtures=33 no-leaks=yes smep=yes
```

### Host-side ELF check

`scripts/elf_check.py` parses each embedded ELF independently with its own
Python `struct` ELF64 reader (no kernel code), derives entry, file length,
`PT_LOAD` page ranges, flags and permission strings, then matches every
`m2b load` and `m2b segment` line in the serial log. Command and real output:

```text
$ python scripts/elf_check.py --log build/logs/m2b-gate-256M.log \
    --elf hello.elf=build/user/hello.elf --elf user.elf=build/user/user.elf
host ELF check
  parsed  hello.elf: file=build/user/hello.elf bytes=12648 entry=0x400000 segments=3 pages=3
  parsed  user.elf: file=build/user/user.elf bytes=12744 entry=0x400000 segments=3 pages=5
  loads   hello.elf: 1
  loads   user.elf: 12
  checked loads=13 segments=39 elfs=2
HOST ELF CHECK: PASS (loads=13 segments=39 elfs=2)
```

### Malformed-file results

33 broken ELFs were generated by `scripts/m2b_fixtures.py` from the valid
`user.elf`, packed into the kernel, and fed to `process::validate_elf` before
any process or frame allocation. Every row below was refused with `got` equal
to its expected stable reason code, with `refused=yes`,
`frames-unchanged=yes` and `heap-unchanged=yes`. The frame/heap values shown
are the 256 MiB run (`51124 -> 51124`, `0 -> 0`); the 512 MiB run has the same
result with `116656 -> 116656` and `0 -> 0`.

| # | fixture | expected | got | refused | frames before/after | heap before/after |
| --- | --- | --- | --- | --- | --- | --- |
| 0 | `bad-magic` | `bad-magic` | `bad-magic` | yes | 51124/51124 | 0/0 |
| 1 | `bad-class` | `bad-class` | `bad-class` | yes | 51124/51124 | 0/0 |
| 2 | `bad-data` | `bad-data` | `bad-data` | yes | 51124/51124 | 0/0 |
| 3 | `bad-ident-version` | `bad-version` | `bad-version` | yes | 51124/51124 | 0/0 |
| 4 | `bad-file-version` | `bad-version` | `bad-version` | yes | 51124/51124 | 0/0 |
| 5 | `bad-machine` | `bad-machine` | `bad-machine` | yes | 51124/51124 | 0/0 |
| 6 | `bad-type-pie` | `bad-type` | `bad-type` | yes | 51124/51124 | 0/0 |
| 7 | `bad-ehsize` | `bad-ehsize` | `bad-ehsize` | yes | 51124/51124 | 0/0 |
| 8 | `bad-phentsize` | `bad-phentsize` | `bad-phentsize` | yes | 51124/51124 | 0/0 |
| 9 | `bad-shentsize` | `bad-shentsize` | `bad-shentsize` | yes | 51124/51124 | 0/0 |
| 10 | `file-too-small` | `file-too-small` | `file-too-small` | yes | 51124/51124 | 0/0 |
| 11 | `phdr-table-outside` | `phdr-table-out-of-file` | `phdr-table-out-of-file` | yes | 51124/51124 | 0/0 |
| 12 | `phdr-table-overflow` | `phdr-table-overflow` | `phdr-table-overflow` | yes | 51124/51124 | 0/0 |
| 13 | `too-many-phdrs` | `too-many-program-headers` | `too-many-program-headers` | yes | 51124/51124 | 0/0 |
| 14 | `no-load-segments` | `no-load-segments` | `no-load-segments` | yes | 51124/51124 | 0/0 |
| 15 | `too-many-segments` | `too-many-segments` | `too-many-segments` | yes | 51124/51124 | 0/0 |
| 16 | `segment-outside-file` | `segment-outside-file` | `segment-outside-file` | yes | 51124/51124 | 0/0 |
| 17 | `segment-offset-overflow` | `segment-offset-overflow` | `segment-offset-overflow` | yes | 51124/51124 | 0/0 |
| 18 | `segment-vaddr-overflow` | `segment-vaddr-overflow` | `segment-vaddr-overflow` | yes | 51124/51124 | 0/0 |
| 19 | `segment-outside-user` | `segment-outside-user-half` | `segment-outside-user-half` | yes | 51124/51124 | 0/0 |
| 20 | `segment-filesz-gt-memsz` | `segment-filesz-gt-memsz` | `segment-filesz-gt-memsz` | yes | 51124/51124 | 0/0 |
| 21 | `segment-align-not-power2` | `segment-bad-alignment` | `segment-bad-alignment` | yes | 51124/51124 | 0/0 |
| 22 | `segment-align-mismatch` | `segment-bad-alignment` | `segment-bad-alignment` | yes | 51124/51124 | 0/0 |
| 23 | `segment-overlap` | `segment-overlap` | `segment-overlap` | yes | 51124/51124 | 0/0 |
| 24 | `segment-overlaps-stack` | `overlaps-user-stack` | `overlaps-user-stack` | yes | 51124/51124 | 0/0 |
| 25 | `segment-wx` | `segment-wx` | `segment-wx` | yes | 51124/51124 | 0/0 |
| 26 | `segment-invalid-flags` | `segment-invalid-flags` | `segment-invalid-flags` | yes | 51124/51124 | 0/0 |
| 27 | `segment-empty` | `segment-empty` | `segment-empty` | yes | 51124/51124 | 0/0 |
| 28 | `too-many-total-bytes` | `too-many-total-bytes` | `too-many-total-bytes` | yes | 51124/51124 | 0/0 |
| 29 | `pt-interp` | `pt-interp` | `pt-interp` | yes | 51124/51124 | 0/0 |
| 30 | `pt-dynamic` | `pt-dynamic` | `pt-dynamic` | yes | 51124/51124 | 0/0 |
| 31 | `entry-not-executable` | `entry-not-executable` | `entry-not-executable` | yes | 51124/51124 | 0/0 |
| 32 | `entry-outside-segments` | `entry-outside-segments` | `entry-outside-segments` | yes | 51124/51124 | 0/0 |

### Frame and heap counts

| RAM | free frames before first process | free frames after last teardown | heap in-use before | heap in-use after | frames allocated at `BOOT COMPLETE` | frames total |
| --- | --- | --- | --- | --- | --- | --- |
| 256 MiB | 51124 | 51124 | 0 | 0 | 44 | 56446 |
| 512 MiB | 116656 | 116656 | 0 | 0 | 44 | 121982 |

Per process: `hello.elf` (pid 1) allocates 3 ELF pages + 16 stack pages = 19
user frames, 4 kernel-stack frames and 8 page-table frames, freeing 31 frames
total. Every `user.elf` process (pids 2..13) allocates 5 ELF pages + 16 stack
pages = 21 user frames, 4 kernel-stack frames and 8 page-table frames, freeing
33 frames total. Every teardown logged `failed=0`; 16 + 12 * 18 = 232 frame frees across
the gate left the free count exactly at baseline. The zero-fill and zero-scan
processes each held 6 physical user frames and the gate proved the two lists
are the same frames.

M2A's own gate at 256 MiB also passed with all cases loaded from the embedded
ELF, zero failed frees and no leaks. The full suite covers the M2A negative
controls, x2APIC on `-cpu max`, and all earlier M0/M1 gates.

## Out of scope / limits

Dynamic linking, PIE or ASLR, a filesystem, multiple live processes, a
scheduler, argument pages and new syscalls are not part of M2B. One process
runs at a time. The test programs are embedded in the kernel; no filesystem
loader is involved. The flat-binary path is retired and removed.

## Recommended M2C slice: scheduler and multiple live processes (implemented)

M2C is now implemented and verified; the design, changed files, commands and
evidence are in `docs/milestone-2c.md`. The original recommendation follows.

M2B now gives a validated, W^X, zeroed ELF load into the M2A address-space
builder with a real entry point and fault isolation. The next useful dependency
is more than one live process: a bounded process table and per-process control
blocks; each process keeps its page-table root, guarded kernel stack and saved
user context; a timer-driven scheduler switches CR3 and kernel stacks between
runnable processes; and `yield`/`wait` plus a small `block`/`reap` lifecycle
preserve exit status for a parent. Start with two embedded ELF processes and
prove that a fault or exit in one leaves the other running and that no frames
or heap leak across scheduling cycles. A filesystem is still not required for
that slice. The x2APIC timer path remains a separate task after M2 for M5
hardware bring-up.
