# Forgeframe OS: App Suite and Compatibility Plan

*Familiar on the surface. Built differently underneath.*
Draft v0.1, 14 December 2026. Short version: [`app-strategy.md`](app-strategy.md).

## 1. Position

Forgeframe will ship a curated suite of free, open-source Rust applications that cover the everyday roles of the Windows desktop. Apps are ported to Forgeframe by implementing standard Rust platform layers, not by rewriting each app from scratch.

**Running as many Windows programs (.exe) as possible through a compatibility layer is a planned track.** The runtime choices are an own Rust PE32+ loader and Win32 layer, unmodified Wine on a POSIX layer, or a virtualisation fallback. The options, principles and open maintainer decision are in [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md). Nothing runs Windows programs today; the compatibility list stays empty until named tests pass.

## 2. Platform layers to build

- **Rust standard library:** a std target so ordinary Rust programs compile for Forgeframe (files, threads, time, processes, later sockets).
- **winit + softbuffer backend:** windows, input events and pixel buffers on the Forgeframe compositor. This is the main multiplier for GUI apps.
- **wgpu (later):** hardware-accelerated rendering for GPU-heavy apps such as Zed.
- **Reference:** Redox OS (MIT) has already done this for a Rust OS and is the main reference for how to sequence it.

## 3. Recommended app suite

| Role (Windows equivalent) | Primary choice | Alternatives | Licence* | Port effort | Phase |
|---|---|---|---|---|---|
| File Explorer | rustyfiles (design base; reuse rf-core logic) | COSMIC Files | MIT | Medium: new UI on Forgeframe toolkit | A then B |
| Terminal | Alacritty | WezTerm, Rio | Apache-2.0 | Low-medium (winit) | B |
| Shell (PowerShell) | Nushell | - | MIT | Low once std works | A |
| Core utilities | uutils coreutils, ripgrep, fd, bat | - | MIT / Apache-2.0 / Unlicense | Low | A |
| Notepad | COSMIC Text Editor | Helix (terminal) | GPL-3.0 / MPL-2.0 | Medium | B |
| Code editor (VS Code) | Lapce | Zed (needs GPU) | Apache-2.0 / GPL-AGPL mix | High | C |
| Settings | Forgeframe-native (COSMIC Settings as reference) | - | Own / GPL-3.0 ref | Build own | B |
| Task Manager | Forgeframe-native, using M0 observability contract | bottom (CLI) | Own / MIT | Build own | B |
| Photos | ViewSkater | Loupe (GTK4) | MIT/Apache-2.0 / GPL-3.0 | Medium | B |
| Disk cleanup / duplicates | Czkawka | - | Verify (CLI vs GUI differ) | Medium | C |
| Documents / PDF output | Typst | - | Apache-2.0 | Low (CLI) / high (GUI) | C |
| Browser (Edge) | Servo | NetSurf (interim, C) | MPL-2.0 | Very high | D |
| Remote desktop | RustDesk | - | AGPL-3.0 | High (network, video) | D |

\*Licences must be verified against each repository at the pinned version before bundling. MIT/Apache-2.0 suit bundling best; GPL/AGPL/MPL impose source-sharing obligations.

## 4. File Explorer: rustyfiles

rustyfiles (MIT) is the chosen basis for the Forgeframe file manager. Its interface uses GPUI, windows-rs and Win32 shell calls on Windows and AppKit on macOS, so the window layer cannot run on Forgeframe. The plan is:

- Study and, where licence-compatible, reuse the platform-independent rf-core logic once the Rust std target exists (Phase A).
- Build a new Forgeframe UI on the winit/softbuffer layer (Phase B), keeping the familiar Windows layout: sidebar, breadcrumbs, tabs, details view.
- Keep three design rules: list folders off the UI thread; separate the core model (location, history, entries) from drawing; give the copy engine explicit progress, skip and retry states.
- Retain the MIT notice and record the source commit in `docs/dependencies.md`.

**Acceptance target (M4):** open a folder, switch windows, and copy a file with visible progress, without the UI freezing on a slow disk.

## 5. Phasing

| Phase | Forgeframe prerequisite | What it unlocks |
|---|---|---|
| A | Rust std target: files, threads, time, processes (after M2-M3) | Nushell, coreutils, ripgrep, fd, bat; rustyfiles core logic tested headless |
| B | winit + softbuffer backend on the user-space compositor (M4) | Terminal, Notepad, Photos, native Settings, Task Manager, Files UI |
| C | wgpu / GPU path, larger std coverage, packaging | Lapce, Zed, Czkawka GUI, Typst GUI |
| D | Networking stack, TLS, media codecs | Servo, RustDesk, media apps |

## 6. Windows compatibility track (planned)

- Status: **Planned** (M8). Options and open runtime decision: [`adr-0002-windows-compatibility.md`](adr-0002-windows-compatibility.md).
- User-space only: the compatibility layer uses Forgeframe's public syscalls. The kernel does not implement the NT kernel ABI or Windows drivers.
- Order: first prove one 64-bit console program with a named test; GUI programs follow after the M4 compositor. NTFS read, SMB and RDP clients are native Forgeframe components.
- Run as many Windows programs as possible, each proven by a named test with written pass criteria and listed publicly. No program is claimed without a passing test; never describe Forgeframe as Windows-compatible without test evidence.
- Study Wine and ReactOS behaviour and documentation. Do not copy GPL or LGPL code into Forgeframe; if the Wine option is chosen, keep Wine in a separate user-space component. Never bundle Microsoft DLLs, fonts or other Microsoft files.
- Do not use the Windows name, logos or Microsoft assets in Forgeframe branding.

## 7. Bundling rules

- Pin each app to a commit or release; record licence, source URL and local patches.
- Prefer apps whose platform code is isolated behind winit, softbuffer or wgpu.
- Each bundled app needs a smoke test on Forgeframe before it ships in an image.
- Ship fewer apps that work well rather than many that half work.
