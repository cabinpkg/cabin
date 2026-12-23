-- Accounts and credentials: users, their external identities, browser
-- sessions and API tokens.

-- The registry-native identity model (README.md, "Accounts and
-- tokens"): users are registry rows, external accounts live
-- in `identities` keyed by (provider, provider_account_id) -
-- provider-neutral in schema, GitHub-only in policy - and packages are
-- keyed by (scope, name), where a scope is a registry entity claimed by
-- proving control of the same-named GitHub account.
CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    created_at TEXT NOT NULL,
    -- Quota class name; the class -> quota map lives in code
    -- (src/quota.rs).
    quota_class TEXT NOT NULL DEFAULT 'default',
    -- Publish token-bucket state, NULL until the user's first publish:
    -- rl_tokens is the remaining fractional token count, rl_updated_at
    -- the Unix epoch milliseconds (as text) of the last successful
    -- take. One bucket per user: every token the user holds draws on
    -- it, so minting more tokens buys no more burst.
    rl_tokens REAL,
    rl_updated_at TEXT,
    -- Exact tallies of the rows the per-user quotas count: packages
    -- with created_by = id, and archive_size summed over revisions with
    -- published_by = id that are not rejected. Every batch that writes
    -- such a row adjusts them in the same transaction
    -- (src/sql/admission.rs, src/sql/quota.rs), so the publish preflight
    -- reads one row instead of the account's whole history
    -- (README.md, "Quota tallies").
    package_count INTEGER NOT NULL DEFAULT 0,
    stored_bytes INTEGER NOT NULL DEFAULT 0,
    -- The account's notification address: the verified primary e-mail
    -- of its GitHub account, read at sign-in (src/notification_email.rs).
    -- NULL until a sign-in reads one, and again once GitHub reports none
    -- the registry can use. Never an identity: accounts stay keyed by
    -- the numeric GitHub id in identities.
    notification_email TEXT
);

-- One row per external account that ever signed in. The numeric
-- provider account id (as text) is the identity; `login_snapshot` is
-- the provider login as of the most recent sign-in, display-only
-- (logins can be renamed and reassigned).
CREATE TABLE identities (
    provider TEXT NOT NULL,
    provider_account_id TEXT NOT NULL,
    login_snapshot TEXT NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users,
    PRIMARY KEY (provider, provider_account_id)
);

-- The operator's own account, pre-promoted so a wipe never resets it
-- to 'default' (src/quota.rs). Keyed by the immutable numeric GitHub
-- id (26405363 = ken-matsui); `login_snapshot` is display-only and
-- refreshed at every sign-in. Sign-in finds this identity and binds
-- to this row instead of creating one, so the class survives.
-- users.id 1 is explicit and deliberate: the operator is user 1, and
-- the rows arrive with their tables so that no sign-in takes the id
-- first.
INSERT INTO users (id, created_at, quota_class)
VALUES (1, '2026-08-27T00:00:00.000Z', 'operator');
INSERT INTO identities (provider, provider_account_id, login_snapshot, user_id)
VALUES ('github', '26405363', 'ken-matsui', 1);

-- One row per live browser sign-in (src/session.rs). The id is random
-- and sealed into the session cookie with the GitHub account id; the
-- session plane authenticates a cookie only while its row exists, so
-- logout deletes exactly that row and a copied cookie stops working
-- with it. expires_at (Unix seconds) is the cookie's own sealed expiry,
-- kept only so the sign-in batch can prune dead rows.
CREATE TABLE browser_sessions (
    id TEXT PRIMARY KEY NOT NULL,
    provider_account_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);

CREATE TABLE tokens (
    id TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users,
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    scopes TEXT NOT NULL,
    -- Canonical toISOString shape, same round-trip CHECK as
    -- expires_at below: created_at is the trustpub ceiling's anchor
    -- (parsed by strftime) AND the auth lookup's not-before bound
    -- (compared lexicographically), and those two views agree only on
    -- canonical text - a parseable non-canonical anchor like a Julian
    -- day string ('+5372750' = year 9997) would satisfy the ceiling
    -- while sorting below the current instant.
    created_at TEXT NOT NULL CHECK (
        length(created_at) = 24
        AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) IS created_at
    ),
    last_used_at TEXT,
    revoked_at TEXT,
    -- Required (non-NULL) for every kind by the shape CHECK
    -- constraints below: no token stands forever. Same ISO-8601 UTC
    -- text shape as created_at
    -- (JS toISOString: fixed-width, so lexicographic comparison is the
    -- ordering): the auth lookup enforces expiry with a string
    -- comparison in SQL. The shape is schema-enforced because the
    -- comparison fails OPEN for a malformed value sorting above the
    -- ISO range (e.g. 'z' > any timestamp = a token that never
    -- expires). length() pins the fixed width, and the strftime
    -- round-trip admits only a value SQLite renders back unchanged -
    -- compared with IS, not =, so an unparsable value's NULL render
    -- is a definite refusal ('2026-99-99...'),
    -- and a normalizable one must re-render byte-identically
    -- (datetime() alone would silently accept '2026-02-31...' as
    -- March 3rd while the lookup compares the stored text; a 24-char
    -- space-separated form parses but re-renders with the 'T').
    -- Deliberately NOT a fixed-width GLOB: D1 caps LIKE/GLOB patterns
    -- at 50 bytes AT EVALUATION, so a digit-position pattern makes
    -- every INSERT into this table fail on D1 with "pattern too
    -- complex" while passing every host-side test - the host suites
    -- pin the D1 limit on their connections so a reintroduction fails
    -- there too (tests/sql_validation/).
    expires_at TEXT CHECK (
        expires_at IS NULL
        OR (
            length(expires_at) = 24
            AND strftime('%Y-%m-%dT%H:%M:%fZ', expires_at) IS expires_at
        )
    ),
    -- NULL is an unlimited token. When set, the token may only perform
    -- write-side operations on packages under exactly this scope; the
    -- refusal is the same uniform 403 as a membership miss.
    scope_limit TEXT,
    -- NULL inherits the owning user's users.quota_class (the session
    -- mint never writes this column). The trustpub exchange persists
    -- its config's granted tier here so the grant rides the
    -- short-lived token instead of rewriting the backing user's
    -- standing class; the auth lookup coalesces token-first.
    quota_class TEXT,
    -- Closed domain like scope_members.role: 'trustpub' tokens are the
    -- short-lived product of a GitHub Actions OIDC exchange, 'session'
    -- tokens are the CLI login's short-lived human credential. Every
    -- kind is machine-minted and expiring; no standing credential
    -- exists, and both mints write the column explicitly (no DEFAULT).
    kind TEXT NOT NULL CHECK (kind IN ('trustpub', 'session')),
    -- Short-lived and exactly one of two shapes is what 'trustpub'
    -- MEANS, and the schema enforces both so a bug in a minting path
    -- cannot widen an exchange into a standing or over-privileged
    -- credential. The publish shape (the config arm) is confined to
    -- its config's scope and carries the config's granted quota
    -- class; the verify shape (the pinned verifier arm) is
    -- unconfined and unclassed - NULL quota_class inherits the
    -- backing user's class - because the verify scope reads the
    -- admin plane and drives the governor, never per-scope writes.
    -- A verify-scoped token still cannot deliver a verdict: the
    -- verdict route takes no registry token at all, only a per-PATCH
    -- OIDC JWT bound to the VERIFIER_AUDIENCE. The expiry sits
    -- within one day of issuance - a CEILING, not the policy; the
    -- exchange sets the real TTL in code, the schema only refuses a
    -- mint that could not belong to any legitimate exchange window.
    -- ifnull makes a malformed created_at anchor fail closed rather
    -- than NULL out of the comparison, and a FORGED far-future anchor
    -- buys nothing: the auth lookup refuses rows before their
    -- created_at, so outrunning the ceiling requires a token that
    -- cannot authenticate until the forged instant arrives.
    CHECK (
        kind != 'trustpub'
        OR (
            expires_at IS NOT NULL
            AND expires_at <=
                ifnull(strftime('%Y-%m-%dT%H:%M:%fZ', created_at, '+1 day'), '')
            AND (
                (
                    scopes = 'publish'
                    AND scope_limit IS NOT NULL AND scope_limit != ''
                    AND quota_class IS NOT NULL
                )
                OR (
                    scopes = 'verify'
                    AND scope_limit IS NULL
                    AND quota_class IS NULL
                )
            )
        )
    ),
    -- The 'session' shape, enforced for the same reason as trustpub's:
    -- a session is the short-lived credential a signed-in human holds,
    -- and a bug in the minting path must not widen it into a standing or
    -- confined credential. Twelve hours is the TTL the mint sets in code
    -- (src/session_tokens.rs); the schema reuses trustpub's one-day
    -- ceiling with the same fail-closed ifnull anchor. The scope set is
    -- publish,yank, with verify only for the operator's own account (the
    -- mint keys it on the seeded operator row, users.id 1), and NULL
    -- quota_class inherits the owning user's class live through the auth
    -- lookup's COALESCE.
    CHECK (
        kind != 'session'
        OR (
            expires_at IS NOT NULL
            AND expires_at <=
                ifnull(strftime('%Y-%m-%dT%H:%M:%fZ', created_at, '+1 day'), '')
            AND scopes IN ('publish,yank', 'publish,yank,verify')
            AND scope_limit IS NULL
            AND quota_class IS NULL
        )
    )
);
