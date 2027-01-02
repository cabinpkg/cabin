//! scopes: the claim flow and membership management. A row enters
//! `scope_members` through [`SEED_CLAIM_OWNER`] or
//! [`ACCEPT_SCOPE_INVITATION`] alone.

statements! {
    /// The claim callback's pre-check: claims are permanent, so an
    /// existing row refuses whoever asks.
    SCOPE_EXISTS = "SELECT COUNT(*) AS n FROM scopes WHERE name = ?1";

    /// Claims a scope, guarded on the claimant's lifetime claim limit:
    /// the count over the append-only `scope_claims` history (`?5` the
    /// claimant, `?6` the class limit), so releasing or transferring a
    /// scope never restores capacity. The claim batch's first three
    /// statements repeat this guard verbatim - the history only grows at
    /// the third, so within the transaction the three always agree - and
    /// each later one inserts only when the statement before it did, so
    /// an over-limit claim suppresses every insert (zero changed rows;
    /// the glue answers the uniform denial).
    ///
    /// The second guard, repeated the same way, is the name-fidelity
    /// refusal the primary key cannot give: `?7` is the requested
    /// scope's skeleton (`crate::names::skeleton`, mirrored as the
    /// `REPLACE` chain - the fold's outputs `l`/`o` are never later
    /// inputs, so the sequential replaces equal the per-character
    /// fold), and an existing *other* scope with that skeleton
    /// suppresses the batch. Running inside the transaction, it closes
    /// the race two confusable claims could otherwise win together
    /// through the preflight read. `name != ?1` keeps the guard blind
    /// to the row this statement inserts, so its repeats in the two
    /// siblings still pass, and leaves an exact-name collision to the
    /// primary key: the loser of a claim race fails the statement,
    /// which rolls back its whole batch - [`SEED_CLAIM_OWNER`] and
    /// [`RECORD_SCOPE_CLAIM`] must run in that same batch, so a lost
    /// race can never seed the loser as an owner of the winner's
    /// scope, and a failed claim can never consume claim capacity. The
    /// glue binds `NULL` for an operator-exempted scope
    /// (`CLAIM_SKELETON_EXEMPT_SCOPES`), which matches nothing.
    CLAIM_SCOPE =
        "INSERT INTO scopes (name, proof_provider, proof_account_id, claimed_at) \
         SELECT ?1, ?2, ?3, ?4 \
         WHERE (SELECT COUNT(*) FROM scope_claims WHERE claimed_by = ?5) < ?6 \
         AND NOT EXISTS (SELECT 1 FROM scopes WHERE name != ?1 AND \
           REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(name, '-', ''), '_', ''), \
                   '1', 'l'), 'i', 'l'), '0', 'o') = ?7)";

    /// Seeds the claiming user as the new scope's first owner, in the
    /// same batch as [`CLAIM_SCOPE`] and under the same two guards.
    SEED_CLAIM_OWNER =
        "INSERT INTO scope_members (scope_name, user_id, role) \
         SELECT ?1, ?2, 'owner' \
         WHERE (SELECT COUNT(*) FROM scope_claims WHERE claimed_by = ?2) < ?3 \
         AND NOT EXISTS (SELECT 1 FROM scopes WHERE name != ?1 AND \
           REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(name, '-', ''), '_', ''), \
                   '1', 'l'), 'i', 'l'), '0', 'o') = ?4)";

    /// Records the granted claim in the append-only history, after its
    /// two siblings (the guards must count the history *before* this
    /// grant, like theirs). Rows here are never
    /// updated or deleted: the lifetime limit counts grants, not
    /// current ownership.
    RECORD_SCOPE_CLAIM =
        "INSERT INTO scope_claims (scope_name, claimed_by, claimed_at) \
         SELECT ?1, ?2, ?3 \
         WHERE (SELECT COUNT(*) FROM scope_claims WHERE claimed_by = ?2) < ?4 \
         AND NOT EXISTS (SELECT 1 FROM scopes WHERE name != ?1 AND \
           REPLACE(REPLACE(REPLACE(REPLACE(REPLACE(name, '-', ''), '_', ''), \
                   '1', 'l'), 'i', 'l'), '0', 'o') = ?5)";

    /// Records a granted claim in the membership history. It runs
    /// directly after [`RECORD_SCOPE_CLAIM`] in the claim's batch, and
    /// does nothing unless that recorded the claim.
    RECORD_CLAIM_EVENT =
        "INSERT INTO scope_member_events \
           (scope_name, user_id, actor, event, role, created_at) \
         SELECT ?1, ?2, ?2, 'claimed', 'owner', ?3 WHERE (SELECT changes()) = 1";

    /// Every claimed scope name, for the claim callback's preflight
    /// skeleton confusability refusal (the in-batch guard in
    /// [`CLAIM_SCOPE`] is what closes the race). Scopes are few; the
    /// breaker's `d1_rows_read_day` budget is the tripwire if that
    /// stops holding.
    LIST_SCOPE_NAMES = "SELECT name FROM scopes ORDER BY name";

    /// Whether the user holds the `owner` role in the scope: the gate on
    /// every endpoint under `/api/v1/user/scopes/`. A scope that does not
    /// exist has no owners, so nonexistent and foreign scopes answer
    /// identically, mirroring [`SCOPE_MEMBERSHIP`](super::packages::SCOPE_MEMBERSHIP).
    SCOPE_OWNER_MEMBERSHIP =
        "SELECT COUNT(*) AS n FROM scope_members \
         WHERE scope_name = ?1 AND user_id = ?2 AND role = 'owner'";

    /// The members listing, resolved back to the external identity the
    /// management API speaks (the provider bind is policy's `github`).
    /// Ordered by the stable registry user id for determinism.
    LIST_SCOPE_MEMBERS =
        "SELECT i.provider_account_id, i.login_snapshot, sm.role \
         FROM scope_members sm \
         JOIN identities i ON i.user_id = sm.user_id AND i.provider = ?2 \
         WHERE sm.scope_name = ?1 ORDER BY sm.user_id";

    /// One member's current role, if any (shapes the invite and remove
    /// responses).
    SCOPE_MEMBER_ROLE =
        "SELECT role FROM scope_members WHERE scope_name = ?1 AND user_id = ?2";

    /// Invites account `?2` to scope `?1` with role `?3`, sent by `?4`
    /// at `?5` and open until `?5` moved by `?6`. An invitation still
    /// open keeps its role and its end; an expired one is replaced.
    /// Nothing is written for an account that is a member already, nor
    /// once the scope's invitations of the UTC day of `?5` owe `?7`
    /// mails (`quota::SCOPE_GRANT_MAILS_PER_DAY`):
    /// [`NOTIFY_INVITATION`](super::notifications::NOTIFY_INVITATION)
    /// records them in this statement's batch, under an event that
    /// begins with the scope and the time, so no concurrent request
    /// passes the bound. Nothing is written either unless `?4` is still
    /// an owner and its browser session `?8` still stands at `?5`.
    INVITE_SCOPE_MEMBER =
        "INSERT INTO scope_invitations \
           (scope_name, user_id, role, invited_by, created_at, expires_at) \
         SELECT ?1, ?2, ?3, ?4, ?5, strftime('%Y-%m-%dT%H:%M:%fZ', ?5, ?6) \
         WHERE NOT EXISTS (SELECT 1 FROM scope_members \
                           WHERE scope_name = ?1 AND user_id = ?2) \
         AND (SELECT COUNT(*) FROM notifications \
              WHERE kind = 'member_invited' \
              AND event >= ?1 || '@' || substr(?5, 1, 11) \
              AND event < ?1 || '@' || substr(?5, 1, 10) || 'U') < ?7 \
         AND EXISTS (SELECT 1 FROM scope_members \
                     WHERE scope_name = ?1 AND user_id = ?4 AND role = 'owner') \
         AND EXISTS (SELECT 1 FROM browser_sessions \
                     WHERE id = ?8 AND expires_at > unixepoch(?5)) \
         ON CONFLICT (scope_name, user_id) DO UPDATE SET \
           role = excluded.role, invited_by = excluded.invited_by, \
           created_at = excluded.created_at, expires_at = excluded.expires_at \
         WHERE scope_invitations.expires_at <= excluded.created_at";

    /// Records the invitation [`INVITE_SCOPE_MEMBER`] wrote, directly
    /// after it in one batch, and nothing if it wrote none.
    RECORD_INVITATION_EVENT =
        "INSERT INTO scope_member_events \
           (scope_name, user_id, actor, event, role, created_at) \
         SELECT scope_name, user_id, invited_by, 'invited', role, created_at \
         FROM scope_invitations \
         WHERE scope_name = ?1 AND user_id = ?2 AND (SELECT changes()) = 1";

    /// Account `?2`'s invitation to scope `?1` that has not expired at
    /// `?3`.
    SCOPE_INVITATION =
        "SELECT role, invited_by, expires_at FROM scope_invitations \
         WHERE scope_name = ?1 AND user_id = ?2 AND expires_at > ?3";

    /// A scope's invitations that have not expired at `?3`, resolved
    /// to the external identities under provider `?2`.
    LIST_SCOPE_INVITATIONS =
        "SELECT i.provider_account_id, i.login_snapshot, si.role, \
                b.login_snapshot AS invited_by, si.created_at, si.expires_at \
         FROM scope_invitations si \
         JOIN identities i ON i.user_id = si.user_id AND i.provider = ?2 \
         JOIN identities b ON b.user_id = si.invited_by AND b.provider = ?2 \
         WHERE si.scope_name = ?1 AND si.expires_at > ?3 ORDER BY si.user_id";

    /// The invitations account `?1` can accept at `?3`: not expired,
    /// and sent by an account that is still an owner of the scope.
    LIST_USER_INVITATIONS =
        "SELECT si.scope_name, si.role, b.login_snapshot AS invited_by, \
                si.created_at, si.expires_at \
         FROM scope_invitations si \
         JOIN identities b ON b.user_id = si.invited_by AND b.provider = ?2 \
         WHERE si.user_id = ?1 AND si.expires_at > ?3 \
         AND EXISTS (SELECT 1 FROM scope_members m WHERE m.scope_name = si.scope_name \
                     AND m.user_id = si.invited_by AND m.role = 'owner') \
         ORDER BY si.scope_name";

    /// Makes account `?2` a member of scope `?1` under its invitation:
    /// only while that invitation names role `?3` and sender `?4`, the
    /// ones the account accepts, has not expired at `?5`, its sender is
    /// still an owner, and browser session `?6`, the account's own,
    /// still stands at `?5`.
    ACCEPT_SCOPE_INVITATION =
        "INSERT OR IGNORE INTO scope_members (scope_name, user_id, role) \
         SELECT si.scope_name, si.user_id, si.role FROM scope_invitations si \
         WHERE si.scope_name = ?1 AND si.user_id = ?2 AND si.role = ?3 \
         AND si.invited_by = ?4 AND si.expires_at > ?5 \
         AND EXISTS (SELECT 1 FROM scope_members m WHERE m.scope_name = ?1 \
                     AND m.user_id = si.invited_by AND m.role = 'owner') \
         AND EXISTS (SELECT 1 FROM browser_sessions \
                     WHERE id = ?6 AND expires_at > unixepoch(?5))";

    /// Records the acceptance at `?3`, directly after
    /// [`ACCEPT_SCOPE_INVITATION`] in one batch, and nothing if that
    /// added no member.
    RECORD_ACCEPT_EVENT =
        "INSERT INTO scope_member_events \
           (scope_name, user_id, actor, event, role, created_at) \
         SELECT scope_name, user_id, user_id, 'accepted', role, ?3 \
         FROM scope_invitations \
         WHERE scope_name = ?1 AND user_id = ?2 AND (SELECT changes()) = 1";

    /// Records that account `?2` declines its invitation to scope `?1`
    /// at `?3`: only one not expired, and while its browser session
    /// `?4` stands.
    RECORD_DECLINE_EVENT =
        "INSERT INTO scope_member_events \
           (scope_name, user_id, actor, event, role, created_at) \
         SELECT scope_name, user_id, user_id, 'declined', role, ?3 \
         FROM scope_invitations \
         WHERE scope_name = ?1 AND user_id = ?2 AND expires_at > ?3 \
         AND EXISTS (SELECT 1 FROM browser_sessions \
                     WHERE id = ?4 AND expires_at > unixepoch(?3))";

    /// Records that owner `?3` revokes account `?2`'s invitation to
    /// scope `?1` at `?4`: only one not expired, and while `?3` is an
    /// owner and its browser session `?5` stands.
    RECORD_REVOKE_EVENT =
        "INSERT INTO scope_member_events \
           (scope_name, user_id, actor, event, role, created_at) \
         SELECT scope_name, user_id, ?3, 'revoked', role, ?4 \
         FROM scope_invitations \
         WHERE scope_name = ?1 AND user_id = ?2 AND expires_at > ?4 \
         AND EXISTS (SELECT 1 FROM scope_members \
                     WHERE scope_name = ?1 AND user_id = ?3 AND role = 'owner') \
         AND EXISTS (SELECT 1 FROM browser_sessions \
                     WHERE id = ?5 AND expires_at > unixepoch(?4))";

    /// Removes the invitation that the statement directly before it in
    /// the batch accepted, declined, or revoked, as that one's event
    /// records.
    DELETE_SCOPE_INVITATION =
        "DELETE FROM scope_invitations \
         WHERE scope_name = ?1 AND user_id = ?2 AND (SELECT changes()) = 1";

    /// Records the removal of member `?2` from scope `?1` by `?3` at
    /// `?5`, with the role it had. It runs directly before
    /// [`REMOVE_SCOPE_MEMBER`] in one batch, under the same guard
    /// (`?4` the session), so the two write together or not at all.
    RECORD_REMOVE_EVENT =
        "INSERT INTO scope_member_events \
           (scope_name, user_id, actor, event, role, created_at) \
         SELECT scope_name, user_id, ?3, 'removed', role, ?5 \
         FROM scope_members WHERE scope_name = ?1 AND user_id = ?2 \
         AND (role != 'owner' OR \
              (SELECT COUNT(*) FROM scope_members \
               WHERE scope_name = ?1 AND role = 'owner') > 1) \
         AND EXISTS (SELECT 1 FROM scope_members \
                     WHERE scope_name = ?1 AND user_id = ?3 AND role = 'owner') \
         AND EXISTS (SELECT 1 FROM browser_sessions \
                     WHERE id = ?4 AND expires_at > unixepoch(?5))";

    /// Removes a member unless that would leave the scope ownerless: the
    /// last-owner rule is enforced inside the statement, so concurrent
    /// removals cannot race past it. Nothing is removed either unless
    /// `?3` is still an owner and its browser session `?4` still stands
    /// at `?5`.
    REMOVE_SCOPE_MEMBER =
        "DELETE FROM scope_members WHERE scope_name = ?1 AND user_id = ?2 \
         AND (role != 'owner' OR \
              (SELECT COUNT(*) FROM scope_members \
               WHERE scope_name = ?1 AND role = 'owner') > 1) \
         AND EXISTS (SELECT 1 FROM scope_members \
                     WHERE scope_name = ?1 AND user_id = ?3 AND role = 'owner') \
         AND EXISTS (SELECT 1 FROM browser_sessions \
                     WHERE id = ?4 AND expires_at > unixepoch(?5))";

    /// Records, as revoked by `?3` at `?4`, the open invitations to
    /// scope `?1` sent by `?2`, which is no longer an owner: they ended
    /// with its ownership, and a later return to the scope must not
    /// revive them. It runs in a removal's batch.
    RECORD_LAPSED_INVITATION_EVENTS =
        "INSERT INTO scope_member_events \
           (scope_name, user_id, actor, event, role, created_at) \
         SELECT scope_name, user_id, ?3, 'revoked', role, ?4 \
         FROM scope_invitations \
         WHERE scope_name = ?1 AND invited_by = ?2 AND expires_at > ?4 \
         AND NOT EXISTS (SELECT 1 FROM scope_members \
                         WHERE scope_name = ?1 AND user_id = ?2 AND role = 'owner')";

    /// Removes those invitations, expired ones too, directly after
    /// [`RECORD_LAPSED_INVITATION_EVENTS`].
    DELETE_LAPSED_INVITATIONS =
        "DELETE FROM scope_invitations WHERE scope_name = ?1 AND invited_by = ?2 \
         AND NOT EXISTS (SELECT 1 FROM scope_members \
                         WHERE scope_name = ?1 AND user_id = ?2 AND role = 'owner')";

    /// A scope's newest `?3` membership events, newest first, with the
    /// account and the actor resolved under provider `?2`.
    LIST_SCOPE_HISTORY =
        "SELECT e.event, e.role, e.created_at, \
                u.provider_account_id, u.login_snapshot, \
                a.provider_account_id AS actor_account_id, a.login_snapshot AS actor_login \
         FROM scope_member_events e \
         JOIN identities u ON u.user_id = e.user_id AND u.provider = ?2 \
         JOIN identities a ON a.user_id = e.actor AND a.provider = ?2 \
         WHERE e.scope_name = ?1 ORDER BY e.id DESC LIMIT ?3";
}
