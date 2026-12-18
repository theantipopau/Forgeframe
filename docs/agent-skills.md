# Agent skills

Status: pinned and recorded on 2026-12-16. External skills are installed
**outside** the Forgeframe repository. None of their hooks or MCP servers are
enabled. `skills/forgeframe-kernel/SKILL.md` is the project skill and is
committed with this record.

## Sources, pins and licences

Checkouts are kept under `~/.local/share/forgeframe-agent-skills/`. Selected
skills are copied into the global `~/.agents/skills/` directory. The source
repositories are not copied into Forgeframe. Each checkout is shallow at the
commit shown.

| Source | Pinned commit | Licence | What was read and installed |
| --- | --- | --- | --- |
| [`mohitmishra786/low-level-dev-skills`](https://github.com/mohitmishra786/low-level-dev-skills) | `92ded2dd7e5bd291ad798571dfca5b226b229a2c` | MIT (`LICENSE`, Copyright (c) 2026 chessMan) | Read all nine `SKILL.md` files in full and installed only `rust-no-std`, `rust-unsafe`, `rust-sanitizers-miri`, `rust-security`, `linkers-lto`, `elf-inspection`, `assembly-x86`, `fuzzing`, and `gdb` into `~/.agents/skills/`. |
| [`leonardomso/rust-skills`](https://github.com/leonardomso/rust-skills) | `0e94a9e517cb2539bfd30694f5d785f610c27374` | MIT (`LICENSE`, Copyright (c) 2025 Leonardo Maldonado) | Read `SKILL.md` in full and installed the index with `rules/`, `references/` and `LICENSE` as `~/.agents/skills/rust-skills`. |
| [`trailofbits/skills`](https://github.com/trailofbits/skills) | `c8b882174a4a67ef0ff56ea9eb1f02fd62e764e5` | CC-BY-SA-4.0 (`LICENSE`, Attribution-ShareAlike 4.0 International) | Installed and read the `static-analysis` plugin (1.5.1: `semgrep`, `codeql`, `sarif-parsing`) and `property-based-testing` plugin (1.2.3). Both plugin manifests were read; neither plugin contains a `hooks/` directory, an `.mcp.json`, or hook/MCP entries. No hook or MCP server was enabled. |
| [`anthropics/skills`](https://github.com/anthropics/skills) | `c82f95bc9d46711013adb11f692bcd915f559ce0` | Apache-2.0 (`skills/skill-creator/LICENSE.txt`) | Read `skills/skill-creator/SKILL.md` in full and installed `skill-creator` as `~/.agents/skills/skill-creator`. Used to draft and validate `skills/forgeframe-kernel/SKILL.md`. |
| `NetVar1337/agent-skill-canon` (upstream) and [`huashan/agent-skill-canon`](https://github.com/huashan/agent-skill-canon) (mirror) | Upstream `NetVar1337/agent-skill-canon` returned 404 (not found) on 2026-12-16; could not pin an upstream commit. Public mirror pinned at `b4abbc95a92350b1683eff8061a61b244965d41e` (last commit authored by `NetVar1337`). | No repository-level licence file found. The mirror README says imported skills retain their own frontmatter licence; `os-dev-scratch/SKILL.md` has no licence field. | Read `os-dev-scratch/SKILL.md` in full as a **reference only**. It was not installed into `~/.agents/skills/`; no hooks or sync script were installed or run. |

### Trail of Bits `fuzzing` plugin discrepancy

At the pinned Trail of Bits commit there is no plugin named `fuzzing` and no
`plugins/fuzzing` directory or marketplace entry. The repository's fuzzing
guides are skills inside the `testing-handbook-skills` plugin. To stay within
the requested plugin list, no whole plugin was installed under that name. The
`atheris` skill file from `testing-handbook-skills` was read for reference
only, and the fuzzing pass uses temporary host-side tooling outside the
repository.

## Reference reading (not a skill)

- [`phil-opp/blog_os`](https://github.com/phil-opp/blog_os), "Writing an OS in Rust" (code MIT OR Apache-2.0; blog text under its own licence, do not copy). Relevant posts: Allocator Designs (heap tuning, user-space allocator), Async/Await (cooperative kernel tasks for M5 drivers), Testing (host-side unit tests for `no_std` code). Not applicable: it uses the `x86_64`, `pic8259` and `linked_list_allocator` crates, `bootimage`/BIOS boot, VGA text and the 8259 PIC, all of which Forgeframe replaced. Do not adopt its crates or boot path.

## Precedence and conflicts

The Forgeframe rules win over every external skill. Conflicts are ignored as
follows:

| External advice | Forgeframe rule that wins |
| --- | --- |
| `rust-no-std`, `rust-security`, `rust-skills` suggest `thiserror`, `anyhow`, `linked-list-allocator`, `tokio`, `serde`, `cargo-audit`, `cargo-deny`, `cargo-vet`, and Miri CI. | The kernel is `#![no_std]`, links no external crates, uses `core`/`alloc` with the in-tree heap, and adds no dependency without approval. Do not install project crates or tools from a skill. Host tooling for an audit stays outside the repository. |
| `rust-unsafe` and `rust-skills` use `// SAFETY:` comments and `# Safety` sections; some examples use `std` and safe APIs that assume an operating system. | The project requires every `unsafe` block to state its invariants. Use `// SAFETY:` plus the concrete proof. Kernel code must remain freestanding; no `std`, async runtime, or new crate. |
| `linkers-lto` and `elf-inspection` assume Linux dynamic binaries, PIE, `ldd`, glibc, RELRO and dynamic relocations. | Forgeframe user programs are static non-PIE `ET_EXEC` ELF64 files loaded by the M2B loader. `.got` stays in the read-only `PT_LOAD` segment, there are no dynamic relocations, and the host check in `scripts/elf_check.py` enforces the static rules. |
| `fuzzing` and `atheris` assume C/C++ or Linux/macOS Python fuzzing with libFuzzer/Atheris and extra packages. | The host is Windows and the project scripts use only the Python standard library. Atheris is not supported here. The fuzzing pass uses a temporary, non-committed host harness on the Python parsers; no project dependency is added. |
| `rust-sanitizers-miri` and `rust-skills` recommend `cargo miri test`. | The kernel is bare-metal `x86_64-unknown-none` with `no_std`, custom allocator, inline assembly and no host test harness. Miri does not fit the kernel. Host Fuzzing/property tests are used instead. |
| `os-dev-scratch` teaches C, `x86_64-elf-gcc`, legacy boot and xv6 patterns. | Forgeframe is Rust-first, boots through Limine/UEFI, and already has its own paging, scheduler, heap and drivers. The skill is reference material only; no C or xv6 code is copied. |
| `property-based-testing` says a new test library is a user dependency decision. | No library was added to the repository or its toolchain. Temporary audit tooling stays outside the repository. |
| Semgrep/CodeQL skills describe an approval gate and registry/tooling network access. | The coordinator's instruction to run the Trail of Bits static analysis in this task is the scan request. Every Semgrep command uses `--metrics=off`; scan output and cloned rules stay in the system temp directory and are not committed. No hook or MCP server is enabled. |

## Repository hygiene

No agent tooling wrote `.claude/`, `.agents/`, or `skills-lock.json` into the
repository. `.gitignore` already ignores `.agent/`, `.agents/`, `.claude/`,
`.codex/`, `.cursor/`, `.windsurf/` and `.aider*`; `skills-lock.json` is not
needed because installation was done outside the repository. If a future tool
creates it in the repository, add it to `.gitignore` and do not commit it.

## First-use checks (2026-12-16)

Run on the pre-merge `main` tree with temporary tooling outside the repository.
Findings are summarised below and in the handoff. The two host-side findings
were fixed in the Gate 2 follow-up commit; the Semgrep subprocess matches were
reviewed as false positives (reasons below).

### Static analysis (Trail of Bits `static-analysis` workflow)

- `semgrep 1.189.0` (OSS, `--metrics=off`) in the system temp directory. Semgrep
  Pro was unavailable (`semgrep-core-proprietary` and `SEMGREP_APP_TOKEN`
  absent); the CodeQL CLI is not installed. `PYTHONUTF8=1` was needed on
  Windows so semgrep output did not fail with `cp1252` encoding errors.
- Seven completed scans, zero failed/skipped: `p/secrets`, `p/security-audit`,
  `p/python` (28 files), `p/rust` (61 files), Trail of Bits
  `semgrep-rules` (150 files), Decurity `semgrep-smart-contracts` (61 files)
  and Apiiro `malicious-code-ruleset` (94 files). SARIF merged in temp: 460
  results.
- **High / Medium:** none.
- **Low (host-side, reviewed false positive):** six
  `python.lang.security.audit.dangerous-subprocess-use-tainted-env-args`
  results in local test tooling: `scripts/exception_test.py:537`,
  `scripts/frame_test.py:561`, `scripts/screenshot.py:193`,
  `scripts/smoke_test.py:130`, `scripts/stack_test.py:409`,
  `scripts/x2apic_test.py:88`. These scripts pass local CLI/build arguments to
  subprocesses; they do not process untrusted external input. Per-match
  reasons are recorded in the Gate 2 follow-up section below.
- **Informational (rule noise):** 444 note-level
  `rust.lang.security.unsafe-usage.unsafe-usage` matches across 57 files. The
  rule flags any `unsafe` token in kernel/user code and does not check the
  project's `// SAFETY:` invariants. Ten Apiiro matches are false positives:
  four `generic-obfuscation-stringified-binaries` matches on `\x7fELF` magic
  checks (`kernel/src/elf.rs:208`, `scripts/elf_check.py:108`,
  `scripts/m2b_fixtures.py:71`, `scripts/mkimage.py:361`) and six
  `generic-one-liners` matches on long log/usage strings
  (`kernel/src/fat32.rs:343`, `kernel/src/m3b_tests.rs:346`,
  `kernel/src/m3d_tests.rs:511`, `scripts/build.sh:78`,
  `scripts/m3d_test.py:547`, `scripts/m3d_test.py:735`).

### Gate 2 follow-up fixes (2026-12-17)

- `scripts/elf_check.py` `load_elf` now mirrors `kernel/src/elf.rs` rule by
  rule: header identity and sizes, the `e_shnum`/`e_shentsize` rule, the
  32-program-header limit, program-header table bounds, refusal of `PT_INTERP`
  and `PT_DYNAMIC`, exact `PT_LOAD` flags (R, RX or RW), non-zero `p_memsz`,
  `p_filesz <= p_memsz`, file bounds, `p_vaddr + p_memsz` overflow and user-half
  limit, power-of-two alignment and congruence, the total-page limit (64 in
  this check; raised to 128 by M4G with the matching kernel constant), the
  reserved user argument/stack window, segment page overlap, the 8-segment
  limit, and the entry point being inside an executable segment.
  `check_static_user_elf` calls `load_elf`, so it rejects the same files.
  Fixtures added to `scripts/m2b_fixtures.py`: `bad-shentsize-noshdr`,
  `segment-overlaps-arg` and `segment-flags-extra`; `scripts/test.sh` requires
  the host checker to reject every malformed fixture and checks `load_elf`
  directly on the `p_filesz > p_memsz` fixture.
- `scripts/font_asset.py` reads source bytes and decodes UTF-8 explicitly. A
  non-UTF-8 source prints `error: <file>: invalid UTF-8 at byte offset N: ...`
  and exits 1; an unreadable or missing source prints
  `error: <file>: cannot read source: ...` and exits 1; neither prints a
  traceback. `scripts/test.sh` adds negative checks for a non-UTF-8 source
  (byte offset 13) and a missing source.
- Six Semgrep `python.lang.security.audit.dangerous-subprocess-use-tainted-env-args`
  matches reviewed as false positives, with the reason for each:
  - `scripts/exception_test.py:537` — `subprocess.run(marker_command)` runs the
    local `scripts/smoke_test.py` with a list built from the fixed script path,
    argparse image/log paths and constant marker strings; no untrusted external
    input reaches the command.
  - `scripts/frame_test.py:561` — `subprocess.run(command)` runs the local
    `scripts/smoke_test.py` with argparse image/log paths and fixed marker
    strings; no untrusted external input reaches the command.
  - `scripts/screenshot.py:193` — `subprocess.Popen(command, ...)` starts local
    QEMU with `qemu_mod.guest_arguments` built from CLI image/disk paths, fixed
    resolution and local temp files; no untrusted external input reaches the
    command.
  - `scripts/smoke_test.py:130` — `subprocess.Popen(command, ...)` starts local
    QEMU with a list built from argparse image/log paths and fixed QEMU flags;
    no untrusted external input reaches the command.
  - `scripts/stack_test.py:409` — `subprocess.run(command)` runs the local
    `scripts/smoke_test.py` with argparse image/log paths and fixed marker
    strings; no untrusted external input reaches the command.
  - `scripts/x2apic_test.py:88` — `subprocess.Popen(command, ...)` starts local
    QEMU with fixed image/log paths, a CPU model from the CLI and fixed QEMU
    flags; no untrusted external input reaches the command.

### Host fuzzing / property pass

- Temporary Hypothesis 6.177.0 harness on Python host parsers, configured
  for `max_examples=300` per property (nine properties). Seven properties
  passed 300/300 (2,100 examples); two properties stopped at a falsifying
  example. Positive controls passed; nothing was written into the repository.
- Covered: `scripts/elf_check.py` (`load_elf`, `check_static_user_elf`),
  `scripts/fat32_check.py` (`FatChecker` on raw bytes and a mutated 64 MiB
  image, helpers, `fat32_image.validate_long_name`),
  `scripts/logo_asset.py` (`read_png_rgba` on raw and mutated PNG data), and
  the unmerged `design/fonts:scripts/font_asset.py` `parse_source` (read from
  `git show` into temp; the branch was not checked out). There is no host-side
  MADT parser; the kernel MADT parser is covered only by gate fixtures.
- **Low (host-side):** `elf_check.load_elf` accepts a PT_LOAD segment with
  `p_filesz > p_memsz` (minimal proof: `filesz=100`, `memsz=10`, 120-byte
  ELF64; `check_static_user_elf` reports no failures). The kernel validator
  rejects this at `kernel/src/elf.rs:339` with
  `SEGMENT_FILESZ_GT_MEMSZ`; this is a host-check gap, not a kernel bypass.
- **Low (host-side):** `design/fonts` `scripts/font_asset.py` `parse_source`
  raises an uncaught `UnicodeDecodeError` for non-UTF-8 source bytes (minimal
  input `b"\x80"`); `main()` catches only `OSError` and `FontError`, so the
  build tool prints a traceback instead of a clean error. No kernel effect.
- **Passed:** ELF static checker 300/300; FAT32 four properties 1,200/1,200;
  PNG decoder 300/300; valid-UTF-8 font source mutations 300/300; all positive
  controls (m3e ELF, clean base FAT32, 2x2 PNG, 352-glyph font compile).
