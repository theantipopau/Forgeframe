# Dependencies

Everything below is pinned. `scripts/fetch-deps.sh` downloads the archives into
`tools/` (gitignored) and checks the hashes recorded here. No dependency is
installed system-wide.

## Build and test dependencies

| Dependency | Version | Licence | Used for | What it provides |
| --- | --- | --- | --- | --- |
| Rust toolchain | 1.100.0, pinned by `kernel/rust-toolchain.toml` | MIT OR Apache-2.0 | Compiling the kernel | `rustc`, `cargo`, `rust-lld` |
| `x86_64-unknown-none` target | ships with 1.100.0 | MIT OR Apache-2.0 | Kernel target | `core` and `alloc` for a freestanding x86_64 target; no `std` |
| Limine | 12.11.3 (`limine-binary.zip`, sha256 `e441f2c36038c3f59077f3ca0c4f1c67b90044353fad091d1ea2781f40d85cdd`) | BSD-2-Clause | Booting the kernel | `BOOTX64.EFI` (UEFI x86_64 loader) and the boot protocol implementation |
| OVMF (edk2 via `rust-osdev/ovmf-prebuilt`) | `edk2-stable202611-r1` (`-bin.tar.xz`, sha256 `b8d88df5e1e8c485b133e704bb8c2bf73b054fb721de6832e8f926319a923554`) | BSD-2-Clause-Patent | UEFI firmware in the VM | `x64/code.fd` (3,653,632 bytes) and `x64/vars.fd` (540,672 bytes) |
| QEMU for Windows x86_64 | 10.2.0, build `20251224` (`qemu-w64-setup-20251224.exe`, sha512 `f37d9ee8f498879b7ca92a9959d30ce7971f9894f584de574f2ac6f5ba925a7265e9d8556d0f56bc75e4e384fc7cac6baed78a89c2e42cdbef109724f01ec16c`) | GPL-2.0 | Running the VM | `qemu-system-x86_64.exe`, BIOS/VGA ROMs, `isa-debug-exit` |
| Python | 3.12 (host) | PSF-2.0 | Image builder, logo converter, brand asset renderer, font compiler, icon compiler, smoke test, screenshot tool | `scripts/*.py` need no third-party packages; `scripts/logo_asset.py`, `scripts/brand_asset.py`, `scripts/webp_lossless.py`, `scripts/font_asset.py`, `scripts/font_gap_check.py`, `scripts/font_nearest_match.py`, `scripts/icon_asset.py` and `scripts/icon_check.py` use only the Python standard library (PNG decode, palette/RLE encode, brand SVG-subset parse and 4x-supersample rasterise, PNG/ICO writer, lossless WebP VP8L encoder, brand sheet renderer, glyph-source validation, bitmap compile, PNG specimen/compare/word-check writer, box/block gap check, 16x32-to-8x16 nearest-match check, strict SVG-subset parse and rasterise, FFICON1 compile/fixture writer/sheet renderer and strict decoder/check) |
| Pillow | 12.3.0 (host only, approved for asset builds) | MIT-CMU (HPND) | Host-only UI font rasterising, specimen and screenshot sheets | `scripts/ui_font_asset.py` uses Pillow/FreeType to rasterise Inter TTF outlines into 8-bit FFFONT2 coverage atlases and writes `fonts/ui/specimen.png`; `scripts/ui_font_check.py` checks the specimen; `scripts/m4v1_screenshots.py` builds the before/after sheet. Nothing from Pillow runs inside Forgeframe. |
| fonttools | 4.66.0 (host only, approved for asset builds) | MIT | Host-only kerning and font metrics extraction | `scripts/ui_font_asset.py` reads Inter 4.1 GPOS kerning and metrics while building the FFFONT2 blob. Nothing from fonttools runs inside Forgeframe. |
| 7-Zip | host install | LGPL-2.1-or-later | Unpacking the QEMU installer and the OVMF archive | Never invoked by the kernel or the image itself |
| Git Bash (MSYS2) | host install | GPL-2.0-or-later | Shell for the scripts | Bash, `curl`, `sha256sum`, `unzip` |

The kernel links **no external crates**. The only Rust dependencies are `core`
and `alloc`, which ship with the pinned toolchain. `alloc` (`Box`, `Vec`,
`String`) is backed by the in-tree M1G heap in `kernel/src/heap.rs`; no
allocator crate is downloaded or linked.

## Verification environment

Recorded for reproducibility; these are the versions used for the M0 evidence in
`docs/milestone-0.md`:

- Host: Windows 11 (10.0.26300), x86_64. Shell: Git Bash.
- QEMU: `QEMU emulator version 10.2.0 (v10.2.0-12105-g0f12d445bd)`, `accel=tcg`.
- OVMF: `edk2-stable202611-r1` (code + vars above).
- QEMU machine: `pc` (i440fx), 256 MiB RAM, 1 vCPU, VGA, IDE disk.
- No hardware acceleration is required. `--accel whpx` is accepted by the
  scripts but was **not** used for the recorded results.

## Environment findings that affect the setup

These cost real debugging time, so they are recorded rather than hidden.

1. **The QEMU Windows package ships no OVMF variable-store template.** Its
   firmware descriptor points at `edk2-i386-vars.fd`, which does not exist in
   the package, and booting with blank (0xFF-filled) flash makes the firmware
   assert in `VariableNonVolatile.c(228)` (`VariableStore->Size ==
   VariableStoreLength`) and stop with no screen output. Forgeframe therefore
   uses the matched `code.fd` + `vars.fd` pair from `ovmf-prebuilt` (same edk2
   release family, same 3,653,632/540,672 byte split). The firmware's own
   `-debugcon` output is what identified the assertion.
2. **A release-candidate QEMU build failed to start.** With the 20261201 build,
   the bundled `SDL2.dll` (2.32.74) fails its DLL initialisation on this Windows
   build (`STATUS_DLL_INIT_FAILED`), and every `qemu-system-*` binary exits at
   load time. The stable 10.2.0 package (SDL2 2.32.10) starts normally, so that
   package is pinned instead of patching a DLL.
3. **No `xorriso` or `mtools` on the host**, so a FAT16 EFI System Partition
   image is written directly by `scripts/mkimage.py` instead of an ISO.

## Fonts

- Font files and font sources are **separate from the code licence**:
  Forgeframe fonts are licensed **SIL Open Font License 1.1 (OFL-1.1)** with
  Reserved Font Name **"Forgeframe"**. See [`fonts/OFL.txt`](../fonts/OFL.txt).
- **Forgeframe Console** (refined 8x16 + hand-drawn 16x32 ASCII; Latin-1,
  box drawing, block elements and U+FFFD 16x32 ranges stay 2x2 generated) is
  original data in
  [`fonts/console/forgeframe-console.txt`](../fonts/console/forgeframe-console.txt)
  and
  [`fonts/console/forgeframe-console-16x32.txt`](../fonts/console/forgeframe-console-16x32.txt),
  validated and compiled by `scripts/font_asset.py` (Python standard library
  only), checked for edge-to-edge joins by `scripts/font_gap_check.py`, and
  checked by `scripts/font_nearest_match.py`: every hand-drawn 16x32 glyph
  downsamples to 8x16 and must have itself as the nearest printable-ASCII
  8x16 glyph by Hamming distance, margin at least 1 over the second nearest.
  No third-party console font is used. Spleen (BSD-2-Clause) and Terminus
  (OFL-1.1, RFN "Terminus Font") were evaluated as proportion references only;
  no glyphs were copied or derived (see [`typography.md`](typography.md)).
- **Forgeframe Mono** (vector, planned M4D) is a custom build of Iosevka
  (OFL-1.1, no Reserved Font Name declared in its `LICENSE.md` checked
  2026-12-16). No vector font binaries are bundled yet; plans and base
  evaluation are in [`typography.md`](typography.md).
- **Forgeframe Sans** (UI bitmap atlases, M4V-1 implemented) is built at host
  build time from **Inter 4.1** (OFL-1.1, no Reserved Font Name declared in
  its `LICENSE.txt` checked 2026-12-16), copyright `Copyright (c) 2016 The
  Inter Project Authors (https://github.com/rsms/inter)`. Upstream source
  files are pinned unmodified in `fonts/ui/`:
  - `fonts/ui/Inter-Regular.ttf` (sha256
    `40d692fce188e4471e2b3cba937be967878f631ad3ebbbdcd587687c7ebe0c82`)
  - `fonts/ui/Inter-SemiBold.ttf` (sha256
    `78a843fade9d4612a5567302fb595b56976eb5fcebf4fea5a5912d638bafcde3`)
  - `fonts/ui/Inter-LICENSE.txt` (upstream OFL-1.1 text, sha256
    `262481e844521b326f5ecd053e59b98c8b2da78c8ee1bdbb6e8174305e54935a`)
  The source archive is Inter 4.1 (`Inter-4.1.zip`, sha256
  `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e`, recorded
  in the build manifest as `inter_version=4.1`); `fonts/ui/Inter-LICENSE.txt` is shipped
  with the pinned TTF sources and the compiled atlases remain under
  `fonts/OFL.txt` (OFL-1.1, RFN "Forgeframe"). The derivative font name
  used by the system is **Forgeframe Sans**; the display string in UI code
  and docs credits the Inter source. `scripts/ui_font_asset.py` (host-only
  Pillow and fonttools) rasterises Regular 400 and SemiBold 600 at 100/125/
  150/200 percent into FFFONT2 atlases: 192 codes (printable ASCII, Latin-1
  and U+FFFD), 14 physical sizes, 28 atlases, 51,192 GPOS kerning pairs (both glyphs in the 192-glyph set and at least 1 physical pixel of advance change at that size).
  The build also emits four per-scale FFFONT2 files with 8 atlases each
  (100% 307,975 bytes/76 pages, 125% 432,608/106, 150% 591,259/145,
  200% 976,408/239) and stages them as
  `/disk/system/fonts/forgeframe-sans-{100,125,150,200}.fffont`. The build
  manifest (`build/generated/ui_font.txt`) records the full blob size
  2,091,999 bytes and sha256
  `a009ef89ec5ad3848cfb93a10045448ed88ae88908d99dee3812327c5df8708a`;
  `build/generated/ui_font-scales.txt` records each scale's size, pages and
  sha256. The compositor loads the active scale's file into one shared-memory
  object and passes it read-only to shell, Files, Editor and Settings; if the
  handle is missing or invalid they fall back to the console font. Terminal
  keeps Forgeframe Console. The format, strict untrusted parser
  (`user/src/ui/ui_font.rs`), 25 malformed fixtures (`fonts/ui/fixtures/`),
  shared read-only mapping, gamma-corrected coverage blending and specimen
  (`fonts/ui/specimen.png`) are described in [`typography.md`](typography.md).
- No Microsoft font (Segoe UI, Cascadia or any other) is shipped, embedded or
  copied, and no outline is traced from another font. Cascadia is excluded
  unless its own licence is checked and recorded before use.

## Icons

- The Forgeframe icon set is original artwork in
  [`assets/icons/src/`](../assets/icons/src/): 18 SVG sources on a 24x24 grid,
  drawn from scratch for this repository under the code licence (MIT OR
  Apache-2.0). No third-party icon set is used, and no Microsoft icon is
  copied, traced or adapted.
- `scripts/icon_asset.py` (Python standard library only) validates the strict
  SVG subset, rasterises the icons at 16, 24, 32 and 48 px with light, dark
  and high-contrast variants, and writes the compact `FFICON1` blob, manifest,
  malformed fixtures, review sheet and Start options sheet.
  `scripts/icon_blob.py` is the shared strict decoder. `scripts/icon_check.py`
  is the fixture/contrast/sheet check. `scripts/icon_nearest_match.py` checks
  that every 16 px icon is nearest to itself by the documented margin. The
  format, parser rules, Start options and brand mark v2 are in
  [`specs/icons.md`](specs/icons.md).

## Brand assets

- The Forgeframe brand mark, wordmark and lockups are original artwork in
  [`assets/brand/src/`](../assets/brand/src/): eight SVG sources (colour,
  white and dark-background marks, app icon, white and brand ink wordmarks,
  horizontal lockup and hero banner) drawn from scratch for this repository
  under the code licence (MIT OR Apache-2.0). The mark is the approved Start
  option C shape: a top-left frame corner in brand ink `#1b2430` (or white)
  with an ember diamond in brand orange `#ff8a3d`. The wordmark
  (`wordmark.svg` for dark backgrounds, `wordmark_ink.svg` for light) is
  hand-drawn geometric letterforms spelling "Forgeframe" (lower-case second
  f) followed by "OS": "Forgeframe" in white or brand ink, "OS" in the
  interface blue `#4c9aff` (`color_accent` in
  [`specs/tokens.md`](specs/tokens.md)). No font outlines are converted or
  used: no Inter or other third-party font is involved, and no font
  dependency is added. The lockup and hero banner sources reference
  `wordmark.svg` as a nested SVG `<image>`.
- `scripts/brand_asset.py` (Python standard library only) validates the
  strict SVG subset, rasterises with 4x supersample coverage and
  area-filtered image scaling, and writes the mark, wordmark, lockup,
  banner, app icon, `imgs/forgeframe.ico` (16-256 px), `imgs/img_suite.png`,
  site favicon and WebPs, the boot logo input and
  `assets/brand/brand_sheet.png`. `scripts/webp_lossless.py` (standard
  library only) is its lossless WebP (VP8L) encoder, checked to
  round-trip pixels exactly. The kernel boot logo blob is built by
  `scripts/logo_asset.py` from the rendered white mark and the rendered
  wordmark (11,268 bytes, within the 150 KiB budget). No image editor, AI
  image generator or third-party graphics library is used, and no bitmap is
  edited by hand.

## Not used

- No GRUB, no systemd-boot, no UEFI shell.
- No Linux kernel, no Windows kernel components, no Windows binaries in the
  boot path.
- No third-party Rust crates.
- No icons, sounds, or images from other operating systems. The console font
  glyphs are original data in this repository (OFL-1.1, RFN "Forgeframe").
