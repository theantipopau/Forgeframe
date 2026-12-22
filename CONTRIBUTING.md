# Contributing to Forgeframe

Forgeframe aims to be a lightweight operating system that feels familiar to
Windows users, runs as many Windows programs as possible through a
compatibility layer, ships free Rust apps as the default, uses few resources
and boots quickly. Read [`docs/charter.md`](docs/charter.md) for the full aim,
targets and status labels.

**Status:** early development. Forgeframe boots and runs in QEMU only. It is
not usable as a daily operating system or server yet.

## Getting started

The scripts target a Windows 10/11 x86_64 host with Git Bash. No administrator
rights are needed. Install Git Bash, Python 3.10 or newer, 7-Zip and `rustup`
with the pinned toolchain from `kernel/rust-toolchain.toml`. From the
repository root:

```bash
# Fetch pinned QEMU, OVMF and Limine into tools/
./scripts/fetch-deps.sh

# Build the kernel, user programs and bootable image
./scripts/build.sh

# Boot headless in QEMU (omit --headless for a window)
./scripts/run.sh --headless

# Full acceptance suite: M0 through M3D, negative controls and x2APIC -cpu max
./scripts/test.sh
```

`build.sh` writes `build/forgeframe.img`. `test.sh` must pass with 0 compiler
warnings. The full suite takes time and writes logs to `build/logs/`.

The M3D filesystem gate can be run alone:

```bash
./scripts/build.sh --m3d-gate
python scripts/fat32_image.py --out build/m3d-scratch.img
python scripts/m3d_test.py \
    --image build/forgeframe-test-m3d-gate.img \
    --log-prefix build/logs/m3d-gate-256M \
    --memory 256M \
    --scratch build/m3d-scratch.img
```

## How work is done

- Work in small milestone slices. Keep each change focused and link it to the
  roadmap or a milestone document.
- Every behavior change has a gate that can fail. Add a negative control where
  a wrong result must make the gate fail, and show that it fails for the right
  reason.
- Never claim support without test evidence. Use real command output and logs.
- `scripts/test.sh` must pass with 0 compiler warnings before a change is
  accepted.
- Update the relevant milestone, limits and error documentation when behavior
  changes.

## Project rules

- Do not bundle or redistribute Microsoft code, DLLs, fonts, icons, sounds or
  other Microsoft files. A user supplies any Windows files needed at runtime.
- Do not copy GPL or LGPL code into Forgeframe. Study references such as Wine
  and ReactOS for behavior only. Record every dependency decision and licence
  in [`docs/dependencies.md`](docs/dependencies.md).
- Do not add new kernel crates without discussion. `kernel/` links no external
  crates today; `core` and `alloc` come from the pinned Rust toolchain.
- Rust-first: every base-system component is Rust. A non-Rust component needs a
  recorded exception with its reason.
- Desktop UI follows [`docs/design-language.md`](docs/design-language.md) and
  the Windows 11 familiarity rule in
  [`docs/specs/windows-parity.md`](docs/specs/windows-parity.md): same
  placement, function names, shortcuts, gestures and defaults; only identity
  differs. Write a 3 to 5 line Windows 11 reference behaviour note in the spec
  before designing UI, and record deviations with a reason in the parity
  table. If a task is silent, copy Windows.

## Kernel safety

- Every `unsafe` block states the invariants that make it sound. Keep unsafe
  blocks small and local.
- Treat every external input as untrusted. This includes boot images,
  filesystems, ACPI tables, ELF files, syscall pointers and sizes, and device
  data. Validate bounds, checksums, lengths and state before use.
- Never allocate memory in interrupt context. The kernel heap fails closed
  there, and interrupt handlers must not take blocking locks.
- Keep W^X mappings, guard pages and user-pointer validation intact. Do not
  weaken fault containment to make a program appear to work.

## AI-assisted contributions

AI-assisted contributions are welcome. Say which parts were generated or
assisted. Include real test output and logs from your own run. Never invent
logs, hashes, timings or measurements, and review generated code as carefully
as hand-written code.

## Good first areas

These areas come from [`docs/roadmap.md`](docs/roadmap.md):

- Add or tighten gate coverage and negative controls in `scripts/test.sh` and
  the milestone gate scripts.
- Improve documentation so it matches the roadmap, measured logs and current
  behavior.
- Add malformed-input fixtures for the existing untrusted-input validators:
  ELF files, ACPI/MCFG tables, `FFRAMFS1` images, FAT32 volumes and the boot
  logo.

## Commit style

Use a short imperative subject with the repository's conventional prefix, for
example:

- `feat(kernel): ...`
- `fix(fat32): ...`
- `fix(test): ...`
- `docs: ...`
- `boot: ...`

Keep one milestone slice or one focused fix per commit. In the body, say why
the change is needed. If AI tools helped, add the agreed attribution footer.

## Pull request checklist

- [ ] The change is one focused milestone slice or fix.
- [ ] `scripts/test.sh` passes with 0 compiler warnings, or the description
      states the smaller check run for a docs-only change.
- [ ] New or changed behavior has a gate that can fail and a negative control.
- [ ] Test output in the description is real; no log or measurement is
      invented.
- [ ] Documentation, limits and error codes are updated.
- [ ] No Microsoft files or GPL/LGPL code were added.
- [ ] `unsafe` invariants, untrusted input and interrupt-context rules are
      respected.
- [ ] UI changes follow `docs/design-language.md`.
- [ ] AI assistance is stated in the description or commit footer.
- [ ] The contribution is offered under MIT OR Apache-2.0.

## Bug reports

Include enough detail for someone else to reproduce the problem:

- the Forgeframe commit (`git rev-parse HEAD`);
- the QEMU version (`tools/qemu/qemu-system-x86_64.exe --version` or
  `qemu-system-x86_64 --version`);
- the exact command, image, memory size, machine type and scratch image used;
- expected behavior and observed behavior;
- a real serial log excerpt from `build/logs/`, including the relevant
  `FORGEFRAME:` lines and the exit status.

Use the bug report issue template. Do not paste invented logs.

## Security issues

Do not report security issues in a public issue or discussion. Use GitHub
private vulnerability reporting through the repository Security tab or
<https://github.com/theantipopau/Forgeframe/security/advisories/new>. Keep the
details private until a fix or advisory is ready.

## Licence

Forgeframe is dual-licensed under **MIT OR Apache-2.0**. See
[`LICENSE-MIT`](LICENSE-MIT) and [`LICENSE-APACHE`](LICENSE-APACHE).

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in Forgeframe by you, as defined in the Apache-2.0
licence, shall be dual licensed as above, without any additional terms or
conditions.

## Code of conduct

Be respectful and constructive. Harassment, discrimination, personal attacks
and sharing private information without consent are not acceptable. Discuss
code and behavior, not people, and assume good faith. Maintainers may edit or
remove comments and may block contributors who break these rules.
