# App strategy

Short version of how Forgeframe gets applications. The longer draft is
[`appsuite_plan.md`](appsuite_plan.md). This is a plan, not a dependency: the
tree adds no app and no crate.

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

## Windows binaries

Running existing Windows `.exe` programs is a **separate research track**. It
needs a loader, a Win32 API layer, and a large runtime surface. It is not
promised, and Forgeframe must not be described as Windows-compatible without
test evidence. A virtual machine for selected apps is the fallback.

## Licensing and bundling

- Every bundled app's licence is verified at its pinned commit or release
  before it ships.
- Pin the version, record the source URL and local patches, and keep the
  required notices.
- Prefer apps whose platform code is already isolated behind `winit`,
  `softbuffer`, or `wgpu`.
- Each app needs a smoke test on Forgeframe before it enters an image.
