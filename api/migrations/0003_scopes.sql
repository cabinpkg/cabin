-- Scopes and Trusted Publishing: who may publish under which `<scope>/`.

-- A claimed scope: the `<scope>/` prefix of every package name. The
-- proof columns freeze which external account proved control of the
-- same-named provider account at claim time, so a later account reusing
-- the login can never re-claim the string.
CREATE TABLE scopes (
    name TEXT PRIMARY KEY,
    proof_provider TEXT NOT NULL,
    proof_account_id TEXT NOT NULL,
    claimed_at TEXT NOT NULL
);

-- Membership within a scope ('owner' is the admin role). Publish/yank
-- authorization consults only registry state - this table - never a
-- live provider call. The role domain is closed in the schema: the
-- last-owner rule and the owner gate key on the exact 'owner' spelling,
-- and membership disputes are manual SQL - the constraint keeps a
-- hand-run typo from silently widening access or orphaning a scope.
CREATE TABLE scope_members (
    scope_name TEXT NOT NULL REFERENCES scopes,
    user_id INTEGER NOT NULL REFERENCES users,
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    PRIMARY KEY (scope_name, user_id)
);

-- Append-only history of successful claims: one row per grant, written
-- in the claim batch, never updated or deleted. The per-user lifetime
-- claim limit (src/quota.rs, `max_scope_claims_total`) counts these
-- rows, deliberately not `scopes` or `scope_members`: a future release
-- or transfer removes rows there, and giving a name back must never
-- restore claim capacity. No foreign key to `scopes` for the same
-- reason - the history must outlive the scope row.
CREATE TABLE scope_claims (
    scope_name TEXT NOT NULL,
    claimed_by INTEGER NOT NULL REFERENCES users,
    claimed_at TEXT NOT NULL
);
CREATE INDEX scope_claims_claimed_by ON scope_claims (claimed_by);

-- Trusted Publishing (the crates.io RFC 3691 model): one row per
-- (scope, repository, workflow) a scope's owners have registered as
-- allowed to exchange a GitHub Actions OIDC token for a short-lived
-- 'trustpub' registry token. The repository binding is by numeric
-- GitHub ids, never names: owner logins and repository names can be
-- renamed and reassigned, the ids cannot. git_ref / environment are
-- optional extra claims constraints (NULL matches any). quota_class
-- is the tier the exchange grants when it mints, persisted onto the
-- minted token row's tokens.quota_class - never onto the backing
-- user's users.quota_class, so the grant expires with the token
-- instead of upgrading a standing account. No foreign key to scopes:
-- configs are operator/owner data that must survive scope-membership
-- churn, and the seed below predates any claimed scope row.
CREATE TABLE trustpub_configs (
    id INTEGER PRIMARY KEY,
    scope TEXT NOT NULL,
    repository_owner_id INTEGER NOT NULL,
    repository_id INTEGER NOT NULL,
    workflow_filename TEXT NOT NULL,
    git_ref TEXT,
    environment TEXT,
    quota_class TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (scope, repository_id, workflow_filename)
);
CREATE INDEX trustpub_configs_repository
    ON trustpub_configs (repository_owner_id, repository_id);

-- The operator-seeded config for the foundation-ports publishing
-- workflow: the ports tree lives in cabin-ports/ports and its publish
-- workflow (.github/workflows/publish.yml) publishes under the
-- cabin-ports scope from main only. The numeric ids are cabin-ports/ports
-- (1446491029) and the cabin-ports organization (308231483). Exactly one
-- repository may publish the scope.
INSERT INTO trustpub_configs (
    scope, repository_owner_id, repository_id, workflow_filename,
    git_ref, environment, quota_class, created_at
) VALUES (
    'cabin-ports', 308231483, 1446491029, 'publish.yml',
    'refs/heads/main', NULL, 'operator', '2026-08-14T00:00:00.000Z'
);

-- Replay protection for GitHub OIDC JWTs, shared across every
-- audience the registry accepts (GitHub mints jti values unique
-- across audiences): a JWT's jti is consumed exactly once (INSERT
-- into the primary key; the loser of a race fails). NOT NULL is
-- load-bearing on a TEXT primary key: SQLite permits duplicate
-- NULLs in a non-INTEGER PRIMARY KEY, which would exempt a null
-- jti from the once-only rule. expires_at is the end of the
-- JWT's acceptance window (src/trustpub.rs
-- GithubClaims::verifiable_until: the token's `exp` PLUS the
-- verification leeway, Unix seconds) so rows can be pruned once the
-- JWT they name could no longer verify anyway - storing raw `exp`
-- would reopen replay inside the leeway.
CREATE TABLE oidc_used_jtis (
    jti TEXT PRIMARY KEY NOT NULL,
    expires_at INTEGER NOT NULL
);
