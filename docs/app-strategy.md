# App strategy

Short version of how Forgeframe gets applications. The longer draft is
[`appsuite_plan.md`](appsuite_plan.md). This is a plan, not a dependency: the
tree adds no app and no crate.

## The lightness rule

Choose the lightest app that meets the need. Native Rust apps are the default.
Use a Windows app through the compatibility layer only as a fallback when no
good Rust app exists. Heavy apps are optional and are not part of the base
system.

## The order

1. **A Rust `std` target for Forgeframe.** Files, threads, time, processes,
   and later sockets. Without this, ordinary Rust programs cannot build for
   the system.
2. **A `winit` + `softbuffer` backend on the user-space compositor.** Windows,
   input events, and a pixel buffer. This is the main multiplier: one backend
   unlocks many GUI apps.
3. **A curated suite of ported open-source Rust apps.** Small, proven apps
   first. `wgpu` and GPU-heavy apps come later.

Redox OS is the reference. It is a Rust operating system that has already built
its `std` target and ported a desktop suite, so its sequence and its pain points
are the model to study.

## Windows compatibility (planned)

Running as many Windows `.exe` programs as possible through a compatibility
layer is a **planned track**, not a research note. The options and the open
runtime decision are in
[`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md).

- The compatibility runtime is not chosen yet: an own Rust PE32+ loader and
  Win32 layer, unmodified Wine on a POSIX layer, or a virtualisation fallback.
  All options stay in user space, and the kernel does not implement the NT
  kernel ABI or Windows drivers.
- The first useful proof is one 64-bit console program with a named test; GUI
  programs follow after the M4 compositor. NTFS read, SMB and RDP clients are
  native Forgeframe components independent of the runtime choice.
- Every claimed program needs a named test with written pass criteria. Publish
  a compatibility list of tested programs only; no program is claimed without
  a passing test.
- Wine and ReactOS are references for behaviour and documentation. Their GPL or
  LGPL code is not copied into the Forgeframe codebase without a separate
  recorded licence decision. Microsoft DLLs, fonts and other Microsoft files
  are never bundled.

Nothing runs Windows programs today. The compatibility list is empty until the
first named test passes.

## The file manager

The M4 file manager uses **rustyfiles** (MIT,
<https://github.com/gelenmedya/rustyfiles>) as its design basis, not as a
dependency.

- Its Windows UI is GPUI plus `windows-rs` and Win32 shell calls; its macOS UI
  is AppKit. That window layer cannot run on Forgeframe, so **the UI is
  rewritten** for the Forgeframe toolkit.
- The platform-independent core logic (`rf-core`: locations, history, entries,
  formats) may be reused after the Rust `std` target exists.
- Three design rules carry over: list folders off the UI thread, keep the core
  model separate from drawing, and give the copy engine explicit progress,
  skip, and retry states.
- Reference version: commit
  `fc09901e3db7636f657a600025ec25f1622a0407` (14 December 2026). Its `LICENSE`
  is MIT, copyright (c) 2026 Özer Güzel (gelenmedya). Any reused file keeps
  that notice, and [`dependencies.md`](dependencies.md) records the same pin
  when code is actually vendored. No crate or source is a dependency now.

## Planned desktop apps

The suite replaces the usual Windows applications with free, open-source Rust
apps. Each entry is a candidate, not a dependency. The licence is verified at
the pinned version before bundling.

| Role | Planned app or base | Replaces | Status |
| --- | --- | --- | --- |
| File explorer | rustyfiles (MIT) design basis, UI rewritten | File Explorer | Planned |
| Terminal | A Rust terminal emulator on the native PTY/serial layer | Windows Terminal | Planned |
| Text editor | A small Rust editor on the shared toolkit | Notepad | Planned |
| Browser | A Rust browser engine or a native shell around one | Edge | Planned |
| Image viewer | A Rust image viewer | Photos | Planned |
| Settings | A native settings app | Settings | Planned |

The list is deliberately short. A role enters the suite only when it has a
named smoke test and a verified licence.

## Planned server apps

The server edition is planned for M6. These are **candidates**, not
dependencies. Each licence must be verified at the pinned version before
bundling, and each app needs a named test on Forgeframe.

| Role | Candidate | Why it fits | Licence |
| --- | --- | --- | --- |
| SSH server | `russh` plus a small Forgeframe server | Rust SSH library; the server policy stays in this repository | To verify before bundling |
| Lightweight web server | `axum` | Small Rust HTTP service layer | To verify before bundling |
| DNS resolver | `hickory-dns` | Rust DNS resolver and server components | To verify before bundling |
| Container or service runner | `youki` | Rust OCI runtime; useful as a service-runner reference | To verify before bundling |
| System monitoring | `bottom` or `sysinfo` | Rust monitoring UI and system-information library | To verify before bundling |

Prefer Rust projects. A candidate is not a dependency until it is pinned,
licensed, tested and recorded in [`dependencies.md`](dependencies.md).

## Licensing and bundling

- Every bundled app's licence is verified at its pinned commit or release
  before it ships.
- Pin the version, record the source URL and local patches, and keep the
  required notices.
- Prefer apps whose platform code is already isolated behind `winit`,
  `softbuffer`, or `wgpu`.
- Each app needs a smoke test on Forgeframe before it enters an image.
- Windows compatibility follows the separate licensing rules in
  [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md).
