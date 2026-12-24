# Milestone 4E: Files app and compositor window caps

Status: **implemented and verified** (M4E). Out of scope: other base apps,
file icons or thumbnails, drag-and-drop, multi-select, recursive copy/delete,
new filesystem syscalls, kernel changes for a stat call, and disk drivers.

M4E completes the Files desktop slice. M4D was verified as the core toolkit
slice; tickless idle and display scaling are added separately by M4F (see
[`milestone-4f.md`](milestone-4f.md)).

## Scope

- **Compositor window cap (`user/src/compositor.rs`):** `MAX_WINDOWS = 64`.
  The compositor tracks at most 64 windows (five shell surfaces including the
  M4L-3 tooltip, plus 59 app windows at the gate). At the cap it refuses another `MSG_WINDOW_CREATE` with
  ACK `-11`, logs
  `FORGEFRAME: m4a compositor window-refused owner=<pid> id=<id>
  reason=window-limit max=64 ret=-11`, and closes any passed buffer handle
  (including handle 0) so a refusal leaves no object, handle or mapping behind.
- **Kernel IPC limits (`kernel/src/ipc.rs`):** ordinary processes keep 20
  handles and 20 shared-memory mappings. The compositor role gets
  `MAX_COMPOSITOR_HANDLES = MAX_COMPOSITOR_MAPPINGS = MAX_WINDOWS +
  CHANNEL_CAPACITY = 72` (one handle and mapping per window plus one full
  channel queue of eight messages as headroom for pipelined create requests
  at the window cap). `MAX_SHM_OBJECTS = 72`. The shared-memory mapping window keeps
  base `0x40000000` and holds 72 slots of 8,294,400 bytes; the last ends at
  `0x63988000`, below `FB_MAP_BASE = 0x70000000` (the framebuffer window,
  up to 4096 pages). Kernel IPC init logs `max-windows=64
  max-compositor-handles=72 max-compositor-mappings=72`.
- **Cap probe (`user/src/m4e_cap_probe.rs`):** creates one shared-memory
  buffer and 59 app windows (pushing the total to the 64-window cap), sends
  creates 60, 61 and 62 before reading ACKs (pipelined refusals), verifies all
  three ACKs are `-11`, destroys window 1, creates recovery window 63 and
  verifies ACK 0, destroys the rest, and exits 0. It logs
  `FORGEFRAME: m4e probe result=PASS created=59 refused=3 recovered=1
  destroyed=60`. The kernel gate records the post-probe usage
  `shm-objects=5 compositor-handles=5 compositor-mappings=5` (compositor and
  shell surfaces), proving the refused windows and closed handles left no
  leaked objects, handles or mappings.
- **Real Files app (`user/src/m4c_files.rs`):** replaces the M4C placeholder.
  It uses the shared UI toolkit with a 512x384 client area (516x412 outer
  window at (80,48)) and title `Files`. It has `/disk` and `/ram` sidebar
  places, Back/Forward/Up buttons, a path field, a details list (Name, Type,
  Size), and an item-count status bar. `/disk` is read-write; `/ram` is
  read-only with disabled action buttons and a read-only refusal status.
  - **Navigation:** double-click or Enter opens a directory or file;
    Backspace and Up go to the parent; Back/Forward use a 12-entry history.
    Listings hold up to 64 entries. Refreshes read at most one directory
    entry per iteration, and a file size probe reads at most 16 chunks of
    64 KiB per iteration, so large files never stall the shell for a full
    read in one timeslice.
  - **Actions on `/disk`:** New Folder, Copy, Rename and Delete with modal
    confirm/cancel dialogs. Copy suggests `<stem> copy.<ext>`. Names are
    validated for FAT32: forbidden characters, trailing dot or space, reserved
    names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`..`COM9`, `LPT1`..`LPT9`, with or
    without extension) and the 63-character name limit are rejected before any
    syscall. Duplicate copy/rename destinations report `Name already exists`.
  - **Copy:** copies one 4 KiB chunk per timer tick (about 400 KB/s at 100 Hz)
    with a progress modal and Cancel. On cancel or write error it closes both
    handles, unlinks the partial destination and logs
    `copy-cancel ... result=cancelled`/`result=error` or `copy-error` followed
    by `copy-cleanup ... removed=yes|no code=<rc>`. Disk full is reported as `reason=disk-full code=-11
    status="Disk full"`, and completion fsyncs the destination and logs
    `copy-result ... fsync=<rc> result=ok`.
  - **Programs:** `/disk/bin` files are opened only when they start with the
    ELF magic `\x7fELF`. Opening one spawns it as a child (two child slots,
    each reaped with `wait_nohang`), and the child's Files window can receive
    focus through Alt+Tab. Any non-ELF file or other file logs
    `open ... result=no-app status="no app for this file type yet"`, shows the
    same status text, and spawns nothing.
  - **Rendering and idle:** the app sends one merged damage update per frame
    and waits for its ACK before sending the next, sleeps one wakeable tick
    while work is active, and blocks in `channel_recv` when idle. `q` exits
    with status 0; the shell reaps it and clears its taskbar entry.
- **Fixture and gate (`kernel/src/m4e_tests.rs`, `scripts/m4e_test.py`,
  `scripts/m4e_fixtures.py`, `scripts/fat32_image.py`):** the M4E gate builds
  a minimal 64 MiB FAT32 image with `bin/files`, `bin/readme.txt` (non-ELF),
  `docs/{notes.txt,copy-me.txt,rename-me.txt,delete-me.txt,large.bin,too-big.bin}`
  and `filler/big.bin`. `scripts/fat32_image.py --fill-reserve CLUSTERS`
  creates the filler directory/file so the volume starts with 1024 free
  clusters (512 KiB) and the M4E fixture sets `docs/too-big.bin` to 2 MiB.
  That leaves room for the earlier 1 MiB `large.bin` cancel-during-copy test,
  and the 2 MiB copy fills the remaining 512 KiB mid-copy so disk full is
  tested with a partial file on disk.
  The kernel gate logs phases `shell-launch`, `files-nav`, `files-copy`,
  `files-cancel`, `files-diskfull`, `files-ram`, `files-run`, `final-shot`.
  QMP drives the real mouse and keyboard through Start, Win+E and taskbar
  launches, folder navigation and history, copy/duplicate error, rename, new
  folder, invalid/reserved name, delete cancel/confirm, copy cancel with
  cleanup, disk full with cleanup, read-only `/ram`, non-ELF refusal, running
  `/disk/bin/files` in a second window and Alt+Tab switching, then `q`.
  Host checks run the FAT32 checker (13 entries, clean bit, FAT copies match,
  FSInfo free count matches, no lost clusters, free clusters at most the
  reserve, SHA-256 contents, no partial/old/deleted entries), 7-Zip listing
  and extraction, screenshot pixels, and kernel idle/no-leak lines. QEMU exit
  status is 83 (`QEMU_M4E_EXIT_CODE`), and the kernel logs
  `FORGEFRAME: M4E PASS checks=23/23`.

## Limits and reasoning

The compositor owns one passed shared-memory handle and one mapping for every
window, plus a full channel queue (eight messages) of headroom for pipelined
create requests at the window cap, so 64 windows need at most 72 handles and
72 mappings. Ordinary apps and the shell keep the existing 20-handle and
20-mapping caps; the M4A probe still checks the 20-handle limit, holding at
most 40 objects (20 mapped after closing handles plus 20 open handles).
`MAX_SHM_OBJECTS = 72` is logged in the IPC init line, but no gate exercises
a 73rd-object refusal. The 72 shared-memory
mapping slots fit between `0x40000000` and `0x63988000`, leaving the
framebuffer window at `0x70000000` separate. The per-process 16 MiB shared
memory quota and the dynamic system-wide page limit (`min(free_frames_at_boot
/ 8, 16384)`) are unchanged.

## Gate and gap tests

- **Window cap:** probe creates 59 app windows on top of the five live
  compositor/shell windows (including the M4L-3 tooltip), logs total 64,
  pipelines three refusals with ACK `-11`, recovers after destroying one
  window, destroys all windows, and leaves `(shm-objects, compositor-handles,
  compositor-mappings) = (5, 5, 5)` for the five remaining shell surface objects.
- **Disk full:** the filled volume leaves 512 KiB free. Files copies the 2 MiB
  `/disk/docs/too-big.bin` to `/disk/docs/too-big copy.bin`; the copy writes a
  partial file (520,192 bytes in the recorded run), the kernel refuses the
  next write with `reason=no-space ret=-11`, Files logs `copy-error ...
  reason=disk-full code=-11 status="Disk full"` then `copy-cleanup ...
  removed=yes code=0`, and the host FAT32 checker confirms the volume is
  consistent and `docs/too-big copy.bin` is absent.
- **Non-ELF file in `/disk/bin`:** double-clicking `/disk/bin/readme.txt`
  logs `result=no-app status="no app for this file type yet"`, shows that
  status, and logs no child spawn or new window; `/disk/bin/files` (ELF) still
  spawns and runs in a second Files window.
- **Small screen / configs:** M4E is run at 256 MiB and 512 MiB at 1280x800
  and at 800x600. The host checks that the outer window (516x412 at (80,48))
  fits above the 48 px taskbar and that every control rectangle lies inside
  the 512x384 client area. The layout needed no change for 800x600: the
  window spans x=80..596 and y=48..460, inside 800x600 with the taskbar at
  y=552..600.
- **Cleanup-failure branch stays untested.** If `unlink` of a cancelled or
  failed copy's partial destination fails, Files logs `copy-cleanup ...
  removed=no`, shows `Copy cancelled; cleanup failed` or `Copy failed;
  cleanup failed`, and keeps the partial file. No test injects an unlink
  failure. Other untested corners: the 73rd shared-memory object refusal, a
  disk-full error at file creation with zero free clusters, fsync failure
  after a disk-full copy, cleanup failure on `/ram` (actions are refused
  before any write), and UI text input beyond ASCII.

## Verification

### Recorded results (final full-suite run)

Full suite command `./scripts/test.sh` exited `0` with no compiler warnings
and no `[FAIL]` lines. All gates passed on the first run; no timing gate
needed a rerun.

| Config | Host checks | Kernel gate | Idle initial (`ticks-before/after`, `idle-halts-before/after`) | Idle final (`ticks-before/after`, `idle-halts-before/after`) | Input summary | No-leak baseline |
| --- | --- | --- | --- | --- | --- | --- |
| 256 MiB 1280x800 | 242 passed, 0 failed | `M4E PASS checks=23/23` | `16/36`, `0/20` | `11930/11950`, `9927/9947` | `pushed=400 dropped=0 ring-pending=0 mouse-packets=280 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=49076 frames-allocated=58 heap-in-use=0 live=0 zombies=0 table-occupied=0` |
| 256 MiB 800x600 | 242 passed, 0 failed | `M4E PASS checks=23/23` | `12/32`, `0/20` | `11902/11922`, `10004/10024` | `pushed=375 dropped=0 ring-pending=0 mouse-packets=255 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=49125 frames-allocated=57 heap-in-use=0 live=0 zombies=0 table-occupied=0` |
| 512 MiB 1280x800 | 242 passed, 0 failed | `M4E PASS checks=23/23` | `16/36`, `0/20` | `11918/11938`, `10000/10020` | `pushed=400 dropped=0 ring-pending=0 mouse-packets=280 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=114608 frames-allocated=58 heap-in-use=0 live=0 zombies=0 table-occupied=0` |
| 512 MiB 800x600 | 242 passed, 0 failed | `M4E PASS checks=23/23` | `13/33`, `0/20` | `11919/11939`, `9955/9975` | `pushed=375 dropped=0 ring-pending=0 mouse-packets=255 sync-errors=0 overflow-errors=0 wheel=yes` | `free-frames=114657 frames-allocated=57 heap-in-use=0 live=0 zombies=0 table-occupied=0` |

All four runs log the probe PASS lines (`created=59 refused=3 recovered=1
destroyed=60`, three `window-refused id=60/61/62 code=-11`,
`window-recover id=63 code=0`), the cap cleanup `(5,5,5)`, disk-full
`copy-error` and `copy-cleanup removed=yes code=0` (partial copy 520,192 bytes),
non-ELF `no-app` with no spawn, host FAT32 `PASS` with 13 entries and
`free=1022`, 7-Zip listing and extraction checks, clean unmount, no
frame/heap/process leaks (`pass=yes`), and QEMU exit status 83. All four runs
log the Files fit and no-clipped-controls checks as passed. The full suite
passed every other gate too (M0 smoke through M4D and M4C), so no gate is in
FAIL or NOT RUN state.

### Verification-session items

- `scripts/m4c_test.py` updated: pixel regions now check the real Files window
  (left border, title bar, toolbar background, list and sidebar surfaces,
  text), log waits expect `m4e files ready ... w=512 h=384`, the `/disk`
  listing count 11, `m4e files exit reason=q`, and kernel IPC caps
  `max-windows=64 max-compositor-handles=72 max-compositor-mappings=72` with
  `max-shm-objects=72`. Documented in `docs/milestone-4c.md`.
- `docs/process-model.md` updated: limits table lists the 64-window cap,
  ordinary 20 handles/mappings, compositor-role 72 handles/mappings, 72
  shared-memory objects, the 72-slot mapping window ending at `0x63988000`,
  framebuffer base `0x70000000`, and the role/refusal behaviour.
- `docs/milestone-4c.md` annotated at the top and at the placeholder Files,
  backend limits and verification bullets to mark what M4E replaced.
- `scripts/test.sh` item 22 and the M4E gate section added: builds
  `--m4e-gate`, runs the four configs with 240 s timeout, and records
  `M4E GATE: PASS` / `M4E: PASS`. The dedicated image and tests are wired in
  `scripts/build.sh` and `scripts/test.sh`.
- `docs/roadmap.md` under M5 now says: "Files copy: adaptive chunk size with a
  frame-time budget instead of one 4 KiB chunk per tick; current speed is
  about 400 KB/s." (M5A keeps adaptive chunk sizing as follow-on storage work
  and adds the large-copy interrupt/idle-halt and polling comparison gate.)

### Builds checked (0 warnings)

All builds below exited 0 with zero `warning:` lines in their logs:

- `./scripts/build.sh` (default)
- `./scripts/build.sh --desktop`
- `./scripts/build.sh --m4a-gate` and `--m4a-crash`
- `./scripts/build.sh --m4b-gate`
- `./scripts/build.sh --m4c-gate`
- `./scripts/build.sh --m4d-gate`
- `./scripts/build.sh --m4e-gate`

### Screenshots

Real Files screenshots from the gate runs:

- 1280x800: `build/screenshots/m4e-gate-256M-1280x800/files-docs.png` and
  512M copy.
- 800x600: `build/screenshots/m4e-gate-256M-800x600/files-docs.png` and
  512M copy.

Each run also writes `desktop-final.png` showing the desktop after Files exits.
