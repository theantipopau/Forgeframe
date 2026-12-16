# ADR-0003: User-space compositor and shared UI toolkit

- Status: **Proposed**
- Date: 2026-12-16
- Deciders: Forgeframe project
- Related: [`design-language.md`](design-language.md),
  [`charter.md`](charter.md), [`roadmap.md`](roadmap.md),
  [`process-model.md`](process-model.md)

## Context

The planned M4 desktop needs windows, a taskbar, flyouts, focus handling and a
consistent look across base apps. It also needs a clear isolation rule: one app
must not be able to read another app's pixels or input.

The kernel already isolates ring-3 processes with separate address spaces,
W^X mappings, guard pages and fault containment. The desktop should use that
containment, not weaken it by moving drawing or input decoding into the kernel.

This ADR records the process and security model for the M4 desktop. It adds no
GUI code.

## Decision

### 1. The compositor and shell run in user space

- The **compositor** is a normal ring-3 process. It owns the screen output,
  window list, stacking order, surface composition and input routing.
- The **shell** is a normal ring-3 process. It owns the taskbar, Start menu,
  Quick Settings and notification flyouts, and asks the compositor to present
  its own surfaces.
- Neither gets kernel privilege. They use the public syscall surface and may be
  restarted without kernel changes.
- The kernel does not draw windows, parse GUI input or hold window-manager
  policy. It provides only bounded mechanisms such as shared buffers, events
  and validated copies.

### 2. Each app draws into its own shared buffer

- Each app owns one or more surfaces backed by buffers that it shares with the
  compositor. The app draws only into its own buffers.
- The compositor reads those buffers to compose the screen. It never maps one
  app's buffer into another app, and it never gives an app a handle to another
  app's buffer.
- One app cannot read another app's pixels. A surface is private to its owner
  and the compositor.
- Buffer size, stride, pixel format and damage rectangles are validated before
  the compositor reads them. Shared memory lifetime is tracked so a closed
  window cannot leave the compositor reading freed pixels.

### 3. Input stays separated by app

- The compositor receives pointer and keyboard input and routes each event
  only to the app that owns the focused window or the pointer target.
- The compositor never lets one app receive another app's input. An app cannot
  subscribe to raw global input or observe keys sent to another window.
- A background app gets no key events. Focus changes are explicit and visible.
- Global hotkeys are handled by compositor-controlled paths. Apps may request
  a hotkey through the compositor, and the compositor decides whether to grant
  it. Apps do not install global hooks.
- Screenshots go through a compositor-controlled path only. An app cannot read
  the framebuffer or another window's surface to take a screenshot. Any
  screenshot interface is policy-checked by the compositor.

### 4. One shared Rust UI toolkit for all base apps

- All base apps use one shared Rust UI toolkit on top of the compositor
  protocol. The toolkit owns widgets, layout, text input, focus, scaling,
  theme tokens and accessibility semantics.
- The toolkit is a library, not a privileged service. It uses the same public
  compositor protocol as any other app.
- Third-party apps may use the toolkit or implement the protocol themselves.
  Base apps use the shared toolkit so behaviour and accessibility stay
  consistent.

## Architecture shape

```text
ring 3
  apps (Files, settings, ...) --each owns its shared buffers--> compositor
  shell (taskbar, Start, Quick Settings, notifications)
       --presents its own surfaces-------------------------------> compositor
  compositor (surfaces, stacking, focus, input, hotkeys, screenshots)
        |
        | public syscalls: shared buffers, events, validated copies
        v
ring 0
  kernel: memory, scheduler, IPC/syscall boundary, framebuffer/input drivers
```

The arrows show ownership and control flow, not a new syscall ABI. The exact
buffer and event interfaces are designed in M4A and M4B.

## Security rules

1. An app's surface is mapped only into that app and the compositor.
2. The compositor validates every buffer before reading it and clips drawing
   to the surface bounds.
3. Input is delivered only to the owning app. No app gets another app's input.
4. Global hotkeys, screenshots and screen capture are compositor policy paths,
   never an app privilege.
5. A crashing app loses only its own windows and buffers. The compositor
   discards its surfaces and continues with other apps.
6. A crashing compositor does not crash the kernel. The shell and apps can be
   notified or restarted; the first M4 slice defines the recovery contract.

## Alternatives considered

- **Compositor in the kernel.** Rejected: window policy, drawing and input
  routing would enlarge the privileged kernel and turn a compositor bug into a
  kernel fault. User space already has the isolation needed.
- **Apps draw directly to the framebuffer.** Rejected: every app could read and
  overwrite every other app's pixels and spoof global UI.
- **One shared framebuffer with app-side clipping.** Rejected: sharing one
  writable mapping lets an app read all other windows and global UI.
- **A separate toolkit per app.** Rejected: inconsistent behaviour,
  duplicated accessibility work and a larger base system. The shared Rust
  toolkit keeps the Rust-first rule and one theme.

## Consequences

- The desktop inherits process isolation and fault containment. A failed app
  cannot read other apps' pixels or input.
- The compositor and shell are restartable user-space components, so their
  startup, protocol and recovery paths need tests.
- The compositor is on the frame path for every frame. Its redraw work must be
  damage-tracked and stay within the software frame budget in
  [`design-language.md`](design-language.md).
- M4 needs bounded shared-buffer and event mechanisms in the public syscall
  surface. Those are designed in M4A/M4B; none are added by this ADR.
- M4 starts only after M3E (exec from disk), so the desktop processes can be
  loaded from `/disk` rather than embedded in the kernel image.
