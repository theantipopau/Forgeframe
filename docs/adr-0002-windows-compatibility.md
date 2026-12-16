# ADR-0002: Windows compatibility in user space

- Status: **Proposed**
- Date: 2026-12-16
- Deciders: Forgeframe project
- Related: [`charter.md`](charter.md), [`app-strategy.md`](app-strategy.md),
  [`process-model.md`](process-model.md), [`roadmap.md`](roadmap.md)

## Context

Forgeframe aims to fit into existing Windows environments. That aim includes
running selected Windows programs (`.exe` files) and working with common
Windows file formats and network services. The kernel is a small Rust kernel
with its own syscall surface, W^X mappings, guard pages and isolated ring-3
processes. It does not implement the NT kernel ABI and has no Windows drivers.

Running Windows programs is **planned**. Nothing in this repository runs a
Windows program today.

## Decision

Windows programs run through a **user-space compatibility subsystem**.

- A **PE32+ loader** maps the program image into a normal Forgeframe process.
- A **Win32 API layer** translates the calls the program makes into
  Forgeframe's own native syscalls.
- The compatibility subsystem uses only the public syscall surface. It gets no
  kernel privileges and no private kernel entry points.
- The kernel does **not** implement the NT kernel ABI or Windows drivers.

The compatibility subsystem is a normal user-space service plus libraries. A
Windows program is an ordinary Forgeframe process with the same address-space
rules, W^X, guard pages and fault containment as a native program. A crash in
the compatibility layer or in the Windows program kills only that process.

## Order of work

1. **64-bit console programs.** A PE32+ loader and the console subset of Win32
   first. This is the smallest useful proof and needs no compositor.
2. **A subset of Win32 GUI programs on the Forgeframe compositor.** Window
   creation, messages, drawing and input through the native compositor. This
   starts only after the M4 desktop and shared UI toolkit exist.
3. **File and network interoperability.** NTFS read, an SMB client and an RDP
   client. These are native Forgeframe components that the compatibility layer
   can use; they are not Windows kernel drivers.

## Tests and compatibility claims

- Every claimed program has a **named test** with written pass criteria.
- The test records the exact program version, the Forgeframe commit, the
  compatibility-layer version and the observed result.
- Publish a **compatibility list of tested programs only**. Do not list a
  program as working because it is expected to work.
- A program that is not on the list is unsupported, even if it starts.
- A failing test is a bug in the compatibility layer or a documented limit,
  not a reason to weaken process isolation.

## Licensing

- Study Wine and ReactOS behaviour and documentation. They are useful
  references for API semantics and edge cases.
- Do **not** copy Wine or ReactOS code into Forgeframe without a separate,
  recorded licence decision. Wine is LGPL and ReactOS is mostly GPL; their
  code has different obligations from this project's MIT OR Apache-2.0
  licence.
- Never bundle or redistribute Microsoft DLLs, fonts or other Microsoft files.
  The user supplies any Windows files that a program needs, subject to their
  own licence.
- Record every compatibility dependency and its licence in
  [`dependencies.md`](dependencies.md) before it ships.

## Alternatives considered

- **Kernel-level NT compatibility.** Implement the NT kernel ABI and Windows
  drivers inside the Forgeframe kernel. Rejected: too much attack surface, too
  much privileged code, and it would break the small-kernel design.
- **Virtualisation only.** Run a full Windows system in a virtual machine.
  Rejected as the primary path because it is heavy and does not give a native
  desktop integration. Kept as a fallback for programs the user-space layer
  cannot run.
- **No compatibility track.** Rejected because fitting into Windows
  environments is one of the project's three goals.

## Consequences

- The kernel stays small and keeps its existing isolation rules.
- The compatibility layer can fail, be restarted and be tested like any other
  user-space service.
- Some programs will never run without a virtual machine. The compatibility
  list and the fallback make that limit explicit.
- The first useful result is a console program, not a GUI program. GUI support
  depends on the M4 compositor.
