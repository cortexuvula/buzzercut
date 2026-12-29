# BuzzerCut Website (`website/`)

Static product website, master brand mark, and legacy-domain redirect bundle for **BuzzerCut** (`https://buzzercut.me/`).

## Directory Layout

- `DESIGN.md` — Design-system contract, semantic color/type/spacing/shape tokens, component states, motion discipline, and accessibility rules. Update `DESIGN.md` before changing visual tokens or adding new UI primitives.
- `public/` — **Complete deployment unit** for `https://buzzercut.me/` (deploy `website/public` directly to Cloudflare Pages with no build step required):
  - `index.html` — Product landing page with preserved section anchors (`#features`, `#whats-new`, `#shortcuts`, `#platforms`, `#install`, `#tab-linux`, `#tab-desktop`, `#tab-source`), interactive ±5s court-side workflow illustration, and v0.7.0 OS download links.
  - `404.html` — Branded `noindex` not-found page.
  - `styles.css` — Self-contained stylesheet using locally served fonts and `DESIGN.md` tokens. Whenever the CSS changes, increment the `v` query parameter in `/styles.css?v=2` in both `public/index.html` and `public/404.html` to prevent browsers from reusing a stale cached layout.
  - `app.js` — Progressive enhancement for the interactive ±5s replay illustration, WAI-ARIA install tabs, and command copy buttons. All links, anchors, and install commands work without JavaScript.
  - `favicon.svg` — Self-contained square vector master mark (`512x512`, no external refs, no embedded fonts/text). Serves as both the browser SVG favicon and the master source for generating native Tauri desktop app icons (`src-tauri/icons/*`).
  - `favicon.ico` — Multi-size (`16x16`, `32x32`, `48x48`) rasterized icon.
  - `apple-touch-icon.png` — `180x180` opaque touch icon.
  - `og-image.png` — `1200x630` Open Graph / social preview card.
  - `fonts/` — Locally hosted SIL Open Font License 1.1 `.woff2` subsets (`Barlow Condensed` 700/800/800i and `Plus Jakarta Sans` variable) plus `OFL.txt`.
  - `_headers` — Cloudflare Pages response headers (`Content-Security-Policy`, `Strict-Transport-Security`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy`, `Permissions-Policy`, `Cross-Origin-Opener-Policy`, and static cache rules). See [Analytics and caching](#analytics-and-caching).
  - `robots.txt` & `sitemap.xml` — Search indexing metadata for `https://buzzercut.me/`.
- `redirect/` — Redirect bundle for `www.buzzercut.me` and the previous site:
  - `_redirects` — Permanent redirect (`/* https://buzzercut.me/:splat 301`). Verify the status, destination, query and original bookmarks on the live host.
  - `_headers`, `index.html`, `404.html`, `styles.css`, `redirect.js` — `noindex, nofollow` fallback pages with zero legacy naming.
  - Deployed on its own `www-redirect` branch of the `buzzercut` Cloudflare Pages project; see [Deployment](#deployment).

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

Use the directory and Pages branch for the intended hostname. Never upload the repository root or the parent `website` directory. Keep the last working deployment for rollback.

| Host | Pages project | Pages branch | Upload directory |
| --- | --- | --- | --- |
| `buzzercut.me` | `buzzercut` | `main` | `website/public` |
| `www.buzzercut.me` | `buzzercut` | `www-redirect` | `website/redirect` |
| Previous site | Previous project | `main` | `website/redirect` |

Publish the main site first. Verify HTTPS, the six installer links, the branded 404, `/icon.png`, and the permanent redirect from `/site.js` to `/app.js` (which returns 200). A local Python server does not apply Pages routes or headers.

Keep `www.buzzercut.me` attached to the project as a custom domain with a proxied CNAME to `www-redirect.buzzercut.pages.dev`. This [Pages branch alias](https://developers.cloudflare.com/pages/how-to/custom-branch-aliases/) serves the redirect bundle independently of the apex. Do not delete it or overwrite it during a normal site release. These are Pages deployment branches, not separate Git branches.

After the main site works, deploy the redirect bundle separately to each redirect target. Check that `/` and nested paths return 301 to the same path on `https://buzzercut.me/`, preserving query strings. Open bookmarked sections in a browser with and without JavaScript.

### Analytics and caching

Cloudflare previously added an analytics script to the homepage and 404 responses. Do not weaken the strict content security policy. `_headers` keeps the [documented opt-out](https://developers.cloudflare.com/web-analytics/faq/) `Cache-Control: public, no-transform` on `/*`. Pages [combines matching header rules](https://developers.cloudflare.com/pages/configuration/headers/), so narrower rules carry only the cache lifetime and revalidation or immutability directives:

- `/`, `/*.txt`, `/sitemap.xml`, `/404`, `/*.css`, `/*.js`, `/*.svg`, `/*.png`, and `/favicon.ico` add `max-age=0, must-revalidate`.
- `/fonts/*.woff2` keeps `max-age=31536000, immutable`.

These directives apply to successful responses. Pages overrides the cache policy on missing paths with `no-store`, so `no-transform` alone cannot protect the 404 page. Keep [Web Analytics explicitly disabled for this zone](https://developers.cloudflare.com/api/zones/rum/methods/edit/). Verify that the site’s ruleset is disabled, not just that the zone switch says `off`.

After changes propagate, compare the HTML from `/`, `/404`, and a genuinely missing URL with the local `index.html` and `404.html`. Check the status (200, 200, and 404 respectively) and confirm there is no injected script. Do not relax the CSP to allow analytics.

### Shared artwork

The app and the site share the same mark: keep `icon-source/buzzercut.svg`, `static/logo.svg` and `website/public/favicon.svg` byte-identical. Regenerate the desktop icons and `website/public/icon.png` when updating the mark.
