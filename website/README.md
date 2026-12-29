# BuzzerCut Website (`website/`)

Static product website, master brand mark, and legacy-domain redirect bundle for **BuzzerCut** (`https://buzzercut.me/`).

## Directory Layout

- `DESIGN.md` — Design-system contract, semantic color/type/spacing/shape tokens, component states, motion discipline, and accessibility rules. Update `DESIGN.md` before changing visual tokens or adding new UI primitives.
- `public/` — **Complete deployment unit** for `https://buzzercut.me/` (deploy `website/public` directly to Cloudflare Pages with no build step required):
  - `index.html` — Product landing page with preserved section anchors (`#features`, `#whats-new`, `#shortcuts`, `#platforms`, `#install`, `#tab-linux`, `#tab-desktop`, `#tab-source`), interactive ±5s court-side workflow illustration, and v0.7.0 OS download links.
  - `404.html` — Branded `noindex` not-found page.
  - `styles.css` — Self-contained stylesheet using locally served fonts and `DESIGN.md` tokens.
  - `app.js` — Progressive enhancement for the interactive ±5s replay illustration, WAI-ARIA install tabs, and command copy buttons. All links, anchors, and install commands work without JavaScript.
  - `favicon.svg` — Self-contained square vector master mark (`512x512`, no external refs, no embedded fonts/text). Serves as both the browser SVG favicon and the master source for generating native Tauri desktop app icons (`src-tauri/icons/*`).
  - `favicon.ico` — Multi-size (`16x16`, `32x32`, `48x48`) rasterized icon.
  - `apple-touch-icon.png` — `180x180` opaque touch icon.
  - `og-image.png` — `1200x630` Open Graph / social preview card.
  - `fonts/` — Locally hosted SIL Open Font License 1.1 `.woff2` subsets (`Barlow Condensed` 700/800/800i and `Plus Jakarta Sans` variable) plus `OFL.txt`.
  - `_headers` — Cloudflare Pages response headers (`Content-Security-Policy`, `Strict-Transport-Security`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy`, `Permissions-Policy`, `Cross-Origin-Opener-Policy`, and static cache rules).
  - `robots.txt` & `sitemap.xml` — Search indexing metadata for `https://buzzercut.me/`.
- `redirect/` — Standalone deployment unit for redirecting a previous Cloudflare Pages project to `https://buzzercut.me/`:
  - `_redirects` — Permanent redirect (`/* https://buzzercut.me/:splat 301`). Verify the status, destination, query and original bookmarks on the live host.
  - `_headers`, `index.html`, `404.html`, `styles.css`, `redirect.js` — `noindex, nofollow` fallback pages with zero legacy naming.

## Release Checklist (Updating Installer Links)

Before publishing a new desktop release (currently `v0.7.0`), confirm the six hosted GitHub Release filenames in `public/index.html` match the actual artifacts uploaded under `https://github.com/cortexuvula/buzzercut/releases/tag/vX.Y.Z`:

1. `BuzzerCut_0.7.0_universal.dmg` (macOS Universal)
2. `BuzzerCut_0.7.0_amd64.AppImage` (Linux AppImage)
3. `BuzzerCut_0.7.0_amd64.deb` (Debian / Ubuntu)
4. `BuzzerCut-0.7.0-1.x86_64.rpm` (Fedora / RHEL — note hyphenated RPM convention)
5. `BuzzerCut_0.7.0_x64-setup.exe` (Windows NSIS setup)
6. `BuzzerCut_0.7.0_x64_en-US.msi` (Windows MSI)

## Local Preview

Serve `website/public` over loopback HTTP to verify root-relative asset paths (`/styles.css`, `/app.js`, `/fonts/*`, `/favicon.svg`):

```sh
python3 -m http.server 8788 --bind 127.0.0.1 --directory website/public
```

## Deployment

Publish only `website/public` to the `buzzercut` Cloudflare Pages project. The production branch is `main`. The `www` hostname redirects to the apex; `/site.js` and `/icon.png` keep old asset links working. Verify the six installer downloads, the 404 page, HTTPS and query-string redirects on a real deployment. A local Python server does not apply Pages routes or security headers.

Deploy `website/redirect` separately to the previous Pages project only after the new domain and downloads work. Do not upload the repository root or the parent `website` directory. Retain the last working deployment for rollback.

The app and the site share the same mark: keep `icon-source/buzzercut.svg`, `static/logo.svg` and `website/public/favicon.svg` byte-identical. Regenerate the desktop icons and `website/public/icon.png` when updating the mark.
