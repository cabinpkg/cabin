//! Executed-semantics tests for `src/sql/scopes.rs`: the claim flow
//! and membership management.

use cabin_api_worker::{names, sql};

use crate::common::{
    Limits, Op, accept, admit_new, authorize, count, decline, fresh_upload_id, invite,
    migrated_connection, remove, revoke, rows, seed_scope_collision, sign_in_session,
};

/// One claim's write, modeled on how the claim callback runs it: the
/// four statements inside one transaction (a D1 batch), aborting at
/// the first failure the way D1 aborts and rolls back a batch. The
/// error comes back to the caller because the scope insert's failure
/// is load-bearing: it is what makes the loser of a claim race roll
/// back seedless. `Ok(applied)` mirrors the glue's zero-changed-rows
/// read on the scope insert - an over-limit claim suppresses every
/// statement and refuses in-band. The skeleton bind mirrors the
/// glue's: the scope's fold, `NULL` when the operator exempted it.
fn claim(
    conn: &rusqlite::Connection,
    scope: &str,
    account_id: &str,
    user_id: i64,
    now: &str,
    limit: i64,
) -> rusqlite::Result<bool> {
    claim_with_skeleton(
        conn,
        scope,
        Some(&names::skeleton(scope)),
        account_id,
        user_id,
        now,
        limit,
    )
}

fn claim_with_skeleton(
    conn: &rusqlite::Connection,
    scope: &str,
    skeleton: Option<&str>,
    account_id: &str,
    user_id: i64,
    now: &str,
    limit: i64,
) -> rusqlite::Result<bool> {
    let tx = conn.unchecked_transaction()?;
    let applied = tx.execute(
        sql::CLAIM_SCOPE,
        rusqlite::params![scope, "github", account_id, now, user_id, limit, skeleton],
    )?;
    tx.execute(
        sql::SEED_CLAIM_OWNER,
        rusqlite::params![scope, user_id, limit, skeleton],
    )?;
    tx.execute(
        sql::RECORD_SCOPE_CLAIM,
        rusqlite::params![scope, user_id, now, limit, skeleton],
    )?;
    tx.execute(
        sql::RECORD_CLAIM_EVENT,
        rusqlite::params![scope, user_id, now],
    )?;
    tx.commit()?;
    Ok(applied > 0)
}

fn member_role(conn: &rusqlite::Connection, scope: &str, user_id: i64) -> Option<String> {
    conn.query_row(
        sql::SCOPE_MEMBER_ROLE,
        rusqlite::params![scope, user_id],
        |row| row.get(0),
    )
    .map(Some)
    .or_else(|err| match err {
        rusqlite::Error::QueryReturnedNoRows => Ok(None),
        other => Err(other),
    })
    .expect("member role")
}

#[test]
fn a_claim_seeds_its_owner_and_a_lost_race_fails_seedless() {
    let conn = migrated_connection();
    conn.execute_batch(
        "INSERT INTO users (id, created_at) VALUES (2, '2026-07-15T00:00:00.000Z'),
                                                   (3, '2026-07-15T00:00:00.000Z');",
    )
    .expect("seed users");

    let applied =
        claim(&conn, "fmtlib", "7280970", 2, "2026-07-15T00:00:00.000Z", 3).expect("winning claim");
    assert!(applied);
    assert_eq!(member_role(&conn, "fmtlib", 2), Some("owner".to_owned()));

    // The claim callback pre-checks SCOPE_EXISTS, but the write must
    // stay correct without it: a claim that lost the race between the
    // pre-check and the batch fails the primary-key insert - even with
    // byte-identical proof and timestamp, the collision two same-instant
    // admins of one org produce - which aborts and rolls back its
    // batch, so the loser never becomes an owner and the winner's row
    // is untouched.
    let lost = claim(&conn, "fmtlib", "7280970", 3, "2026-07-15T00:00:00.000Z", 3);
    assert!(lost.is_err(), "a second claim must fail the insert");
    assert_eq!(member_role(&conn, "fmtlib", 3), None);
    // The rollback covers the claim-history insert too: a failed claim
    // never consumes claim capacity.
    assert_eq!(
        count(&conn, "scope_claims"),
        1,
        "only the winner's claim is on record"
    );
    assert_eq!(count(&conn, "scope_member_events"), 1);
    let (proof, claimed_at): (String, String) = conn
        .query_row(
            "SELECT proof_account_id, claimed_at FROM scopes WHERE name = 'fmtlib'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("scope row");
    assert_eq!(proof, "7280970");
    assert_eq!(claimed_at, "2026-07-15T00:00:00.000Z");
    assert_eq!(
        count(&conn, "scope_members"),
        1,
        "the winner stays the sole owner"
    );

    // SCOPE_EXISTS is the pre-check the callback's refusal rests on.
    for (scope, expected) in [("fmtlib", 1), ("ghost", 0)] {
        let n: i64 = conn
            .query_row(sql::SCOPE_EXISTS, [scope], |row| row.get(0))
            .expect("scope exists");
        assert_eq!(n, expected, "scope: {scope}");
    }
}

#[test]
fn the_lifetime_claim_limit_counts_history_not_ownership() {
    let conn = migrated_connection();
    conn.execute_batch(
        "INSERT INTO users (id, created_at) VALUES (2, '2026-07-15T00:00:00.000Z'),
                                                   (3, '2026-07-15T00:00:00.000Z');",
    )
    .expect("seed users");
    let now = "2026-07-15T00:00:00.000Z";

    // The default class's lifetime capacity: three grants land...
    for (scope, account_id) in [("one", "10"), ("two", "20"), ("three", "30")] {
        assert!(
            claim(&conn, scope, account_id, 2, now, 3).expect("claim under the limit"),
            "scope: {scope}"
        );
    }
    // ...and the fourth refuses in-band: every statement of the batch
    // repeats the guard, so nothing is inserted anywhere.
    assert!(!claim(&conn, "four", "40", 2, now, 3).expect("over-limit claim still executes"));
    for (table, expected) in [("scopes", 3), ("scope_members", 3), ("scope_claims", 3)] {
        assert_eq!(count(&conn, table), expected, "table: {table}");
    }
    assert_eq!(member_role(&conn, "four", 2), None);

    // Releasing scopes (operator surgery; there is no release or
    // transfer endpoint) never restores capacity: the append-only
    // history outlives the `scopes` rows.
    conn.execute_batch(
        "DELETE FROM scope_members WHERE scope_name IN ('one', 'two');
         DELETE FROM scopes WHERE name IN ('one', 'two');",
    )
    .expect("release two scopes");
    assert!(!claim(&conn, "five", "50", 2, now, 3).expect("claim after release"));

    // The limit is per user: another account's capacity is untouched,
    // and a re-claim of a released name spends the new claimant's.
    assert!(claim(&conn, "one", "10", 3, now, 3).expect("another user's claim"));

    // The usage read reports the history count the guard enforces.
    for (user, expected) in [(2, 3), (3, 1)] {
        let n: i64 = conn
            .query_row(sql::USER_SCOPE_CLAIM_COUNT, [user], |row| row.get(0))
            .expect("claim count");
        assert_eq!(n, expected, "user: {user}");
    }
}

/// The confusability guard runs inside the batch, so a claim whose
/// skeleton matches an already-claimed scope refuses in-band however
/// it got past the preflight read - the two-OAuth-roundtrip race -
/// and writes nothing anywhere. The SQL fold is pinned to the Rust
/// one through the same examples `names::skeleton` is tested with.
#[test]
fn a_confusable_claim_refuses_inside_the_batch() {
    let conn = migrated_connection();
    conn.execute_batch(
        "INSERT INTO users (id, created_at) VALUES (2, '2026-07-15T00:00:00.000Z'),
                                                   (3, '2026-07-15T00:00:00.000Z');",
    )
    .expect("seed users");
    let now = "2026-07-15T00:00:00.000Z";
    assert!(claim(&conn, "fmtlib", "10", 2, now, 10).expect("first claim"));
    assert!(claim(&conn, "zolog", "20", 2, now, 10).expect("second claim"));

    for confusable in ["fmtl1b", "f-mt-lib", "fmtl-ib", "z0log"] {
        assert!(
            !claim(&conn, confusable, "30", 3, now, 10).expect("confusable claim executes"),
            "scope: {confusable}"
        );
    }
    for (table, expected) in [("scopes", 2), ("scope_members", 2), ("scope_claims", 2)] {
        assert_eq!(count(&conn, table), expected, "table: {table}");
    }
    // A different skeleton is not confusable.
    assert!(claim(&conn, "fmts", "40", 3, now, 10).expect("distinct claim"));
    // The operator exemption binds no skeleton, which skips the guard.
    assert!(claim_with_skeleton(&conn, "fmtl1b", None, "30", 3, now, 10).expect("exempt claim"));
    assert_eq!(member_role(&conn, "fmtl1b", 3), Some("owner".to_owned()));
}

/// The reverse order pins the SQL fold itself: here the *stored* name
/// carries the digit, hyphen or underscore, so only the `REPLACE`
/// chain - not the Rust fold of the candidate - can connect the two.
/// Each case starts from a fresh database, so an earlier refusal
/// cannot mask a missing fold, and a refusal leaves every table as the
/// stored claim left it.
#[test]
fn the_sql_fold_matches_stored_digits_hyphens_and_underscores() {
    for (stored, candidate) in [
        ("fmtl1b", "fmtlib"),
        ("fmt-lib", "fmtlib"),
        ("fmt_lib", "fmtlib"),
        ("z0log", "zolog"),
    ] {
        let conn = migrated_connection();
        conn.execute_batch(
            "INSERT INTO users (id, created_at) VALUES (2, '2026-07-15T00:00:00.000Z'),
                                                       (3, '2026-07-15T00:00:00.000Z');",
        )
        .expect("seed users");
        let now = "2026-07-15T00:00:00.000Z";
        assert!(
            claim(&conn, stored, "10", 2, now, 10).expect("stored claim"),
            "stored: {stored}"
        );
        assert!(
            !claim(&conn, candidate, "30", 3, now, 10).expect("confusable claim executes"),
            "stored: {stored}, candidate: {candidate}"
        );
        for table in ["scopes", "scope_members", "scope_claims"] {
            assert_eq!(count(&conn, table), 1, "stored: {stored}, table: {table}");
        }
    }
}

const NOW: &str = "2026-07-16T00:00:00.000Z";

const MONA: i64 = 2;
const OCTOCAT: i64 = 3;
const HUBOT: i64 = 4;

/// Three signed-in accounts, and the scope `fmtlib` claimed by
/// [`MONA`].
fn claimed_scope() -> rusqlite::Connection {
    let conn = migrated_connection();
    conn.execute_batch(
        "INSERT INTO users (id, created_at) VALUES (2, '2026-07-15T00:00:00.000Z'),
                                                   (3, '2026-07-15T00:00:00.000Z'),
                                                   (4, '2026-07-15T00:00:00.000Z');
         INSERT INTO identities (provider, provider_account_id, login_snapshot, user_id)
           VALUES ('github', '424242', 'mona', 2),
                  ('github', '583231', 'octocat', 3),
                  ('github', '480938', 'hubot', 4);",
    )
    .expect("seed users");
    claim(
        &conn,
        "fmtlib",
        "7280970",
        MONA,
        "2026-07-15T00:00:00.000Z",
        3,
    )
    .expect("claim");
    conn
}

/// `user` joins `fmtlib` through an invitation from `by`.
fn join(conn: &rusqlite::Connection, user: i64, role: &str, by: i64) {
    assert_eq!(invite(conn, "fmtlib", user, role, by, NOW)[..2], [1, 1]);
    let session = sign_in_session(conn, user);
    assert_eq!(
        accept(conn, "fmtlib", user, role, by, &session, NOW)[..3],
        [1, 1, 1]
    );
}

fn owner_gate(conn: &rusqlite::Connection, user: i64) -> i64 {
    conn.query_row(
        sql::SCOPE_OWNER_MEMBERSHIP,
        rusqlite::params!["fmtlib", user],
        |row| row.get(0),
    )
    .expect("owner gate")
}

fn backing_owner(conn: &rusqlite::Connection) -> Option<i64> {
    let mut statement = conn.prepare(sql::TRUSTPUB_BACKING_OWNER).expect("prepare");
    let mut rows = statement.query(["fmtlib"]).expect("query");
    rows.next()
        .expect("row")
        .map(|row| row.get(0).expect("user id"))
}

/// The history, oldest first: event, role, account, actor.
fn history(conn: &rusqlite::Connection) -> Vec<String> {
    let mut statement = conn.prepare(sql::LIST_SCOPE_HISTORY).expect("prepare");
    let mut events: Vec<String> = statement
        .query_map(rusqlite::params!["fmtlib", "github", 100], |row| {
            Ok(format!(
                "{} {} {} by {}",
                row.get::<_, String>("event")?,
                row.get::<_, String>("role")?,
                row.get::<_, String>("login_snapshot")?,
                row.get::<_, String>("actor_login")?,
            ))
        })
        .expect("history")
        .collect::<Result<_, _>>()
        .expect("events");
    events.reverse();
    events
}

/// A pending invitation is no membership: it passes no gate, admits no
/// publish, backs no token, and does not count as an owner.
#[test]
fn a_pending_invitation_grants_nothing() {
    let conn = claimed_scope();
    let stamp = NOW;
    // A token of hubot's from before it left the scope.
    authorize(&conn, 4.0, "fmtlib", stamp);
    conn.execute("DELETE FROM scope_members WHERE user_id = 4", [])
        .expect("leave the scope");
    let upload_id = fresh_upload_id();
    let op = Op {
        user: 4.0,
        class: "default",
        scope: "fmtlib",
        name: "fmt",
        version: "1.0.0",
        revision: "cc",
        metadata: "{}",
        size: 10.0,
        opt_in: false,
        skip_existing: false,
        stamp,
        upload_id: &upload_id,
    };

    assert_eq!(
        invite(&conn, "fmtlib", HUBOT, "owner", MONA, NOW),
        [1, 1, 2]
    );
    assert_eq!(member_role(&conn, "fmtlib", HUBOT), None);
    assert_eq!(owner_gate(&conn, HUBOT), 0);
    let member: i64 = conn
        .query_row(
            sql::SCOPE_MEMBERSHIP,
            rusqlite::params!["fmtlib", HUBOT],
            |row| row.get(0),
        )
        .expect("membership");
    assert_eq!(member, 0);
    assert!(
        admit_new(&conn, &op, &Limits::of("default"))
            .iter()
            .all(|(changed, _)| *changed == 0)
    );
    let mona = sign_in_session(&conn, MONA);
    assert_eq!(
        remove(&conn, "fmtlib", MONA, MONA, &mona, NOW),
        [0; 5],
        "the only owner"
    );

    let hubot = sign_in_session(&conn, HUBOT);
    assert_eq!(
        accept(&conn, "fmtlib", HUBOT, "owner", MONA, &hubot, NOW)[0],
        1
    );
    assert_eq!(owner_gate(&conn, HUBOT), 1);
    assert_eq!(admit_new(&conn, &op, &Limits::of("default"))[0].0, 1);
}

/// The claimant who left a scope backs its trusted publishing again only
/// once it has accepted an invitation back.
#[test]
fn a_former_claimant_backs_the_scope_again_only_after_accepting() {
    let conn = claimed_scope();
    join(&conn, HUBOT, "owner", MONA);
    assert_eq!(backing_owner(&conn), Some(MONA));
    let hubot = sign_in_session(&conn, HUBOT);
    assert_eq!(remove(&conn, "fmtlib", MONA, HUBOT, &hubot, NOW)[1], 1);
    assert_eq!(backing_owner(&conn), None);

    assert_eq!(invite(&conn, "fmtlib", MONA, "owner", HUBOT, NOW)[0], 1);
    assert_eq!(backing_owner(&conn), None);
    assert_eq!(member_role(&conn, "fmtlib", MONA), None);

    let mona = sign_in_session(&conn, MONA);
    assert_eq!(
        accept(&conn, "fmtlib", MONA, "owner", HUBOT, &mona, NOW)[0],
        1
    );
    assert_eq!(backing_owner(&conn), Some(MONA));
}

/// Nothing is written by an acceptance unless the invitation it names
/// still stands, its sender still owns the scope, and the accepting
/// account's session still stands.
#[test]
fn an_acceptance_needs_a_standing_invitation_and_session() {
    // Seven days after NOW, to the millisecond.
    const END: &str = "2026-07-23T00:00:00.000Z";
    let refused = |lapse: &str, user: i64, role: &str, inviter: i64, now: &str| {
        let conn = claimed_scope();
        join(&conn, OCTOCAT, "owner", MONA);
        assert_eq!(invite(&conn, "fmtlib", HUBOT, "member", MONA, NOW)[0], 1);
        let session = sign_in_session(&conn, user);
        conn.execute_batch(lapse).expect("lapse");
        let events = count(&conn, "scope_member_events");
        assert_eq!(
            accept(&conn, "fmtlib", user, role, inviter, &session, now),
            [0; 4],
            "{lapse} {user} {role} {inviter} {now}"
        );
        assert_eq!(member_role(&conn, "fmtlib", HUBOT), None);
        assert_eq!(count(&conn, "scope_member_events"), events);
    };
    // Past the end, for an account with no invitation, and naming
    // another role or sender than the invitation's.
    refused("", HUBOT, "member", MONA, END);
    refused("", HUBOT, "owner", MONA, NOW);
    refused("", HUBOT, "member", OCTOCAT, NOW);
    for lapse in [
        "DELETE FROM scope_invitations",
        "UPDATE scope_members SET role = 'member' WHERE user_id = 2",
        "DELETE FROM scope_members WHERE user_id = 2",
        "DELETE FROM browser_sessions",
        "UPDATE browser_sessions SET expires_at = 1",
    ] {
        refused(lapse, HUBOT, "member", MONA, NOW);
    }

    let conn = claimed_scope();
    assert_eq!(invite(&conn, "fmtlib", HUBOT, "member", MONA, NOW)[0], 1);
    let octocat = sign_in_session(&conn, OCTOCAT);
    assert_eq!(
        accept(&conn, "fmtlib", OCTOCAT, "member", MONA, &octocat, NOW),
        [0; 4],
        "another account"
    );
    let hubot = sign_in_session(&conn, HUBOT);
    let last = "2026-07-22T23:59:59.999Z";
    assert_eq!(
        accept(&conn, "fmtlib", HUBOT, "member", MONA, &hubot, last),
        [1, 1, 1, 2]
    );
    assert_eq!(
        accept(&conn, "fmtlib", HUBOT, "member", MONA, &hubot, last),
        [0; 4],
        "twice"
    );
    let mona = sign_in_session(&conn, MONA);
    assert_eq!(revoke(&conn, "fmtlib", HUBOT, MONA, &mona, last), [0; 2]);
    assert_eq!(decline(&conn, "fmtlib", HUBOT, &hubot, last), [0; 2]);
}

/// An owner sees the invitations that have not expired, and an invited
/// account only those it can accept.
#[test]
fn the_listings_hold_the_invitations_that_still_stand() {
    let conn = claimed_scope();
    join(&conn, OCTOCAT, "owner", MONA);
    assert_eq!(invite(&conn, "fmtlib", HUBOT, "member", OCTOCAT, NOW)[0], 1);
    let listed = |statement: &str, subject: &dyn rusqlite::ToSql, now: &str, columns: &[&str]| {
        conn.prepare(statement)
            .expect("prepare")
            .query_map(rusqlite::params![subject, "github", now], |row| {
                columns
                    .iter()
                    .map(|&name| row.get::<_, String>(name))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .expect("list")
            .collect::<rusqlite::Result<Vec<_>>>()
            .expect("invitation fields")
    };
    let sent = |scope: &str, now| {
        listed(
            sql::LIST_SCOPE_INVITATIONS,
            &scope,
            now,
            &[
                "provider_account_id",
                "login_snapshot",
                "role",
                "invited_by",
                "created_at",
                "expires_at",
            ],
        )
    };
    let received = |user: i64, now| {
        listed(
            sql::LIST_USER_INVITATIONS,
            &user,
            now,
            &[
                "scope_name",
                "role",
                "invited_by",
                "created_at",
                "expires_at",
            ],
        )
    };
    let end = "2026-07-23T00:00:00.000Z";
    let invitation = [["480938", "hubot", "member", "octocat", NOW, end]];
    assert!(sent("elsewhere", NOW).is_empty());
    assert!(received(MONA, NOW).is_empty());
    let last = "2026-07-22T23:59:59.999Z";
    for at in [NOW, last] {
        assert_eq!(sent("fmtlib", at), invitation);
        assert_eq!(
            received(HUBOT, at),
            [["fmtlib", "member", "octocat", NOW, end]]
        );
    }
    assert!(sent("fmtlib", end).is_empty());
    assert!(received(HUBOT, end).is_empty());

    // Ownership of another scope cannot keep this invitation valid.
    assert!(claim(&conn, "elsewhere", "583231", OCTOCAT, NOW, 3).expect("claim"));
    conn.execute(
        "UPDATE scope_members SET role = 'member' WHERE user_id = ?1 AND scope_name = 'fmtlib'",
        [OCTOCAT],
    )
    .expect("demote");
    assert_eq!(sent("fmtlib", NOW), invitation);
    assert!(received(HUBOT, NOW).is_empty());
}

/// A declined or revoked invitation is gone; a decline or revocation
/// that changes nothing writes nothing.
#[test]
fn an_invitation_is_declined_or_revoked_once() {
    let conn = claimed_scope();
    join(&conn, OCTOCAT, "member", MONA);
    let [mona, octocat, hubot] = [MONA, OCTOCAT, HUBOT].map(|user| sign_in_session(&conn, user));
    let late = "2026-08-01T00:00:00.000Z";

    assert_eq!(invite(&conn, "fmtlib", HUBOT, "member", MONA, NOW)[0], 1);
    // An expired invitation, another account's session standing for a
    // lapsed one, and a member that owns nothing.
    assert_eq!(decline(&conn, "fmtlib", HUBOT, &hubot, late), [0; 2]);
    assert_eq!(decline(&conn, "fmtlib", HUBOT, "gone", NOW), [0; 2]);
    assert_eq!(revoke(&conn, "fmtlib", HUBOT, MONA, &mona, late), [0; 2]);
    assert_eq!(revoke(&conn, "fmtlib", HUBOT, MONA, "gone", NOW), [0; 2]);
    assert_eq!(
        revoke(&conn, "fmtlib", HUBOT, OCTOCAT, &octocat, NOW),
        [0; 2]
    );
    assert_eq!(count(&conn, "scope_invitations"), 1);

    assert_eq!(decline(&conn, "fmtlib", HUBOT, &hubot, NOW), [1, 1]);
    assert_eq!(decline(&conn, "fmtlib", HUBOT, &hubot, NOW), [0; 2]);
    assert_eq!(
        accept(&conn, "fmtlib", HUBOT, "member", MONA, &hubot, NOW),
        [0; 4]
    );

    assert_eq!(invite(&conn, "fmtlib", HUBOT, "owner", MONA, NOW)[0], 1);
    assert_eq!(revoke(&conn, "fmtlib", HUBOT, MONA, &mona, NOW), [1, 1]);
    assert_eq!(revoke(&conn, "fmtlib", HUBOT, MONA, &mona, NOW), [0; 2]);
    assert_eq!(
        accept(&conn, "fmtlib", HUBOT, "owner", MONA, &hubot, NOW),
        [0; 4]
    );
    assert_eq!(member_role(&conn, "fmtlib", HUBOT), None);
    assert_eq!(
        history(&conn),
        [
            "claimed owner mona by mona",
            "invited member octocat by mona",
            "accepted member octocat by octocat",
            "invited member hubot by mona",
            "declined member hubot by hubot",
            "invited owner hubot by mona",
            "revoked owner hubot by mona",
        ]
    );
}

/// An open invitation is not sent twice, an expired one is replaced, and
/// a member is not invited.
#[test]
fn an_open_invitation_is_not_sent_again() {
    let conn = claimed_scope();
    let invitation = |now: &str| -> Option<(String, String)> {
        let mut statement = conn.prepare(sql::SCOPE_INVITATION).expect("prepare");
        let mut rows = statement
            .query(rusqlite::params!["fmtlib", HUBOT, now])
            .expect("query");
        rows.next().expect("row").map(|row| {
            (
                row.get("role").expect("role"),
                row.get("expires_at").expect("expires_at"),
            )
        })
    };
    let first = Some(("member".to_owned(), "2026-07-23T00:00:00.000Z".to_owned()));

    assert_eq!(invite(&conn, "fmtlib", HUBOT, "member", MONA, NOW)[0], 1);
    let again = "2026-07-22T23:59:59.999Z";
    assert_eq!(invite(&conn, "fmtlib", HUBOT, "owner", MONA, again), [0; 3]);
    assert_eq!(invitation(again), first);
    let end = "2026-07-23T00:00:00.000Z";
    assert_eq!(invitation(end), None);
    assert_eq!(
        invite(&conn, "fmtlib", HUBOT, "owner", MONA, end)[..2],
        [1, 1]
    );
    assert_eq!(
        invitation(end),
        Some(("owner".to_owned(), "2026-07-30T00:00:00.000Z".to_owned()))
    );
    assert_eq!(count(&conn, "scope_invitations"), 1);

    let events = count(&conn, "scope_member_events");
    assert_eq!(invite(&conn, "fmtlib", MONA, "member", MONA, NOW), [0; 3]);
    assert_eq!(member_role(&conn, "fmtlib", MONA), Some("owner".to_owned()));
    assert_eq!(count(&conn, "scope_member_events"), events);
}

/// The invitations an owner sent end with its ownership, and its return
/// does not revive them.
#[test]
fn a_removed_owners_invitations_end_with_its_ownership() {
    let conn = claimed_scope();
    join(&conn, HUBOT, "owner", MONA);
    assert_eq!(invite(&conn, "fmtlib", OCTOCAT, "owner", HUBOT, NOW)[0], 1);
    let [mona, octocat] = [MONA, OCTOCAT].map(|user| sign_in_session(&conn, user));

    // A removal the statement refuses ends nothing.
    assert_eq!(remove(&conn, "fmtlib", HUBOT, MONA, "gone", NOW), [0; 5]);
    assert_eq!(count(&conn, "scope_invitations"), 1);

    assert_eq!(
        remove(&conn, "fmtlib", HUBOT, MONA, &mona, NOW)[3..],
        [1, 1]
    );
    join(&conn, HUBOT, "owner", MONA);
    assert_eq!(
        accept(&conn, "fmtlib", OCTOCAT, "owner", HUBOT, &octocat, NOW),
        [0; 4]
    );
    assert_eq!(
        history(&conn)[3..6],
        [
            "invited owner octocat by hubot",
            "removed owner hubot by mona",
            "revoked owner octocat by mona",
        ]
    );
}

/// Only the owner role manages the scope, and the last owner stays,
/// whatever invitations are open.
#[test]
fn membership_management_enforces_the_last_owner_rule() {
    let conn = claimed_scope();
    let mona = sign_in_session(&conn, MONA);
    join(&conn, OCTOCAT, "member", MONA);
    assert_eq!(owner_gate(&conn, MONA), 1);
    assert_eq!(owner_gate(&conn, OCTOCAT), 0);

    // The role domain is closed in the schema itself: membership
    // disputes are manual SQL, and a typo there must not silently widen
    // access or orphan a scope.
    let bad_role = conn.execute(
        "INSERT INTO scope_members (scope_name, user_id, role) VALUES ('fmtlib', 4, 'admin')",
        [],
    );
    assert!(bad_role.is_err(), "the role CHECK must refuse 'admin'");

    // The listing resolves members back to their GitHub identity,
    // deterministically ordered.
    let mut statement = conn.prepare(sql::LIST_SCOPE_MEMBERS).expect("prepare");
    let members: Vec<(String, String, String)> = statement
        .query_map(rusqlite::params!["fmtlib", "github"], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("list members")
        .collect::<Result<_, _>>()
        .expect("member rows");
    assert_eq!(
        members,
        vec![
            ("424242".to_owned(), "mona".to_owned(), "owner".to_owned()),
            (
                "583231".to_owned(),
                "octocat".to_owned(),
                "member".to_owned()
            ),
        ]
    );

    assert_eq!(invite(&conn, "fmtlib", HUBOT, "owner", MONA, NOW)[0], 1);
    let events = count(&conn, "scope_member_events");
    assert_eq!(
        remove(&conn, "fmtlib", MONA, MONA, &mona, NOW),
        [0; 5],
        "the last owner"
    );
    assert_eq!(count(&conn, "scope_member_events"), events);
    assert_eq!(
        remove(&conn, "fmtlib", OCTOCAT, MONA, &mona, NOW)[..2],
        [1, 1]
    );

    // With a genuine second owner the first one may leave, and then the
    // second is the last.
    let hubot = sign_in_session(&conn, HUBOT);
    assert_eq!(
        accept(&conn, "fmtlib", HUBOT, "owner", MONA, &hubot, NOW)[0],
        1
    );
    assert_eq!(remove(&conn, "fmtlib", MONA, MONA, &mona, NOW)[..2], [1, 1]);
    assert_eq!(remove(&conn, "fmtlib", HUBOT, MONA, &mona, NOW), [0; 5]);
    assert_eq!(remove(&conn, "fmtlib", HUBOT, HUBOT, &hubot, NOW), [0; 5]);
    assert_eq!(owner_gate(&conn, HUBOT), 1);
}

/// The history table starts from the claims already granted.
#[test]
fn the_invitation_migration_backfills_the_claims() {
    let conn = rusqlite::Connection::open_in_memory().expect("open in-memory sqlite");
    conn.pragma_update(None, "foreign_keys", true)
        .expect("enable foreign_keys");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrations: Vec<_> = std::fs::read_dir(dir)
        .expect("read migrations/")
        .map(|entry| entry.expect("entry").path())
        .collect();
    migrations.sort();
    let (before, after): (Vec<_>, Vec<_>) = migrations.into_iter().partition(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name < "0010")
    });
    let apply = |path: &std::path::PathBuf| {
        conn.execute_batch(&std::fs::read_to_string(path).expect("read migration"))
            .expect("apply migration");
    };
    before.iter().for_each(apply);
    conn.execute_batch(
        "INSERT INTO users (id, created_at) VALUES (2, '2026-07-15T00:00:00.000Z');
         INSERT INTO scopes (name, proof_provider, proof_account_id, claimed_at)
           VALUES ('fmtlib', 'github', '1', '2026-07-15T00:00:00.000Z');
         INSERT INTO scope_members (scope_name, user_id, role) VALUES ('fmtlib', 2, 'owner');
         INSERT INTO scope_claims (scope_name, claimed_by, claimed_at)
           VALUES ('fmtlib', 2, '2026-07-15T00:00:00.000Z');",
    )
    .expect("a claimed scope");
    after.iter().for_each(apply);
    assert_eq!(
        rows(
            &conn,
            "SELECT scope_name, user_id, actor, event, role, created_at \
             FROM scope_member_events"
        ),
        [
            r#"Text("fmtlib") | Integer(2) | Integer(2) | Text("claimed") | Text("owner") | Text("2026-07-15T00:00:00.000Z")"#
        ]
    );
}

/// The claim confusability read is a plain ordered name listing.
#[test]
fn scope_names_list_in_order() {
    let conn = migrated_connection();
    seed_scope_collision(&conn);
    let mut statement = conn.prepare(sql::LIST_SCOPE_NAMES).expect("prepare scopes");
    let names: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .expect("run scopes")
        .collect::<Result<_, _>>()
        .expect("scope names");
    assert_eq!(names, ["alpha", "beta"]);
}

/// An invitation is sent or revoked and a member removed only while the
/// caller is still an owner and its browser session still stands.
#[test]
fn changing_membership_needs_a_standing_owner_session() {
    for lapse in [
        "DELETE FROM browser_sessions",
        "UPDATE browser_sessions SET expires_at = 1",
        "UPDATE scope_members SET role = 'member' WHERE user_id = 2",
        "DELETE FROM scope_members WHERE user_id = 2",
    ] {
        let conn = claimed_scope();
        conn.execute(
            "INSERT INTO scope_members (scope_name, user_id, role) VALUES ('fmtlib', 4, 'member')",
            [],
        )
        .expect("a member to remove");
        let session = sign_in_session(&conn, MONA);
        conn.execute_batch(
            "INSERT INTO users (id, created_at) VALUES (5, '2026-07-15T00:00:00.000Z');
             INSERT INTO scope_invitations
               VALUES ('fmtlib', 5, 'member', 2, '2026-07-16T00:00:00.000Z',
                       '2026-07-23T00:00:00.000Z');",
        )
        .expect("an invitation to revoke");
        conn.execute(lapse, []).expect("lapse");
        let events = count(&conn, "scope_member_events");
        let invited = conn
            .execute(
                sql::INVITE_SCOPE_MEMBER,
                rusqlite::params![
                    "fmtlib", OCTOCAT, "owner", MONA, NOW, "+7 days", 30, session
                ],
            )
            .expect("invite");
        assert_eq!(invited, 0, "{lapse}");
        assert_eq!(
            revoke(&conn, "fmtlib", 5, MONA, &session, NOW),
            [0; 2],
            "{lapse}"
        );
        assert_eq!(
            remove(&conn, "fmtlib", HUBOT, MONA, &session, NOW)[..3],
            [0; 3],
            "{lapse}"
        );
        assert_eq!(count(&conn, "scope_member_events"), events, "{lapse}");
    }
}
