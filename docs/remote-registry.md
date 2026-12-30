# Remote Registry Protocol

> **The hosted registry is in private alpha.**  `registry.cabinpkg.com` - foundation ports
> included - is restricted to its maintainer and the repository automation that account backs;
> no other account can sign in to it or read from it yet, and anonymous requests are refused.
> Cabin itself, local builds, local file registries (`--index-path`), and other HTTP registries
> are unaffected.  The read routes below are the stable client protocol any registry may serve,
> publicly or behind [`auth-required`](#registry-configuration).  `cabin login` / `cabin logout`
> are stable too, but `cabin login` signs in only to the hosted registry or a loopback one
> ([Minting a session token](#minting-a-session-token)).  The experimental HTTP publish and yank
> commands (`cabin publish` against an HTTP index source, `cabin yank`) require
> `-Z remote-registry`, and the publish and yank routes require a token.  Those routes and the
> [admin API](#admin-api-scope-verify), a verifier interface `cabin` does not call, carry no
> compatibility promise: those routes, framings, and status codes may change or disappear between
> releases without a migration path.

> **Names are scoped.** Registry packages are always `<scope>/<name>` (e.g. `fmtlib/fmt`): every
> package route carries the `<scope>/<name>` pair, the artifact filename embeds the scope and the
> packaging revision (`<scope>-<name>-<version>-<revision>.zip`, so a downloaded archive stays
> self-identifying outside the
> directory tree), and publish/yank additionally require the token's user to be a member of the
> target scope ([Scopes](#scopes)).  Bare names exist only in
> local-only manifests and local file registries; `cabin publish` rejects them before any
> connection.

> **Published packages declare a license.** `cabin publish` rejects a manifest without
> [`[package] license`](manifest.md#license) before any connection, and the registry rejects an
> upload whose metadata lacks one.

> **`[package.upstream]` belongs to the `cabin-ports` scope.** Only a package of that scope may
> declare [`[package.upstream]`](manifest.md#packageupstream), which publishes it as the
> [recipe](artifacts.md#recipes) for the upstream archive it pins; without the table it is an
> ordinary source package, like any other.  `cabin publish` rejects the table from another scope
> before any connection, and the registry rejects it in an upload.

This is the authoritative contract for Cabin's remote registry protocol: what the `cabin` client
sends and expects, and so what a compatible registry server must implement.  Accounts, token
issuance, and storage are the server's own ([Registry Interface](registry-design.md)); a section
that describes only the hosted registry at `registry.cabinpkg.com` says so.

Client status today: the [`config.json` fields](#registry-configuration) below and client-side
token handling - `cabin login` / `cabin logout` plus
[token-optional reads](#client-side-token-handling) - are stable, and the hosted registry is the
[default index origin](#the-default-registry) when no explicit override applies.
[Publishing](#publishing-from-the-client) (`cabin publish` against an HTTP index source) and
[yanking](#yanking-from-the-client) (`cabin yank`) are implemented behind `-Z remote-registry`.

## The default registry

When a command needs an index and neither the CLI (`--index-path` / `--index-url`) nor the
config (`[registry]`, see [`config.md`](config.md#registry)) names one, Cabin uses its default
hosted-registry index origin, `https://registry.cabinpkg.com`.  If a project's own
`.cabin/config.toml` selects an index, the [project trust rules](config.md#registry) apply
even when it names that same URL.  `[source-replacement]` applies to the built-in default
as well as to configured URLs.  With the default, `--offline` and `--frozen` read
[what an earlier run saved of it](package-index.md#offline-and-frozen-runs).  Resolving a project uses it only
when the selected closure has versioned dependencies; a command that looks up packages by itself, such
as `cabin add`, `cabin info`, `cabin install` or `cabin search`, may ask it whatever the project
depends on.  With `cabin publish --dry-run` and no `--registry-dir`, the
[verification build](package-format.md#publish-verification) can also read dependencies
from the default registry.  Publishing and yanking require an explicit destination.
`cabin login` and `cabin logout` fall back to the hosted registry.  During the
private alpha, a project that needs the default registry fails with the
[private-alpha refusal](#error-envelope) unless the caller is admitted.

## Registry configuration

A remote registry serves the same registry-root layout as the sparse HTTP index documented in
[`package-index.md`](package-index.md).  Its `config.json` may carry three additional fields,
the two below and [`dl`](package-index.md#sparse-http-index), which names a separate host for
the archives:

```json
{
  "schema": 2,
  "kind": "file-registry",
  "packages": "packages",
  "archives": "archives",
  "auth-required": false,
  "api": "https://cabinpkg.com"
}
```

| Field | Type | Default | Description |
| --- | --- | --- | --- |
| `auth-required` | bool | `false` | When `true`, every request to this registry's index origin **except `config.json` itself** - package metadata and artifact downloads included - must carry `Authorization: Bearer <token>`.  Artifacts served from a `dl` on another origin are requested without it, and when the field is `false` or absent these requests carry no credential at all.  `config.json` stays publicly readable so `cabin login` can discover the `api` origin before any credential exists: sessions are the only credential, so a registry that authenticated its own configuration could never be logged in to.  The hosted registry serves `true` during its private alpha (see [Read routes](#read-routes)); the declaration informs clients, and the server enforces it. |
| `api` | string | absent | Absolute base URL of the registry's API origin - on the hosted registry the **website origin** `"https://cabinpkg.com"`, following crates.io's `"api": "https://crates.io"` discipline (see [One role per hostname](#one-role-per-hostname)).  Non-`http(s)` schemes and URLs with `userinfo` credentials are rejected, and `cabin publish`, `cabin login` and `cabin search` refuse plain `http` for a host other than loopback, as the sparse HTTP client does for the index URL.  The read routes never consult it.  A loopback index (which project config or `[source-replacement]` can select) may only declare a loopback `api`: `cabin login`, `cabin search`, the trusted-publishing exchange, `cabin publish` and `cabin yank` refuse any other before sending a credential, while reads of that index keep working.  When absent, `cabin publish` fails with an error naming the field: mutation requests are only ever sent to an explicitly declared API origin. |

Both index parsers (the local `--index-path` loader and the sparse HTTP client) recognize the
fields unconditionally: a vendored or mirrored copy of a hosted registry loads like any other
file registry, and the read routes never consult `api` - in `cabin`, only `cabin login`,
`cabin search` and the gated publish and yank commands use it to choose where to send a request.

A registry must not add fields of its own to `config.json`.  Cabin refuses the whole registry for one
that it does not know.

## One role per hostname

The hosted registry splits its hostnames by role, exactly crates.io's discipline
(`index.crates.io` serves the index, `static.crates.io` the downloads, and `crates.io` the web
UI plus the entire API, glued together by `config.json`'s `dl`/`api` fields):

| Hostname | Role |
| --- | --- |
| `registry.cabinpkg.com` | The machine read plane **only**: `config.json`, package metadata, the [catalog](#the-catalog), artifact downloads, and `/healthz`.  During the private alpha only `config.json` and the bodyless `/healthz` answer without an admitted credential.  The hosted registry keeps artifacts on the index host and declares no `dl`, so this one hostname covers what crates.io splits across `index.crates.io` and `static.crates.io`. |
| `cabinpkg.com` | The website, plus everything else the registry serves: the browser sign-in flow, the session-cookie user API, the Bearer mutation routes, [package search](#search), `GET /api/v1/stats`, aggregate download/package totals, and `GET /api/v1/stats/packages/<scope>/<name>`, one package's download total and its downloads on each UTC day from where counting started, at most the last 90 (service-local; not part of the client protocol; during the private alpha Bearer routes like the others).  `config.json`'s [`api`](#registry-configuration) field names this origin. |

On the index host, every path outside the read plane - the mutation routes included - answers
the same uniform `401` as a missing token, whatever credential comes along: the mutation
surface is indistinguishable from any unknown path there.

## Authentication

The authenticated surfaces - publish, yank, the admin API's listings, and any registry declaring
[`auth-required`](#registry-configuration) - authenticate with a bearer token:

```text
Authorization: Bearer cabin_ses_<base64url>
```

- Reads on the hosted registry need a token whose account the private alpha admits (see
  [Read routes](#read-routes)).  When the client holds one for the origin and the registry
  declares `auth-required`, it is [attached](#when-the-token-is-sent); a presented token that
  fails to validate answers
  the uniform `401` rather than being ignored, so a rotated or revoked credential fails loudly
  instead of silently reading as anonymous.
- During the private alpha the hosted registry admits only the GitHub accounts on its operator
  allowlist (today, the maintainer's), checked on **every** request against the account a
  token belongs to - not only when it is minted - so a credential issued to any other account
  is refused with the `403` [private-alpha refusal](#error-envelope).  Trusted-publishing and
  verifier tokens are backed by an admitted account and keep their own narrower scopes.
- Every token is short-lived and machine-minted; there are no standing API keys.
  [Login sessions](#login-sessions) mint `cabin_ses_<base64url>` tokens from a GitHub access
  token (the human flow), and [trusted publishing](#trusted-publishing) mints
  `cabin_tp_<base64url>` tokens from a workflow's OIDC JWT; both ride the same
  `Authorization: Bearer` header.
- Token scopes: `publish`, `yank`, and `verify`, the verifier's scope
  ([Admin API](#admin-api-scope-verify)).
- How to get a token is documented, not negotiated: [`cabin login`](#cabin-login-and-cabin-logout)
  discovers only the `api` origin (from `config.json`) before running GitHub's device flow, and
  the [login-URL challenge](#the-login-url-challenge) below points humans at this documentation.

### The login-URL challenge

Every unauthenticated (`401`) response from the Bearer plane carries a `WWW-Authenticate`
challenge naming where to read how to get a token, mirroring Cargo's `Cargo login_url`
challenge:

```text
WWW-Authenticate: Cabin login_url="https://cabinpkg.com/docs/remote-registry"
```

The grammar is the scheme token `Cabin` (ASCII case-insensitive, per RFC 7235) followed by a
quoted `login_url` parameter carrying an absolute `http(s)` URL.  The header is byte-identical
on every path and failure reason - a missing token on the mutation surface, an invalid token,
and an unknown path all answer the same challenge - so the Bearer plane's 401s stay
indistinguishable from one another.  On the index host the challenge answers every `401`: each
non-read-plane path, every read without a valid token (`config.json` excepted), and any read
whose presented token fails to validate.

## Client-side token handling

Token handling is part of the stable read path: when a credential is available for the index
origin of a registry that declares [`auth-required`](#registry-configuration), the sparse HTTP
client authenticates its reads with it, and `cabin login` / `cabin logout` manage the stored
credential.

### `cabin login` and `cabin logout`

`cabin login` resolves the registry from `--index-url` (or the `[registry] index-url` setting in
[`config.md`](config.md#registry), else the [default registry](#the-default-registry) - a local
`index-path` is rejected, since sessions only apply to HTTP registries), names the resolved
origin, and mints a [login session](#login-sessions) through GitHub's OAuth device flow:

```console
$ cabin login
logging in to `https://registry.cabinpkg.com`

To authorize this login, open https://github.com/login/device and enter the code:

    ABCD-1234

waiting for the login to be approved on github.com ...
       Login session for `https://registry.cabinpkg.com` saved (expires <RFC 3339>)
```

The client discovers the registry's [`api`](#registry-configuration) origin from `config.json`
(public even on an [`auth-required`](#registry-configuration) registry, so a first login needs
no credential), requests a device code from github.com - asking for the `user:email` scope alone, which the
registry uses for the account's [notification address](#notification-address) - and prints the verification URL and user code (to
stderr, so they show under `--quiet`).  On an interactive terminal it offers to open the page
in the browser - only after Enter, never unprompted - and piped runs just print the URL and
code.  It then polls GitHub at the server-set interval, honoring `slow_down`, until the login
is approved, denied, or the device code expires.  The GitHub access token the grant answers is
presented to the registry's [mint route](#minting-a-session-token) exactly once and then
dropped - never written to disk, never logged - and GitHub's refresh-token fields are discarded
the same way: an expired session is replaced by running `cabin login` again, not refreshed.
What is stored is the minted `cabin_ses_` token, its expiry, and the `api` origin it was minted
for.

`cabin login` signs in to a registry account that already exists and never creates one.  The
first sign-in on the registry's website creates the account.  For a GitHub account the hosted
registry admits, it accepts that sign-in only once the GitHub account is at least 90 days old -
a younger one is refused and told a UTC date from which it will be accepted - and a
`cabin login` before the account exists gets the uniform refusal described under
[minting](#minting-a-session-token).

The credential commands consult *user-level* config only: a checked-out project's
`.cabin/config.toml` (registry selection or `[source-replacement]`) must not be able to steer
where a minted credential is stored.  Login refuses a plain-`http` origin beyond loopback up
front, and refuses to run at all under [offline mode](vendoring-offline.md).  The confirmation
only ever names the origin and the expiry, never token bytes.

`cabin logout` best-effort [revokes](#revoking-a-session-token) the stored session against the
`api` origin it was minted for, then removes it from storage and reports whether one existed.
A failed revocation (the session already expired or was revoked, or the registry is
unreachable) is tolerated, and offline mode skips the revocation outright; local storage or
configuration failures can still fail the command.  When the platform keychain itself cannot be asked,
logout says so - a session stored there survives and would be used again once the keychain is
back, so the warning advises re-running `cabin logout` then.

### Credential storage

Sessions are stored in the platform keychain when one is available - the macOS Keychain,
the Windows Credential Manager, or the Linux secret service - under the `cabin-registry`
service, one entry per normalized index origin.  When no keychain is reachable (headless
Linux, typically), the session falls back to `credentials.toml` inside the user config home -
the same directory resolution as the user-level `config.toml` in
[`config.md`](config.md#file-locations): `$CABIN_CONFIG_HOME` verbatim when set, else the
platform user config home with the `cabin` suffix (Linux and macOS: `$XDG_CONFIG_HOME/cabin` /
`$HOME/.config/cabin`; Windows: `%APPDATA%\cabin`) - and `cabin login` says so with a one-line
notice.  Setting `$CABIN_CONFIG_HOME` bypasses the keychain entirely, which is what keeps
tests and sandboxed runs off the real one.

```toml
[registries."https://registry.cabinpkg.com"]
token = "cabin_ses_..."
expires-at = "<the mint's expiry, RFC 3339 UTC with milliseconds>"
api-url = "https://cabinpkg.com"
```

Keys are normalized index origins - scheme + host + port, no path, no trailing slash.  All
three fields are required and unknown fields are rejected; `api-url` is the
[`api`](#registry-configuration) URL the session was minted for: `cabin logout` revokes there
without re-reading `config.json`, and the token goes to
[no API on another origin](#when-the-token-is-sent).  A file this client cannot read - the pre-session
`token`-only shape included, whose long-lived keys no registry accepts any more - holds no
usable session: reads treat it as absent (with a warning naming the state) and the next
`cabin login` replaces it wholesale.  On Unix the file is created with mode `0600`, and
Cabin warns once per invocation when an existing file is group- or world-readable.  Writes are
atomic (sibling temp file + rename).  Credentials are deliberately **not** part of
`config.toml`: [`config.md`](config.md#what-config-does-not-do) rejects credential-shaped
tables so a secret can never ride along in a published archive.

Client-side, the stored `expires-at` is advisory: an expired session is withheld from requests
and surfaced with a message naming the expiry, and `cabin login` as the fix where it
[serves the registry](#minting-a-session-token), because the registry's own uniform `401` could
never name the cause.  The server remains authoritative - a session revoked early still answers
`401` with the token present.

### Environment override

When [`CABIN_REGISTRY_TOKEN`](environment-variables.md) is set and non-empty, its value wins over
a stored session for the origins it applies to: the [default registry](#the-default-registry)'s
origin, and a loopback origin (local testing) **that the user chose** - named by `--index-url`, or
configured in the user-level `config.toml` (the file `CABIN_CONFIG` points at counts as
user-level).  Any other registry always uses the stored session, and so does a loopback origin
that a workspace- or package-level `.cabin/config.toml` picked or that a `[source-replacement]`
hop rewrote the index onto.  The override carries no origin key of its own, so without that
restriction a checked-out project could aim the index at a listener it started itself and collect
the token; session storage is origin-keyed by construction and has no such hole.  Nor does the
override record an API: it goes to the `api` origin that the registry's `config.json` names.

`[source-replacement]` disqualifies the override for a loopback origin even when the user declared
the replacement in their own `config.toml`: a resolution records the hops it walked, not which
file declared each of them, so the safe answer is the only available one.  Run
`cabin login --index-url <mirror>` to store a session for the loopback replacement instead: that
is origin-keyed.

Whenever the variable is set, an origin is refused it, and no stored credential answers either,
Cabin says so before the registry's own "authentication required" error - a withheld credential is
otherwise indistinguishable from one that was never configured.

The override is useful for CI, where writing a credentials file is undesirable; it also works when
no user config home can be resolved at all.  Cabin removes the variable from the environment of
every child it spawns - `cabin run` / `cabin test` executables, the Ninja build backend (and the
compile / wrapper commands it runs), the toolchain detection probes, `clang-format`,
`run-clang-tidy`, and `pkg-config` - so spawned code cannot read the credential.

### Publishing from GitHub Actions

Inside a GitHub Actions run whose workflow (or job) grants `permissions: id-token: write`,
`cabin publish` needs no token at all against the default hosted registry: with no explicit
`CABIN_REGISTRY_TOKEN` set, the client fetches the run's own OIDC token from the runner and
performs the [trusted-publishing exchange](#trusted-publishing) automatically.  The
credential-source precedence is fixed: the explicit `CABIN_REGISTRY_TOKEN` override first, then
the GitHub Actions auto-exchange, then the stored [login session](#login-sessions) - so CI's
explicit or ambient credential always wins over an ambient personal session.  The override
keeps its documented
origin gate ([above](#environment-override)); the exchange is stricter, because the run's OIDC
token is itself a credential the hosted registry accepts from any presenter: it serves the
default hosted registry always, a loopback registry only when named by an explicit `--index-url`
(the test-harness path), and a loopback index's config.json may only declare a loopback `api` -
so an index or `api` origin steered by a checked-out project's config never sees the JWT.  Only `cabin publish` exchanges: the minted token carries exactly the
`publish` scope, so `cabin yank` keeps using the override or a stored session - an auto-exchange
there would trade a working yank credential for a token the route must refuse.

The uploads of one command invocation share one exchange - the minted token is multi-use within
its 30-minute lifetime, and GitHub's OIDC endpoint is rate-limited.  When the registry refuses
that token during a batch that has outlasted it, the client exchanges once more, revokes the old
token, and retries the refused upload with the new one.  One more exchange precedes
it only when a package of the invocation has dependencies, for the reads of the build that
[verifies](package-format.md#publish-verification) it: that token is revoked when the build
ends, so the length of the build spends none of the upload token's lifetime.  The publish flow
owns its token
for exactly its own duration and best-effort revokes it on the way out (success and failure
alike), so concurrent or repeated invocations in one process each mint and revoke their own
token, never sharing or replaying one.  Neither the OIDC token nor the minted registry token is
written to the workflow log or to disk.  When the command finishes - success or failure - the client
best-effort revokes the minted token; a failed revocation is ignored, since the token expires
server-side anyway.  A run under GitHub Actions *without* the OIDC endpoint (the workflow lacks
`id-token: write`) fails with an error naming that permission instead of a later, unexplained `401`.
Reads outside `cabin publish` never trigger the exchange: they carry a credential only under the
[usual rules](#when-the-token-is-sent), and a `cabin build` inside an unrelated workflow that
granted `id-token: write` for some other service must not mint publish-capable tokens as a side
effect.

Verification runs the build scripts of a package and its consumer tests, if any: code that can
read any credential of its job.  A workflow can verify with `cabin publish --dry-run --record
<path>` in a job that has no token and no `id-token: write`, and upload from a later job of the
same run with `cabin publish --verified <path>`, which runs none of that code
([verification records](package-format.md#verification-records)).

### When the token is sent

`config.json` is always requested without a credential: it is public by the protocol, and its
[`auth-required`](#registry-configuration) field decides whether the index's other requests carry
one.  A stored token is sent to at most two destinations: (a) the index origin it is stored
under, on package metadata and artifact requests, and only when that registry declares
`auth-required`, and (b) the [`api`](#registry-configuration) origin declared by that index's
`config.json`, where the mutation routes and [search](#search) live - and nowhere else: a public
registry's index serves its reads without it, and so does a `dl` host on another origin.  This mirrors
Cargo, whose tokens go to the api host named in `config.json`.  A stored session goes to no
other `api` origin than the one it was minted for: `cabin search`, `cabin publish` and `cabin yank`
fail if `config.json` names another, and a registry that moved its API to another origin needs a new
session.  The client follows no redirects: a `3xx` response fails the request.  Neither
destination ever sees the token over plain `http` except loopback hosts (`127.0.0.0/8`, `::1`,
`localhost`), which keeps local testing possible.
On the [trusted-publishing](#publishing-from-github-actions) leg the client has no token yet: it
discovers `api` from the same `config.json` read and presents the run's OIDC token to that
origin's exchange route to obtain one.
`cabin publish -v` and `cabin yank -v` name the `api` URL they send the mutation to
(`cabin: registry api = <api>`, on stderr).
Client-side error mapping: a `401` to a request sent without a credential advises
`cabin login --index-url <URL>` (the actionable path to a working read).  A package metadata read
or a search names the index's whole URL there, any other read the origin that refused, and none
gives the advice for a registry that `cabin login` [does not serve](#minting-a-session-token).  A
`401` to a request that carried a credential reports the token as rejected (revoked or expired),
and a `403` to such a request reports a possible missing scope.  The
`registry_private_alpha` [code](#error-envelope) on a tokenless `401` or any `403` from a
[read route](#read-routes), or on a `403` from the API, explains the account restriction.
If a registry supports anonymous search but refuses your account, retry without a
stored or environment token.  Cabin never silently retries without your credential.  On an
interactive terminal, `cabin publish` and `cabin yank` with no usable stored credential offer
to run the login flow inline before their API request - only for a registry the user
chose (`--index-url` or user-level config), never one steered by a checked-out project's
config, the same user-level-only rule `cabin login` itself enforces; non-interactive runs with
an *expired* session fail with the expiry as the cause, since the registry's uniform `401`
cannot name it.  The token never appears in logs, error messages,
or debug output, and neither does the OIDC token of the GitHub Actions flow.

## Client identification

Every HTTP request Cabin sends carries `User-Agent: cabin/<version>`, naming the running
Cabin's version.  A registry may use it to tell Cabin's downloads from other traffic in its
statistics.  It is not a credential: any client may send it.

## Read routes

The read routes are the same shapes as the sparse HTTP index in
[`package-index.md`](package-index.md), served from the index origin:

| Route | Purpose |
| --- | --- |
| `GET /config.json` | Registry configuration (this document's fields included). |
| `GET /packages/<scope>/<name>.json` | Per-package index document. |
| `GET /archives/<scope>/<name>/<scope>-<name>-<version>-<revision>.zip` | Source archive download, one route per [packaging revision](package-index.md#packaging-revisions).  The `<revision>` segment must be exactly 16 lowercase hex characters and the `<version>` segment must not carry SemVer build metadata; anything else is not a read route and answers the uniform `401` below before storage is consulted. |

An edge rule can block an archive before these checks.  A `403` on that path does not
establish whether a token was valid, or even present.

On a public registry all three serve unauthenticated `GET`s, and non-`GET` methods answer
`405`.  A request that *does* present a token gets it validated - an invalid one is the uniform
`401` with the [error envelope](#error-envelope) body
`{"errors":[{"detail":"authentication required"}]}` and the
[login-URL challenge](#the-login-url-challenge), never a silent downgrade to anonymous.  On a
registry declaring [`auth-required`](#registry-configuration), the package and artifact routes
instead return that same `401` whenever the request carries no valid token, identical whether
or not the requested package exists - only `config.json` stays public, the discovery
[`cabin login`](#cabin-login-and-cabin-logout) bootstraps from.  Either way the `401` bytes match every
[non-read-plane path](#one-role-per-hostname) of the index host, so the mutation surface stays
indistinguishable from unknown paths.

The hosted registry declares `auth-required` during its private alpha.  Its uniform `401` carries
the private-alpha envelope
`{"errors":[{"detail":"the hosted Cabin registry is in private alpha and restricted to its maintainer","code":"registry_private_alpha"}]}`,
and a valid token whose account the alpha does not admit gets that envelope with `403`.  Both are
decided before the method, any package data, edge-cached copy, or service state is consulted, so
the `405` answers admitted callers only; an anonymous `GET /config.json` and the bodyless
`/healthz` are the only answers without an admitted token.

On a registry with the [verification lifecycle](#verification-lifecycle), the composed
`/packages/<scope>/<name>.json` document contains **served** revisions only - verified ones whose
archive the registry has placed in its archive store.  Each version's `revision` pointer names its
current one and its `revisions` map lists every served revision of it, and the artifact route
serves them to ordinary tokens; a package with no served revisions is indistinguishable from an
unknown one.  A superseded revision carries its own `resolution` when it resolves differently
from the current one.  It stays downloadable unless the registry
[blocks the archive](package-index.md#sparse-http-index).  A block can prevent a download
even while the index still lists the revision.

The hosted registry serves `/packages/<scope>/<name>.json` - including the `404` for an unknown
package - and [`/catalog.json`](#the-catalog) from a per-location edge cache that keeps each answer
for 60 seconds and is never purged, so a verdict or a yank can take about a minute to reach every
reader.

### The catalog

`GET /catalog.json` on the hosted registry is the website's package catalog, not part of the client
protocol: no `cabin` command reads it.  It lists every package, in every scope, that has a served,
non-yanked version, and exactly those versions - what the package documents serve as resolvable -
each at its current revision:

```json
{"schema":1,"packages":[{"name":"<scope>/<name>","latest":"1.3.1","versions":[
  {"version":"1.3.1","revision":"<16 hex>","dependencies":{},"license":"Zlib",
   "upstream":{"url":"https://...","checksum":"sha256:<64 hex>"}}]}]}
```

Packages appear in bytewise name order, each one's versions in descending SemVer precedence.
`latest` is the greatest version without a pre-release tag, the one a `*` requirement selects, or
the greatest pre-release when a package has nothing else.  Each version carries its served
packaging `revision` and, when its stored index entry has them, that entry's `dependencies`, `build-dependencies`,
`dev-dependencies`, `features`, and `license` verbatim, plus the `url` and `checksum`
of its `upstream` block and its [catalog fields](manifest.md#catalog-fields); nothing else of the entry.  The route is admitted like the package documents: during the private alpha an
anonymous request gets the uniform private-alpha `401`.

The website's package pages show this route as an anonymous reader sees it, so during the
private alpha they list no packages, and they change only when the website is rebuilt.  The
hosted registry can rebuild the website itself when the route's answer changes, checking every 15
minutes.  While that is enabled and the rebuilds succeed, the pages trail the registry by about one
such interval plus a website build plus the route's 60-second edge cache; this is an estimate, not
a deadline.  `https://cabinpkg.com/catalog-provenance.json` records which catalog the deployed
pages show: its `state` (`available` or `unavailable`) and, when available, the SHA-256 of the
catalog bytes.

## Search

`cabin search <text>` lists the packages whose name or description contains a text, each as a line for
`[dependencies]`:

```
$ cabin search fmt --limit 2
"fmtlib/fmt" = "12.1.0"       # A modern formatting library
"acme/fmt-extra" = "0.3.0"
```

Several words are one text, joined by single spaces.  When more packages match than `--limit` lists, a
note on stderr says how many.  The command asks the registry that `--index-url` or the
[`[registry]`](config.md#registry) setting names, or else the [default one](#the-default-registry),
and needs the network.  With `--index-url`, the `[registry]` and `[source-replacement]` settings do not
apply.  A registry in a local directory has no search, and neither has one whose `config.json`
declares no `api`.

The route is `GET <api>/api/v1/packages?q=<text>&limit=<n>`, on the
[`api`](#registry-configuration) origin:

```json
{"schema":1,"total":2,"packages":[
  {"name":"fmtlib/fmt","version":"12.1.0","description":"A modern formatting library"},
  {"name":"acme/fmt-extra","version":"0.3.0"}]}
```

- `q` is 1 to 64 characters, not counting surrounding whitespace.  A package matches when its name
  or its description contains the text; ASCII letters match in either case.
- `limit`, from 1 to 100 and 10 by default, bounds `packages`.  `total` counts every match; there is
  no way to ask for the ones left out.
- Packages whose name is the text come first, with or without the scope, then those whose name
  starts with it, then the others, each group by name.
- `version` is the package's `latest` in the [catalog](#the-catalog), and `description` is that
  version's, absent when it has none.

The answer is for people to read; the [package document](#read-routes) says what can be resolved.
Search covers the packages of a stored copy of the catalog, never one that was not served.  The
hosted registry renews that copy every 15 minutes and may answer from the one before for another
minute, so a new or yanked version usually shows within about 16 minutes.  That is an estimate, not
a deadline: when the copy cannot be renewed or read, search goes on answering from the last good one
it has.

Search is admitted like the package documents, with the `api` origin's uniform `401` for a request
without a valid token.  It answers `400` for an invalid `q` or `limit`, and a registry without search
answers `404`.  When it holds no copy of the catalog, it refuses as archive downloads do: `429` with
`read_rate_limited`, `503` with `registry_over_budget`.  While the registry's operator has paused
reads, it answers that `503` with or without a copy.  When there is no good catalog at all, as
before the registry's first package, it answers `503` without a code, never an empty `packages`: a
`200` with `total` 0 means that nothing matched.

## Publish

```text
PUT /api/v1/packages/<scope>/<name>/<version>[?new-revision=true | ?skip-existing=true]
```

Requires a token with the `publish` scope.  The route lives on the API origin - the
[`api`](#registry-configuration) base URL (the website origin, on the hosted registry) the
registry's `config.json` must declare for mutations.
The request body is a length-prefixed frame (crates.io-style):

```text
[u32 LE metadata_len][canonical per-version metadata JSON]
[u32 LE archive_len][zip bytes]
```

The metadata JSON is exactly the canonical document `cabin package` emits - one
[packaging revision](package-index.md#packaging-revisions) of a version, carrying that revision's
checksum and revision-qualified source path.

A `new-revision` query parameter accepts only the value `true` (any other value is a `400`, so a
typo can never silently drop the opt-in); other query parameters are ignored.  It is the opt-in
described under **Revisions** below.  A `skip-existing` query parameter likewise accepts only
`true`, and not beside `new-revision`; it is the mode described under **First publication only**.

Cabin names each upload with a `Cabin-Upload-Id` request header: 32 lower-case hex digits,
random for each package it publishes and the same on every attempt of that upload, so a registry
can count a retried upload once.  The header is not a credential.  The hosted registry requires
it (`400` when it is missing or malformed) and binds each id to the upload it first named: an id
that already names a different upload cannot start another one (`409`), and neither can the id of
an upload that was rejected or has expired, for as long as the registry remembers it - publish
again as a new upload.

`cabin publish` refuses a metadata document over the size and dependency-count limits below
before it builds or uploads anything, with `--dry-run` and `--registry-dir` too.

Server-side behavior is part of the contract:

- **Validation.**  The server validates the framing (the whole body is capped at the publisher's per-archive
  size limit plus the metadata frame and length fields, a longer one being the `413` below whatever
  it holds, and the metadata frame at 256 KiB, both refused before anything is hashed or parsed), refuses metadata that nests arrays
  and objects more than 16 levels deep, parses the metadata under the index schema
  (an unknown top-level key is refused, the `system-dependencies` an older Cabin wrote among them,
  and so are `schema` values other than `1` - a document the
  [verifier](#the-verifiers-checks) cannot judge must never enter the pending queue; the document and its `source`,
  `upstream`, and copy-step blocks must be JSON objects, and each dependency table holds at most 256 entries), requires
  the URL's `<scope>/<name>` / `<version>` segments to match the metadata (the metadata's `name` field carries the full `<scope>/<name>` string), requires every key of the
  metadata's `dependencies`, `dev-dependencies`, and `build-dependencies` maps to be a canonical `<scope>/<name>`
  name, neither part a Windows device name, requires the `source` type to be `"archive"` or `"recipe"`
  and holds that a package is a [recipe](artifacts.md#recipes) exactly when it declares `upstream`,
  and that only a package of the `cabin-ports` scope is one, requires a declared `build-script` to be `"build.c"` or `"build.cpp"`, requires a declared `upstream` provenance block to pass a lexical mirror of the
  manifest's provenance rules (credential-free HTTPS URL, `sha256:`-prefixed 64-hex `checksum`,
  `"tar.gz"` / `"zip"` format, single-component `strip-prefix`, non-escaping copy paths, copy
  `fill` tables within their key and value bounds and in key order, non-escaping `patches`
  entries distinct from copy paths and the root manifest, and at most 16 non-escaping
  `empty-files` entries distinct from each other, copy paths, patches, and the root manifest - the server never
  fetches the URL), requires a declared `links` map to pass a lexical mirror of the manifest's rules (valid
  target-name keys, identities of ASCII letters, digits, `.`, `_`, `+`, and `-`, each identity
  claimed at most once), requires a non-blank `license` that is a JSON string (the
  [verifier](#the-verifiers-checks)'s consistency check holds the value to the archived manifest's
  SPDX-validated field), and verifies the archive
  bytes against the metadata's `sha256:<hex>` checksum.  Failures are `400`.
  Two name-level rules join the same `400` family: a reserved package name
  (`package name is reserved` - the DOS device stems plus a short project vocabulary, matched
  exactly), and, for a
  publish that would create a new package, a name that collides with an existing same-scope
  package under `-`/`_` folding (`package name conflicts with an existing package in this scope
  (differs only in '-' vs '_')`).
  A name that only resembles a project name, such as `c0re`, is accepted: a package is always
  named under its scope.
  A version must be a plain upstream version: a `<version>` segment carrying SemVer build metadata
  is a `400` (`package version must not carry build metadata; packaging corrections are published
  as revisions of the same version`).
  A publish whose archive file name, `<scope>-<name>-<version>-<revision>.zip`, exceeds 247 bytes
  is a `400` (`package name and version are too long`): a path component holds 255 bytes on the
  common filesystems, and `cabin vendor` stages a copy under that name with eight bytes added.
- **Package metadata limit.**  The metadata documents of all of one package's pending and verified
  revisions hold at most 2 MiB (2,097,152 bytes, as uploaded) together, for every quota class.  A
  publish that would pass the limit is a `403` coded `quota_package_metadata`, and nothing
  is stored and no allowance is charged.  A revival's metadata takes the place of the revision's
  previous one.  A retry of an upload already recorded stores no metadata and is not refused.
  Yanking does not clear the refusal: a yanked revision keeps counting.  A rejected revision stops
  counting, except that an upload whose archive never arrived counts until thirty days after the
  registry released it.
- **Upload allowances.**  A publish that would store a new archive is admitted only while the
  publisher's daily upload allowance, the registry's shared daily capacity, and the number of the
  publisher's uploads awaiting verification all have room; otherwise it is a `429` coded
  `daily_upload_limit_exceeded` or `pending_limit_exceeded` ([error envelope](#error-envelope)),
  and nothing is stored and no allowance is charged.  An admitted upload stays charged to its UTC
  day whatever becomes of it - verified, rejected, or expired - and the daily allowances reopen at
  00:00 UTC.  A retry of the same upload under the same `Cabin-Upload-Id` is not charged again:
  while the first attempt's archive is not stored yet, the retry completes that upload.  The
  registry releases an upload whose archive never arrived within about half an hour; the same id
  and publisher may still take it up again within fourteen days of the first attempt.
- **Idempotency.**  Re-publishing byte-identical metadata and archive succeeds with `200` and body
  `{"ok":true,"no_op":true,"revision":"<16 hex>","verification":"<status>"}`, reporting the recorded
  revision and its current [verification status](#verification-lifecycle).  The stored metadata is
  preserved, not rewritten.
- **Revisions.**  Different bytes for a version that already has a live (pending or verified)
  revision require the `?new-revision=true` opt-in.  Without it the request is a `409` explaining
  the mechanism: *the version is already published with different bytes; published revisions are
  immutable - pass `--new-revision` to publish the changed bytes as a new packaging revision
  of this version, or bump the version.*  With it, a new revision is created in `pending`.  Two
  different archives whose digests share the same 16-hex prefix are a loud `409` (`a packaging
  revision with this id already exists with different bytes`), never a silent overwrite.
- **First publication only.**  Under `?skip-existing=true` a version the registry holds - any
  revision in any verification state, but a released reservation, whose archive never arrived -
  gains nothing: its own bytes are the usual no-op, converge, or resume of the same upload, and
  anything else - a revival, different bytes beside a live revision, or new bytes beside a
  rejected one - is a `409` with code `version_exists`, whose detail names no verification state.
  A version holding only released reservations is published as usual.  The admission re-checks it
  in its one transaction, so of two first publications racing for a version only one is admitted.
  Every other conflict keeps its own `409` without that code.
- **Per-revision resolution metadata.**  A revision may change what resolution consumes:
  `dependencies`, `build-dependencies`, `build-script`, `features`, `standards`, and `links`.  Each revision keeps its own stored
  document, and the package document gives a superseded revision whose fields differ from the
  current revision's its own `resolution`, which makes the document `"schema": 2`
  ([packaging revisions](package-index.md#packaging-revisions)).  A lockfile pinning that revision
  keeps resolving what its archive declares; a client that predates schema 2 refuses the document
  rather than misread it.
- **Recovery.**  A version whose revisions are all **rejected** never became part of the registry,
  so fresh bytes are accepted without the opt-in.  Byte-identical bytes revive the rejected revision
  in place - new metadata, timestamp, and publisher - back to `pending` with a `201`.  A revival
  is a new upload: it carries a `Cabin-Upload-Id` of its own and is charged like one.  The new
  timestamp must be later than the stored one, since the timestamp names the generation a verdict
  binds: a revival whose clock sample is not (a server clock behind the one that stamped the row,
  or a slow revival overtaken by another revival of the same row that was rejected in the
  meantime) is the same `409` a racing revival gets, and a retry succeeds once its sample is later.
- A publish that creates or revives a revision succeeds with `201` and body
  `{"ok":true,"name":...,"version":...,"checksum":...,"revision":"<16 hex>","verification":"pending"}`:
  the revision is accepted but becomes resolvable only once verified.  Clients read the
  `verification` and `revision` fields tolerantly - a registry without the lifecycle simply omits
  them.

### Publishing from the client

`cabin publish` targets a remote registry when the effective index source is an HTTP URL
(`--index-url`, or the `[registry] index-url` setting in [`config.md`](config.md#registry)) and no
`--registry-dir` is given.  Without `-Z remote-registry`, the `--index-url` flag (even combined
with `--dry-run`) and publishing against a config-supplied HTTP index both fail with the standard
experimental-feature error.  The flow is log in once, publish, then resolve like any consumer:

```console
$ cabin login --index-url https://registry.cabinpkg.com
logging in to `https://registry.cabinpkg.com`

To authorize this login, open https://github.com/login/device and enter the code:

    ABCD-1234

waiting for the login to be approved on github.com ...
       Login session for `https://registry.cabinpkg.com` saved (expires <RFC 3339>)
$ cabin -Z remote-registry publish --manifest-path fmt/cabin.toml \
    --index-url https://registry.cabinpkg.com
Published fmtlib/fmt 10.2.1 to https://registry.cabinpkg.com
  checksum: sha256:...
  revision: 9a93b2b7dfdac77c
$ cabin resolve --manifest-path app/cabin.toml
```

Client-side behavior:

- The staging pipeline is the *same* one `cabin package` and the local
  `cabin publish --registry-dir` run - same validation, same
  [publish checks](language-standards.md#publish-checks), same deterministic archive and canonical
  per-version metadata document ([`package-format.md`](package-format.md)).  The uploaded bytes are byte-identical to what `cabin package` writes into
  `dist/` for the same source tree.
- Before the first upload, every package of the invocation is built from its staged archive, its
  registry dependencies read from this registry
  ([publish verification](package-format.md#publish-verification)).  Those reads carry the
  credential the reads of any build carry; a
  [trusted-publishing run](#publishing-from-github-actions), which stores none, exchanges a token
  for them.
- A package verified by [consumer tests](package-format.md#consumer-tests), as every
  [port](foundation-ports.md) is, is uploaded only with `--verified`, from a
  [verification record](package-format.md#verification-records): the tests run code that could read
  the credential the upload carries.  `--verified` replaces the build above for any package.
- `config.json` (which supplies the [`api`](#registry-configuration) origin) and the lint baseline
  ride the read path, the baseline with the publisher's token attached when the registry declares
  `auth-required`; the upload carries the same bearer token to the API origin,
  under the same https-or-loopback cleartext rule.
- On `201` the client reports the published name, version, checksum, and revision.  On `200` it
  reports that byte-identical bytes were already published and exits successfully - the same
  "re-running with identical input succeeds" semantics as the local flows.  On `409` it explains
  that the version exists with different bytes, that published revisions are immutable, and that
  the remedies are `--new-revision` or a version bump.
- `cabin publish --skip-existing` sends `?skip-existing=true`, reports each `version_exists`
  member as skipped (under `--format json`, a line with `"published": false`, `"skipped": true`,
  and the member's `name`, `version`, and `registry`), and goes on: rerunning a batch
  after an interruption or a lost response uploads only what the registry does not hold, and never
  revives a rejected version it holds or adds a packaging revision.  It is for remote registries only.
- `cabin publish --new-revision` sends the `?new-revision=true` opt-in.  The same flag drives the
  local `--registry-dir` flow, so the rule is identical whichever registry is targeted: changed
  bytes for a published version are a deliberate act, never an accident of a forgotten version bump.
- Repeating `--manifest-path`, or listing the paths in a `--manifest-path-file`, publishes a
  **batch** in one invocation: every package stages,
  validates, and lint-checks before the first upload - a failure in any of that publishes
  nothing - and the uploads then run in exactly the order the flags were given, each package's
  report emitted as its receipt arrives.  An *upload* failure mid-batch stops the run there,
  naming the failing package; the members before it are already live (the registry has no
  cross-package transaction), and their reports were already printed.  One credential serves the
  whole batch, which is what lets a [trusted-publishing](#publishing-from-github-actions) run
  exchange one OIDC token however many packages it publishes, and another only when the batch
  outlasts that token.  What makes that
  consolidation safe: each package's registry resolves through its **own** effective config (inside
  a workspace, the root's; any `[source-replacement]` hop included), and unless every member
  resolves the same remote index URL - byte-for-byte; spelling variants of one origin do not agree - the batch refuses
  before staging, credentials, or any connection, naming the first two members that disagree.  A
  batch mixing a remote member with one that resolves no remote index (a local or absent registry
  source) is refused the same way, and the consolidated registry counts as
  [user-chosen](#environment-override) only when it would for every member alone.  An explicit
  `--index-url` remains a whole-batch override: member configs are never consulted.  In a
  multi-package batch a
  registry `429` between uploads is waited out (the advertised `Retry-After`, capped, a few
  attempts) rather than failing the batch - a serial batch can outrun the user's publish bucket,
  and every attempt charges it; a single-package publish keeps its fail-fast `429` unless
  `--retry-rate-limits` opts it into the same pacing (automation whose reruns hit the same
  drained bucket).  Only a rate limit is waited out: a `429` whose code names a spent upload
  allowance (`daily_upload_limit_exceeded`, `pending_limit_exceeded`) fails at once.  Later batch members see the versions published earlier in the same
  invocation as part of their lint baseline, exactly as sequential publishes would.  With
  `--format json` each package's report is one compact JSON object on its own line (JSON
  Lines), in publish order - the per-receipt streaming that keeps a mid-batch failure from
  swallowing earlier reports rules out one enclosing document.  Repeated
  paths are incompatible with `--package`, which answers the different question
  "which member of this workspace".
- When the response's optional `"verification"` field says `"pending"`, the report adds that the
  version was accepted and becomes resolvable after verification (typically within a few
  minutes).  The field is read tolerantly: a registry that omits it changes nothing.
- Under [offline mode](environment-variables.md) (`CABIN_NET_OFFLINE`), a remote publish fails
  before any request - credential exchange and login included; `--dry-run` and `--registry-dir`
  still work where the build that verifies the package can read its registry dependencies
  offline.
- `--dry-run` writes to no registry: it stages into `--output-dir` (default `dist/`), and the
  only connections it opens are the reads of the build that verifies a package with registry
  dependencies, and the downloads of the upstream archives that ports pin; those of the
  invocation's ports are made before any build with
  [`--fetch-first`](package-format.md#publish-verification).  Without `--registry-dir`, a dry run
  skips the [patch-release check](language-standards.md#publish-checks).  With it, a batch lints
  each member against the
  registry as it stands - to the lints, members of one invocation are invisible to each other
  (a dry run writes nothing), so the in-batch lint baseline above and an in-batch bytes conflict
  surface only on the real publish; the verifying build does see them.  A staging batch shares its one `--output-dir`: distinct names can
  flatten to the same artifact stem (`a-b/c` and `a/b-c`), and such a same-version collision
  fails closed on the second member - nothing is clobbered - so stem-colliding packages need
  separate invocations with separate output directories.

## Verification lifecycle

Verification is **per packaging revision**, not per version:

```text
publish (201) --> pending --verdict: verified--> verified --archive placed--> served
                    ^  |                                       (resolvable, immutable)
                    |  +--verdict: rejected--> rejected (storage quota refunded)
                    |                              |
                    +--republish, identical bytes--+
                                   (201)
```

- **pending** - accepted and stored, but not part of the registry yet: excluded from composed
  `/packages/<scope>/<name>.json` documents and not downloadable with ordinary tokens.  The
  registry's verifier inspects pending revisions and renders a verdict, through the
  [admin API](#admin-api-scope-verify) when it runs outside the server.  One still pending fourteen
  days after its archive was stored is rejected.
- **verified** - passed verification.  The registry then places the archive in its archive
  store - within the verdict's own request, or on a later scheduled pass when that did not
  finish - and from that moment the revision is **served**: part of the registry, composed,
  resolvable, and covered by the immutability guarantee, which applies to served revisions
  **only**.  A [download block](package-index.md#sparse-http-index) does not change the
  revision's state.  Served is not a state of its own on the wire - listings report the
  revision as `verified` throughout - and until it is served a verified revision is as
  invisible as a pending one.  One whose uploaded archive can no longer be read back intact is
  rejected instead.
- **rejected** - the revision never became part of the registry: the publisher's storage quota
  is refunded (the day's upload allowance is not).  The registry keeps a record of the upload - its
  name, version, revision, checksum, size, publisher, and times, and the reason of the rejection -
  but drops its metadata document.  Republishing the identical bytes revives that
  revision to `pending` for a fresh verdict, and the new upload's record replaces the old one,
  publisher, times, and reason included; different bytes create a new revision, needing the
  opt-in only while some other revision of the version is still live.

A version's **current** revision - the one the composed document's `revision` field names - is the
served revision with the newest `published_at`, breaking ties on the greater revision id.  Its
`revisions` map carries every served revision of the version, so superseded ones stay resolvable
by pin.  Pending and rejected revisions, and verified ones not served yet, appear in neither: a
respin under review never disturbs what consumers are being served, and it becomes current only
when it is served itself.

**Fail-safe direction.**  If the verifier never runs, nothing new ever becomes resolvable.
Broken verification infrastructure can only keep content unexposed; it must never expose
unverified content.

The verifier may also **abstain** - render no verdict at all, because an advisory name check
wants an operator's review first (see [name advisories](#the-verifiers-checks)).  Abstain is
not a wire state: the version simply stays `pending`, and clients see exactly what they would
see while awaiting any verdict.

### Admin API (scope `verify`)

These routes are an experimental interface for a verifier that runs as a separate client of the
registry, as the hosted registry's does; `cabin` does not call them.  A registry that verifies
revisions internally serves the CLI without them, and one with a separate verifier serves the
operations that verifier calls.

The two admin listings below and pending-artifact downloads take a token with the `verify` scope.
The listings authenticate it like publish and yank, with `Authorization: Bearer` on the API
origin, and the [artifact route](#read-routes) on the index origin serves a pending revision only
to such a token (ordinary tokens cannot download one; rejected revisions are downloadable by no
one).  The verdict route authenticates its verifier separately, by a means the registry chooses;
the hosted registry accepts a verdict only from its own verification workflow, and any other
credential gets its uniform `401`.

```text
GET /api/v1/admin/versions?status=pending
```

Lists **revisions** by status (`pending`, `verified`, or `rejected`; anything else is `400`) as a
single JSON object, `{"versions":[...]}`.  Each entry carries `name`, `version`, `revision`,
`checksum` (the canonical `sha256:<64 lowercase hex>` value, exactly as stored), the
publisher's registry-native user id as `published_by`,
`published_at`, and the stored canonical metadata document as `metadata` (`null` for a stored
document that is not a JSON object the listing can carry; `{}` for a rejected revision, whose
document is dropped at once, or thirty days after the release of an upload whose archive never
arrived).  Deterministic:
ordered by name, then version, then revision.  A `pending` listing leaves out an upload whose
archive is not stored yet.

```text
GET /api/v1/admin/packages
```

The package corpus for the verifier's [name advisories](#the-verifiers-checks):
`{"packages":[{"scope":...,"name":...,"vetted":<bool>}]}`, every package ordered by scope
then name, `vetted` reporting whether any of its revisions is verified - the advisories skip a
name that was accepted once.  Deliberately not "has any verdict": a rejection never vets a
name, so rejecting an abstained squat cannot exempt that same name's next version.

```text
PATCH /api/v1/admin/versions/<scope>/<name>/<version>
{ "verdict": "verified" | "rejected", "reason": "...", "checksum": "...", "published_at": "..." }
```

Renders a verdict on a pending revision; `reason` is required for rejections and recorded on the
revision.  The route names a version, so **`checksum` and `published_at` are required for both
verdicts** (`400` without them): `checksum` - the canonical `sha256:<64 lowercase hex>` value
echoed from the listing; any other spelling is `400` - selects which revision of that version the
verdict applies to, and `published_at` - which changes whenever a revision is revived - binds it to
exactly the row generation the listing reported.  A rejected revision can be revived at any
moment under the same checksum, so a stale verdict of either direction must never land on a
generation it never judged.  A binding that does not match the stored row
conflicts (`409`), and the same guard is enforced transactionally: a verdict racing a conflicting
verdict or a revival answers `409` rather than applying.
`verified` stamps `verified_at` and starts the archive's placement, after which the revision is
resolvable; `rejected` refunds the publisher's storage quota.  The response reports the state the
verdict left the revision in and whether the request changed it, mirroring yank:
`{"ok":true,"name":...,"version":...,"revision":"...","verification":"...","changed":<bool>}`.

Verdicts are idempotent for the same value: repeating the verdict a revision already carries -
`verified` on a verified revision, `rejected` on a rejected one - with a matching binding is a
`200` no-op, so a verifier retrying after a lost response converges - unless the registry has
rejected the revision since because its archive could not be placed, when the retry conflicts.
Conflicts are `409`: a
rejecting verdict on a verified revision hits the immutability wall, and a verifying verdict on
a rejected revision is refused - republishing is the recovery path.  A late duplicate verdict
still cannot race a revival: the revival changes `published_at`, so the stale binding answers
`409` before the transition is consulted.  An unknown `(name, version, revision)` triple is an
authenticated `404`.

### The verifier's checks

The hosted registry's verifier inspects each pending archive
against the canonical metadata the listing reported - parsing the zip container by hand,
metering every entry's decompressed output against one archive-global budget, extracting
nothing to disk before these checks have accepted it (and then only a recipe, in check 4), and
assuming the archive is hostile.  The archive must conform to the
[strict zip archive profile](archive-format.md), which specifies each container rule and its
reason code.  The checks, in order (checks 1 and 2 run as one pass over the container, so either
can report first):

1. **Size discipline**: decompression is metered against the profile's
   [size limits](archive-format.md#size-limits) - first the entries' declared sizes, then the
   bytes actually inflated - along with the entry count and name length, and crossing any limit
   aborts the inspection: a decompression bomb is rejected once its output crosses the budget.
2. **Structure**: the container must satisfy every rule of the profile except the producer's
   [Determinism](archive-format.md#determinism) pins: the fixed-offset
   end-of-central-directory record and contiguous layout, no banned zip feature, local headers
   that agree with the central directory, entries that decompress to exactly their declared sizes
   and CRC-32s, regular files only, safe and portable entry names with no duplicates and no
   case or normalization collisions, and `cabin.toml` at the archive root.
3. **Consistency**: the embedded manifest is parsed with Cabin's real manifest parser, must
   pass the same publishability rules `cabin package` enforces (no `[patch]` table, no path
   dependencies, no escaping source paths, no standard contradictions), must have every
   target source it declares present in the archive (a package missing a declared source would
   extract but fail to build; a recipe's sources are held to this in check 4), and must reproduce the
   entire stored canonical metadata document through the same derivation publish used - name,
   version, the four dependency tables, language-standard fields and the per-target standards
   table, the per-target links claims, features, profiles, toolchain, build settings, the declared
   license, the upstream provenance block, the build script the archive holds in its root, and the
   source block, whose type is `recipe` exactly when the manifest declares `[package.upstream]` -
   and the archive
   bytes must hash to the recorded checksum (defense in depth; the server already checked at
   publish).
4. **Upstream**, when the manifest declares a `[package.upstream]` block
   ([`manifest.md`](manifest.md#packageupstream)), which makes the archive a
   [recipe](artifacts.md#recipes).  The verifier downloads the pinned upstream archive without
   sending any registry credential to the publisher-controlled URL, requires the bytes to hash
   to the pinned SHA-256, requires the recipe to hold nothing but its manifest, the patches the
   manifest declares and a root build script, and then rebuilds the package's source tree in a
   scratch directory with the code a user's Cabin runs: the hardened extraction of the upstream
   archive (bomb caps, lexical path safety, `strip-prefix` matching, symlinks skipped), the
   declared copy steps in order (filling the templates of those with a `fill` table), the
   declared `empty-files`, the declared `patches` in order - byte-exact unified diffs, held to a
   strict diff-only grammar (free text around the diff would let one file be both a valid patch
   and valid source code) - then the recipe's own files, and last the cut to the files
   `cabin package`'s include / exclude policy keeps (with the manifest's `[package] include`),
   among which every source a target declares has to be.  Verification so needs exactly two
   inputs: the pinned upstream archive and the recipe.  When the
   upstream download fails - including a pinned archive over
   the 256 MiB download cap, which is part of the provenance contract
   ([`manifest.md`](manifest.md#packageupstream)), or when a pass runs out of time for upstream
   downloads - the verifier still runs the structure and consistency passes (which can reject on
   their own); a revision whose provenance could then not be checked stays pending for a later
   pass, because a transport failure must not terminally reject a package (the fourteen-day limit
   of the [verification lifecycle](#verification-lifecycle) still applies).  Deterministic disagreements - a digest
   mismatch, an uninterpretable archive, an inapplicable copy step, an empty file the tree already
   holds, a malformed or inapplicable patch, a file in the recipe that is not its own, a declared
   source the tree lacks - are rejections with the stable codes below.  A root `build.c` or
   `build.cpp` in the upstream tree, shipped by the archive or put there by a copy step, an
   `empty-files` entry, or a patch, is one too: a
   [build script](build-scripts.md#publishing-a-package-with-a-build-script) is a file of the
   recipe.

A rejection records machine-readable reason codes in the revision's `verification_reason`:

| Code | Check |
| --- | --- |
| `archive_invalid`, `unsupported_zip_feature`, `header_mismatch`, `decompressed_too_large`, `too_many_entries`, `path_too_long`, `forbidden_entry_type`, `absolute_path`, `path_traversal`, `invalid_path`, `duplicate_path`, `case_conflict`, `path_conflict`, `manifest_missing` | the archive breaks the [strict zip archive profile](archive-format.md#reason-codes), or Cabin's extractor refuses a recipe archive when the verifier unpacks it (`archive_invalid`); the profile's [reason codes](archive-format.md#reason-codes) define each code and its details |
| `missing_source` | the manifest declares a target source absent from the archive, or, for a recipe, from the tree rebuilt from it |
| `manifest_invalid` | the manifest does not parse as a publishable package, or a declared [`readme` or `license-file`](manifest.md#catalog-fields) is missing from the ZIP |
| `name_mismatch` | manifest name disagrees with metadata or the listing |
| `version_mismatch` | manifest version disagrees with metadata or the listing |
| `dependency_mismatch` | manifest dependency tables disagree with metadata |
| `language_standard_mismatch` | manifest standard fields or the derived standards table disagree with metadata |
| `checksum_mismatch` | archive bytes do not hash to the recorded checksum |
| `metadata_mismatch` | any other canonical-metadata field disagrees with what the manifest derives, or `build-script` with the build script in the archive's root |
| `upstream_mismatch` | the stored `upstream` block disagrees with the manifest's `[package.upstream]` declaration |
| `upstream_checksum_mismatch` | the downloaded upstream archive does not hash to the pinned SHA-256 |
| `upstream_archive_invalid` | the pinned upstream archive cannot be interpreted as declared: the hardened extractor refused it, its compressed stream would not decode (`stream`), an entry name cannot be materialized on the verifier's filesystem (`file name`), the declared strip prefix is absent (`strip prefix`), or the rebuilt tree's file set violates packaging rules (`file set`) |
| `upstream_copy_invalid` | a declared copy step cannot be applied to the extracted upstream tree: its `from` file is absent (`missing source`), its `to` cannot name a regular file there (`destination`), a template it fills or the filled result is over 16 MiB (`too large`), or its `fill` table and the template disagree (`unfilled placeholder`, `unused key`, `value type`; [Filling a template](manifest.md#filling-a-template)) |
| `upstream_empty_file_invalid` | a declared `empty-files` entry names a path the tree already holds after the copy steps - a file or directory under some spelling - or a path below one of its regular files or below a directory it spells differently |
| `upstream_patch_invalid` | a declared patch file cannot be applied to the assembled upstream tree: the recipe lacks the declared entry (`missing file`), the patch exceeds the 1 MiB per-file cap (`too large`), the patch path also names a file the upstream transformation produces (`shadows tree`), it is not strictly a unified diff - free text around the diff or inside git's preamble lines is rejected along with structural corruption (`malformed`), it carries binary content (`binary`), a diff header path cannot address the tree (`unsafe path`), the patched file is absent (`missing target`), the patched or created path cannot name a regular file (`target conflict`), the patched file exceeds the 16 MiB per-target cap (`target too large`), the `patches` list carries more than 1024 file entries (`too many file entries`), applying the whole list would read or rewrite more than 128 MiB of the tree (`work budget exceeded`), or the tree's bytes do not match the patch context exactly (`context mismatch`) |
| `upstream_tree_mismatch` | the recipe holds a file that is not its manifest, a patch the manifest declares or a root build script (`extra file`), or the rebuilt tree has no file at or below a `[package] include` entry (`missing file`) |
| `upstream_build_script` | the upstream tree holds a root `build.c` or `build.cpp`, shipped by the archive or put there by a copy step, an `empty-files` entry, or a patch; a [build script](build-scripts.md#publishing-a-package-with-a-build-script) is a file of the recipe |

A recorded reason is the `code` above, optionally followed by one parenthesized detail that
narrows the cause - `unsupported_zip_feature (zip64)`, `header_mismatch (crc)`,
`invalid_path (trailing dot)`.  The machine-readable code is always the first token; the detail is
fixed text and never echoes archive bytes.

What each size limit bounds is fixed; the values are the verifier's configuration
([Size limits](archive-format.md#size-limits) lists the defaults).  Verifier failures leave
revisions pending - fail-safe: broken verification infrastructure keeps content unexposed, never
exposes it.

**Name advisories.**  Before downloading anything, the verifier checks each version that would
introduce a new package name against the [package corpus](#admin-api-scope-verify):
confusability under a skeleton fold (`-`/`_` fold away, `1`/`i` to `l`, `0` to `o`) against
every existing package and scope, edit distance 1 on the folded full name against other
scopes' packages, and a short unambiguous-profanity list matched as folded substrings.  A
finding never rejects - the verifier **abstains** (no verdict; the version stays `pending`)
and an operator reviews it, so an advisory never rejects by itself, though the fourteen-day limit
of the [verification lifecycle](#verification-lifecycle) still applies to a revision left pending.  Once any
version of a package is **verified**, later versions skip the advisories; a rejection never
vets a name.

### Server checks versus client extraction

These server-side checks agree in spirit with the client's
[extraction safety contract](package-format.md#extraction-safety-contract), and the two are
deliberately independent.  **The client's rules are the ones that must hold**: `cabin` extracts
archives from third-party registries and local file registries too, and must stay safe against a
hosted registry that has itself been compromised.  Nothing on the client trusts this verifier.

With its default limits, the verifier is at least as strict as the client on every axis they
share.  It enforces every rule of the strict zip archive profile that changes what an extractor
writes or how the container parses - rejecting the zip64, extra-field, data-descriptor, and
non-contiguous-layout constructions the client's extractor tolerates in some form - and leaves unchecked
only the producer's cosmetic byte pins ([Determinism](archive-format.md#determinism)).  It applies
the client's own path-portability rules, one shared implementation, so the two reject the same
Windows-hostile shapes (`:`, control characters, `< > " | ? *`, leading or trailing spaces,
trailing dots, reserved device names, `.git`, precompiled header and 8.3 short names, and code points HFS+ ignores).
It additionally rejects names that differ only by case or Unicode normalization form, which the
client deliberately tolerates (they would refuse archives legitimate on case-sensitive Linux).  Its
default limits (a 10x ratio above a floor of about 23.5 MiB, 256 MiB in all, 10000 entries,
256-byte paths) sit at or below the client's (a 32x ratio above a 64 MiB floor, 256 MiB per entry
and 1 GiB in all, 10000 entries, 256-byte paths).  The client also refuses an archive file over
1 GiB, a bound the verifier's limits do not imply; a version whose archive fits it, as every upload
to the hosted registry does, and that passes a verifier running the defaults also clears the
client's extraction rules.

That the verifier is stricter does not fold the two into one.  Its limits are configurable, and a
registry that widens them does not widen the client's: only the client's own constants do that,
and an archive past them is refused at extraction even if it was verified.  "Verified" is never a
promise the client may delegate its safety to a registry.

## Yank

```text
PATCH /api/v1/packages/<scope>/<name>/<version>/yank
```

Requires a token with the `yank` scope, on the same API origin as publish.  The JSON body sets the
version's yanked state in the per-package index document:

```json
{ "yanked": true }
```

`{"yanked": false}` un-yanks.  The response is a `200` reporting the resulting state and whether the
request changed it: `{"ok":true,"yanked":<bool>,"changed":<bool>}`.  The route is idempotent:
setting the state a version already has reports `"changed":false`.  Yank is **version-level** - it
covers every packaging revision of the version at once, and there is no per-revision yank.  It
applies to versions with at least one [**served**](#verification-lifecycle) revision - a version
with none was never part of the registry's resolvable surface, so there is nothing to retract and it
answers an authenticated `404`.

A yank is never rate limited.  An un-yank is: once an account's un-yanks of one scope's packages
reach 30 in a UTC day, or all accounts' un-yanks of them reach 90, further ones answer `429` with
code [`scope_rate_limited`](#error-envelope) until the day rolls over.

### Yanking from the client

`cabin yank` takes a strict `<scope>/<name>@<version>` spec - an exact scoped package name and an exact SemVer
version, no ranges - and resolves the registry exactly like remote publish: `--index-url`, else the
`[registry] index-url` setting in [`config.md`](config.md#registry) - never the
[default registry](#the-default-registry); a mutation must not target a registry the user did not
name.  A local `index-path` is rejected, since yanked state lives in the remote registry's index.  The registry's `config.json`
must declare the [`api`](#registry-configuration) origin the request is sent to.  Like remote
publish, it fails under offline mode before any request.

```console
$ cabin -Z remote-registry yank fmtlib/fmt@10.2.1 --index-url https://registry.cabinpkg.com
fmtlib/fmt@10.2.1 is now yanked
$ cabin -Z remote-registry yank --undo fmtlib/fmt@10.2.1 --index-url https://registry.cabinpkg.com
fmtlib/fmt@10.2.1 is no longer yanked
```

The report states the *resulting* state.  Because the route is idempotent, that wording also
covers the no-op: yanking an already-yanked version succeeds and prints the same line.  A `404`
reports that the version is not published on this registry; `401` / `403` follow the
[token conventions of the read path](#when-the-token-is-sent).

What yanking means - matching the resolver behavior in
[`package-index.md`](package-index.md#yanked-version):

- A yanked version is excluded from **new** resolution: `cabin resolve` skips it when picking
  candidates, and if every matching version is yanked and
  [no lockfile pins one](lockfile.md#yanked-versions), resolution fails.
- A yank alone leaves every revision's artifact downloadable for existing lockfiles.
  Yanking never changes or deletes an archive.  A separate block can prevent a download.
- Unpublish / delete is deliberately not offered: removing bytes other projects may already
  depend on breaks reproducible builds, so the strongest retraction is the yank flag.

## Trusted publishing

Trusted publishing (the crates.io RFC 3691 model) lets a registered GitHub Actions workflow
publish without holding any long-lived secret: the workflow's own OIDC token is exchanged for a
short-lived registry token.  Which workflows may exchange is operator-side registry data - a
config binds a scope to a repository and workflow by their immutable numeric GitHub ids,
optionally pinning a git ref and an environment - not part of this protocol.  The protocol
surface is the two routes below, on the [`api`](#registry-configuration) origin.  The `cabin`
client runs this exchange [automatically under GitHub
Actions](#publishing-from-github-actions); nothing below needs a manual caller.

### Exchanging an Actions OIDC token

```text
PUT /api/v1/trusted_publishing/tokens
```

One of the two Bearer-plane routes that take no `Authorization` header (the other is the
[login-session mint](#login-sessions)): the credential is the GitHub Actions OIDC JWT itself,
requested by the workflow with audience `cabinpkg.com` and sent as the body:

```json
{ "jwt": "<github actions oidc jwt>" }
```

The registry verifies the JWT statelessly first - `RS256` signature against GitHub's published
keys, issuer, audience, time claims with a small leeway, and the required claim set - then
routes the verified claims through one of two arms.  Claims matching the registry's
deployment-pinned verifier identity (the same pins the verdict route of the [verification
lifecycle](#verification-lifecycle) enforces) mint a `verify`-scoped token for the verification
pipeline itself.  Every other claim set is matched against the registered configs: the workflow
filename extracted from `workflow_ref` must equal the config's, and where the config pins a git
ref or an environment the corresponding claim must equal it.  A ref or an environment the config
leaves unpinned matches any value; a pinned one is compared byte for byte, so `Release` does not
match `release`, and a config that pins an environment refuses a token that carries none.  Claims
that match more than one config are refused.  The JWT's `jti` is accepted
exactly once, whichever arm it takes; replaying a token whose exchange already succeeded
answers `401` however valid it still is.

Success is `200`:

```json
{ "token": "cabin_tp_<base64url>", "expires_at": "<RFC 3339>" }
```

The plaintext is rendered exactly once, in this response.  The minted token is a bearer token
like any other, multi-use within its 30-minute lifetime.  The config arm's token is `publish`-scoped, confined to the config's
scope, and carries the config's quota class; the verifier arm's is `verify`-scoped with
neither confinement nor a class of its own.  Every exchange failure - a malformed body, a bad
signature, an unknown repository, a mismatched workflow, ref, or environment, a replayed
`jti` - answers the byte-identical uniform `401`, the
[challenge](#the-login-url-challenge) included, so the route is no oracle for what is
registered.  The config arm is gated by the registry's budget breaker like every other write
(`503` + `Retry-After` when tripped, once the JWT has matched a config whose backing owner the
private alpha admits); the verifier arm is
deliberately exempt, like the verdict route - the verification pipeline must be able to drain
the pending queue whatever the service mode.

A config-arm token publishes as the account that claimed the config's scope, and its publishes count
against that account's quotas.  The exchange is refused with the same `401` once that account is no
longer an owner of the scope; no other owner takes its place.

### Revoking the exchanged token

```text
DELETE /api/v1/trusted_publishing/tokens
```

Authorized by the exchanged token itself (`Authorization: Bearer cabin_tp_...`): the token row
is deleted and the answer is `204`.  Anything else - a token of any other kind, an unknown,
expired, or already-revoked one - answers the uniform `401`, which also makes a repeated
`DELETE` idempotent.  Workflows should revoke when their run completes rather than letting the
lifetime lapse.

## Login sessions

A login session is the human counterpart of a [trusted-publishing](#trusted-publishing)
exchange: a GitHub access token is traded for a short-lived registry token.  The two routes below live on the
[`api`](#registry-configuration) origin and dispatch exactly like the exchange routes.

### Minting a session token

```text
PUT /api/v1/sessions/tokens
```

Like the exchange, the route takes no `Authorization` header: the credential is the GitHub
access token in the body:

```json
{ "github_token": "<github access token>" }
```

The registry proves the identity with one call to GitHub's
[check-token endpoint](https://docs.github.com/en/rest/apps/oauth-applications#check-a-token),
authenticated with its own OAuth client credentials, and resolves the numeric GitHub id exactly
as the web sign-in does - the allowlist gate included - except that no account is ever created:
minting is for accounts that already exist
([the web sign-in creates them](#cabin-login-and-cabin-logout)), so an unknown or unadmitted
identity refuses.
Signing in grants nothing by itself: during the hosted registry's private alpha a GitHub
account the allowlist does not name is refused here, whatever it proves.
Check-token also pins the credential to the registry's own OAuth app: a token issued by any
other OAuth app - even one the same account authorized - or a personal access token proves
nothing and refuses, so a third party's GitHub grant can never become a registry login.  A
mint that succeeds also reads the account's [notification address](#notification-address) with
the presented GitHub access token, when its grant carries the `user:email` scope; a read that
fails never fails the mint.  The token is then dropped: never stored, never logged.

The same pinning bounds `cabin login` itself: the CLI's device flow requests its grants under
the hosted registry's OAuth app, so a mint pinned to a different app refuses them.  The CLI
enforces the boundary up front, because the grant is itself a credential: `cabin login` sends
it only to the hosted registry's API, or to a loopback API declared by a loopback registry,
and refuses any other index before the device flow starts - a malicious registry could
otherwise relay the grant to the hosted mint and trade it for the user's session.
Registry-supplied client-id discovery is deliberately left to a future revision of
`config.json`.

Success is `200`:

```json
{ "token": "cabin_ses_<base64url>", "expires_at": "<RFC 3339, UTC>" }
```

`expires_at` is UTC RFC 3339 (the hosted registry mints the millisecond `Z` form); the client
refuses a value it cannot parse as a UTC time, and stores and prints its own millisecond `Z`
rendering of the parsed time, so a registry cannot smuggle text through the field.  The plaintext is rendered exactly once, in
this response.  The minted token is a bearer token
like any other, multi-use within its 12-hour lifetime, carrying `publish` and `yank` - plus
`verify` when the account is the operator's own - at the account's own quota class.  A proven
identity the allowlist does not admit answers the `403`
[private-alpha refusal](#error-envelope), so `cabin login` can say why.  Every other mint
failure - a malformed body, a rejected or unreadable GitHub lookup, an identity that never signed
in - answers the byte-identical uniform `401`, the [challenge](#the-login-url-challenge) included.
The mint sits behind the same per-client admission control as the trusted-publishing exchange
(`429` with code `rate_limited` and `Retry-After`, decided before the body is read, so before the
GitHub lookup spends anything) and behind the registry's budget breaker like every other write
(`503` + `Retry-After` when tripped).  The breaker answers last, after the GitHub lookup and the
admission check, so only an admitted account learns the service state.

### Revoking a session token

```text
DELETE /api/v1/sessions/tokens
```

Authorized by the session token itself (`Authorization: Bearer cabin_ses_...`): the token row
is deleted and the answer is `204`.  Anything else answers the uniform `401`, which also makes
a repeated `DELETE` idempotent - the same contract as the
[trusted-publishing revocation](#revoking-the-exchanged-token).

## Scopes

You do not need to claim or join a scope to [download packages](#read-routes).
During the hosted registry's [private alpha](#authentication), downloads from the default
index require an admitted account.  Joining a scope cannot clear an admission refusal.

On the hosted registry, publishing and yanking a `<scope>/<name>` package require the token's
account to be a member of `<scope>`; every member may publish and yank every package in it.  The
[Usage Policy](https://cabinpkg.com/policies#scopes-and-package-ownership) sets who may claim
a scope and how disputes and package takeovers are handled.
The token and the membership must still stand when the registry admits the change: a publish, yank,
or un-yank still being received when the token is revoked or expires, or the member is removed, is
refused.  The exception is a retry of a publish the registry already admitted but had not finished
storing, which completes that upload.

An account claims a scope by opening `https://cabinpkg.com/api/auth/claim/<scope>`, which runs its
own GitHub authorization and returns to the dashboard with `?claim=granted` or `?claim=denied`.  The
claim succeeds only for an account the registry already knows (one that has signed in), and only
when `<scope>` is that account's GitHub login, lowercased, or a GitHub organization the account is
an active admin of.  The scope is then bound to that GitHub account's numeric id for good, and the
claimant becomes its first owner.  A claim is refused for a scope already claimed, by anyone; for a
reserved name; for a name confusable with a claimed scope or with Cabin's own reserved names, unless
the operator has exempted it; and once the account has used its scope-claim allowance, which the
dashboard shows.

Nobody becomes a member or an owner of a scope except by claiming it or by accepting an
invitation, a former member or owner included.  An invitation that has not been accepted grants
nothing: its account cannot publish or yank in the scope, backs no
[trusted publishing](#trusted-publishing), and does not count as an owner.  It can be accepted for
7 days, and only while the account that sent it is still an owner of the scope.

Scopes are managed through the website's session API, signed in on `https://cabinpkg.com`.
Accounts are named by numeric GitHub id.  Owners of `<scope>` use:

| Request | Effect |
| --- | --- |
| `GET /api/v1/user/scopes/<scope>/members` | Lists the members. |
| `GET /api/v1/user/scopes/<scope>/invitations` | Lists the invitations that have not expired. |
| `POST /api/v1/user/scopes/<scope>/invitations` with `{"github_id": <number>, "role": "owner" \| "member"}` | Invites an account the registry already knows. |
| `POST /api/v1/user/scopes/<scope>/invitations/<github_id>/revoke` | Revokes an invitation. |
| `POST /api/v1/user/scopes/<scope>/members/<github_id>/remove` | Removes a member, except the last owner. |
| `GET /api/v1/user/scopes/<scope>/history` | Lists the newest 100 membership events, newest first. |

An invited account uses:

| Request | Effect |
| --- | --- |
| `GET /api/v1/user/invitations` | Lists the invitations it can accept. |
| `POST /api/v1/user/invitations/<scope>/accept` with `{"role": "owner" \| "member"}` | Joins the scope with the invitation's role, which the body must name. |
| `POST /api/v1/user/invitations/<scope>/decline` | Declines the invitation. |

Each `POST` must carry `Content-Type: application/json` and `X-CSRF-Protection: 1`.

A scope holds one open invitation per account.  Inviting an account that has one, or that is
already a member, changes nothing and answers with what it holds; there is no role change, so
revoke an invitation to send one with another role.  Removing an owner also revokes the
invitations that owner sent.  A scope's invitations stop at a daily limit (code
`scope_rate_limited`); acceptances, revocations and removals are never refused for it.  Accepting
or declining answers `404` when the account has no invitation that it can answer that way.

The caller's session, and for an owner's request its ownership, must still stand when a change is
written.  Each claim, invitation, acceptance, decline, revocation and removal is recorded in the
scope's history; an expiry records nothing, and a change made before the registry kept this
history is missing from it, claims excepted.  Membership is registry data: authorization never asks
GitHub again, so a later change on GitHub, such as losing an organization's admin role, changes no
membership.  The dashboard lists the packages an account created only in scopes it is still a
member of.

## Notification address

The hosted registry keeps one notification address per account, for notices about that
account: the verified primary email address of the account's GitHub account.  The website's
sign-in and `cabin login` each ask GitHub for the `user:email` scope and nothing else; the
registry reads the account's addresses with that grant and stores only the one GitHub marks
both primary and verified.  An account without one still signs in and has no address on file.

Every later sign-in on the website and every `cabin login` reads the address again, so
changing it means changing it on GitHub and signing in again.  A sign-in that cannot read it -
GitHub does not answer, or the grant does not carry the scope - leaves the stored address as it
is; one that learns the account has no verified primary address any more removes it.

The registry sends a message to the address when the account is created, and afterwards when
the account:

- publishes a revision, normally 15 to 30 minutes after the revision is first
  [served](#verification-lifecycle);
- [yanks](#yank) or un-yanks a version;
- claims a scope;
- is invited to a scope, or owns a scope that sends an invitation;
- joins a scope or is removed from one, or owns a scope whose members change.

A revision published through [trusted publishing](#trusted-publishing) is published as the account
that claimed the package's scope, and the message goes to that account.  The messages come from
`noreply@cabinpkg.com`.  A message writes a `.` that comes before a letter in a version as `[.]`,
as in `1.0.0-rc[.]final`, so that no pre-release label reads as a link.  A message owed to an account
with no address on file is dropped at the registry's next delivery pass; a sign-in that stores an
address later does not bring it back.

The address is not an identity.  Accounts stay keyed by the numeric GitHub id, two accounts
may hold the same address, and nothing is granted, merged, or transferred because addresses
match.  It is shown only to its own account, on the website's profile page, and never appears
in the package index, the [catalog](#the-catalog), package metadata, or anything else the
registry serves to others.

## Status codes

| Code | Meaning |
| --- | --- |
| `200` | Success that created no registry content: an idempotent no-op (byte-identical re-publish, or a yank set to the state the version already has), a granted [trusted-publishing exchange](#trusted-publishing) (which consumes the JWT's `jti` and mints its token, but publishes nothing), or a granted [login-session mint](#login-sessions). |
| `201` | Publish that created a packaging revision - a first publish of the version, an opted-in respin, or the revival of a rejected revision. |
| `204` | A [trusted-publishing](#revoking-the-exchanged-token) or [session](#revoking-a-session-token) revocation that deleted the presented token. |
| `400` | Malformed request: bad framing, an oversized body or metadata frame, invalid metadata, a version carrying build metadata, an invalid JSON body, a `new-revision` or `skip-existing` query value other than `true` (or both at once), a missing or malformed `Cabin-Upload-Id`, or an invalid [search](#search) parameter. |
| `401` | An invalid token, or a missing token on a surface that requires one - the mutation routes, every non-read-plane path of the index host (never reveals whether anything exists there), and on the hosted registry every read but `config.json` - and every [trusted-publishing](#trusted-publishing) exchange, [login-session](#login-sessions) mint (unadmitted identities excepted), or revocation failure.  Carries the [login-URL challenge](#the-login-url-challenge); on the hosted registry's index host, also the `registry_private_alpha` code. |
| `403` | A missing token scope, insufficient membership, a quota refusal distinguished by its [code](#error-envelope), or an archive blocked before authentication.  On publish and yank, a token confined to another scope and a caller outside the requested scope get the same refusal whether or not that scope exists, before the registry reads the request body or checks the version.  A valid token or proven GitHub identity outside the hosted registry's allowlist gets code `registry_private_alpha` except on the [trusted-publishing](#trusted-publishing) exchange, which keeps its uniform `401`. |
| `404` | Request for an unknown package, version, or revision - including revisions that are not [served](#verification-lifecycle), which are indistinguishable from unknown ones: only a pending revision answers a token with the `verify` scope. |
| `409` | Publish of different bytes for a version with a live revision and no `new-revision` opt-in; a `skip-existing` publish of a version the registry holds (code `version_exists`); a revision-id collision between two different archives; a revival that lost a race or whose timestamp is not later than the rejected revision's; a new upload under a `Cabin-Upload-Id` that already names a different upload, or whose upload was rejected or has expired; an upload the registry released before its archive was stored (retry it under the same id); or a conflicting [verdict](#admin-api-scope-verify). |
| `413` | The uploaded archive exceeds the per-archive size limit, or the publish body is longer than any that frames an archive within it (envelope code `archive_too_large`). |
| `429` | A rate limit: the publish token bucket is empty, or the per-client admission budget of the [trusted-publishing](#trusted-publishing) exchange, the verdict route, and the [login-session](#login-sessions) mint is spent (both code `rate_limited`); or the caller's daily allowance of registry-side storage reads is spent (code `read_rate_limited`); or a scope's daily limit of un-yanks or of invitations is reached (code `scope_rate_limited`).  Carries `Retry-After` (seconds) saying when the limit resets.  A publish is also refused while an upload allowance is spent: `daily_upload_limit_exceeded` carries `Retry-After` up to the next UTC midnight; `pending_limit_exceeded` carries none, because it clears as those uploads are verified or rejected.  The website's sign-in and claim callbacks draw on the same admission budget; when it is spent they answer `302` to their denial page instead. |
| `503` | The registry is protecting its own infrastructure budget (the hosted service blocks itself before provider limits or real spend are reached): its service-wide breaker tripped, or its per-request cost governor refused - or could not be reached - for the specific resource the request needed.  Writes refuse first; archive downloads and [searches](#search) refuse when the registry's read allowance for fresh storage reads is exhausted (recently downloaded archives, and searches of a catalog copy the registry still holds, can keep serving through that), or service-wide when the registry's operator has paused reads outright.  Carries `Retry-After` (seconds) and the envelope code `registry_over_budget`.  The refusal is operator-side and temporary, so it is a `503` rather than a `402`: nothing the caller can pay clears it, and `503` has explicit `Retry-After` semantics where `402` has none.  A search without any good catalog also answers `503`, with neither the header nor a code. |

## Error envelope

The registry API and index use a JSON envelope for errors.  Responses from a download host,
an edge rule or the hosting platform can have a different format.

```json
{ "errors": [ { "detail": "authentication required" } ] }
```

Quota, rate-limit, budget, private-alpha, and `skip-existing` refusals additionally carry a machine-readable `code` field:

```json
{ "errors": [ { "detail": "total package quota exhausted", "code": "quota_packages_total" } ] }
```

Clients must ignore unknown fields in the envelope; errors without a `code` stay exactly as
before.  The defined codes:

| `code` | Status | Meaning |
| --- | --- | --- |
| `rate_limited` | `429` | The publish token bucket is empty, or the per-client admission budget of the exchange, verdict, and login-session mint routes is spent; `Retry-After` says when it refills. |
| `read_rate_limited` | `429` | The caller's daily allowance of registry-side storage reads, by archive downloads and [searches](#search), is spent; `Retry-After` reaches the next UTC day.  Cached downloads, and searches of a catalog copy the registry still holds, are unaffected. |
| `scope_rate_limited` | `429` | A daily limit of [un-yanks](#yank) in the scope - the account's, or the scope's for all its accounts - or the scope's daily limit of invitations is reached; `Retry-After` reaches the next UTC day.  Yanks, revocations, acceptances, and removals are never limited. |
| `daily_upload_limit_exceeded` | `429` | A daily upload allowance is spent: the caller's, or the registry's shared one.  The error also carries `limit_kind` (`user_bytes`, `user_count`, `shared_bytes`, or `shared_count`), `limit`, `used`, and `reset_at`, the next UTC midnight, which `Retry-After` counts down to. |
| `pending_limit_exceeded` | `429` | Too many of the caller's uploads await verification.  The error also carries `limit` and `used`, and no `Retry-After`: the limit clears as those uploads are verified or rejected. |
| `archive_too_large` | `413` | The archive exceeds the per-archive size limit, or the publish body is longer than any that frames an archive within it. |
| `version_exists` | `409` | A `skip-existing` publish of a version the registry holds; the request wrote nothing. |
| `quota_storage` | `403` | The publish would exceed the total stored-bytes quota. |
| `quota_packages_daily` | `403` | The daily new-package quota is exhausted. |
| `quota_packages_total` | `403` | The total package quota is exhausted. |
| `quota_versions_daily` | `403` | The daily per-package version quota is exhausted. |
| `quota_package_metadata` | `403` | The publish would exceed the package's total revision metadata limit. |
| `registry_private_alpha` | `401`, `403` | On a recognized read route, `401` means a valid token is missing.  The hosted index also returns it for [unknown paths](#one-role-per-hostname) regardless of credentials.  A `403` with this code means the account is outside the private alpha.  Signing in cannot grant admission. |
| `registry_over_budget` | `503` | The registry's budget protection refused the request: the service-wide breaker has the plane paused, or the per-request cost governor refused (or could not answer for) the specific resource the request needed; `Retry-After` covers the next re-evaluation. |

Cabin reports the account restriction for a tokenless read refused with `401` or a request
refused with `403` when the response carries `registry_private_alpha`.  A refusal of a
credential does not tell you whether the registry allows [anonymous reads](#read-routes).
A `401` despite a token stays a rejected token, so an admitted
caller with an expired session is still told to log in again.  For the breaker it keys on the
`registry_over_budget` code, not on the `503` alone - a `503` can also come from the hosting
platform, and an outage must not be reported as a budget refusal; a `503` without the code stays
a plain server error, which `cabin search` words as a registry that cannot search right now.  A
coded `503` on the mutation routes reports the registry as temporarily not accepting publishes (over
its free budget), a coded `503` on the read routes and on search reports the request as temporarily
refused to stay within the registry's infrastructure budget, and the `429` reports the rate limit - each echoing
`Retry-After` as a "try again in N seconds" hint when the header is usable; the `413` reports the
archive as too large, appending the server's `detail`; and a `403` whose `code` starts with
`quota_` surfaces the server's `detail` verbatim - for a per-user quota the detail itself embeds
the registry's usage-dashboard URL (`https://cabinpkg.com/dashboard` on the hosted registry), so
the client never derives a web URL from the index origin.  A `429` coded `daily_upload_limit_exceeded` or
`pending_limit_exceeded` surfaces the server's `detail` verbatim too, and is not a rate limit to
wait out.  For unknown codes, the publish and yank clients can include the server's
`detail` in the status diagnostic.  Index, search, and archive reads use the status
without displaying the server's `detail`.
