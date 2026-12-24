# Site credits and licences

The Forgeframe project site is plain HTML, CSS and vanilla JavaScript. It has
no frameworks, build step, external CDNs, trackers, analytics, cookies or
third-party fonts. Images are copied from this repository's own brand and
screenshot files and optimised into `site/assets/`.

## Skill repositories

These repositories were cloned outside the Forgeframe repository into
`../forgeframe-skills/` and pinned to the commits below. Nothing from them is
copied into the site except the small MIT-licensed scroll approach noted for
Scrolltide AI Studio.

| Repository | Pinned commit | Licence | What was used |
| --- | --- | --- | --- |
| [`scrolltide/ai-studio-skill`](https://github.com/scrolltide/ai-studio-skill) | `c8f31ea93ee21ffc1531f7acdcc9a76d9775f062` | Two licences: **MIT** for the skill (instructions, house style, patterns, checks and scripts; Copyright (c) 2026 Scrolltide); the library builds and their assets are all rights reserved. | Read `skills/scrolltide-ai-studio/SKILL.md`, `checks.md`, `house-style.md`, `patterns/INDEX.md`, `patterns/engine.md`, `patterns/drawn.md`, `patterns/reveals.md` and `patterns/type.md`. Adapted the plain-JavaScript scroll approach (one passive scroll/rAF loop, progress windows, `easeOutCubic`) and the drawn-path idea for the roadmap. Used `scripts/scrollshot.mjs` for checkpoint screenshots. No library builds, WebGL, frame-sequence films or downloaded media were used. |
| [`PageAI-Pro/page-ui`](https://github.com/PageAI-Pro/page-ui) | `bb4951f98c1d2960bc3093f377aa836b508fa9c0` | **MIT** (`LICENSE.md`, Copyright (c) 2024 Shipixen) | Layout and section reference only: read `components/landing/navigation/LandingHeader.tsx`, `LandingProductFeaturesGrid.tsx`, `LandingProductSteps.tsx`, `cta/LandingPrimaryCta.tsx` and `footer/LandingFooter.tsx` for the header, feature grid, steps, call-to-action and footer structure. Rebuilt in plain HTML and CSS. No React, Next.js, Tailwind or npm dependencies were added, and no code was copied. |
| [`liyupi/awesome-vibe-coding-websites`](https://github.com/liyupi/awesome-vibe-coding-websites) | `7cebc516326aa4bf43464371f59a3f84ee8e3dfc` | **CC BY-NC 4.0** for prompts, `DESIGN.md` files and text (credit VibeFather, <https://vibefather.ai>, licence <https://creativecommons.org/licenses/by-nc/4.0/>); demo previews and screenshots are for viewing only. | Inspiration only. Browsed the template list and read the `DESIGN.md` files for **Open Source Project Homepage**, **Dark Developer Tool Launch Page**, **Terminal-Style Docs Site**, **API Reference Docs Site**, **Retro Desktop OS Portfolio** and **Open Source DevTool Growth Pitch Deck**. No template code, prompts or assets were copied. |

### Layout direction

The layout direction is a technical editorial page with a dark ink ground,
hairline rules, one accent colour and monospace labels. The main influences
were:

- **Open Source Project Homepage**: docs-density layout, hairline rules, one
  accent colour and README-confident tone.
- **Dark Developer Tool Launch Page**: dark ink ground, hairline grid, mono
  labels and terse technical copy.
- **Terminal-Style Docs Site**: monospace headings and labels, terminal
  flavour and a calm, exact tone.

API Reference Docs Site, Retro Desktop OS Portfolio and Open Source DevTool
Growth Pitch Deck were reviewed for layout ideas but did not shape the page.
Forgeframe's own brand colours and `docs/design-language.md` override the
house style of these references.

### Scrolltide MIT notice

The roadmap scroll approach adapts the plain-JavaScript patterns from
Scrolltide AI Studio:

```text
MIT License

Copyright (c) 2026 Scrolltide

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## Images and fonts

The site itself loads no third-party web fonts. Forgeframe's UI font source
uses **Inter 4.1**, copyright (c) 2016 The Inter Project Authors
(<https://github.com/rsms/inter>), licensed under the **SIL Open Font License
1.1** with no Reserved Font Name. The pinned Regular and SemiBold TTF sources
and the full upstream licence are in `fonts/ui/Inter-Regular.ttf`,
`fonts/ui/Inter-SemiBold.ttf` and `fonts/ui/Inter-LICENSE.txt`; the host build
rasterises them into the FFFONT2 UI atlases (`fonts/ui/specimen.png` shows
the specimen, `fonts/ui/files-before-after.png` the Files before/after sheet).
No Microsoft font is used.

| Site asset | Source in this repository | Notes |
| --- | --- | --- |
| `assets/hero-banner.webp` | `imgs/hero_banner_ondark.png` | Forgeframe banner, 1672x501, lossless WebP (rendered from `assets/brand/src/hero_banner.svg`). |
| `assets/boot-screen.webp` | `imgs/boot-screen.png` | Real QEMU boot capture, 1280x800, lossless WebP. |
| `assets/shell-session.webp` | `imgs/shell-session.png` | Real QEMU shell capture on a clean FAT32 disk, 1280x800, lossless WebP. |
| `assets/font-specimen.webp` | `fonts/console/specimen.png` | Forgeframe Console specimen, 720x870, lossless WebP. |
| `assets/mark.webp` | `assets/brand/src/mark_dark.svg` | Dark-background Forgeframe mark, 128x128, lossless WebP. |
| `assets/wordmark.webp` | `assets/brand/src/wordmark.svg` | "Forgeframe OS" wordmark, 1064x163, lossless WebP. |
| `assets/favicon.png` | `assets/brand/src/app_icon_512.svg` | Forgeframe application icon, 64x64 PNG. |
| `assets/desktop.webp` | `imgs/desktop.png` | Real QEMU desktop capture, 1280x800, lossless WebP. |
| `assets/desktop-start.webp` | `imgs/desktop-start.png` | Real QEMU capture with Start open, 1280x800, lossless WebP. |
| `assets/desktop-quick-settings.webp` | `imgs/desktop-quick-settings.png` | Real QEMU capture with Quick Settings open, 1280x800, lossless WebP. |
| `assets/desktop-notification.webp` | `imgs/desktop-notification.png` | Real QEMU capture with one notification, 1280x800, lossless WebP. |
| `assets/files-disk.webp` | `imgs/files-disk.png` | Real QEMU capture of Files showing `/disk`, 1280x800, lossless WebP. |
| `assets/files-copy.webp` | `imgs/files-copy.png` | Real QEMU capture of a Files copy in progress, 1280x800, lossless WebP. |
| `assets/terminal-dir-args.webp` | `imgs/terminal-dir-args.png` | Real QEMU capture of the Terminal window running the built-in shell commands `dir /disk` and `args alpha beta`, 1280x800, lossless WebP. |
| `assets/desktop-200.webp` | `imgs/desktop-200.png` | Real QEMU capture at 200% scale, 1600x1200, lossless WebP. |

All brand images are rendered from the SVG sources in `assets/brand/src/` by
`scripts/brand_asset.py`; the mark is the frame-corner-and-ember design with
brand ink `#1b2430` / white and brand orange `#ff8a3d`, and the wordmark is
the hand-drawn "Forgeframe OS" lettering (white or brand ink "Forgeframe",
interface blue `#4c9aff` "OS"). The desktop screenshots are real QEMU
screendumps (QMP `screendump`) from a normal desktop-profile boot on a clean
FAT32 disk with no test fixtures; the site gallery shows the same files as the
README and no mock-ups are used.

## First-load budget

The first-load transfer is **59,375 bytes** (`index.html`, `styles.css`,
`site.js`, `favicon.png`, `mark.webp`, `wordmark.webp` and the hero
`desktop.webp`) - about 11.9% of the 500 KB budget. All 11 gallery images use
`loading="lazy"` and add 72,202 bytes when scrolled (131,577 bytes for the
whole page).

The Forgeframe brand assets belong to the Forgeframe project. Code in the
repository is dual-licensed under **MIT OR Apache-2.0**. Fonts and font
sources in `fonts/` are licensed under **OFL-1.1** with Reserved Font Name
"Forgeframe" (`fonts/OFL.txt`).

No web build of Forgeframe Sans or Forgeframe Mono exists yet, so the site
uses a system font stack and ships no font files.
