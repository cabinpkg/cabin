//! Login sessions: the CLI's short-lived human credential
//! (`docs/remote-registry.md`, "Login sessions").
//!
//! `PUT /api/v1/sessions/tokens` trades a GitHub access token for a
//! 12-hour `session` bearer token. The
//! host-testable parts live here: the GitHub check-token proof behind
//! [`GithubUserProvider`] (the [`crate::trustpub::JwksProvider`]
//! pattern - tests inject a fake, no network) and the mint body's
//! parsing. The D1 statements and the uniform-401 wiring are the wasm
//! glue's job, mirrored by this module's tests running the same SQL in
//! the glue's order against the really-migrated schema.

use serde::Deserialize;

use crate::notification_email;

/// A session's lifetime: half a day, so a leaked credential dies the
/// same day while one login still covers a working session. The
/// schema's session CHECK caps the window at one day
/// (`migrations/0002_accounts.sql`), a ceiling like trustpub's - this
/// constant is the policy.
pub const TOKEN_TTL_SECS: i64 = 12 * 60 * 60;

/// The mint body, exactly `{"github_token": "<access token>"}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MintBody {
    github_token: String,
}

/// The check-token fields the mint reads: the token's user, and of the
/// user the numeric id alone - stable across renames, the identity the
/// allowlist and `identities` key on - and the scopes the token was
/// granted.
#[derive(Deserialize)]
struct CheckedToken {
    user: GithubUser,
    scopes: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct GithubUser {
    id: i64,
}

/// What GitHub's check-token answer says about a presented access
/// token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checked {
    /// The numeric GitHub id the token authenticates as.
    pub user_id: i64,
    /// Whether the token may read the account's e-mail addresses
    /// ([`crate::notification_email::scope_granted`]): a login from a
    /// client that asked for no scope cannot.
    pub email_scope: bool,
}

/// What a mint body's GitHub access token proved, with the token for
/// the one read the mint still makes with it: the account's
/// notification address.
pub struct Proof {
    pub checked: Checked,
    pub github_token: String,
}

/// The source of the GitHub identity a presented access token proves.
/// Production is the wasm glue's check-token call against
/// `GITHUB_API_BASE`, which proves the token was issued by the
/// registry's own OAuth app - not merely that it reads as somebody -
/// so another app's grant for an allowlisted account can never become
/// a registry login. Tests substitute a fake.
// async fn without a Send bound is fine here: the Worker runtime is
// single-threaded, and the host-side consumer is the test executor.
#[allow(async_fn_in_trait)]
pub trait GithubUserProvider {
    /// What `github_token` proves. `Err` carries the refusal reason
    /// for the operator log; every failure - a refused read, a network
    /// error or timeout, an unparsable body - must end in the caller's
    /// one uniform 401. Implementations never persist or log the access
    /// token itself.
    async fn check(&self, github_token: &str) -> Result<Checked, String>;
}

/// Parses a check-token response body; unknown fields are GitHub's
/// business.
pub fn parse_check_token(body: &[u8]) -> Option<Checked> {
    let checked: CheckedToken = serde_json::from_slice(body).ok()?;
    Some(Checked {
        user_id: checked.user.id,
        email_scope: checked
            .scopes
            .iter()
            .flatten()
            .any(|scope| notification_email::scope_granted(scope)),
    })
}

/// The mint's credential resolution: request body to proven GitHub id.
/// Every refusal is a reason for the log, and the caller's one uniform
/// 401 - a malformed body is an absent credential, not a 400. The
/// GitHub access token goes no further than the returned [`Proof`]:
/// never persisted, never logged.
///
/// # Errors
///
/// The refusal reason, for the operator log only.
pub async fn resolve_github_id(
    body: &[u8],
    provider: &impl GithubUserProvider,
) -> Result<Proof, String> {
    let Ok(MintBody { github_token }) = serde_json::from_slice(body) else {
        return Err("malformed body".to_owned());
    };
    // Graphic-ASCII only: no GitHub credential contains anything else,
    // so junk refuses here - before it can reach any outbound encoding
    // or spend the check-token call.
    if github_token.is_empty() || !github_token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("malformed body".to_owned());
    }
    let checked = provider.check(&github_token).await?;
    Ok(Proof {
        checked,
        github_token,
    })
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::test_db::migrated_connection;
    use crate::{allowlist, auth, sql};

    /// The test provider's futures are always immediately ready, so one
    /// poll is the whole executor.
    fn block_on<F: Future>(future: F) -> F::Output {
        match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(output) => output,
            Poll::Pending => unreachable!("test futures never pend"),
        }
    }

    /// A fake GitHub: one known access token proving one numeric id,
    /// everything else refused - or a provider-level failure, the
    /// network-error case.
    enum FakeGithub {
        Knows { github_token: &'static str, id: i64 },
        Broken,
    }

    impl GithubUserProvider for FakeGithub {
        async fn check(&self, github_token: &str) -> Result<Checked, String> {
            // The ready-future await keeps the trait's async signature
            // under clippy 1.98's `unused_async_trait_impl`, like the
            // trustpub `TestJwks` fake.
            std::future::ready(match self {
                Self::Knows {
                    github_token: known,
                    id,
                } if *known == github_token => Ok(Checked {
                    user_id: *id,
                    email_scope: false,
                }),
                Self::Knows { .. } => Err("github check-token refused the token".to_owned()),
                Self::Broken => Err("github check-token fetch failed".to_owned()),
            })
            .await
        }
    }

    #[test]
    fn the_body_grammar_is_exact() {
        let provider = FakeGithub::Knows {
            github_token: "gho_abc",
            id: 42,
        };
        let resolve = |body: &str| {
            block_on(resolve_github_id(body.as_bytes(), &provider))
                .map(|proof| (proof.checked.user_id, proof.github_token))
        };
        assert_eq!(
            resolve(r#"{"github_token": "gho_abc"}"#),
            Ok((42, "gho_abc".to_owned()))
        );
        // Unknown fields, a missing field, non-JSON, and a token that
        // could not be a GitHub token (empty, or carrying bytes no
        // GitHub credential contains) all read as an absent
        // credential.
        for body in [
            r#"{"github_token": "gho_abc", "scopes": ["publish"]}"#,
            r#"{"token": "gho_abc"}"#,
            r"{}",
            "not json",
            r#"{"github_token": ""}"#,
            "{\"github_token\": \"gho_abc\\r\\nx-injected: 1\"}",
            r#"{"github_token": "gho abc"}"#,
        ] {
            assert_eq!(
                resolve(body),
                Err("malformed body".to_owned()),
                "body: {body:?}"
            );
        }
    }

    #[test]
    fn the_provider_answer_passes_through_verbatim() {
        let provider = FakeGithub::Knows {
            github_token: "gho_abc",
            id: 42,
        };
        let refusal = |body: &[u8], provider: &FakeGithub| {
            block_on(resolve_github_id(body, provider))
                .err()
                .expect("the provider refuses")
        };
        assert_eq!(
            refusal(br#"{"github_token": "gho_other"}"#, &provider),
            "github check-token refused the token"
        );
        assert_eq!(
            refusal(br#"{"github_token": "gho_abc"}"#, &FakeGithub::Broken),
            "github check-token fetch failed"
        );
    }

    #[test]
    fn the_check_token_body_parses_on_the_token_users_id_and_scopes() {
        let checked = |email_scope| {
            Some(Checked {
                user_id: 583_231,
                email_scope,
            })
        };
        // GitHub's real check-token answer carries dozens of fields
        // around the nested token user.
        assert_eq!(
            parse_check_token(
                br#"{"scopes": [], "app": {"client_id": "Ov23x"}, "user": {"login": "octocat", "id": 583231, "type": "User"}}"#
            ),
            checked(false)
        );
        assert_eq!(
            parse_check_token(br#"{"scopes": ["read:org", "user:email"], "user": {"id": 583231}}"#),
            checked(true)
        );
        // Scopes that are null or absent are a token without the read,
        // not a refused login.
        for body in [
            &br#"{"scopes": null, "user": {"id": 583231}}"#[..],
            br#"{"user": {"id": 583231}}"#,
        ] {
            assert_eq!(parse_check_token(body), checked(false));
        }
        // A user-less 200 (a client-credentials shape) is no identity.
        assert_eq!(parse_check_token(br#"{"scopes": []}"#), None);
        assert_eq!(
            parse_check_token(br#"{"user": {"login": "octocat"}}"#),
            None
        );
        assert_eq!(parse_check_token(b"not json"), None);
    }

    /// The publish path's bearer lookup, as `glue::authenticate` binds
    /// it: `(scopes, quota_class, scope_limit)` for the hash, if any.
    fn auth_lookup(
        conn: &rusqlite::Connection,
        token_hash: &str,
        now: &str,
    ) -> Option<(String, String, Option<String>)> {
        conn.query_row(
            sql::AUTH_TOKEN_LOOKUP,
            rusqlite::params![token_hash, now],
            |row| Ok((row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .map(Some)
        .or_else(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .expect("auth lookup")
    }

    /// The token statements of the glue's mint transaction: the insert
    /// and the lazy prune, committed as one unit like a D1 batch.
    fn mint_batch(
        conn: &rusqlite::Connection,
        token_id: &str,
        user_id: i64,
        token_hash: &str,
        created_at: &str,
        expires_at: &str,
    ) -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            sql::INSERT_SESSION_TOKEN,
            rusqlite::params![token_id, user_id, token_hash, created_at, expires_at],
        )?;
        tx.execute(sql::PRUNE_EXPIRED_SHORT_LIVED_TOKENS, [created_at])?;
        tx.commit()
    }

    /// One allowlisted GitHub identity (id 42) with a signed-in user
    /// row behind it, the mint's resolution fixture.
    fn seed_identity(conn: &rusqlite::Connection) {
        conn.execute_batch(
            "INSERT INTO users (id, created_at) VALUES (2, '2026-08-15T00:00:00.000Z');
             INSERT INTO identities (provider, provider_account_id, login_snapshot, user_id)
               VALUES ('github', '42', 'octocat', 2);",
        )
        .expect("seed the identity");
    }

    /// The registry-native user a GitHub id resolves to, as
    /// `web_glue::user_record` binds it.
    fn user_by_identity(conn: &rusqlite::Connection, github_id: i64) -> Option<i64> {
        conn.query_row(
            sql::USER_BY_IDENTITY,
            rusqlite::params!["github", github_id.to_string()],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .expect("identity lookup")
    }

    fn count_tokens(conn: &rusqlite::Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM tokens", [], |row| row.get(0))
            .expect("count tokens")
    }

    /// The mint end to end at the layer host tests can drive: the fake
    /// GitHub through [`resolve_github_id`], the allowlist gate, the
    /// identity resolution, and the token's D1 statements - in the
    /// glue's order - against the migrated schema, through the
    /// publish path's auth check, expiry, and revocation. (The wasm
    /// handler's wiring - breaker gate, uniform 401, auth exemption -
    /// is `cargo registry-smoke`'s job.)
    #[test]
    fn the_session_flow_mints_authenticates_expires_and_revokes() {
        let conn = migrated_connection();
        seed_identity(&conn);

        let provider = FakeGithub::Knows {
            github_token: "gho_abc",
            id: 42,
        };
        let github_id = block_on(resolve_github_id(
            br#"{"github_token": "gho_abc"}"#,
            &provider,
        ))
        .expect("the fake proves the id")
        .checked
        .user_id;
        assert!(allowlist::parse_allowed_ids("0,42").contains(&github_id));
        let user_id = user_by_identity(&conn, github_id).expect("the identity resolves");
        assert_eq!(user_id, 2);

        let token = auth::format_session_token(&[7; 32]);
        let hash = auth::token_hash(&token);
        let created_at = "2026-08-15T00:00:00.000Z";
        let expires_at = "2026-08-15T12:00:00.000Z";
        mint_batch(&conn, "tok-ses-1", user_id, &hash, created_at, expires_at)
            .expect("the mint batch commits");

        // The publish path's auth check: within the TTL the token
        // authenticates with publish and yank - no verify, the user is
        // not the operator - unconfined, at the owning user's class
        // (the row's own quota_class is NULL; COALESCE must answer the
        // user's).
        let (scopes, quota_class, scope_limit) =
            auth_lookup(&conn, &hash, "2026-08-15T06:00:00.000Z").expect("the token is live");
        assert_eq!(scopes, "publish,yank");
        assert_eq!(quota_class, "default");
        assert_eq!(scope_limit, None);

        // The operator's own session - user 1, the row the baseline
        // migration seeds as the operator - is the one that carries
        // verify, and it publishes at the operator class (the row's
        // NULL class falls through to the user's, which also sizes the
        // publish bucket).
        let operator_hash = auth::token_hash(&auth::format_session_token(&[8; 32]));
        mint_batch(
            &conn,
            "tok-ses-op",
            1,
            &operator_hash,
            created_at,
            expires_at,
        )
        .expect("the operator's mint batch commits");
        let (scopes, quota_class, _) =
            auth_lookup(&conn, &operator_hash, "2026-08-15T06:00:00.000Z")
                .expect("the operator's token is live");
        assert_eq!(scopes, "publish,yank,verify");
        assert_eq!(quota_class, "operator");

        // A quota promotion is not an admin grant: the operator class
        // raises another account's limits, and its next mint still
        // carries no verify.
        conn.execute("UPDATE users SET quota_class = 'operator' WHERE id = 2", ())
            .expect("the manual promotion");
        let promoted_hash = auth::token_hash(&auth::format_session_token(&[9; 32]));
        mint_batch(
            &conn,
            "tok-ses-promoted",
            user_id,
            &promoted_hash,
            created_at,
            expires_at,
        )
        .expect("the promoted user's mint batch commits");
        let (scopes, quota_class, _) =
            auth_lookup(&conn, &promoted_hash, "2026-08-15T06:00:00.000Z")
                .expect("the promoted user's token is live");
        assert_eq!(scopes, "publish,yank");
        assert_eq!(quota_class, "operator");

        // Expiry is boundary-inclusive refusal, and an expired session
        // is byte-for-byte the same no-row answer an unknown hash gets -
        // one lookup, one uniform 401, no oracle.
        assert_eq!(auth_lookup(&conn, &hash, "2026-08-15T12:00:00.000Z"), None);
        assert_eq!(
            auth_lookup(
                &conn,
                &auth::token_hash("cabin_ses_unknown"),
                "2026-08-15T06:00:00.000Z"
            ),
            None
        );

        // Revocation by the token itself: the first DELETE removes the
        // row, a repeat changes nothing - the glue reads that zero as
        // the same uniform 401, the documented idempotent answer.
        let deleted = conn
            .execute(sql::DELETE_SESSION_TOKEN, ["tok-ses-1"])
            .expect("delete the session");
        assert_eq!(deleted, 1);
        let repeat = conn
            .execute(sql::DELETE_SESSION_TOKEN, ["tok-ses-1"])
            .expect("repeat the delete");
        assert_eq!(repeat, 0);
        assert_eq!(auth_lookup(&conn, &hash, "2026-08-15T06:00:00.000Z"), None);
    }

    #[test]
    fn an_unknown_or_unallowlisted_identity_resolves_to_nothing() {
        let conn = migrated_connection();
        seed_identity(&conn);

        // A GitHub id that never signed in has no identity row: the
        // glue answers the uniform 401 before any mint statement runs.
        assert_eq!(user_by_identity(&conn, 977), None);
        // The allowlist gate runs first and an empty allowlist admits
        // nobody, the seeded identity included.
        assert!(!allowlist::parse_allowed_ids("").contains(&42));
        assert!(!allowlist::parse_allowed_ids("0,1,3").contains(&42));
        assert_eq!(count_tokens(&conn), 0);
    }

    #[test]
    fn a_github_failure_leaves_no_partial_state() {
        let conn = migrated_connection();
        seed_identity(&conn);

        // The provider failure - network error, timeout, refused read -
        // surfaces before any statement runs: the resolution is the
        // first fallible step and the tokens table stays untouched.
        let refused = block_on(resolve_github_id(
            br#"{"github_token": "gho_abc"}"#,
            &FakeGithub::Broken,
        ));
        assert_eq!(
            refused.err().as_deref(),
            Some("github check-token fetch failed")
        );
        assert_eq!(count_tokens(&conn), 0);
    }

    /// The lazy prune sweeps expired trustpub AND session rows in one
    /// statement, boundary-inclusive, and never touches a live row.
    #[test]
    fn the_prune_sweeps_both_short_lived_kinds() {
        let conn = migrated_connection();
        seed_identity(&conn);
        conn.execute_batch(
            "INSERT INTO tokens (id, user_id, name, token_hash, scopes, created_at, expires_at, kind)
               VALUES ('ses-dead', 2, 'login session', 'h1', 'publish,yank,verify',
                       '2026-08-15T00:00:00.000Z', '2026-08-15T12:00:00.000Z', 'session');
             INSERT INTO tokens (id, user_id, name, token_hash, scopes, created_at, expires_at, kind)
               VALUES ('ses-live', 2, 'login session', 'h2', 'publish,yank,verify',
                       '2026-08-15T06:00:00.000Z', '2026-08-15T18:00:00.000Z', 'session');
             INSERT INTO tokens (id, user_id, name, token_hash, scopes, created_at,
                                 expires_at, scope_limit, kind, quota_class)
               VALUES ('tp-dead', 2, 'tp', 'h3', 'publish',
                       '2026-08-15T00:00:00.000Z', '2026-08-15T00:30:00.000Z', 'smoke',
                       'trustpub', 'default');",
        )
        .expect("seed the three rows");

        let swept = conn
            .execute(
                sql::PRUNE_EXPIRED_SHORT_LIVED_TOKENS,
                ["2026-08-15T12:00:00.000Z"],
            )
            .expect("prune");
        assert_eq!(swept, 2);
        let survivor: String = conn
            .query_row("SELECT id FROM tokens", [], |row| row.get(0))
            .expect("list survivors");
        assert_eq!(survivor, "ses-live");
    }
}
