# Boot screen and Forgeframe shell console

Status: implemented and verified; committed as the Gate 2 boot-screen commit
after M3B (`163e11d`).

## Brand sources and host conversion

The boot logo is built from two PNGs that are never edited by hand:

- `imgs/mark_white_transparent.png` (256x256, RGBA8), rendered from the brand
  SVG source `assets/brand/src/mark_white.svg` by `scripts/brand_asset.py`;
  the white frame and brand orange ember read well on the dark `#0c0f14`
  boot background
- `imgs/wordmark_large_transparent.png` (1064x163, RGBA8), rendered from the
  brand SVG source `assets/brand/src/wordmark.svg` by
  `scripts/brand_asset.py`; "Forgeframe" in white and "OS" in interface blue
  `#4c9aff`

`scripts/brand_asset.py` renders the brand PNGs, ICO, site WebPs and review
sheet from `assets/brand/src/` (see
[`specs/icons.md`](specs/icons.md#brand-mark-v2)). `scripts/logo_asset.py
--out build/generated/boot_logo.bin --manifest
build/generated/boot_logo.txt` runs at build time from `scripts/build.sh` before
Cargo. It uses only the Python standard library: a PNG decoder for 8-bit
RGBA/RGB non-interlaced images (filters 0-4, chunk CRC validation), a 5-bit
RGBA histogram, deterministic weighted median-cut to at most 255 visible
colours, and a transparent palette entry 0. Runs are encoded as `(count, index)`
for counts 1-254, or `(255, u16 count, index)` for longer runs. No external
crates are added to the kernel.

The generated blob is embedded with `include_bytes!` and is 11,268 bytes
(mark 2,468 bytes, wordmark 8,788 bytes; mark 256x256). At the Gate 2 commit (`df4cd19`)
the stripped release kernel grew from 286,768 bytes at M3B to 330,840 bytes, a
44,072-byte delta within the 150 KiB logo budget (153,600 bytes). Later
milestones add kernel code: `scripts/test.sh` still records the cumulative
stripped-size change from M3B as `logo-stripped-release-size-delta-bytes` in
`build/logs/resources.txt`; with M3E, the font slice and brand v2 it is
252,776 bytes, so that cumulative row reports `within-budget=no` even though
the embedded boot logo blob is 11,268 bytes, within its own 150 KiB budget,
and the Gate 2 measurement itself was within budget.

## Kernel rendering

`kernel/src/framebuffer.rs` treats the embedded blob as untrusted input. It
validates the magic, version, image count, dimensions, palette sizes, stream
offsets and lengths, every run count and palette index, and requires each image
stream to end exactly at its declared end before drawing. Every pixel write
goes through the bounds-checked `Canvas` (honouring pitch, bpp/masks for
32/24/16 bpp) and is clamped to the framebuffer.

The documented background colour is `#0c0f14` (dark blue-black). Palette
entries with alpha are alpha-blended onto that background; transparent entry 0
leaves the background untouched. The mark is centred above the wordmark, with
the four-line status block (including the usable memory figure and
framebuffer details) centred below it using the Forgeframe Console 8x16
bitmap font (hand-drawn 16x32 ASCII high-resolution at scale 2), validated as
untrusted input by `kernel/src/font.rs`.

Layout uses the largest integer downscale factor from 1 to 8 that fits the
logo and status block inside the framebuffer with a 16 px margin. On the
default 1280x800 framebuffer the source pixels are used (divisor 1); at
800x600 the logo is drawn at divisor 2 (`mark=128x128`, `wordmark=532x81`). If
no factor fits, the screen falls back to the text status block centred on the
background. A missing or unsupported framebuffer also falls back safely.

Fallback reasons logged on COM1 are `logo-truncated`, `logo-run-past-end`,
`logo-bad-dimensions`, `logo-too-small` and `logo-decode-failed`; the render
outcome line reports `logo=yes` with dimensions/downscale or `fallback logo=no
reason=<reason>`. `run_boot_logo_fixtures()` (under `m3b-gate-test`) covers
truncated data, a run past the end and invalid dimensions, checks canaries
around a stack canvas, and checks layout selection at 1280x800, 800x600 and
160x100.

## Shell output on the framebuffer

The shell itself stays a serial/PS-2 console. In the normal build (without
`qemu-test-exit`), the kernel arms a fixed-size framebuffer text console
(96x32 cells maximum, Forgeframe Console 8x16 glyphs and hand-drawn 16x32
ASCII high-resolution glyphs at 2x; non-ASCII high-res ranges stay 2x2
generated) that mirrors only user-space `SYS_WRITE` stdout
after the user first supplies console input. Until then the boot logo stays
visible. The terminal handles CR/LF, wrapping, scrolling, backspace, UTF-8
code points (Latin-1, box drawing and block elements) and the
`ESC[2J`/`ESC[H` clear-screen sequence, so the real QEMU capture
`imgs/shell-session.png` shows the shell after `dir /disk/bin` and
`args alpha beta exit=7` (a program run from `/disk/bin`). Kernel logs remain
on COM1.

## Screenshots

`imgs/boot-screen.png` and `imgs/shell-session.png` are real QEMU screendumps
captured with `scripts/screenshot.py` at 1280x800, with matching 800x600
captures in `imgs/boot-screen-800x600.png` and
`imgs/shell-session-800x600.png` (`--resolution 800x600`). The shell captures
attach a fresh FAT32 scratch image with `--disk <scratch.img>` (the same staged
`/disk/bin` layout that `scripts/m3e_test.py` uses) and send `dir /disk/bin`
and `args alpha beta exit=7` over the COM1 TCP serial backend, waiting for the
shell prompt after each command. After a build, create a fresh scratch image
with `python -c "import sys; sys.path.insert(0, 'scripts'); import m3e_test; m3e_test.generate_scratch('build/logs/capture-scratch.img')"`.
Use a fresh image for each capture: QEMU quit can leave the image dirty, and
the kernel then mounts `/disk` read-only. At 1280x800 the shell uses the
hand-drawn 16x32 high-resolution ASCII glyphs at 2x; at 800x600 it uses the
8x16 glyphs at 1x.
