# Cabin Registry Service

The hosted side of Cabin's experimental remote registry: a Cloudflare Worker
(Rust, [`workers-rs`](https://github.com/cloudflare/workers-rs)) serving the
sparse HTTP file-registry contract in
[`../docs/remote-registry.md`](../docs/remote-registry.md) - the authoritative
protocol document - with D1 as the canonical store and R2 for the package
archives: the read routes (verified
content; during the private alpha, closed to every account
`ALLOWED_GITHUB_IDS` does not admit) plus the authenticated `publish` and `yank`
API routes and the verifier's `verify`-scoped admin routes (publish
validation, the immutability rule, and the verification lifecycle are part
of that protocol document), and the browser
plane - GitHub OAuth sign-in plus a session-cookie JSON user API backing
the account dashboard - served on the **website origin**
(`cabinpkg.com`) while the registry domain serves only the machine read
plane: one role per hostname, dispatched on the Host header (see
[`../docs/remote-registry.md`](../docs/remote-registry.md#one-role-per-hostname)).
See "Operations" below for running it.

The service is in private alpha: the client's read path is stable, but the
mutation surfaces stay behind the client's `-Z remote-registry` gate, and
routes and storage formats may change without migration paths. Use of the
hosted service is governed by the
[Usage Policy](https://cabinpkg.com/policies).

## Accounts and tokens

[`../docs/remote-registry.md`](../docs/remote-registry.md) specifies how
clients get tokens - [`cabin login`](../docs/remote-registry.md#cabin-login-and-cabin-logout)
and [login sessions](../docs/remote-registry.md#login-sessions) for people,
[trusted publishing](../docs/remote-registry.md#trusted-publishing) for CI -
and how [scopes](../docs/remote-registry.md#scopes) are claimed and who may
publish under them; the [Usage Policy](https://cabinpkg.com/policies) sets
the ownership rules. The registry stores only each token's SHA-256 hash.

During the private alpha the registry admits only the accounts whose
numeric GitHub ids `ALLOWED_GITHUB_IDS` lists, a plain var in
`wrangler.jsonc`: admitting an account means adding its id there and
deploying.

## Development

```sh
cargo test                                # host-target unit tests
cargo clippy --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -- -D warnings
cargo kani                                # proof harnesses (`cargo install kani-verifier@=0.68.0 --locked && cargo kani setup`)
(cd proofs && java -XX:+UseParallelGC -jar tla2tools.jar -workers auto -cleanup -config RegistryLifecycle.cfg RegistryLifecycle.tla)  # TLA+ lifecycle model (proofs/README.md: the pinned jar)
(cd .. && CABIN_REGISTRY_SMOKE_TOKEN=cabin_smoke cargo registry-smoke)  # end-to-end, local
```

`cargo registry-smoke` runs the Worker locally under two `wrangler dev`
instances, one per hostname role, with the local D1, R2 and governor
state under `.wrangler/`, and drives the protocol end to end against a
local GitHub mock: the private-alpha refusals, sign-in, scope claims and
membership, publish, yank and verification. Prerequisites:
`rustup target add wasm32-unknown-unknown` and Node, then `npm ci --ignore-scripts` in this directory (again after
`package-lock.json` changes) to install the wrangler `package.json` pins,
and `cargo install worker-build@=0.8.5 --locked`, the version CI
installs: every `wrangler dev` and `wrangler deploy` runs
`worker-build --release` from `PATH` (except with `CABIN_WORKER_PREBUILT`
set, which CI's deploy uses).

`cargo gen-fixtures <dir>`, run from the repository root (the alias names a
root-workspace package), builds the in-tree `cabin` binary and
packages real archive + canonical-metadata pairs; the `#[ignore]`d
conformance test in `tests/publish_validation.rs` feeds them through the
server's publish validation (`CABIN_REGISTRY_FIXTURES=<dir> cargo test --
--include-ignored`). CI runs it whenever the registry or the client's
publish-pipeline crates change. The frozen pair under `tests/fixtures/` is a
checked-in copy of its `withdep` output for offline unit tests; regenerate it
with the alias when the canonical metadata format changes intentionally.

This directory is a standalone Cargo workspace, excluded from the root
workspace: `cargo build`/`cargo test` at the repository root never touch it.
A merge to `main` that changes the Worker deploys it, and a stale
`migrations-applied` stamp on `main` blocks every other merge ("Deploys and
migrations" below).

## Operations

What a maintainer needs to change and run the service safely. The
production-specific procedures (where the credentials are, and the
commands that plan, apply and store the Terraform state) are kept
privately by the operators.

### Who owns what

- `../infra/core` (Terraform): the `cabinpkg.com` zone's DNS records,
  DNSSEC, settings, WAF rules (the `banned_ips` block list and the
  rate-limiting rule included) and cache rules, the D1 database (not
  its schema or rows), the R2 buckets with their lifecycle rules, the
  archives' lock and CORS, the public hosts `index.cabinpkg.com` and
  `static.cabinpkg.com`, the Logpush job of the archives host's
  requests, Email Sending, and the billing and HTTP DDoS alerts. An
  apply puts all of it back to the HCL, so a dashboard edit that no
  pull request carried is undone. The exception is the Logpush job's
  destination: the provider does not read it back, so a dashboard
  change to it alone does not make an apply correct it.
- The wrangler files (`wrangler.jsonc`, `../website/wrangler.jsonc`),
  through the deploys: everything about the two Workers, their routes,
  custom domains and Cron Triggers included. A deploy does not reliably
  detach a route or custom domain its file no longer lists: detach it in
  the dashboard. The `DB` binding's `database_id` is
  `cloudflare_d1_database.registry`'s id.
- `cargo registry-migrate`: the D1 schema. `wrangler secret put`: the
  Worker secrets.
- The dashboard alone: the `website` Worker's Workers Builds connection
  and deploy hook, Page Shield, and the Web Analytics site.

### Infrastructure

An `infra/core` change is a pull request; CI only formats and validates
it (`registry.yml`'s `terraform` job). After the merge an operator plans
`main` against the one canonical state, reads the plan, and applies
exactly that saved plan. Nothing plans or applies production anywhere
else: no second state, no separate `terraform import`, and no dashboard
edit to make a plan match. That state is the newest copy in the
operators' password manager, and only a run replaces it. A run downloads
it into a private directory outside every checkout and works there, in
the workspace `cabin-core-prod`, which `versions.tf` requires. After any
apply, a failed or interrupted one included, it uploads the new state,
reads it back, compares it, and only then deletes the directory. Nothing
locks the state, so start no run while another is open on any machine: a
run is open until its directory is gone. The commands are in the
operators' private notes.

- Stop at a plan that creates, deletes or replaces anything the change
  did not mean to, that undoes a dashboard edit, that changes an
  existing alert's recipient, or that warns that a ruleset's dry
  run failed (the token may lack a permission, and the apply would stop
  halfway); in short, at any surprise.
- After an apply, check what changed, and for a zone change run the
  smoke checks under "Deploys and migrations": an `infra/core` change
  deploys nothing. A new plan must then show no changes. A change that comes
  back after every apply means the API stores something other than what
  the HCL sends: find out why before applying again.
- A failed or interrupted apply can change Cloudflare without recording
  it. Adopt what it created with an `import` block in a pull request,
  never with a second create. R2 lifecycle rules, CORS and locks have no
  import, and their create puts the whole rule set again, so planning
  them again is right.
- A Worker change whose bindings need a new resource merges only after
  the apply that creates it. A new zone route in `wrangler.jsonc`, or a
  website path that machine clients fetch, needs its exclusion from the
  website challenge (`security.tf`) applied first; until then it answers
  `403` with `cf-mitigated: challenge`.

### Deploys and migrations

A merge to `main` that changes the registry (the `registry` filter in
`.github/path-filters.yml`) deploys `api` through `registry.yml`; a
change under `website/` or `docs/` makes Workers Builds deploy
`website`. The deploy token (`CF_REGISTRY_DEPLOY_TOKEN`, an environment
secret only `main` reaches, with Workers Scripts Edit and Workers Routes
Edit and nothing more) never shares a runner with a build: the
secret-free `build-registry-worker` job builds and bundles the Worker,
and `deploy-registry` deploys that artifact once its digest matches.
A `deploy-registry` run ends one of three ways:

- deployed: Cloudflare shows the version the run tagged serving all
  traffic;
- superseded: `main` already has a newer registry change, whose run
  deploys; the job stays green;
- blocked: `migrations/` no longer matches `migrations-applied`; the job
  fails red, deploys nothing, and names the recovery.

`Registry deploy unconfirmed` means the deploy exited 0 but the run
could not confirm its version serving all traffic: re-run all jobs,
since re-running `deploy-registry` alone fails. Check a red deploy with
`node_modules/.bin/wrangler deployments list`, which can show that it
activated anyway.

The deploy token cannot change D1. A schema change is applied by hand,
from its pull request's branch, before the merge:

1. Wait until no `deploy-registry` run is in flight.
2. From the repository root, run `cargo registry-migrate --remote`. It
   applies the pending files, checks that D1 reports none left, and only
   then refreshes `migrations-applied`.
3. Commit the stamp to the pull request and merge it at once: until it
   merges, a deploy from `main` ships a Worker built for the schema the
   database just left.

Never edit the stamp by hand. The required `registry-build` check runs
the same gate on every pull request, so while `main` is out of step only
the pull request that repairs the stamp can merge. A pull request
abandoned after its migration ran leaves production ahead of `main`:
land its migration file with the stamp that run wrote, since
`registry-migrate` refuses an applied migration whose file is gone. It
also refuses an applied file edited in place: write a new file instead
("Data policy"). The stamp covers the files' content, comments
included, so an applied file's prose records what was true when it was
applied.

Run wrangler by hand from this directory as `node_modules/.bin/wrangler`
(see "Development"), with `CLOUDFLARE_API_TOKEN` in the environment:
Workers Scripts Edit, D1 Edit, R2 Edit, and on the `cabinpkg.com` zone
Zone Read, Workers Routes Edit and DNS Edit.
`node_modules/.bin/wrangler deploy` is the fallback when CI cannot
deploy. After any deploy, and again a minute later if one fails (the
previous version can answer for about a minute):

```sh
curl -sS -o /dev/null -w '%{http_code}\n' https://registry.cabinpkg.com/healthz      # 200
curl -sS -o /dev/null -w '%{http_code}\n' https://registry.cabinpkg.com/config.json  # 200
curl -sS -D - https://registry.cabinpkg.com/unknown/path  # 401, WWW-Authenticate: Cabin login_url=...
curl -sS -o /dev/null -w '%{http_code}\n' https://cabinpkg.com/api/v1/user            # 401
```

After a route change, also check that `https://cabinpkg.com/api/auth/login`
redirects to GitHub and that `https://cabinpkg.com/` and
`https://cabinpkg.com/login/denied` (where refused sign-ins land) are
still the website. `/healthz` answers `200` in every service mode.
Monitor `/catalog.json` with an admitted token. A `503` with
`registry_over_budget` can mean a read pause, or on a cache miss an
exhausted allowance or an unreachable governor. Check the service mode
and governor usage with `cargo registry-diagnose`. A `429` is the
caller's daily read limit. A `503` without a code can mean there is no
readable catalog yet. A write pause alone does not stop reads.

### Secrets and provisioning

`wrangler.jsonc` names the Worker secrets and what each is for. Put one
with
`printf '%s' "$VALUE" | node_modules/.bin/wrangler secret put <NAME>`;
`SESSION_SECRET` is `openssl rand -base64 32`, and replacing it signs
every browser out (CLI login tokens stay valid). `ANALYTICS_API_TOKEN`
has only Account Analytics Read on the one account, and
`CACHE_PURGE_TOKEN` only the zone's Cache Purge. Rotate a token by
creating the new one, putting it, and only then deleting the old one.
While `WEBSITE_DEPLOY_HOOK` is set, the cron requests a rebuild when
the site's catalog falls behind, including after a rollback. A pass
that reads three recorded attempts for the same target only logs.
Attempts are recorded before the request, so disabling the receiving
hook alone can exhaust the retries. The count starts over for a
different target or after the cron sees the site catch up.

A [merge can also trigger a build](../website/README.md#deployment).
Before restoring an earlier site, hold promotions. Confirm that
merge-triggered website builds are paused and new `api` invocations
have no `WEBSITE_DEPLOY_HOOK` binding. Keep the registry cron running.
Wait for every invocation with the old binding to finish, including
those running earlier jobs. The count then remains unchanged while
the binding is absent.

Drain queued and running builds. Confirm no promotion is pending or
in progress. Restore only the intended deployment. After propagation,
verify the serving website version, its catalog and provenance, and
check again for competing promotions. Keep the hold until all checks
pass.

`VERIFIER_APP_PRIVATE_KEY` belongs to the GitHub App below.

The GitHub OAuth app has the homepage `https://cabinpkg.com` and one
callback, `https://cabinpkg.com/api/auth/callback`, with wildcard
matching off. `wrangler.jsonc` holds its client id, the account id and
the database id, which are public identifiers.

From nothing: apply `infra/core`, put the database's id into
`wrangler.jsonc`, run `cargo registry-migrate --remote`, deploy with
`node_modules/.bin/wrangler deploy` (it creates the Worker and the
`registry.cabinpkg.com` custom domain), then put the secrets. Each step
can be repeated.

### Data policy

The boundary between disposable and permanent data is in time, not in
infrastructure: there is one registry, under its final names.

- Before launch (`meta.launched` = `'false'`) the data is disposable: a
  wipe can still empty the database and the four buckets.
- From launch (`'true'`) published archives and index state are never
  wiped, changed or deleted, and every format change is a real
  migration. Destructive commands run the launch guard first
  (`cargo registry-launch-guard`), which refuses unless the flag is
  exactly `'false'`.

The schema is the numbered files in `migrations/`, one responsibility
per file. Once a file is applied to the deployed database its name and
content stay fixed, and a schema change is a new numbered file. Only a
wipe, which applies every file from zero, can carry an edit to one.

### Wipes

Before launch only, from the repository root: `cargo registry-wipe`
prints what to stop before it starts and, once it has emptied the
registry, the follow-ups in order. It empties the four buckets, then
drops every table and view of the database, `d1_migrations` included,
in one transaction and applies the migrations from zero. The database,
its id and the deployed Worker stay, so `infra/core` sees no change. A
wipe also revokes every token and browser session, and leaves the
governor's Durable Object alone: its windows count R2 operations
Cloudflare has already billed. Beyond what it prints:

- The archives' lock refuses the sweep of `registry-archives` until an
  applied pull request empties its `rules`; another restores them once
  the wipe is done. The edge keeps cached copies of what the wipe
  deleted: purge the zone's cache too.
- A wipe that stops partway runs again once the cause is fixed. Its
  guard refuses only when the drop landed and no migration did, which
  leaves no `meta` table: run `cargo registry-migrate --remote` first,
  which applies every file to the emptied database.
- Republishing the ports afterwards needs Workers Paid: a publish pass
  over that many packages exceeds the free plan's 50 D1 queries an
  invocation and never completes.
- `cargo registry-wipe --local` resets the local `.wrangler/` state; a
  rerun of the smoke test wants it first.

### Launch checklist

1. Preserve existing data when opening reads. A final wipe is only
   for starting over with disposable test data.
2. Set the marker once, before accepting permanent data. Skip this
   step if already set. It prevents wipes without granting access.

   ```sh
   node_modules/.bin/wrangler d1 execute DB --remote --command \
     "UPDATE meta SET value = 'true' WHERE key = 'launched'"
   ```

3. Keep reads private. If a wipe disabled `registry-verify`, re-enable
   it and dispatch it once. An empty registry gets its first catalog
   only after verification, archive placement and a publish pass.
4. Wait for verification, placement and publication to finish. Compare
   the catalog generation and contents in INDEX with settled D1. Check
   the verified, placed, non-yanked versions, their current revisions
   and each package's latest version. After the old edge copy expires
   (60 seconds), check that an admitted `GET /catalog.json` returns
   those bytes. INDEX and the route can agree on a stale catalog.
5. Enabling anonymous reads requires changing `Route::is_public` in
   `src/routes.rs` and `auth-required` in `src/documents.rs`. Remove the
   private-alpha labels from `website/` only after confirming that
   anonymous reads work and the website can fetch the catalog.

Keep account admission separate. Expanding `ALLOWED_GITHUB_IDS` or
opening sign-up needs Workers Paid. The free plan's CPU limit fails
large publishes and downloads, and its Durable Object quotas fail the
governed paths first. Either change first needs a limit on each
account's share of the catalog ("The catalog's size").

There is no standing staging environment: rehearse a risky change
(migrations, storage formats, the breaker) on a temporary deployment
under scratch names, made from this directory's `wrangler.jsonc` and
`migrations/`, and tear it down.

### Incidents

`cargo registry-diagnose`, from the repository root, prints the
aggregate state an incident report needs - the stamp, the service mode
with each analytics metric's last read and failed passes since, the
pipeline's oldest waits, the alert rows, the notification counts,
the deployments, and with `CABIN_REGISTRY_TOKEN` the governor's usage.
That token is the operator's own login-session token (`cabin login`),
the one session that carries the `verify` scope.
`node_modules/.bin/wrangler tail` shows each request's log line; the
dashboard keeps about one request in ten (`head_sampling_rate`). To end
every browser session of an account (a stolen cookie), delete its rows:
`DELETE FROM browser_sessions WHERE provider_account_id = '<github id>'`.
To end its registry tokens (a stolen one), the trusted-publishing ones it
backs included, revoke them:

```sql
UPDATE tokens SET revoked_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
WHERE revoked_at IS NULL AND user_id = (
  SELECT user_id FROM identities
  WHERE provider = 'github' AND provider_account_id = '<github id>');
```

A workflow can get a new one at once: to stop it, suspend the account. To
do that, take the account's id out of `ALLOWED_GITHUB_IDS` and deploy: every
request with its sessions or tokens checks the list. Once that is live, end
those too, or the unexpired ones work again when the id is back. The
operator's account backs the verifier and the ports' uploads, which stop
while it is out.

#### Service mode

Every 15 minutes the cron compares usage with the budgets
(`src/breaker.rs`) and writes `meta.service_mode`: `normal`, `warn`,
`writes_blocked` or `reads_blocked`. To block writes during an incident:

```sh
node_modules/.bin/wrangler d1 execute DB --remote --command \
  "UPDATE meta SET value = 'writes_blocked' WHERE key = 'service_mode'"
```

The next pass overwrites a manual mode, and requests cache the mode for
about a minute; to keep a block, lower the matching `BUDGET_*` var and
deploy. Setting `BUDGET_R2_CLASS_B_MONTH` arms `reads_blocked`: set it
only when deciding read budgets, from the limits the account actually
has or the funding that pays for it, whichever is smaller, with headroom
for the cron's 15 minutes plus the Analytics API's lag. The breaker
cannot un-spend stored bytes: keep the storage budget within the tier
the registry would fall back to if that funding ended. Avoid lowering a
read budget once set: CI installs start failing with `503`.

#### The cost governor

A Durable Object admits every billable R2 operation the Worker makes
before it is made (`src/governor.rs`); when it cannot answer, those
paths fail closed with `503 registry_over_budget`. Reads through the
public hosts reach R2 without it. `cargo registry-governor usage`
shows the month's windows. Its limits change only through
`wrangler.jsonc` vars and a deploy, which `cargo check-deploy` checks.
The windows cannot be rebuilt, so:

- Never delete or recreate the `Governor` class; only rename or
  transfer it.
- Each month, compare its usage with the account's R2 analytics for the
  same UTC month, and with the plan's limits: analytics well above the
  governor's counts means R2 spending that bypasses it.
- On the Workers Free plan the object's daily quotas fail the governed
  paths before the R2 limits do: do not raise
  `GOVERNOR_R2_CLASS_B_ORDINARY_MONTH` toward its cap there.
- Roll back only to an adjacent version whose governor protocol matches
  the deployed one (`src/governor.rs`, `src/governor_do.rs`), never below
  the `v1` migration: the platform refuses that rollback, and old code
  must not be redeployed around it. Once a publish that declares display
  fields (`DISPLAY_FIELDS` in `src/documents.rs`) has been accepted, a
  pending one included, never go below commit `d108ee5ff` either: an
  older Worker writes them into the sparse index, whose readers reject
  unknown fields. A version's `workers/tag` starts with the id of the
  Registry run that deployed it, and the run names the commit. Prefer a
  `git revert` through CI;
  `node_modules/.bin/wrangler rollback` is for when CI is the problem.
  After a rollback, read `cargo registry-governor usage` as well as the
  smoke checks: `/healthz` answers without asking the governor.
- If the accounting looks wrong, first capture `cargo registry-diagnose`
  and `cargo registry-governor usage`: Cloudflare's 30-day Durable
  Object point-in-time recovery needs the time of the incident, and no
  rollback restores the object. An object that lost its storage starts
  the month's windows at zero, on top of operations already billed:
  restore it to just before the loss.
- Validate a governor change with the local smoke run on fresh state,
  from the repository root:

  ```sh
  cargo registry-wipe --local
  CABIN_REGISTRY_SMOKE_TOKEN=cabin_smoke cargo registry-smoke
  ```

  After its deploy, download one verified archive twice: the second
  download must not move `b_ordinary` in
  `cargo registry-governor usage` (on a cold edge both may).

#### Alerts

The cron mails `ALERT_RECIPIENT_EMAIL` when an alert kind
(`src/alerts.rs`) fires, rises or recovers, from `noreply@cabinpkg.com`
through Email Sending, never Email Routing. On the Workers Free plan,
Email Sending delivers only to addresses verified in the account. A
cron that has stopped, or a mail path that is down, cannot report
itself: each normal `registry-verify` run reads the cron's state and
fails on such trouble (`crates/xtask-registry-admin/src/cron.rs`). Its
lines read what the cron last recorded, so a run can fail after the
repair until the row's next mail goes out. It counts an alert's failed
mails at one level only: a mail path that is down while a kind changes
level every few passes shows only through account notifications, and
not at all while no account is owed a mail. A failed mail is tried for
four passes, then once a day; once the mail path is repaired, this has
the next pass try again:

```sh
node_modules/.bin/wrangler d1 execute DB --remote --command \
  "UPDATE alerts SET attempts = 0 WHERE attempts >= 4"
```

#### The catalog's size

The publish pass composes the catalog from at most 8 MiB of metadata.
The rendered document must also fit in 8 MiB, the most a reader buffers.
Over either limit the pass leaves the previous catalog in INDEX, completes
no change and logs the size. The stalled-publication alert follows.
Search and `/catalog.json` can still show the last stored catalog,
without what changed since. The Worker still answers with current package
documents. Those in the INDEX bucket still get new versions, but once 100
packages have an open change, a yank in a further one does not reach its
document there: act soon.

The quotas set no limit on one account's share of the catalog. Add one
before `ALLOWED_GITHUB_IDS` admits more publishers.

Yanked versions do not count, so yanking large ones, which takes a member
of their scope, brings the catalog back with the next pass. Otherwise
compose it in parts, or raise the limit after measuring. In either case
account for the memory used by concurrent readers, including search.

#### Verification

`registry-verify` verifies the pending versions on a five-minute schedule
and on dispatch (`gh workflow run registry-verify.yml`). GitHub's
schedule is best-effort and starts it far less often than that, so the
cron dispatches it too ("The verifier's GitHub App"). A dispatch only asks
for a run: only a verdict changes a version's status, and the
`verification` alert, not the workflow's history, is what notices a
stalled verifier. A version whose name resembles
another's is left pending for the operator: dispatch the workflow with
its `resolve` input, and `resolution` `reject` with a `reason` to refuse
the name. Only the workflow's own OIDC identity can deliver a verdict:
the verdict route takes no registry token, only a GitHub Actions OIDC
JWT with the audience `cabinpkg.com/verifier` (so a trusted-publishing
token is dead there and vice versa), from the repository owner,
repository, workflow file, and git ref the `VERIFIER_*` vars in
`wrangler.jsonc` pin, each `jti` accepted once.
To verify another deployment, set the repository variables
`REGISTRY_VERIFY_ORIGIN` and `REGISTRY_VERIFY_API_ORIGIN` together:
each defaults to production on its own. The repository variables
`VERIFY_RATIO_CAP`, `VERIFY_ABS_CAP_BYTES`, `VERIFY_MAX_ENTRIES`, and
`VERIFY_MAX_PATH_LEN` set the archive size limits
(`../docs/archive-format.md`, "Size limits"); an unset one keeps its
default.
`CLAIM_SKELETON_EXEMPT_SCOPES` lets one exact scope past the claim
flow's confusability check: set it just before the legitimate claimant
claims, and empty it afterwards.

#### The verifier's GitHub App

While stored uploads are pending, each cron pass dispatches the workflow
`VERIFIER_WORKFLOW_FILENAME` of `VERIFIER_REPOSITORY` at
`VERIFIER_GIT_REF`, at most three times while the pending uploads stay the
same; after that they are left to the schedule. The pass signs in as a
GitHub App with an installation token narrowed to that repository and to
`actions: write`, which it keeps for that one dispatch.

GitHub has no narrower permission. Whoever holds the App's private key can
start, cancel, re-run and disable every workflow of the repository, and
start this one with its `resolve` input, which waives a name advisory. If
the key leaks, rotate it as below: GitHub does not delete an App's only
key, and an installation token already minted with the leaked one works for
up to an hour.

To set it up:

1. Create a GitHub App owned by `cabinpkg`, with the one repository
   permission Actions: Read and write, and no webhook. Install it on
   `cabinpkg/cabin` only.
2. Generate a private key. GitHub downloads it as PKCS#1
   (`BEGIN RSA PRIVATE KEY`), which the Worker cannot import; convert it
   once:

   ```sh
   openssl pkcs8 -topk8 -nocrypt -in app.private-key.pem -out app.pkcs8.pem
   ```

3. Put the App's id and the installation's id (the number that ends the
   installation's settings URL) into `VERIFIER_APP_ID` and
   `VERIFIER_APP_INSTALLATION_ID` in `wrangler.jsonc`, and deploy.
4. From `api/`, put the key, then delete both files:

   ```sh
   node_modules/.bin/wrangler secret put VERIFIER_APP_PRIVATE_KEY < app.pkcs8.pem
   ```

The dispatch is off while the secret or either id is missing. To rotate the
key, generate a second one in the App's settings, convert and put it, and
only then delete the old one there. Deleting the secret turns the
dispatch off.

A dispatch that fails logs a `verifier dispatch:` line
(`node_modules/.bin/wrangler tail`) with the step and GitHub's status,
does not count, and is tried again by the next pass; a disabled workflow
fails this way. The `verification` alert says when the cron last started
the verifier, or that it has not, and when the verifier last obtained a
token: a start with no later token means the run did not get that far, so
read the workflow's runs.

The dispatch shares the workflow's concurrency group, so while a run is
in progress it replaces a queued one, a queued `resolve` included: check
that an operator dispatch ran, and dispatch it again if it was cancelled.

#### Trusted publishing

The account that claimed a config's scope backs its trusted publishing while
it is still an owner. When it is not, exchanges answer `401` and the Worker
logs `scope <name> has no claimant among its owners to back a token`; an
owner inviting that account back as an owner, and its acceptance, restore
it. The operator's account should hold
`cabin-ports`, because the backing account's quotas pay for the ports. Claim
it again after every wipe.

#### Notifications

An account's mail is retried for about 64 hours, then given up; one to
a suppressed recipient is given up at once (`src/notifications.rs`), and so
is one owed to an account with no notification address
(`failure` is `no_address`); `sent` means the mail service accepted it, and
the dashboard's Email Sending log has the delivery. Once what stopped
the mails is fixed, this has the next passes try the given-up ones again,
at most ten mails each, leaving alone any that a pass claimed in the last 30
minutes and any never tried for want of an address. Put in the time the
trouble began, in UTC: rows are never deleted, so an earlier time also sends
mails given up long ago for another reason:

```sh
node_modules/.bin/wrangler d1 execute DB --remote --command "
  UPDATE notifications
  SET attempts = 0, attempted_at = NULL, failure = NULL, failed_at = NULL
  WHERE sent_at IS NULL AND failed_at IS NOT NULL
    AND attempted_at >= '<YYYY-MM-DDTHH:MM>'
    AND attempted_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-30 minutes');"
```

A row still retrying waits out its backoff, up to 32 hours, and the
`registry-verify` check reports it from its fourth try; the same
statement with `failed_at IS NULL AND attempts > 0` in place of
`failed_at IS NOT NULL` has the next passes try those rows.

#### Download statistics

Counted from a Logpush job's request logs once `ARCHIVES_ORIGIN` is set;
the job is `../infra/core/logpush.tf`, and what the count needs of it is
in `src/download_log.rs`. Each pass also sends the archives host one
request of its own, so a working job writes a new file within minutes
of each pass. A `download_logs` alert of no new file means the job
stopped delivering, the request cannot reach the host (the Worker's log
names that failure), or the cron itself did not run for that long (the
next pass clears it). Check the job's health in the dashboard:
Cloudflare disables a job that cannot deliver for a day, and an apply
of `infra/core` enables it again. A file the pass cannot count gets an
error row and is not read again; once the cause is fixed, and while the
file is younger than 14 days, delete its row and the progress row, and a
later pass counts it:

```sql
DELETE FROM processed_log_files WHERE key = '<key>' AND status = 'error';
DELETE FROM meta WHERE key = 'download_log_progress';
```

If the file is still not counted after the next pass, delete the progress
row again: a pass that was running can have written it back.

Counted files stay in the bucket for their 14 days. Each pass lists only
the files past the key in the progress row, which an unread file or an
error row holds back. A listing that stops before the bucket's end passes
an error row, and the alert can then clear while that file is still not
counted: `SELECT key FROM processed_log_files WHERE status = 'error'`
names every such file. Deleting the progress row is safe at any time: the
row of each file, not this key, keeps it from being counted twice, and
the next passes list the bucket from its start.

#### Quota tallies

`users.package_count` and `users.stored_bytes` are kept exact by the
batches that change the rows. This check must return no rows:

```sh
node_modules/.bin/wrangler d1 execute DB --remote --command "
  SELECT id, package_count, stored_bytes FROM users u
  WHERE package_count != (SELECT COUNT(*) FROM packages WHERE created_by = u.id)
     OR stored_bytes != (SELECT COALESCE(SUM(archive_size), 0) FROM revisions
                         WHERE published_by = u.id AND verification != 'rejected');"
```

A row it returns is a bug: investigate it first, then recompute the
tallies:

```sh
node_modules/.bin/wrangler d1 execute DB --remote --command "
  UPDATE users SET
    package_count = (SELECT COUNT(*) FROM packages WHERE created_by = users.id),
    stored_bytes = (SELECT COALESCE(SUM(archive_size), 0) FROM revisions
                    WHERE published_by = users.id AND verification != 'rejected');"
```

#### Block a revision

A yank leaves pinned downloads working. To stop one packaging revision on
every read path, for a rights or safety report, add it to
`../infra/core/rules/blocked-revisions.txt`, with its package's source
viewer, whose route names no revision:

```text
or http.request.uri.path contains "-<revision>.zip"
or starts_with(http.request.uri.path, "/api/v1/user/source/<scope>/<name>/")
```

Land it as a pull request and apply `infra/core`. When it cannot wait, make
the same edit to the `blocked-revisions` rule in the Cloudflare dashboard
first and land it right after: an apply without it lifts the block. The rule
runs before the edge cache and the Worker, so nothing needs purging.

Then check both lines without signing in, since a mistyped one blocks
nothing:

- the archive answers 403 on `registry.cabinpkg.com`, and another archive
  does not. The rule names no host, so this covers `static.cabinpkg.com`;
- `https://cabinpkg.com/api/v1/user/source/<scope>/<name>/<version>`
  answers 403, and another package's answers 401.

The all-zero revision in the rule names no package: request it the same way
to test the rule itself.

A block leaves the revision in the index. A new resolution can still
select it and fail to download it until a yank or a replacement reaches
the package document the client reads. A lockfile can keep selecting the
blocked revision. The catalog can lag behind the package document during
publication or while cached. Check the block with archive requests.
The bytes stay in the locked bucket. Clients that already have matching
bytes can keep using them.

To lift a block, take its lines out the same way, but keep the source
viewer's while another revision of the package is blocked: it covers them
all. Then check, with a token while reads need one, that the archive
downloads with the SHA-256 its package document lists. If you took the
source viewer's line out too, its URL answers 401 again without signing in.
A yank made for the block stays, for a later revision too, until a member of
the scope undoes it.

### Disaster recovery

The registry keeps no backup of its own, and all of it lives in one
Cloudflare account: losing the account, or a bucket, loses the data.
These are accepted risks.

- D1: Cloudflare's Time Travel restores a point in time (read D1's
  current documentation for the retention). A deleted database can be
  undeleted within 7 days: ask at once, and apply no `infra/core` plan
  that creates a database meanwhile. Time Travel cannot go back past an
  undelete. A restore moves D1 alone: check the rows against UPLOADS and
  ARCHIVES, and after restoring to a point before launch, run the launch
  checklist's `UPDATE` again at once, or the guard would let a wipe
  through. INDEX is not restored either: its documents, the catalog that
  search answers from among them, can record generations the restored
  database has not reached, and the publish pass leaves a document alone
  for a change numbered at or below them.
- R2: republishing the same bytes does not bring an archive back. For 14
  days after its upload, an archive lost from ARCHIVES still has its
  upload in UPLOADS (`uploads/<upload_id>.zip`, the row's `upload_id`);
  copy it back once its size and SHA-256 match the row. Never delete an
  UPLOADS object by hand: a row may still name it.
- The catalog: `/catalog.json` and search answer `503` while INDEX has no
  catalog, except where the edge or search still holds a copy. The log
  names a missing object. The publish pass regenerates it only when
  processing a package change within the size limits ("The catalog's
  size"). At the same or a later generation the stored catalog must
  match the pass's rendering byte for byte. A mismatch leaves the work
  open for another pass. If it persists, compare the stored generation
  and bytes with D1 before recovery.
  Do not overwrite a newer catalog with an older rendering. Preserve the
  existing yank state. An un-yank can be rate limited.
