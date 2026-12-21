# Drag-and-drop protocol (design)

Status: **Design only** for a future milestone. M4J implements no drag-and-drop
protocol and no kernel changes. This document defines the proposed contract so
the compositor, the toolkit and the apps can add drag-and-drop in one later,
reviewed change.

## Scope

In-window drags already exist (Editor and Terminal use left-button drag to
select text). Window-to-window drag-and-drop adds one gesture that crosses
window ownership, for example dragging a file row from Files onto Editor or
Terminal, or dragging selected text between Editor and Terminal.

## Source and destination ownership

- The **source** is the window where the press started. The source owns the
  drag payload and the drag session id (a per-owner monotonic counter).
- The **destination** is the topmost window under the pointer that accepts the
  offered data type. The compositor reports the candidate window id to the
  source; the source sends one offer message to that window through the
  existing channels. No process reads another process's memory.
- A drag session has exactly one source and at most one accepted destination.
  When the destination accepts, it becomes the temporary payload owner until
  the drop completes, the drag is cancelled, or either process exits.

## Mouse capture and routing

- A left-button press on a source drag handle (for example a Files row or an
  Editor selection) starts a drag only after the pointer moves past a small
  threshold (proposed 4 logical pixels). Below the threshold the input stays a
  normal click.
- While a drag is active, the compositor **captures the pointer** to the
  source: pointer moves and the button release go to the source, not to the
  window under the cursor. The cursor renders the drag glyph (copy or move).
- The compositor sends the source a hover-target update when the window under
  the pointer changes. The source asks that window whether it accepts the
  offered type (`MSG_DND_OFFER`); the answer is `accept`, `reject` or `none`.
- The source draws the dragged ghost only inside its own buffer, or the
  compositor draws a small toolkit-drawn ghost from metadata. No app draws into
  another window's buffer.
- Releasing the button over an accepting destination sends `MSG_DND_DROP`.
  Releasing elsewhere, or over a rejecting window, sends `MSG_DND_CANCEL` to
  the source and clears the capture.

## Accepted data types

The initial offer table is deliberately small, plain UTF-8 and byte-oriented:

| Type | Payload | Examples |
| --- | --- | --- |
| `text/plain;charset=utf-8` | up to 4 KiB of UTF-8 | Editor or Terminal selection |
| `application/x-forgeframe-path` | one absolute path, up to 256 bytes | Files row |
| `application/x-forgeframe-path-list` | newline-separated absolute paths, up to 16 entries | Files multi-selection (future) |

Binary or executable payloads are not accepted. A path offer never runs a
program: the destination applies the shared file association table and the
existing kernel ELF validation.

## Payload transfer

- Payload bytes travel through the existing shared-memory + handle-pass path
  used by the clipboard: the source owns a bounded 4 KiB shared object, passes
  the handle with the offer/drop message (`MSG_FLAG_PASS_HANDLE`), and the
  destination maps it read-only-copy style, copies the bytes into its own
  buffer, unmaps and closes the handle.
- The compositor never maps the payload and stores only metadata: session id,
  source pid, destination pid, offered type and byte length.
- Offer size is bounded (4 KiB for text, 256 bytes for one path). Oversize
  offers are clamped or refused with a clear status.

## Cancellation

A drag is cancelled by any of:

- Escape pressed while the drag is active (the compositor cancels the capture).
- Button release outside an accepting destination.
- The source or destination process exiting or destroying its window.
- The compositor losing focus or the session ending (logout/shell exit).
- A refusal or timeout (proposed 2 seconds without an accept reply).

On cancel, the compositor sends `MSG_DND_CANCEL` to both sides, clears the
capture, and both sides drop the payload copy. The source keeps its original
data. No partial drop is applied at the destination.

## Security boundaries

- No private-memory reads: every payload crosses as an explicit, bounded shared
  object passed by handle. The compositor and the shell never see the bytes.
- Single temporary owner: only the accepted destination receives the payload
  handle, and only for one session id. Stale session ids are refused.
- Path drops are just paths. The destination re-checks the path (under
  `/disk` or `/ram` as its own rules require) and applies the central file
  association table. A dropped path cannot execute a file by extension.
- No ambient authority: the drag capture routes input only to the source; the
  destination receives only offer/drop/drop-ack messages, never keyboard input.
- Bounded state: one drag session per process, one accepted destination, fixed
  size payloads, no heap allocation in the compositor.

## IPC requirements

New compositor messages (names are proposals; kinds are chosen at
implementation time):

| Message | Direction | Fields |
| --- | --- | --- |
| `MSG_DND_BEGIN` | source -> compositor | session id, types mask, pointer anchor |
| `MSG_DND_TARGET` | compositor -> source | target pid, window id, accept flag |
| `MSG_DND_OFFER` | source -> destination | session id, type, length, handle |
| `MSG_DND_OFFER_REPLY` | destination -> source | session id, result (accept/reject/busy) |
| `MSG_DND_DROP` | source -> destination (and compositor) | session id, handle |
| `MSG_DND_DROP_ACK` | destination -> compositor | session id, result |
| `MSG_DND_CANCEL` | compositor -> source/destination | session id, reason |
| `MSG_DND_HOVER` | compositor -> source | target pid/window id or 0 |

No kernel changes are required for this design: pointer capture, offer
routing and cancellation are compositor state, and payload transfer reuses
`SYS_SHM_CREATE`, `SYS_SHM_MAP`, `SYS_SHM_UNMAP` and handle-pass channel
messages. Kernel work is needed only if pointer capture must survive a
compositor restart or if payload sizes must exceed the existing shared-memory
limit; both are out of scope for the first implementation.

## Toolkit and app surface

- The shared toolkit adds one pointer-capture state and one theme-token drag
  ghost; no app draws its own cross-window ghost.
- Files is a source for path/path-list offers. Editor and Terminal are sources
  for text offers and destinations for text. Editor is a destination for path
  offers (opens the file); Terminal is a destination for path offers (inserts
  the quoted path at the prompt, never runs it). Drop targets show a theme
  `color_accent` outline while hovered.
