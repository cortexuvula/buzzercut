---
name: BuzzerCut
colors:
  primary: "#FF6B1A"
  on-primary: "#120B06"
  primary-hover: "#FF8138"
  primary-active: "#E85A0C"
  secondary: "#F5A623"
  on-secondary: "#120B06"
  background: "#0E0C0A"
  on-background: "#F5EFE6"
  surface: "#171411"
  on-surface: "#F5EFE6"
  surface-raised: "#211C17"
  on-surface-raised: "#F5EFE6"
  surface-recessed: "#12100E"
  on-surface-recessed: "#EDE6DA"
  muted: "#2A241E"
  on-muted: "#CBBFB0"
  border: "#332B24"
  border-control: "#756352"
  ring: "#FFD166"
  success-surface: "#0F291E"
  on-success-surface: "#D1FAE5"
  danger-surface: "#3B1515"
  on-danger-surface: "#FECACA"
typography:
  font-display: "'Barlow Condensed', 'Arial Narrow', 'Roboto Condensed', sans-serif"
  font-body: "'Plus Jakarta Sans', -apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif"
  display-hero: "clamp(2.25rem, calc((min(100vw, 76rem) - 2 * clamp(1rem, 4vw, 2.5rem) - clamp(1.75rem, 3.5vw, 3rem)) * 5 / 12 * 0.129), 4.95rem) / 0.95 / 800 / -0.02em"
  heading-1: "clamp(2.25rem, 4.4vw, 3.4rem) / 1.0 / 800 / -0.015em"
  heading-2: "clamp(1.65rem, 2.8vw, 2.25rem) / 1.06 / 700 / -0.01em"
  heading-3: "1.3rem / 1.18 / 700 / -0.005em"
  body-lg: "clamp(1.0625rem, 1.35vw, 1.22rem) / 1.58 / 400 / 0"
  body: "1rem / 1.62 / 400 / 0"
  caption: "0.875rem / 1.45 / 500 / 0.01em"
  eyebrow: "0.8125rem / 1.3 / 700 / 0.11em"
spacing:
  xs: "0.25rem"
  sm: "0.5rem"
  md: "1rem"
  lg: "1.5rem"
  xl: "2.25rem"
  2xl: "3.5rem"
  3xl: "5.25rem"
  section: "clamp(4rem, 7.5vw, 6.75rem)"
rounded:
  base: "0.5rem"
  sm: "0.25rem"
  md: "0.5rem"
  lg: "0.875rem"
  pill: "9999px"
components:
  button-primary:
    background: "{colors.primary}"
    color: "{colors.on-primary}"
    border-radius: "{rounded.md}"
    padding: "{spacing.sm} {spacing.lg}"
  button-primary-hover:
    background: "{colors.primary-hover}"
    color: "{colors.on-primary}"
  button-primary-active:
    background: "{colors.primary-active}"
    color: "{colors.on-primary}"
  button-secondary:
    background: "{colors.surface-raised}"
    color: "{colors.on-surface-raised}"
    border-color: "{colors.border-control}"
    border-radius: "{rounded.md}"
    padding: "{spacing.sm} {spacing.lg}"
  button-secondary-hover:
    background: "{colors.muted}"
    color: "{colors.on-background}"
    border-color: "{colors.secondary}"
  card-surface:
    background: "{colors.surface}"
    color: "{colors.on-surface}"
    border-color: "{colors.border}"
    border-radius: "{rounded.lg}"
    padding: "{spacing.lg}"
  keycap:
    background: "{colors.surface-raised}"
    color: "{colors.on-surface-raised}"
    border-color: "{colors.border-control}"
    border-radius: "{rounded.sm}"
  keycap-active:
    background: "{colors.primary}"
    color: "{colors.on-primary}"
    border-color: "{colors.primary}"
  timeline-window:
    background: "{colors.secondary}"
    color: "{colors.on-secondary}"
    border-radius: "{rounded.sm}"
  tab:
    background: "{colors.surface}"
    color: "{colors.on-muted}"
    border-color: "{colors.border}"
    border-radius: "{rounded.sm}"
  tab-active:
    background: "{colors.surface-raised}"
    color: "{colors.on-surface-raised}"
    border-color: "{colors.primary}"
---

## Overview

BuzzerCut is a free, MIT-licensed cross-platform desktop highlight extractor (macOS, Linux, Windows) built for athletes, parents, and coaches who film full games and want to keep the best plays without wrestling an editing timeline, creating an account, or uploading gigabytes of video to the cloud.

- **Surface archetype:** Primary **Decide / Learn** product landing page, anchored by an embedded **Operate / Inspect** interactive product proof above and across the first fold.
- **Three governing adjectives:** **Kinetic, Tactile, Uncluttered.**
- **Primary taste direction:** **Bold / expressive** sports editorial (court-side broadcast framing, condensed scoreboard display typography, high-contrast warm floodlight orange and shot-clock amber on warm arena ink, mechanical keycap physics).
- **Deliberately borrowed secondary direction:** **Operational** precision for tabular timecodes, buffer controls (`0–60s`), keyboard shortcut legends, format matrices, and OS installer tables so technical capabilities and boundaries read honestly at a glance.

## Signature Element

**The Interactive Court-Side ±5s Replay Desk (Explicitly Labelled Illustration):**

Instead of a static screenshot, decorative icon grid, or unclickable fake app chrome, the lead visual is an original, bespoke court-side basketball action editorial illustration (a jump-shot arc toward the rim with court hardwood geometry, teammate setup pass lane, and bench reaction silhouettes) integrated directly with a live, keyboard-and-touch interactive clip window:

- Visitors can scrub or select game moments along the play sequence (the pass setup, the release/make at `00:42.5`, and the bench reaction), adjust **Before (`0–60s`, default `5s`)** and **After (`0–60s`, default `5s`)** buffers independently, and press the physical `C` key on their keyboard or tap the tactile **Clip (C)** button.
- Triggering `C` flashes the shot-clock amber capture bracket across `[current - before, current + after]`, logs a real entry into the interactive **Saved Clips** list with tabular start/end timestamps, announces the saved clip via an ARIA live status region, and lets the visitor inspect or delete saved sample clips.
- Every visible control inside the illustration desk is genuinely interactive with mouse, touch, and keyboard, and a prominent badge labels the scene clearly as an **Interactive workflow illustration** rather than a live video stream or screen recorder.

## Colors

The palette follows a strict **60 / 30 / 10** proportion discipline built around warm arena ink and floodlight orange/amber:

- **60% Warm Arena Ground (`background` `#0E0C0A`, `surface-recessed` `#12100E`):** Absorbs glare like darkened arena seating so the court scene, headlines, and primary download CTA command immediate focus. Paired with warm chalk `on-background` `#F5EFE6` (**17.08:1** contrast).
- **30% Console & Structural Surfaces (`surface` `#171411`, `surface-raised` `#211C17`, `muted` `#2A241E`, `border` `#332B24`, `border-control` `#756352`):** Creates crisp elevation steps without drop-shadow mud or glass blur. Secondary copy uses `on-muted` `#CBBFB0`, maintaining **8.48:1 to 10.80:1** contrast across all dark surfaces. Interactive control borders (`#756352`) clear **3.4:1** non-text contrast against `#171411` and `#0E0C0A`.
- **10% Floodlight Accent Budget (`primary` `#FF6B1A` Buzzer Orange, `secondary` `#F5A623` Shot-Clock Amber):**
  - `primary` `#FF6B1A` is reserved for primary conversion CTAs, active clip triggers, and the brand mark's focal cut. It pairs exclusively with deep espresso `on-primary` `#120B06` (**6.85:1** default, **7.85:1** hover `#FF8138`, **5.48:1** active `#E85A0C`)—never white text on orange, which fails WCAG AA.
  - `secondary` `#F5A623` marks the ±buffer capture window, scoreboard callouts, and version/status highlights (**9.63:1** on `#0E0C0A`; **9.63:1** with `on-secondary` `#120B06`).
  - Focus visibility uses a dedicated `ring` token `#FFD166` (**13.54:1** on `#0E0C0A`), separated by a `2px` dark offset so keyboard focus remains unmistakable even on `#FF6B1A` primary buttons.
  - Semantic feedback pairs `success-surface` `#0F291E` + `on-success-surface` `#D1FAE5` (**13.65:1**) and `danger-surface` `#3B1515` + `on-danger-surface` `#FECACA` (**11.13:1**).

Single dark editorial theme is canonical for the public product brand (`color-scheme: dark`), matching the desktop app's default dark studio posture and warm court-side identity. Print media overrides remap surfaces to white `#FFFFFF` and ink `#120B06` cleanly via CSS variables.

## Typography

Two locally hosted SIL Open Font License 1.1 families carry the entire typographic voice with zero third-party network requests:

1. **Display & Scoreboard Numerals — `Barlow Condensed` (`700`, `800`, `800 Italic`):** Athletic condensed grotesk inspired by arena shot clocks, broadcast lower-thirds, and print sports magazines. Kinetic emphasis uses `800 Italic` paired with tight tracking (`-0.02em`) and tight leading (`0.94–1.06`) so short headlines land with physical momentum. Metric-matched fallback (`Arial Narrow` / `Roboto Condensed` with `size-adjust`) prevents layout shift prior to swap.
2. **Body, Controls & Tabular Readouts — `Plus Jakarta Sans` (Variable `400–700`):** High-aperture humanist-geometric grotesque for effortless reading at `16px–19.5px` (`1.58–1.62` line-height). All timestamps, buffer readouts, and release numbers set `font-variant-numeric: tabular-nums` so scrubbing never jitters character widths. Code snippets use native system monospace (`ui-monospace, SFMono-Regular, Menlo, Consolas, monospace`) inside recessed terminal blocks with zero extra webfont bytes.

Minimum body size is `16px` (`1rem`); captions and metadata never drop below `13px` (`0.8125rem`). If localized into CJK scripts later, append `'Pretendard', 'Noto Sans CJK SC', 'Apple SD Gothic Neo', sans-serif`, disable negative tracking, and enforce a `14px` minimum floor.

## Layout

- **Base spacing unit:** `0.25rem` (`4px`), stepped through the declared `spacing:` scale (`4px`, `8px`, `16px`, `24px`, `36px`, `56px`, `84px`, fluid section rhythm `64px–108px`).
- **Container & Grid:** Max content container `76rem` (`1216px`) with `clamp(1rem, 4vw, 2.5rem)` horizontal gutters, verified down to `320px` narrow mobile without horizontal overflow.
- **Hero display sizing:** The `h1` size is computed from the viewport with the hero grid geometry — `clamp(2.25rem, calc((min(100vw, 76rem) - 2 * clamp(1rem, 4vw, 2.5rem) - clamp(1.75rem, 3.5vw, 3rem)) * 5 / 12 * 0.129), 4.95rem)` on the desktop `5fr`/`7fr` grid, and `clamp(2.25rem, calc((min(100vw, 76rem) - 2 * clamp(1rem, 4vw, 2.5rem)) * 0.129), 4.95rem)` at `<= 68rem` where the hero is a single full-width column. Do not size the hero title with container-query units (`cqw`): Firefox can resolve `cqw` against the viewport before the grid item's inline size settles, painting a transient `4.95rem` tall title whose later reflow slides anchor targets under the sticky header after fonts load.
- **Scroll ownership:** `document.scrollingElement` owns vertical page scroll (`scroll-padding-top: 5.25rem` for sticky top bar clearance). Only `<pre>` code blocks own horizontal overflow (`overflow-x: auto`) when narrow viewports wrap long filenames.
- **Asymmetric Rhythm (No 3-Equal-Card Boilerplate):**
  1. **Sticky Broadcast Header:** Brand mark + wordmark, section anchors (`#features`, `#whats-new`, `#shortcuts`, `#platforms`), GitHub link, and compact primary Download CTA.
  2. **Introduction:** On desktop, pair the tagline and download links with the interactive replay example. Stack them on narrow screens. Keep the exact title “Watch the game. Keep the moments.” and a concrete one-key clipping example. Offer direct links to macOS, Linux and Windows as well as the full package list.
  3. **How it works (`#features`):** Show three steps: open a local file, mark a moment and find saved clips. Group direct formats separately from converted formats. Explain output folders, keyframe timing and the requirement for an existing recording.
  4. **Release notes (`#whats-new`):** Introduce the icon, give existing users a safe upgrade path and link to complete release notes.
  5. **Court-Side Controls (`#shortcuts`):** Tactile mechanical keycap table (`O`, `Space`, `C`, `← / →`, `Shift + ← / →`, `Esc`) with physical keycap styling that mirrors the app's exact bindings.
  6. **OS Download Matrix & CLI / Source Guide (`#platforms` + `#install`):** Three distinct OS download bays exposing all **6 v0.7.0 installers** directly (`BuzzerCut_0.7.0_universal.dmg`, `BuzzerCut_0.7.0_amd64.AppImage`, `BuzzerCut_0.7.0_amd64.deb`, `BuzzerCut-0.7.0-1.x86_64.rpm`, `BuzzerCut_0.7.0_x64-setup.exe`, `BuzzerCut_0.7.0_x64_en-US.msi`), followed by progressively enhanced Linux / macOS & Windows / From Source setup instructions that remain 100% readable without JavaScript.
  7. **Editorial Footer:** Large typographic wordmark lockup, positioning line, grouped resource links, MIT license notice, and canonical GitHub links.

## Elevation & Depth

Depth is communicated through **crisp surface luminance steps, 1px structural borders, and physical tactile keycap bevels**—never frosted-glass `backdrop-filter` cards, neon glow clouds, or blanket drop shadows:

- **Level 0 (`background` `#0E0C0A`):** Primary page canvas and subtle court-line geometric rulework.
- **Level 1 (`surface` `#171411` + `1px solid #332B24`):** Feature modules, OS installer bays, and release ledger rows.
- **Level 2 (`surface-raised` `#211C17` + `1px solid #756352` + `0 2px 0 #070605` bottom bevel):** Interactive buttons, mechanical `<kbd>` keycaps, timeline controls, and the Replay Desk frame. Pressing an interactive button translates `1px` downward and collapses the bottom bevel for physical switch feedback.

## Shapes

A single `--radius: 0.5rem` (`8px`) base token governs all corner geometry:

- `rounded.sm` (`4px` / `calc(var(--radius) * 0.5)`): Mechanical `<kbd>` keycaps, timeline capture brackets, code blocks, format tags.
- `rounded.md` (`8px` / `var(--radius)`): Primary and secondary buttons, interactive controls, tab triggers.
- `rounded.lg` (`14px` / `calc(var(--radius) * 1.75)`): Major editorial panels, Replay Desk housing, OS download bays.
- `rounded.pill` (`9999px`): Release status badge and illustration label chip.

## Components

Every interactive primitive implements explicit **default, hover, focus-visible, active, and disabled/empty** states; zero static simulated controls exist anywhere on the page:

1. **Primary CTA Button (`button-primary`):** Solid `#FF6B1A` fill, `#120B06` bold text, `2px` bottom bevel `#9E3B05`, minimum `44px` height. Hover shifts to `#FF8138`; active translates `translateY(1px)` to `#E85A0C`; `:focus-visible` renders `2px solid #FFD166` with `2px` offset.
2. **Secondary / OS Installer Button (`button-secondary`):** `#211C17` fill, `#F5EFE6` text, `1px solid #756352` border, minimum `44px` touch target on mobile/primary rows (`>=38px` with `>=8px` gap on secondary package pills, exceeding 24x24px SC 2.5.8). Hover shifts surface to `#2A241E` with `#F5A623` border.
3. **Interactive Replay Desk Controls:**
   - **Moment Selector Pills & Playhead Scrubber (`<input type="range">`):** Native accessible range input (`aria-label="Game timeline position"`) + quick-jump play moment buttons (*Pass Setup 00:38.5*, *Corner Three Drops 00:42.5*, *Bench Erupts 00:46.0*) + Play/Pause toggle.
   - **Independent Buffer Steppers (`Before 0–60s`, `After 0–60s`):** Accessible `<input type="range">` sliders (`min="0" max="60" step="1"`) synced with tabular numeric readouts so visitors feel how asymmetric buffers work (e.g., `8s` before + `4s` after).
   - **Clip Trigger (`Clip (C)` button + global `C` key listener when not typing in an input):** Captures the current window, animates the shot-clock bracket (instant state swap under `prefers-reduced-motion: reduce`), prepends the clip to the interactive Saved Clips list, updates the counter, and announces via `role="status" aria-live="polite"`.
   - **Saved Clips List (`empty` & `populated` states):** Each saved clip row has a real, keyboard-focusable `Delete` button (`aria-label="Delete clip ..."`, `>=32x32px` hit area); deleting all clips reveals a purposeful **Empty State** (*"No clips saved for this game yet — press C or tap Clip (C) to grab the play"*) with a one-click *Restore sample clips* action.
4. **Progressive Install Tabs (`#install`):** Without JS (`html.no-js`), all three install panels (*Linux*, *macOS & Windows*, *From Source*) render visibly stacked with clear headings so every command is reachable. With JS (`html.js`), WAI-ARIA `tablist` / `tab` / `tabpanel` with roving `ArrowLeft` / `ArrowRight` / `Home` / `End` keyboard navigation activates cleanly, plus a real **Copy commands** button per code block with confirmation state.

## Motion & Interaction

- **Named timing profiles:**
  - `--motion-snap: 110ms cubic-bezier(0.2, 0, 0, 1)` — button press, keycap depression, tab switch, focus ring.
  - `--motion-editorial: 240ms cubic-bezier(0.22, 1, 0.36, 1)` — capture bracket flash, basketball arc highlight pulse, toast entrance.
- **Native-only scroll:** Anchors glide via native CSS `scroll-behavior: smooth` with `scroll-padding-top: 5.25rem`; zero third-party smooth-scroll libraries, zero scroll-jacking, zero main-thread wheel listeners.
- **What never animates:** Layout dimensions (`width`, `height`, `margin`, `top`, `left`), body text opacity on load (LCP text renders immediately at opacity `1` on frame 1), or perpetual background loops.
- **`prefers-reduced-motion: reduce`:** Disables smooth scroll (`scroll-behavior: auto`), removes transform translations and SVG dash animations, and converts clip capture feedback into an instant high-contrast state highlight.

## Do's and Don'ts

- **Do** keep the hero `<h1>` exact: *"Watch the game. Keep the moments."* with OS download paths immediately visible above the fold at `1440px`, `768px`, and `375px`.
- **Do** label the hero Replay Desk explicitly as an **Interactive illustration** and ensure every visible control (`Play/Pause`, moment buttons, timeline scrubber, `Before`/`After` buffer sliders, `Clip (C)`, clip `Delete`, `Copy`) performs a real action.
- **Do** pair `#FF6B1A` and `#F5A623` fills strictly with dark `#120B06` ink text, never white text.
- **Do** state product boundaries plainly: works on recorded video files (not a live screen recorder), uses fast keyframe stream-copy with H.264 fallback (not frame-exact NLE cutting), converts non-web containers automatically to cached MP4, and saves clips locally with no cloud account or auto-upload.
- **Don't** use blue/indigo/violet SaaS gradients, frosted glass cards, floating 3D blobs, stock photos, or 3-equal-column emoji card grids.
- **Don't** include any legacy product name, legacy domain, or personal details anywhere in copy, code, metadata, SVG paths/IDs, or comments.
- **Don't** load external fonts, scripts, analytics, trackers, or images; `Content-Security-Policy` enforces strict self-hosted isolation.

## Accessibility targets

- **WCAG 2.2 AA design targets:**
  - Semantic landmarks (`<header>`, `<nav>`, `<main>`, `<section aria-labelledby>`, `<footer>`) and a visible-on-focus **Skip to main content** link.
  - Contrast >= `4.5:1` for all body/caption text (`>=5.48:1` measured floor) and `>=3.0:1` for interactive borders, slider tracks, and graphical indicators.
  - Dedicated `#FFD166` `:focus-visible` ring (`2px` outline + `2px` offset) across all links, buttons, range inputs, and tabs; sticky nav height (`4.25rem`) + `scroll-padding-top: 5.25rem` help keep focused targets visible (SC 2.4.11).
  - Primary touch targets `>=44x44px`; all secondary controls `>=28x28px` with spacing clearing SC 2.5.8 (`24x24px` minimum).
  - Timeline scrubbing uses native `<input type="range">` plus single-click moment buttons and keyboard step buttons—zero drag-only interactions (SC 2.5.7).
  - Full no-JavaScript usability: navigation anchors, all 6 OS installer download links, and all platform installation instructions work without JS.

## Release verification

Keep the six package links aligned with the release assets in `website/README.md`. Check the actual downloads before deploying, including after a repository or version change.
