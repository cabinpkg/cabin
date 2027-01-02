## Website

[![SecurityHeaders.io](https://securityheadersiobadges.azurewebsites.net/create/badge?domain=https://cabinpkg.com)](https://securityheaders.io/?q=https://cabinpkg.com&hide=on&followRedirects=on)

A package registry website for Cabin, a package manager and build system for C/C++.

### Architecture

This site is a fully static Astro build. Package data comes from the hosted
registry's catalog, `https://registry.cabinpkg.com/catalog.json`
([`../docs/remote-registry.md`](../docs/remote-registry.md#the-catalog)):
`npm run build` and `npm run dev` first fetch it anonymously into `.catalog/`
(`npm run fetch:catalog`). A `200` renders every package it lists; the
registry's private-alpha `401` renders the unavailable state, with no package
pages and an empty `/packages.json`. Any other final response fails the build.
The site pre-renders package pages, generates `/packages.json` for client-side
search and records the rendered catalog in `/catalog-provenance.json`.

At the end of `npm run build`, a second anonymous fetch must match the first
in availability and, when available, the SHA-256 of the catalog bytes. A
mismatch fails the build. The catalog can change after this check, and
deployments can finish out of order.

`npm run build:fixtures`, the CI build, needs no network: it builds the site
once per catalog state from `fixtures/catalog.json` into `dist-fixtures/` and
verifies each, adding packages until they spill onto a second search page. It
never writes `dist/`.

### Development

Install the locked Node.js dependencies:

```bash
npm ci
```

Start the local Astro dev server:

```bash
npm run dev
```

`npm run dev` starts Astro, which serves the site at
[`localhost:4321`](http://localhost:4321) by default.

### Build and preview

```bash
npm run lint
npm run typecheck
npm run build
npm run preview
```

`npm run build` runs Astro type checking, writes the static site to `dist/`,
and verifies the output, inline scripts and docs links included. It needs
network access to the registry. A pull request's checks are the ones
[`AGENTS.md`](AGENTS.md) ("Verification") lists.

`npm run test:browser` runs `browser-tests/` in Chromium against the fixture
builds, so run `npm run build:fixtures` first. Playwright downloads its browser
once. wrangler serves the pages with the production headers, and the tests
answer the registry's API themselves. To test the other engines as well:

```bash
npx playwright install firefox webkit
npx playwright test
```

Biome is used for TypeScript, JavaScript, CSS, and config files. Astro component
files are excluded from Biome because this setup relies on Astro's own parser and
type checker for `.astro`; run `npm run typecheck` directly, or rely on `npm run build`,
which runs `astro check` before building.

### Deployment

The site is the `website` Worker serving `./dist` as static assets on
`cabinpkg.com` (`wrangler.jsonc`); no SSR adapter, API route, or server
function is involved. A merge to `main` that changes `website/` or `docs/`
deploys it through Cloudflare Workers Builds, and the registry's cron can
rebuild it through a deploy hook when its catalog changes
([`../api/README.md`](../api/README.md), "Deploys and migrations" and
"Secrets and provisioning"). To deploy by hand, for example while Workers
Builds is unavailable, build first and deploy with a Cloudflare login that
can edit the `website` Worker:

```bash
npm run build && npx wrangler deploy
```

### Demo GIF

The home page and repository README share the committed `public/demo.gif`
served at `https://cabinpkg.com/demo.gif`. Building the site needs no
recording tools.

`../demo.tape` builds and runs `examples/workspace-basic` with a released
Cabin, without registry access. The shell uses
[`CABIN_TERM_QUIET=1`](https://github.com/cabinpkg/cabin/blob/0.18.0/docs/environment-variables.md)
to suppress build status lines that include temporary paths.

Regenerate the GIF in one pull request. CI creates the image from the
pushed recording inputs, so the image goes in a later commit.

1. **Push the reviewed recording inputs.** Changes to the tape, `demo.zsh`,
   the example or `crates/xtask-demo` trigger the `demo` job in
   `.github/workflows/website.yml`. To record another release, set
   `CABIN_RELEASE` in that job, check the new tag's terminal settings and
   update the link above and the release named in `src/pages/index.astro`.
   The job verifies the Linux release archive with `gh attestation verify`,
   runs `cargo demo-check` without network access and records with
   `cargo demo-record`. Both checks require successful commands and
   expected output. Visual checks are manual.
2. **Review and commit the CI image.** Download `demo.gif` from the run
   for the reviewed source revision. Inspect every frame at the home page
   and README sizes for temporary paths, clipping, missing glyphs and
   unwanted scrolling. The final screen must show the program's output
   and its dependency tree together. Commit that artifact unchanged as
   `public/demo.gif` and check the updated pull request before merging.
   Repeat both steps if the recording inputs change.

### Account pages

`/dashboard`, `/dashboard/source`, `/dashboard/package`,
`/settings/profile`, and `/login/denied` are the registry account pages.
They are static pages like everything else: their own scripts, except
that of `/login/denied`, talk to the registry's session user API, which
the registry Worker mounts on this site's production origin under `/api/*`
(the GitHub OAuth flow included, at `/api/auth/*`;
`../api/wrangler.jsonc` declares the route). The website itself holds no
sessions and no secrets.

- The pages ship labeled as private alpha, and sign-in is restricted to
  an allowlist of maintainer accounts while the registry is in private
  alpha; every sign-in affordance says so.
- `npm run verify:static` follows the dashboard's [scope help](../docs/remote-registry.md#scopes)
  link for both signed-in and signed-out readers. It checks the generated
  section, its local links and the link to the ownership policy.
- Without the registry routes mounted (or with the registry down), the
  account pages render their signed-out/error states and the rest of the
  site is unaffected; `npm run verify:progressive` enforces at build time
  that no marketing page's HTML depends on `/api/`.
- During `npm run dev`, an Astro dev-server proxy forwards `/api/*`
  to the production origin, so the pages'
  relative fetches resolve and cookies set by proxied responses land on
  localhost. The proxy is dev-only and absent from the production build.
  Signed-in flows still cannot be exercised locally: the OAuth callback
  URL and the host-only session cookie are pinned to the production
  origin, so GitHub always returns the browser to production and no
  session can be minted for localhost. Local development sees the
  signed-out and error states against real API responses; end-to-end
  sign-in happens on production.
- The session API client lives in `src/lib/account.ts`; `npm test` runs
  its `node:test` suite directly on Node (the version in `.node-version`).
- `/dashboard/source` is the signed-in source viewer: it range-reads a
  published version's zip archive through the registry's session source
  route and parses the container client-side (`src/lib/sourceArchive.ts`,
  tested the same way), rendering file contents as escaped text only. It
  shares its frame and script with the public viewer of the package
  detail routes below.
- Signing out posts to the registry's `/api/v1/user/logout` (the session
  cookie is HttpOnly, so only the server's `Set-Cookie` can clear it),
  reached from the signed-in header menu.

### Static search

`/search` is a static page. In the browser it reads `q`, `page`, and `perPage`
from the URL, fetches `/packages.json`, and renders pagination links by updating
the query string. The browser calls no remote package API.

Results and header suggestions list packages whose name or latest version
matches first, using Fuse.js. Packages whose name, description and keywords
together contain every search term follow. The description and keywords are the
latest version's [catalog fields](../docs/manifest.md#catalog-fields).

Every package is also linked in the page itself: the first page of results, then
a "More packages" list. Readers without JavaScript browse that list, and it
stays in place while the index loads or when it fails to load, in which case
"Try again" or another search retries.

`/docs/search` and the header's suggestions on documentation pages search
`/docs-search.json` in the same order (`src/lib/docsSearch.ts`): the page with
that title or address, pages that have every search term, by how often for
their length and whether in the title, and then similar text, which catches
typos. Words such as "how" and "to" are not search terms.

### Package detail routes

Each package gets these statically generated routes:

- `/packages/<group>/<name>` renders the latest version. Follow the
  version number for a permalink, even for a single-version package.
- `/packages/<group>/<name>/<version>` renders that exact version.
  Both detail pages show the packaging revision separately from the
  version and link the same package ZIP the viewer reads. They show the
  description and keywords that version declares.
- `/packages/<group>/<name>/<version>/source` is that version's source
  viewer.

All are pre-rendered at build time from the same catalog. The two detail
pages share their markup through
`src/components/package/PackageDetailView.astro` and link the viewer.
Both link the repository, home page and documentation which that version
declares in its [catalog fields](../docs/manifest.md#catalog-fields).
Both show the exact dependency line for the displayed version. When the
Clipboard API is available, Copy takes just that line, ready to paste
under `[dependencies]` in `cabin.toml`.

The viewer page carries the URL of the version's published archive on the
registry's static archive host (`ARCHIVES_ORIGIN` in `src/lib/constants.ts`),
and `src/scripts/source.ts` requests byte ranges from there in the
visitor's browser without cookies or other credentials. The initial
request for the last 64 KiB can cover a small archive in full. The viewer
requires a matching `206 Partial Content` response and rejects a `200 OK`.
It is the site's only cross-origin fetch,
so that host is the one entry beside `'self'` in the `connect-src` of
`public/_headers`, and the host must allow the site's origin to send
`Range` and to read `Content-Range`.

### Documentation

The documentation at `cabinpkg.com/docs/` is generated from the repository-root
`docs/*.md` Markdown — the canonical source, kept at the repo root rather than
copied into this project. A `docs` content collection (`src/content.config.ts`)
loads them, `src/pages/docs/[...slug].astro` renders each page, and
`src/lib/docsNav.ts` holds the sidebar nav. `npm run build` runs
`npm run verify:docs-links`, which fails the build on a broken internal docs link.
