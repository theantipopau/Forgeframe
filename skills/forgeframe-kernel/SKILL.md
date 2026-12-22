---
name: forgeframe-kernel
description: "Use this skill for any Forgeframe work in this repository: planning or implementing a milestone slice, editing the Rust no_std kernel, user programs, syscall surface, ELF/FAT32/RAMFS/ACPI/font parsers, gates, scripts/test.sh, commits or two-agent coordination. It points to the authoritative project documents and records how to prove a change."
---

# Forgeframe kernel contribution guide

## Read the authoritative documents first

Do not copy their limits or tables into a change. Read and link them, and
update them when behaviour, limits or errors change.

- Aim, status labels, safety rules and unverified budgets:
  [`docs/charter.md`](../../docs/charter.md)
- Address spaces, scheduler, lifecycle, exit-status encoding, syscall table,
  untrusted-input limits and errors:
  [`docs/process-model.md`](../../docs/process-model.md)
- Milestone order and the current slice:
  [`docs/roadmap.md`](../../docs/roadmap.md). For the latest slice, read its
  `docs/milestone-*.md` record.
- Compatibility boundary and open runtime decision:
  [`docs/adr-0002-windows-compatibility.md`](../../docs/adr-0002-windows-compatibility.md)
- User-space compositor, shared buffers, input separation and toolkit:
  [`docs/adr-0003-compositor-and-toolkit.md`](../../docs/adr-0003-compositor-and-toolkit.md)
- Build commands, project rules and contributor checklist:
  [`CONTRIBUTING.md`](../../CONTRIBUTING.md)
- Pinned tools, dependencies and licences:
  [`docs/dependencies.md`](../../docs/dependencies.md)
- Visual and typography direction:
  [`docs/design-language.md`](../../docs/design-language.md) and
  [`docs/typography.md`](../../docs/typography.md) when present.
- Windows 11 familiarity rule and parity tables:
  [`docs/specs/windows-parity.md`](../../docs/specs/windows-parity.md). UI must
  feel immediately familiar to a Windows 11 user: same placement, function
  names, shortcuts, gestures and defaults; only identity differs. Write a 3 to
  5 line "Windows 11 reference behaviour" note in the UI spec before designing
  it. A deviation needs a written reason (unsafe, impossible or deliberate
  improvement) in the parity table. If a task is silent, copy Windows.

## Work in milestone slices

- Follow the roadmap M0 to M8. One commit covers one slice or one focused fix.
- Start only the slice the coordinator assigned. Stop after it is committed,
  tested and reported unless the coordinator asks for the next slice.
- Rust-first: every base-system component is Rust. A non-Rust component needs
  a recorded exception and licence decision.
- The kernel is `#![no_std]` and links **no external crates**. Use `core`,
  `alloc` with the in-tree heap, and approved in-tree code. Do not add a kernel
  crate or dependency without approval.
- Never bundle Microsoft files. Do not copy GPL or LGPL code into the project.
  Record every dependency and licence in `docs/dependencies.md`.
- Preserve W^X, guard pages, per-process address spaces, SMEP/SMAP copies and
  fault containment. A ring-3 fault kills only its process.

## Gate and negative-control pattern

- Every behaviour change needs a gate that can fail. The gate must check real
  observed output, not a restatement of the code.
- Add a negative control or malformed fixture where a wrong result must fail
  for the right reason. For parsers and syscalls, prove the refusal code,
  no kernel fault, and unchanged frames, heap and process table.
- Keep gates at 256 MiB and 512 MiB where the existing milestone pattern does.
  Check no leaks against the recorded baseline.
- Host-side checks parse untrusted artifacts independently from the kernel.
  Kernel-side checks prove the runtime path. Neither replaces the other.
- Do not claim support, a measurement or a budget is met without real test
  output. Write unverified targets as unverified.
- When a check fails, fix the cause. Do not weaken assertions or hide errors.
- Update the milestone document with the command, result and limits. Update
  README, roadmap and charter tables when milestone status changes.

## Build and test

- Full acceptance suite: `./scripts/test.sh`. It must exit 0 with **0 compiler
  warnings**.
- The suite builds the test images, boots at 256 MiB and 512 MiB, runs
  negative controls, host checks, earlier milestone gates and the x2APIC
  `-cpu max` gate. It writes logs and resource values under `build/logs/`.
- `scripts/build.sh` writes `build/forgeframe.img`. Scratch images and logs
  stay under `build/` and are never committed.
- The full suite takes several minutes. Run it as a background command, log
  to `build/logs/`, and check the exit status and warning count.
- Do not run `scripts/fetch-deps.sh`. Use the pinned tools in `tools/` and do
  not edit `tools/`.
- For a focused slice, build and run the smallest relevant gate first, then
  the full suite before the commit is accepted. A docs-only change can use a
  diff check instead.

## Syscall and ABI rules

- [`docs/process-model.md`](../../docs/process-model.md) holds the **single**
  syscall number table and each number's status. Check it before adding or
  using a number. Calls 0-8 and 10-17 are assigned; 9 (`map`) is planned and
  returns `-1`; `0x7F00..=0x7FFF` is test-only and never dispatched by a
  normal build; every other number returns `-1`.
- ABI: syscall number in `rax`; arguments in `rdi`, `rsi`, `rdx`, `r10`,
  `r8`, `r9`; result in `rax` as a non-negative value or a documented negative
  error code.
- Never dereference a user pointer before validation. Use the validated
  copy-in/copy-out helpers and kernel buffers. Copy every path, argv, buffer
  and length through them.
- There is no `fork`. `spawn` (17) loads a static ELF64 from `/disk` into a
  bounded static buffer and reuses the ELF validator and loader.
- Exit status encoding, kill reasons and shell output are defined in
  `docs/process-model.md`. Keep the kernel constants and shell decoding in
  sync; test both normal and killed statuses.
- Keep the syscall table, error codes, limits and docs aligned in the same
  change.

## Treat all external input as untrusted

- Inputs include the boot image, ELF files, FAT32 volumes, RAMFS images,
  ACPI/MADT/MCFG tables, PCI and virtio device data, embedded fonts and logos,
  syscall pointers and lengths, and keyboard/COM1 bytes.
- Validate magic, version, sizes, offsets, alignment, checksums, ordering,
  overlaps, cycles, bounds and pointers with checked arithmetic **before**
  using data, allocating frames or touching the heap.
- Refusals return the stable documented error or print a clear diagnostic.
  They must not fault the kernel and must leave frames, heap and table
  baselines unchanged.
- The kernel heap fails closed in interrupt context. Interrupt handlers do
  bounded work only: no allocation, no blocking lock, no printing in the hot
  path; wake a blocked process and send EOI where required.
- Never silently accept truncated, oversized, overlapping or malformed data.
  Add a fixture for each refusal class and keep positive controls.
- Host scripts that parse artifacts are also untrusted-input code: use bounds
  checks and fail with a clear error.

## Unsafe and assembly invariant style

- Every `unsafe` block states its invariants in a `// SAFETY:` comment next
  to the block. Every `unsafe fn` has a `# Safety` section that says what the
  caller must uphold.
- Keep unsafe blocks small and local. Put the invariant behind a safe wrapper
  where practical. Prove non-null, alignment, initialization, bounds, aliasing
  and lifetime before a dereference.
- Do not add `unsafe` to bypass a check. Preserve `CR0.WP`, NX, SMEP/SMAP and
  the read-only kernel mappings.
- The kernel target emits no SSE data instructions; FPU/SSE process state uses
  FXSAVE/FXRSTOR only, as documented in `docs/process-model.md`.
- Assembly entry stubs and page-table code must keep the documented stack,
  CR3 and register contracts. Test negative controls for mapping bugs.

## Commits, authorship and two-agent coordination

- Use a short imperative subject with the project prefix, for example
  `feat(kernel): ...`, `fix(fat32): ...`, `fix(test): ...`, `docs: ...`.
  Explain why in the body. Keep one slice or focused fix per commit.
- The commit **author and committer** must be
  `Matthew Hurley <171001439+theantipopau@users.noreply.github.com>`.
- AI-assisted commits keep the agreed attribution footer:
  `🤖 Generated with Codebuff` and
  `Co-Authored-By: Codebuff <noreply@codebuff.com>`.
- Stage only the files for the slice. Never commit `build/`, `tools/`, logs,
  generated images, local agent files or external skill checkouts.
- Agent 1 (backend) owns `main` and is the **only** agent that pushes `main`.
  Agent 2 owns `design/fonts` and the separate `../forgeframe-design` worktree.
- While Agent 2 works, do not touch `design/*`, `../forgeframe-design`,
  `fonts/`, `imgs/`, design docs, `kernel/src/framebuffer.rs` or
  `kernel/src/font.rs`. Keep shared-file edits (`README.md`, roadmap and
  similar) small to avoid conflicts.
- Agent 2 rebases `design/fonts` onto current `main`. Agent 1 merges it only
  after the coordinator says `merge design/fonts`, then runs the required
  checks and reports the result. Do not start the next milestone before that.
- Do not force-push, rewrite shared history or push a branch other than `main`
  without a coordinator instruction. Check whether the remote has moved
  before pushing; if it has commits local lacks, stop and report.
- Local skill notes: [`docs/agent-skills.md`](../../docs/agent-skills.md)
  records the pinned external skills and where they override nothing in this
  guide. The Forgeframe rules above always take precedence.
