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

## Deployment

One deployment, one top-level `wrangler.jsonc` configuration (no wrangler
environments, no `--env`), running under its final production names while
the registry remains closed to allowlisted maintainers:

| | |
| --- | --- |
| Index domain | `registry.cabinpkg.com` |
| Browser/API origin | `https://cabinpkg.com` (zone route `/api/*`) |
| D1 database | `registry` |
| R2 buckets | `registry-archives`, `registry-uploads`, `registry-download-logs`, `registry-index` |

## Getting a token

The registry's authentication mechanisms are specified in
[`../docs/remote-registry.md`](../docs/remote-registry.md), the
authoritative protocol document: trusted publishing for CI, and
login-session tokens for interactive use. The mutation surface's uniform
`401` carries a `WWW-Authenticate` challenge naming that document's login
URL - the same URL `cabin login` prints. The registry stores only a
token's SHA-256 hash; a minted plaintext is shown exactly once.

Sign-in is restricted to the numeric GitHub user ids listed in
`ALLOWED_GITHUB_IDS` (a plain var in `wrangler.jsonc`); adding a user later
means adding their numeric id there and redeploying. The first sign-in
creates a registry-native user - it additionally requires the GitHub
account to be at least 90 days old (`src/signup.rs`; a younger account
is told the date it becomes eligible) - bound to the GitHub account
through the `identities` table - the numeric id (never the login, which can be renamed
and reassigned) is the external identity, and everything package- or
token-related keys on the registry's own user id.
Sign-in and `cabin login` ask GitHub for the `user:email` scope only, and the registry keeps the
account's verified primary address in `users.notification_email` as the
address for notices about it (`src/notification_email.rs`;
[`../docs/remote-registry.md`](../docs/remote-registry.md),
"Notification address"). The batch that makes an event true - an
account's creation, a revision's archive recorded, a change of a yank
flag, a scope's claim, a member's addition or removal - records the
mail it owes in `notifications`, and the cron sends what is owed
(`src/notifications.rs`; "Notifications" below).
Package names are scoped (`<scope>/<name>`), and publish/yank
authorization is per scope: the token's user must be a member of the
target scope. A scope is claimed from the website
(`https://cabinpkg.com/api/auth/claim/<scope>`) by proving control of the
same-named GitHub account through a dedicated OAuth roundtrip: the
scope must be your own login (lowercased) or an organization you are an
active admin of. The claim freezes the scope string to that account's
**numeric** GitHub id forever - a later GitHub account reusing the
login can never re-claim it, and disputes are handled manually by the
operator. Scope owners manage members through the session API
(members are added by GitHub numeric id and must have signed in once,
and a scope's additions stop at a daily limit,
`quota::SCOPE_GRANT_MAILS_PER_DAY`);
authorization consults only registry-side membership, never a live
GitHub call, and the proof automation is GitHub-only by policy even
though the schema is provider-neutral. Per-package ownership within a
scope is intentionally out of scope: every member can act on every
package under the scope.

## Development

```sh
cargo test                                # host-target unit tests
cargo clippy --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -- -D warnings
cargo kani                                # proof harnesses (`cargo install kani-verifier@=0.68.0 --locked && cargo kani setup`)
(cd proofs && java -XX:+UseParallelGC -jar tla2tools.jar -workers auto -cleanup -config RegistryLifecycle.cfg RegistryLifecycle.tla)  # TLA+ lifecycle model (proofs/README.md: the pinned jar)
(cd .. && CABIN_REGISTRY_SMOKE_TOKEN=cabin_smoke cargo registry-smoke)  # end-to-end, local
```

`cargo registry-smoke` runs two `wrangler dev` instances - one per hostname
role, the website role's only forwarding to the registry role's worker,
which alone opens the local D1, R2 and governor state under `.wrangler/` -
and checks
`/healthz`, the mutation surface's uniform `401` with its byte-identical
`WWW-Authenticate` challenge, the hostname dispatch (no read plane on the
website origin, no API surface on the registry domain), the OAuth and
session planes' refusals and cookie attributes, the read plane's
private-alpha refusals (anonymous and unadmitted callers alike),
claim -> publish -> fetch end to end - the scope-claim flow against a
local GitHub mock (self-claim, org claim, refusals) and membership
management through the session API, then the full publish / yank flow
on the website origin under the just-claimed scope (first publish,
idempotent re-publish, immutability conflict, yank transitions,
artifact checksum) -
and the verification lifecycle (pending -> verify -> resolvable with a
verify-scoped token, plus the reject -> refund -> republish
flow). Prerequisites: `rustup target add wasm32-unknown-unknown`
and Node, then `npm ci --ignore-scripts` in this directory (again after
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
CI gates `.github/workflows/registry.yml`'s jobs on registry-relevant
changes (the `registry` filter in `.github/path-filters.yml`; the build
and Kani jobs on the narrower `registry-build` filter, the TLC jobs on
the narrower `tlc` filter), except `merge-readiness`, which runs the
deploy's migrations gate on every pull request and merge group, so a
stale `migrations-applied` stamp blocks unrelated merges too; a run on
`main` also deploys the Worker (its `deploy-registry` job, which ships
the artifact the secret-free `build-registry-worker` job built), unless a
newer registry-relevant commit superseded it (green, Deploy step
skipped, the newer run deploys) or unapplied D1 migrations block it
(red). A deploy that exits 0 still fails the job unless Cloudflare then
shows the run's tagged version serving all traffic. That deploy never
applies D1 migrations; those stay manual ("Deploys and migrations"
below).


## Operations

What a maintainer needs to change and run the service safely. The
production-specific procedures (where the credentials and the Terraform
state live, how plans are run and backed up) are kept privately by the
operators.

### Who owns what

- `../infra/core` (Terraform): the `cabinpkg.com` zone's DNS records,
  DNSSEC, settings and WAF rules (the `banned_ips` block list and the
  rate-limiting rule included), the D1 database (not its schema or
  rows), the R2 buckets and their lifecycle rules, Email Sending, and
  the billing alerts. An apply puts all of it back to the HCL, so a
  dashboard edit that no pull request carried is undone.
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
edit to make a plan match. While HCP Terraform is unavailable that state
is local to the operator, in the workspace `cabin-core-prod`, which
`versions.tf` requires; the commands that initialize, plan, apply and
back it up are in the operators' private notes.

- Stop at a plan that creates, deletes or replaces anything the change
  did not mean to, that undoes a dashboard edit, that changes an
  existing billing alert's recipient, or that warns that a ruleset's dry
  run failed (the token may lack a permission, and the apply would stop
  halfway); in short, at any surprise.
- After an apply, check what changed, and for a zone change run the
  smoke checks under "Deploys and migrations": an `infra/core` change
  deploys nothing. A new plan must then show no changes. A change that comes
  back after every apply means the API stores something other than what
  the HCL sends: find out why before applying again.
- A failed or interrupted apply can change Cloudflare without recording
  it. Adopt what it created with an `import` block in a pull request,
  never with a second create. R2 lifecycle rules have no import, and
  their create puts the whole rule set again, so planning them again is
  right.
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
before launch, wipe again from `main`'s tree with that branch's
`wrangler.jsonc` (the wipe refuses a binding to a database it no longer
finds) and follow what the wipe prints; after launch, land the
migration file, since `registry-migrate` refuses an applied migration
whose file is gone. `registry-migrate` also refuses an applied file
edited in place: before launch that edit ships through a wipe run from
its pull request's branch, with the new database id and stamp committed
to that pull request; after launch it must be a new file. The stamp
covers the files' content, comments included, so an applied file's prose
records what was true when it was applied; some still cite the retired
`docs/runbook.md`.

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
still the website. `/healthz` answers `200` in every service mode:
monitoring that must notice a tripped breaker reads `/catalog.json` with
a token and treats a `503` with `registry_over_budget` as the signal
(the governor and verifier routes answer in every mode;
`writes_blocked` shows in the alert mail and in
`cargo registry-diagnose`).

### Secrets and provisioning

`wrangler.jsonc` names the Worker secrets and what each is for. Put one
with
`printf '%s' "$VALUE" | node_modules/.bin/wrangler secret put <NAME>`;
`SESSION_SECRET` is `openssl rand -base64 32`, and replacing it signs
every browser out (CLI login tokens stay valid). `ANALYTICS_API_TOKEN`
has only Account Analytics Read on the one account, and
`CACHE_PURGE_TOKEN` only the zone's Cache Purge. Rotate a token by
creating the new one, putting it, and only then deleting the old one.
While `WEBSITE_DEPLOY_HOOK` is set, the cron rebuilds a website whose
catalog is behind (three times per catalog, then it only logs), a
rollback included: delete the secret to keep a website rollback.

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

- Before launch (`meta.launched` = `'false'`) the data is disposable. An
  incompatible storage change (stored metadata, R2 keys, reshaped D1
  columns) wipes the database and the four buckets instead of migrating
  them, and the baseline migration is edited in place.
- From launch (`'true'`) published archives and index state are never
  wiped, changed or deleted, and every format change is a real
  migration. Destructive commands run the launch guard first
  (`cargo registry-launch-guard`), which refuses unless the flag is
  exactly `'false'`.

### Wipes

Before launch only, from the repository root: `cargo registry-wipe`
prints what to stop before it starts and, once it has recreated and
redeployed the registry, the follow-ups in order. A wipe also revokes
every token and browser session, and leaves the governor's Durable
Object alone: its windows count R2 operations Cloudflare has already
billed. Beyond what it prints:

- `infra/core` holds the database, and its state still names the
  deleted one. Before the pull request with the new database id merges,
  an operator applies a refresh-only plan, which drops the deleted
  database from the state. That pull request also adds an `import` block
  taking `cloudflare_d1_database.registry` to `<account id>/<new
  database id>`; once it has merged, the operator applies the import,
  and a later pull request removes the block.
- A wipe that stops while emptying the buckets has not touched the
  database: fix the cause and run it again. One interrupted between the
  database's deletion and its migrations cannot pass the guard: create
  the database if none is left
  (`node_modules/.bin/wrangler d1 create registry`), make the `DB`
  binding name the id `wrangler d1 list` shows, run
  `cargo registry-migrate --remote`, and wipe again.
- Republishing the ports afterwards needs Workers Paid: a publish pass
  over that many packages exceeds the free plan's 50 D1 queries an
  invocation and never completes. A ports upload that failed can leave
  the receipts lock held: reconcile the receipts log
  (`cabin-ports/ports`, `docs/publishing.md`) before dispatching again.
- `cargo registry-wipe --local` resets the local `.wrangler/` state; a
  rerun of the smoke test wants it first.

### Launch checklist

1. A final wipe, so the registry starts without pre-launch data.
2. Flip the flag, once, by hand. From then on wipes refuse:

   ```sh
   node_modules/.bin/wrangler d1 execute DB --remote --command \
     "UPDATE meta SET value = 'true' WHERE key = 'launched'"
   ```

3. Remove the private-alpha labels from `website/`.
4. Decide the access policy: a wider `ALLOWED_GITHUB_IDS`, or open
   sign-up. Reopening anonymous reads is a code change (`Route::is_public`
   in `src/routes.rs`, `auth-required` in `src/documents.rs`), not a data
   flip, and first needs the catalog's corpus scan off the request path
   (`src/sql/packages.rs`). Opening beyond the allowlist (its check is
   in `src/glue/mod.rs`) needs Workers Paid: the free plan's CPU limit
   fails large publishes and downloads, and its Durable Object quotas
   fail the governed paths first.
5. Re-enable the `registry-verify` workflow if the wipe disabled it, and
   dispatch it once.

There is no standing staging environment: rehearse a risky change
(migrations, storage formats, the breaker) on a temporary deployment
under scratch names, made from this directory's `wrangler.jsonc` and
`migrations/`, and tear it down.

### Incidents

`cargo registry-diagnose`, from the repository root, prints the
aggregate state an incident report needs - the stamp, the service mode,
the pipeline's oldest waits, the alert rows, the notification counts,
the deployments, and with `CABIN_REGISTRY_TOKEN` the governor's usage.
That token is the operator's own login-session token (`cabin login`),
the one session that carries the `verify` scope.
`node_modules/.bin/wrangler tail` shows each request's log line; the
dashboard keeps about one request in ten (`head_sampling_rate`). To end
every browser session of an account (a stolen cookie), delete its rows:
`DELETE FROM browser_sessions WHERE provider_account_id = '<github id>'`.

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

A Durable Object admits every billable R2 operation before it is made
(`src/governor.rs`); when it cannot answer, those paths fail closed with
`503 registry_over_budget`. `cargo registry-governor usage` shows the
month's windows. Its limits change only through `wrangler.jsonc` vars
and a deploy, which `cargo check-deploy` checks. The windows cannot be
rebuilt, so:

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
  must not be redeployed around it. Prefer a `git revert` through CI;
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

#### Verification

`registry-verify` verifies the pending versions every five minutes and
on dispatch (`gh workflow run registry-verify.yml`). GitHub's schedule
is best-effort, so the `verification` alert, not the workflow's history,
is what notices a stalled verifier. A version whose name resembles
another's is left pending for the operator: dispatch the workflow with
its `resolve` input, and `resolution` `reject` with a `reason` to refuse
the name. Only the workflow's own OIDC identity can deliver a verdict.
To verify another deployment, set the repository variables
`REGISTRY_VERIFY_ORIGIN` and `REGISTRY_VERIFY_API_ORIGIN` together:
each defaults to production on its own.
`CLAIM_SKELETON_EXEMPT_SCOPES` lets one exact scope past the claim
flow's confusability check: set it just before the legitimate claimant
claims, and empty it afterwards.

#### Notifications

An account's mail is retried for about 64 hours, then given up; one to
a suppressed recipient is given up at once (`src/notifications.rs`); `sent` means the mail service accepted it, and
the dashboard's Email Sending log has the delivery. Once what stopped
the mails is fixed, this has the next pass try the given-up ones again,
leaving alone any that a pass claimed in the last 30 minutes:

```sh
node_modules/.bin/wrangler d1 execute DB --remote --command "
  UPDATE notifications
  SET attempts = 0, attempted_at = NULL, failure = NULL, failed_at = NULL
  WHERE sent_at IS NULL AND failed_at IS NOT NULL
    AND attempted_at <= strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-30 minutes');"
```

A row still retrying waits out its backoff, up to 32 hours, and the
`registry-verify` check reports it from its fourth try; the same
statement with `failed_at IS NULL AND attempts > 0` in place of
`failed_at IS NOT NULL` has the next pass try those rows.

#### Download statistics

Counted from a Logpush job's request logs once `ARCHIVES_ORIGIN` is set;
the job's settings are in `src/download_log.rs`. A job that stops
delivering looks like a registry nobody downloads from, so watch the
job's own health. A file the pass cannot count gets an error row and is
not read again; once the cause is fixed, and while the file is younger
than 14 days, delete its row and a later pass counts it:
`DELETE FROM processed_log_files WHERE key = '<key>' AND status = 'error'`.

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
  through. INDEX is not restored either: its documents can record
  generations the restored database has not reached, and the publish
  pass leaves a document alone for a change numbered at or below them.
- R2: republishing the same bytes does not bring an archive back. For 14
  days after its upload, an archive lost from ARCHIVES still has its
  upload in UPLOADS (`uploads/<upload_id>.zip`, the row's `upload_id`);
  copy it back once its size and SHA-256 match the row. Never delete an
  UPLOADS object by hand: a row may still name it.
