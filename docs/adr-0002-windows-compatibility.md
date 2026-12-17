# ADR-0002: Windows compatibility in user space

- Status: **Open for maintainer decision** (runtime not chosen)
- Date: 2026-12-16
- Deciders: Forgeframe maintainer
- Related: [`charter.md`](charter.md), [`app-strategy.md`](app-strategy.md),
  [`process-model.md`](process-model.md), [`roadmap.md`](roadmap.md)

## Context

Forgeframe aims to be a lightweight operating system that feels familiar to
Windows users and runs as many Windows programs as possible through a
compatibility layer. That includes `.exe` programs and common Windows file
formats and network services. The kernel is a small Rust kernel with its own
syscall surface, W^X mappings, guard pages and isolated ring-3 processes. It
does not implement the NT kernel ABI and has no Windows drivers.

Running Windows programs is **planned**. Nothing in this repository runs a
Windows program today.

## Principles for every option

- **User space only:** compatibility runs in user space with the same isolation
  as native programs.
- **No kernel privileges:** the compatibility layer gets no kernel privileges.
  The kernel does not implement the NT kernel ABI or Windows drivers.
- **Fault containment:** a Windows program or compatibility component that
  crashes kills only its own process. The rest of the system keeps running.
- **Tested list only:** run as many Windows programs as possible, each proven
  by a named test and listed publicly. No program is claimed without a passing
  test and written pass criteria. A program that is not on the list is
  unsupported, even if it starts.
- **No Microsoft files:** never bundle or redistribute Microsoft DLLs, fonts,
  icons, sounds or other Microsoft files. The user supplies any Windows files
  that a program needs, subject to their own licence.
- **Licence separation:** do not copy GPL or LGPL code into the Forgeframe
  codebase. Record every compatibility dependency and its licence in
  [`dependencies.md`](dependencies.md) before it ships.

## Decision status

**Open for the maintainer.** The compatibility runtime is not chosen. The
options below are alternatives, not a decision. A final decision must name the
selected option, its licence obligations, the first named console test and the
roadmap slice that owns the work.

## Runtime options

### Option A - Own PE32+ loader and Win32 layer in Rust

- **Work needed:** a PE32+ loader that maps an image into a normal Forgeframe
  process; a Win32 API layer that translates calls into Forgeframe's native
  syscalls; loading user-supplied DLLs; a 64-bit console subset first, then a
  Win32 GUI subset on the Forgeframe compositor after M4; tests for each claimed
  program.
- **Likely coverage:** grows one API and one program at a time. Console
  programs come first; GUI programs need the M4 compositor. Breadth is lower
  early than a full compatibility runtime, but every supported path stays under
  project control and can be tested directly.
- **Licence obligations:** new runtime code stays in Forgeframe under
  MIT OR Apache-2.0. Wine and ReactOS may be studied for behaviour only; their
  code is not copied in without a separate recorded licence decision. Microsoft
  files are never redistributed.
- **Resource cost:** a small native compatibility layer keeps base memory,
  disk and startup cost lower than a full runtime or a virtual machine. The
  development cost is high because each API path is written and tested by the
  project. Any size or memory estimate is unverified until measured.

### Option B - Unmodified Wine as a separate user-space component on a POSIX layer

- **Work needed:** first a POSIX-compatible syscall layer and a libc port.
  Wine also needs the process, thread, signal, memory-mapping, file, socket
  and shared-library facilities that layer provides. After that: build and run
  unmodified Wine as a separate user-space component, integrate its display,
  input, audio and network paths, and keep its code outside the Forgeframe
  codebase.
- **Likely coverage:** high for Windows console and GUI programs that Wine
  already supports, once the POSIX layer, libc port and Wine integration work.
  Coverage is limited by Wine's own gaps and by the parts of the desktop,
  graphics, audio and network stack that Forgeframe has not built yet.
  Kernel-dependent software, anti-cheat systems and some installers remain
  unsupported.
- **Licence obligations:** Wine is LGPL-2.1-or-later. Keep Wine in a separate
  user-space component or package, outside the MIT OR Apache-2.0 Forgeframe
  codebase. Provide the required notices and source, and preserve the relinking
  rights that the LGPL requires. Do not copy Wine code into Forgeframe. The
  user supplies Microsoft DLLs and other Windows files; none are redistributed.
  Legal review is required before shipping.
- **Resource cost:** high compared with native Rust apps and option A. A POSIX
  layer, libc and Wine add memory, disk, startup time and maintenance cost.
  Wine would be an optional compatibility component, not part of the
  lightweight default desktop. All estimates are unverified until measured.
- **Roadmap estimate:** option B needs a POSIX-compatible syscall layer and a
  libc port first. Neither is in the current roadmap. Estimate: add them as
  new prerequisite slices after M4 and before the M8 compatibility work, for
  example an early-M8 POSIX/libc stage followed by Wine packaging and
  integration. That would extend the roadmap and delay M8; the slices are not
  scheduled until the maintainer chooses this option.

### Option C - Virtualisation fallback

- **Work needed:** a virtual-machine monitor, either written in Rust or an
  existing VMM kept as a separate user-space component; virtual storage,
  display, input and network bridging; a user-supplied Windows image; start,
  stop and recovery management.
- **Likely coverage:** close to full for programs that run inside a Windows
  virtual machine, including programs that depend on Windows drivers or kernel
  services. The experience is virtualised rather than native, and good desktop
  integration needs extra work.
- **Licence obligations:** the VMM's licence must be recorded and kept separate
  from the Forgeframe codebase if it is GPL or LGPL. The user supplies the
  licensed Windows image; Microsoft files are never redistributed.
- **Resource cost:** very high: guest memory, disk, CPU and boot time on top of
  the VMM. It is a fallback for programs the other options cannot run, not the
  default compatibility path.

## Tests and compatibility claims

- Every claimed program has a **named test** with written pass criteria.
- The test records the exact program version, the Forgeframe commit, the
  compatibility-layer version and the observed result.
- Publish a **compatibility list of tested programs only**. Do not list a
  program as working because it is expected to work.
- A program that is not on the list is unsupported, even if it starts.
- A failing test is a bug in the compatibility layer or a documented limit,
  not a reason to weaken process isolation.

## Order of work

- Whatever runtime is chosen, the first useful proof is one 64-bit console
  program with a named test and a public compatibility-list entry.
- GUI integration starts only after the M4 desktop and shared UI toolkit exist.
- File and network interoperability (NTFS read, an SMB client and an RDP
  client) remains native Forgeframe work and does not depend on the runtime
  decision.
- The kernel stays small and keeps its isolation rules under every option.

## Sources

- ReactOS (GPL-2.0, some LGPL and GPL-3) reimplements the NT kernel, HAL,
  drivers and win32k in the kernel. Forgeframe rejected that architecture.
  ReactOS code is not ported, translated or copied: a translation is a
  derivative work.
- Allowed uses: DLL dependency map, behaviour reference for undocumented edge
  cases, test ideas, and a list of programs known to run. Primary spec:
  Microsoft's published PE and Win32 docs.
- Clean-room rule for M8: the agent that reads ReactOS or Wine source writes
  behaviour specs only (prose, no code). A different agent implements from
  those specs and the Microsoft docs, and does not read ReactOS or Wine
  source.

## Alternatives considered

- **Kernel-level NT compatibility.** Implement the NT kernel ABI and Windows
  drivers inside the Forgeframe kernel. Rejected: too much attack surface, too
  much privileged code, and it would break the small-kernel design.
- **Virtualisation only.** Run a full Windows system in a virtual machine and
  make that the only compatibility path. Rejected as the primary path because
  it is heavy and gives no native desktop integration. It remains option C as
  a fallback.
- **No compatibility track.** Rejected because feeling familiar to Windows
  users and running Windows programs is a core goal.

## Consequences

- The kernel stays small and keeps its existing isolation rules.
- The compatibility layer can fail, be restarted and be tested like any other
  user-space service.
- Some programs will never run without a virtual machine. The compatibility
  list and the fallback make that limit explicit.
- The runtime choice affects licence obligations, resource cost and schedule.
  That choice remains open for the maintainer.
