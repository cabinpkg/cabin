-- Scope invitations and the history of scope membership.

-- One open invitation per scope and account (src/sql/scopes.rs). It
-- grants nothing: authorization reads scope_members alone, which an
-- accepted invitation writes. The row goes when the invitation is
-- accepted, declined, or revoked, or when its sender is removed from
-- the scope. Past expires_at it can no longer be accepted, and a new
-- invitation replaces it.
CREATE TABLE scope_invitations (
    scope_name TEXT NOT NULL REFERENCES scopes,
    user_id INTEGER NOT NULL REFERENCES users,
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    invited_by INTEGER NOT NULL REFERENCES users,
    created_at TEXT NOT NULL,
    expires_at TEXT NOT NULL,
    PRIMARY KEY (scope_name, user_id)
);
CREATE INDEX scope_invitations_user ON scope_invitations (user_id);

-- Append-only history of each scope's membership: one row per change,
-- written in the change's batch, never updated or deleted. user_id is
-- the account the change is about and actor the account that made it.
-- An invitation that expires records nothing. No foreign key to
-- scopes, like scope_claims: the history must outlive the scope row.
CREATE TABLE scope_member_events (
    id INTEGER PRIMARY KEY,
    scope_name TEXT NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users,
    actor INTEGER NOT NULL REFERENCES users,
    event TEXT NOT NULL CHECK (event IN
        ('claimed', 'invited', 'accepted', 'declined', 'revoked', 'removed')),
    role TEXT NOT NULL CHECK (role IN ('owner', 'member')),
    created_at TEXT NOT NULL
);
CREATE INDEX scope_member_events_scope ON scope_member_events (scope_name);

-- The claims granted before this table. Other earlier changes left no
-- record.
INSERT INTO scope_member_events (scope_name, user_id, actor, event, role, created_at)
    SELECT scope_name, claimed_by, claimed_by, 'claimed', 'owner', claimed_at
    FROM scope_claims ORDER BY claimed_at, scope_name;
