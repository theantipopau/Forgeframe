# Terminal programs: pipes, event waiting and child lifecycle

Status: **Implemented in M4L-3** (Terminal side) on the M5P kernel surface.
The kernel syscall `wait_event` is assigned number **37** in M5P; syscalls 34,
35 and 36 are `stat`, `shutdown` and `process_list`. The M5A kernel surface it
uses is `pipe` (31), `spawn_stdio` (32), `kill` (33), `read`, `write`,
`close`, `wait_nohang` (30) and `channel_recv` (24). Syscall numbers, error
codes, pipe limits and status encoding refer to
[`docs/process-model.md`](../process-model.md); the Terminal window, scrollback
and existing hosted commands are in [`terminal.md`](terminal.md).

## Windows 11 reference behaviour

Windows 11 Terminal runs command-line programs in the same window, streams
their output into a bounded scrollback, and sends typed keys to the running
program's input. Ctrl+C copies when text is selected; otherwise it interrupts
the running program without closing the window. Forgeframe follows those
expectations for one direct child at a time, using its own scrollback and
status text (`killed: <reason>`) instead of Windows error codes.

## Problem

M5A pipes are blocking: `read` on an empty pipe with at least one writer
blocks in scheduler state `BlockedPipeRead`, and `write` on a full pipe with at
least one reader blocks in `BlockedPipeWrite`. The Terminal is a single
toolkit client with one event loop and no threads. While a child program runs,
that loop must keep doing four things at the same time:

1. receive compositor messages (`MSG_INPUT`, `MSG_THEME`, `MSG_WINDOW_CLOSE`,
   `MSG_ACK`, `MSG_POPUP_DISMISS`, clipboard replies);
2. read child output from the stdout/stderr pipe until EOF or broken pipe;
3. write typed input to the child's stdin pipe when it has room;
4. notice child exit or death so it can reap the status and print it.

A blocking `read` on the output pipe would freeze the window: no redraw, no
keystrokes, no close request, no theme change and no Ctrl+C until the child
writes or exits. Polling with `read` cannot work without non-blocking I/O.
There are no threads or signals to move the wait elsewhere.

## Kernel request: `wait_event` (syscall 37)

One blocking call waits for either a compositor message or readiness on up to
four pipe descriptors, with an optional tick timeout. It is the single wait
point for the Terminal while a child runs; when no child is running the
Terminal can call the same syscall with `fd_count = 0`.

### Layout

Syscall number **37** (assigned in M5P; 34, 35 and 36 are taken by `stat`,
`shutdown` and `process_list`; Agent 1 owns the table in
`docs/process-model.md`):

```
wait_event(msg_ptr, msg_len, fds_ptr, fd_count, timeout_ticks)
  rdi  msg_ptr        0, or a writable 64-byte user buffer for one message
  rsi  msg_len        0 when msg_ptr is 0; otherwise must be 64
  rdx  fds_ptr        0 when fd_count is 0; otherwise pointer to fd_count
                      little-endian i64 pipe descriptor numbers
  r10  fd_count       0..=4
  r8   timeout_ticks  0 = poll (return immediately), u64::MAX = no timeout,
                      otherwise a bounded wait in 100 Hz ticks
```

The call is available to any user process. Waiting for a message requires the
caller to have an open compositor channel (`SYS_CHANNEL_OPEN`); a process with
only pipe descriptors may pass `msg_ptr = 0` and still wait on pipes.

### Ready conditions

- **Compositor message:** a message is queued on the caller's compositor
  channel. If `msg_ptr != 0`, one message is removed and copied to `msg_ptr`
  exactly as `channel_recv` would; if `msg_ptr == 0`, the message stays queued
  and only the return bit reports it (peek). A process without a compositor
  channel may pass `msg_ptr = 0` and watch only pipe fds or poll/peek.
- **Each listed fd** is validated before blocking. It must be an open pipe end
  (a fd-table slot 3..10 or a stdio slot 0..2 bound to a pipe). It is ready
  when:
  - it is a pipe **read end** and the 4 KiB ring has at least one byte, or
    every writer reference is closed (EOF: `read` will return `0`); or
  - it is a pipe **write end** and the ring has at least one free byte, or
    every reader reference is closed (broken pipe: `write` will return `-13`).
- Closed, non-pipe and out-of-range descriptors are rejected with `-1` before
  any blocking; no event is consumed and no message is copied.

### Return values

The return value is a non-negative bitmask:

| Bit | Value | Meaning |
| --- | --- | --- |
| 0 | `1` | A compositor message was queued; it was copied to `msg_ptr` when `msg_ptr != 0` |
| 1 + i | `2 << i` (2, 4, 8, 16) | Listed fd `i` (`0 <= i < fd_count`) is ready |
| none | `0` | The tick timeout expired (or `timeout_ticks = 0` polled) with no message and no ready fd |

If both a message and one or more fds are ready, the message is copied and
all ready bits are set in one return. The caller still performs the actual
`read`/`write`; readiness is a hint that the next call will not block, except
that a read end at EOF returns `0` at once and a broken write end returns `-13`
at once. A read end whose writers are all closed is reported ready even when
bytes remain, so buffered data is drained before EOF is observed.

Errors: `-1` invalid argument or fd (`fd_count > 4`, `msg_len != 64` with
nonzero `msg_ptr`, `msg_len != 0` with zero `msg_ptr`, `fd_count > 0` with
zero `fds_ptr`, bad, closed or non-pipe fd). Every fd is validated before any
wait, and before any message is consumed. `-2` bad pointer (`msg_ptr` not
writable, or `fds_ptr` not readable user memory). `-3` no compositor channel
when `msg_ptr != 0` (pipe-only waits with `msg_ptr = 0` are allowed for any
process). `-5` is not used here. A poll with `msg_ptr = 0`, `fd_count = 0` and
`timeout_ticks = 0` is valid and returns `1` when a message is queued (without
consuming it) or `0`. Errors never fault the kernel and never consume a
message.

### Blocking, wakeups and scheduler rules

- A call that finds a ready source returns immediately with every ready bit
  (and copies/consumes the message when `msg_ptr != 0`). A call that finds
  nothing ready returns `0` at once when `timeout_ticks == 0` (poll). Otherwise
  the process blocks in a new scheduler state `BlockedWaitEvent`
  (`ProcessEntry.state = 13`) with its `msg_ptr`/`fds` validation done. A
  bounded timeout stores a tick deadline; `timeout_ticks = u64::MAX` stores no
  deadline. It does not spin and does not poll.
- Readiness is checked with interrupts disabled immediately before the state
  change to `BlockedWaitEvent`, so a wake-up between the check and the block
  cannot be lost. SYSCALL entry already has IF = 0 on this path.
- It is woken by: a channel send to the waiting process; a pipe write that
  makes a watched read end non-empty; a pipe close, exit, fault or kill that
  changes a watched pipe end, read end becoming non-empty/EOF, write end
  becoming non-full/broken pipe; and the tick deadline.
- After every wakeup the kernel re-evaluates the ready conditions outside
  interrupt context (the same rule as `complete_pipe_waits`) and returns every
  ready bit and the queued message, or re-blocks if nothing is ready and the
  deadline has not passed. A wakeup for an unrelated fd does not return early
  without a ready bit unless the timeout expired.
- A pending `wait_event` deadline participates in tickless idle exactly like
  `sleep`, `input_read` and pipe waits; waking for a pipe event cancels the
  idle deadline as today.
- Killing a waiting process, faulting it or closing its channel/pipe ends wakes
  it through the normal process teardown path. A `MSG_PEER_GONE` notification
  is produced for a peer that exits while a message wait is pending, as with
  `channel_recv`.
- Normal process exit and fault release pipe references before reporting the
  zombie, so waiters on the opposite end observe EOF/broken promptly.

### Why this shape

- One call covers messages, readable output, writable input and EOF/broken in
  one wait, with no polling and no extra user process.
- Up to four fds fits the Terminal's two pipes (one read end, one write end
  when input is pending) with room to spare and matches the process fd budget
  (`MAX_PIPE_ENDS_PER_PROCESS = 8`, fd table 3..10).
- The bitmask reports multiple ready sources in one wakeup, so draining
  output and writing queued input does not need repeated waits.
- `timeout_ticks` lets the Terminal notice child exit independently of EOF
  (a child can close stdout before it exits) without a busy loop.

## Fallback if `wait_event` is not available: non-blocking pipe I/O (not used)

`wait_event` (37) is implemented, so Terminal does not need this fallback. It
is kept only as a design alternative if the syscall is unavailable: the
minimal alternative is a
non-blocking mode for pipe ends, used with the existing wakeable sleep:

- A per-descriptor non-blocking flag (for example `O_NONBLOCK = 64` on a new
  `pipe2(fds, flags)` or a `set_nonblocking(fd, flags)` call, or a flags
  argument on `read`/`write`): an empty pipe read with at least one writer
  returns `-EAGAIN` immediately, and a full pipe write with at least one
  reader returns `-EAGAIN`; EOF still returns `0` and broken pipe still
  returns `-13`. `-EAGAIN` needs a new negative code (for example `-15`, next
  after `-14` I/O error) in the error table.
- The Terminal loop then runs `sleep(1 | WAKE_ON_CHANNEL)` and, on each wake,
  drains channel messages, drains stdout with non-blocking reads until
  `-EAGAIN`/EOF and flushes pending stdin with non-blocking writes. This costs
  one wakeup per 10 ms tick while a child is running and adds up to one tick
  of output latency; it still leaves the window responsive.
- Either path preserves the same user-visible behaviour. The fallback must not
  be used to spin at full CPU: if the pipe flags are unavailable, a child
  program stays unimplemented in the Terminal rather than freezing its window.

## Terminal side design

### Pipes, descriptors and spawn order

One Terminal process (`/disk/bin/terminal`) runs at most one direct child
program at a time (the existing hosted built-ins continue to run in-process).

1. `SYS_PIPE(&in_fds)` creates the stdin pipe: `in_fds[0]` is the read end for
   the child, `in_fds[1]` is the write end kept by Terminal. `SYS_PIPE(&out_fds)`
   creates the stdout/stderr pipe: `out_fds[0]` is the read end kept by
   Terminal, `out_fds[1]` is the write end for the child. The four ends occupy
   fd-table slots in 3..10 (4 of the 8 `MAX_PIPE_ENDS_PER_PROCESS` ends, i.e.
   two of four allowed pipes), leaving headroom for future error pipes or a
   second job if limits change.
2. `SYS_SPAWN_STDIO(path, len, argv, argc, [in_fds[0], out_fds[1], out_fds[1]])`
   gives the child stdin = the stdin pipe read end, stdout = stderr = the
   stdout pipe write end. The child's own stdio slots 0, 1 and 2 hold those
   references; each inherited pipe end adds one reference to the pipe.
3. **Immediately after a successful spawn**, Terminal calls
   `close(in_fds[0])` and `close(out_fds[1])`. This is required for EOF: if
   Terminal kept the child's ends open, the child's stdout pipe would never
   report EOF after the child exits. Terminal keeps `in_fds[1]` (child stdin)
   and `out_fds[0]` (child output). If the spawn fails, Terminal closes all
   four ends before reporting `error: unknown command` or the spawn error.
4. The returned child pid is the direct child. Only direct children are
   tracked; Terminal does not try to track grandchildren.

### Event loop while a child runs

- Terminal remains a toolkit window client. Its loop uses `wait_event` with:
  - `msg_ptr` pointing at a 64-byte `sys::Message` (message bit 0), and
  - `fds` listing `out_fds[0]` (always while the child runs, or until EOF),
    plus `in_fds[1]` while typed input is pending (at most two fds, well under
    the limit of four), and
  - `timeout_ticks = 5` (50 ms) while the child is unreaped, so exit is
    noticed even if the child closes stdout early; `u64::MAX` (no timeout)
    when no child is running and only messages matter.
- When bit 0 is set, dispatch the message exactly as today: input events
  update line editing or the scrollback, `MSG_THEME` redraws, `MSG_ACK` clears
  the update-in-flight flag, `MSG_POPUP_DISMISS` closes the context menu,
  `MSG_WINDOW_CLOSE` runs the close protocol below. No message waits behind
  child output because both are serviced by the same wakeup.
- When `out_fds[0]` is ready, `read` up to 4096 bytes into a stack buffer and
  append to the scrollback until EOF (`read` returns 0). Bytes are decoded as
  display text: CR and LF move to the next row, printable ASCII and UTF-8 are
  drawn through the console font, other control bytes are dropped or shown as
  the replacement glyph; output never changes window layout. If a read
  returns EOF, close `out_fds[0]` and mark output closed.
- When `in_fds[1]` is ready and input is pending, write up to 4096 bytes of
  the pending buffer (in practice one complete line, at most 64 bytes) and
  advance the pending offset; on `-13` (broken pipe, child closed stdin) close
  `in_fds[1]` and discard the pending input. A write of a short line never
  blocks while the 4 KiB ring has room; the readiness bit guarantees space.
- When the timeout expires (return value 0) or on any wakeup with a child
  tracked, call `wait_nohang(pid, &status)`; on a reaped child decode and
  print the status (below), close any remaining pipe ends, clear the job and
  return to the idle channel wait.
- If the child is still live after all its output EOFs and input closes, the
  short tick timeout reaps it promptly. When no child runs, the loop waits
  with `fd_count = 0` and no timeout, so idle Terminal still wakes only for
  compositor messages (0 pixels copied at idle).

### Line editing stays in Terminal

- Terminal keeps its own line editing exactly as in [`terminal.md`](terminal.md):
  visible prompt, echoed typed characters, 64-byte line cap, Backspace,
  Delete/clear line via existing keys, Enter submits, history not added. The
  line is edited in Terminal, not in the child and not in a kernel line
  discipline; there is no pty.
- On Enter with a running child, Terminal appends `\n` to the line, copies the
  bytes into the pending input buffer and writes them to `in_fds[1]` on a
  ready wakeup. On Enter with no running child, the existing hosted
  `shell_core` built-ins run in-process as today; a non-built-in command is
  looked up under `/disk/bin/<name>` (same token rules as the shell: at most 8
  tokens, absolute only, no `..`) and started with the pipe/spawn sequence
  above. Unknown commands print the existing error and do not create pipes.
- While a child runs, new input is still accepted into the pending buffer (one
  64-byte line plus newline) and shown on screen; if the pending buffer is
  full, further typed bytes are ignored until it drains. Ctrl+D / an explicit
  close of stdin is not required; leaving `in_fds[1]` open lets interactive
  programs read until Terminal closes it on exit/close. A program that exits
  without reading stdin simply leaves the pipe broken and Terminal closes it.

### Ctrl+C

- `Ctrl+C` no longer only cancels the current input line while a child is
  running: it cancels any pending input line, then calls `SYS_KILL(child_pid)`
  on the direct child. `SYS_KILL` terminates only the direct child; it returns
  `-3` if the child already exited or is not a direct child, which Terminal
  treats as "already finishing". No signal is delivered to grandchildren; job
  control and process groups are out of scope.
- Terminal closes `in_fds[1]` and discards pending input, writes `^C` and a
  newline into the scrollback, and keeps draining output until the child is
  reaped. The reaped status has bit 62 set and reason code 13, so the status
  line is `killed: killed-by-parent` (the same decoder as a crash).
- With no running child, Ctrl+C keeps its M4H/M4J behaviour: it cancels the
  current input line and does not kill anything.

### Bounded output and crashing children

- All child output goes through the same bounded scrollback: 512 lines of 64
  columns, oldest lines dropped when the cap is reached (ring buffer, fixed
  memory, no heap growth). Output larger than the cap is still drained from
  the pipe completely (so a fast child never blocks forever on a full 4 KiB
  pipe) but only the most recent 512 lines are kept. Terminal also bounds
  processing per wakeup (for example 16 KiB per drain step) so a continuously
  writing child cannot starve keyboard or close messages; the remainder is
  handled on the next wakeup because the readable bit stays set.
- On reap, decode the 64-bit status exactly as `docs/process-model.md` says:
  - normal exit (`bit 62` clear): `exit(status)` value unchanged. Zero prints
    nothing; a non-zero value prints `exit status <decimal>`.
  - killed (`bit 62` set, `CRASH_STATUS_BASE = 0x4000_0000_0000_0000`): decode
    the reason code in bits 5:0 and print `killed: <reason>` with the same
    names as the shell: 1 `user-stack-guard`, 2 `kernel-address`,
    3 `unmapped-write`, 4 `unmapped-access`, 5 `user-fetch-denied`,
    6 `user-write-denied`, 7 `divide-error`, 8 `noncanonical-return`,
    9 `kernel-return`, 10 `page-fault`, 11 `invalid-opcode`,
    12 `general-protection`, 13 `killed-by-parent`; codes outside 1..13 and
    code 63 print `killed: unknown`.
  - The status line is appended to the scrollback and ends with a fresh
    `forgeframe> ` prompt; the job is cleared after the prompt is drawn.
- Each command also logs structured lines for the gate, extending the M4H/M4J
  style: `FORGEFRAME: m4k terminal job-start pid=<p> path=<path>`,
  `job-read bytes=<n> total=<n>`, `job-write bytes=<n>`,
  `job-eof`, `job-reap pid=<p> status=<hex>`, `job-status <text>` and
  `job-close`. Existing `command=<line>` and `command-done` lines continue for
  hosted built-ins; disk programs log `command=<line>` and `command-done` at
  start and reap as well.

### Close protocol and cleanup

- On `MSG_WINDOW_CLOSE` while a child runs, Terminal cancels pending input,
  calls `SYS_KILL(child_pid)` (ignoring `-3`), closes `in_fds[1]` and
  `out_fds[0]`, continues the existing close path: wait for the child to be
  reaped with a bounded `wait_nohang`/short sleep loop or on process exit let
  the kernel release the child's ends, then `MSG_WINDOW_DESTROY`, release the
  shared buffer and exit. The kernel's normal exit/fault path closes every
  remaining pipe end and wakes the opposite ends, so no pipe or fd leaks even
  if the child is still alive when Terminal exits.
- On `exit` typed at the prompt with no child running, behaviour is unchanged
  (close window and exit). With a child running, `exit` is passed to the
  child only if it is the child's input; a child program receives its own
  input and Terminal does not interpret it as a built-in.

### Limits and out of scope

- One direct child at a time. Two pipes per child (4 pipe ends, 4 fd slots)
  stay within `MAX_PIPE_ENDS_PER_PROCESS = 8` and the fd table 3..10; a second
  concurrent job, pipelines (`a | b`), redirection operators, background jobs,
  job control, signals, ptys, terminal escape sequences beyond the existing
  clear screen and kernel console/argv limits stay out of scope.
- Terminal does not pass inherited environment variables; argument parsing
  uses the same 8-token/2048-byte spawn limits as the shell.

### Required gate for the implementing milestone

The future gate must prove, with QMP input and host checks: running a real
`/disk/bin` program while the Terminal window stays responsive (focus, theme
change, context menu, close request during a child run); stdout/stderr appears
in the scrollback; stdin reaches the child through the pipe; EOF after the
child exits (including when the child writes more than 4 KiB without
blocking); a large output is drained with only the last 512 lines kept;
`Ctrl+C` kills the direct child and prints `killed: killed-by-parent`; a
crashing child (`crashout` divide-error) prints `killed: divide-error`; EOF
and broken-pipe paths are exercised; a failing spawn closes all four pipe
ends; `getpid`/process table, fd table, pipe ends, pipe objects, frames and
heap return to baseline (no leaks); idle Terminal copies 0 pixels; and no
window ever freezes while a child runs.

## Implementation note (M4L-3, Agent 2)

- `shell_core` separates path lookup from execution: `host_execute` returns
  either a hosted result or a `Spawn` request with path, argv and argument
  strings. The serial shell still runs built-ins synchronously; Terminal uses
  the spawn request for `/disk/bin/<name>` and prints the same errors for
  missing files and failing spawns.
- Terminal creates the stdin and stdout pipes, calls `spawn_stdio` with
  `[in_read, out_write, out_write]`, then closes its copies of the child ends
  immediately. If spawn fails it closes all four ends before returning to the
  prompt; no pipes are created for unknown commands.
- The running job waits in `wait_event` with the compositor message and the
  output read end, uses a 4096-byte stack buffer per read, and drains up to
  four ready reads per wakeup. Input is queued in a 288-byte pending buffer
  and written to the stdin pipe on its ready bit; `-13` closes stdin. A short
  poll after each wakeup drains output without blocking, and `wait_nohang`
  notices a silent child exit.
- Ctrl+C with a selection copies as in M4J; with a running job and no
  selection it logs `job-kill`, calls `SYS_KILL` on the direct child, closes
  stdin and keeps draining output until `killed: killed-by-parent`. With no
  job it keeps the cancel-line behaviour. Closing the window kills the child,
  closes both remaining pipe ends, waits up to 60 one-tick `wait_nohang`
  rounds for the reap, logs the status, then destroys the window and exits.
- Logs added for the gate: `m4k terminal job-start pid=<p> path=<path>`,
  `job-read bytes=<n> total=<n>`, `job-write bytes=<n>`, `job-eof total=<t>
  scrollback=<lines> cap=512`, `job-reap pid=<p> status=0x<hex>`,
  `job-status <label>`, `job-kill pid=<p> ret=<n>`, `job-stdin bytes=<n>`,
  `job-close pid=<p> kill=<n>`, `job-spawn-fail path=<path> ret=<n>` and
  `job-line <text>` for the first 64 printable lines per job.

## Kernel implementation note (M5P, Agent 1)

`wait_event` is implemented as syscall **37** in M5P (see
[`docs/process-model.md`](../process-model.md)):

```
SYS_WAIT_EVENT = 37
wait_event(msg_ptr, msg_len, fds_ptr, fd_count, timeout_ticks)
  rdi  msg_ptr        0, or a writable 64-byte user buffer for one message
  rsi  msg_len        0 when msg_ptr is 0; otherwise must be 64
  rdx  fds_ptr        0 when fd_count is 0; otherwise pointer to fd_count
                      little-endian i64 pipe descriptor numbers
  r10  fd_count       0..=4
  r8   timeout_ticks  0 = poll (return immediately), u64::MAX = no timeout,
                      otherwise 100 Hz ticks
```

Decisions as built: `msg_ptr = 0` reports a queued message as ready without
consuming it; with a pointer the message is copied out and consumed. Return
bitmask: bit 0 message, bit (1 + i) fd i ready (read end: bytes or EOF; write
end: space or broken pipe); `0` timeout/poll with nothing ready. Errors: `-1`
invalid argument or fd (every fd validated before blocking), `-2` bad pointer,
`-3` no compositor channel when `msg_ptr != 0`. Readiness is checked with
interrupts disabled immediately before blocking, re-checked after every wake,
and the deadline is included in tickless idle like sleep. Blocked waiters are
woken by channel send, pipe write, close, exit, fault and kill.

The M4K message-ID additions from Agent 2's design (`MSG_SETTINGS_CHANGE = 17`,
the extended `MSG_THEME` arguments and the Alt+T shortcut removal) are now
documented in [`docs/process-model.md`](../process-model.md).

## Fallback summary for the implementer

`wait_event` (37) is implemented, so this fallback is not used. If it were
unavailable, do not block the event loop: use non-blocking
pipe ends (`-EAGAIN` on empty read with a live writer and full write with a
live reader; EOF `0`, broken pipe `-13`) with `sleep(1 | WAKE_ON_CHANNEL)`,
draining channel messages and both pipes per tick. Keep the same Terminal
design for pipes, fd budget, EOF closes, bounded scrollback, line editing,
Ctrl+C direct-child kill and status decoding.
