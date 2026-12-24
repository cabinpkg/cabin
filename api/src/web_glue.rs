//! Cloudflare glue for the browser plane on the website origin: GitHub
//! OAuth sign-in (`/api/auth/login`), the scope-claim flow's dedicated
//! OAuth roundtrip (`/api/auth/claim/<scope>`), the callback the two
//! share (`/api/auth/callback`), and
//! the session-cookie user API (`/api/v1/user/*`) - JSON except the
//! source viewer's ranged byte reads ([`package_source`]) - and the
//! stats plane (`/api/v1/stats`, behind bearer admission). The bearer-token planes live
//! in [`crate::glue`]; no plane accepts another's credential. Sessions
//! and GitHub access tokens are never logged.

use std::pin::pin;

use futures_util::future::{Either, select};
use serde::Deserialize;
use worker::wasm_bindgen::JsValue;
use worker::{
    D1Database, D1PreparedStatement, D1Result, Delay, Env, Fetch, Headers, Method, Request,
    RequestInit, Response, console_error, console_log,
};

use crate::glue::{
    changed_rows, github_id_allowed, js_int, non_negative, now_iso8601, oidc_admitted,
};
use crate::routes::{
    CLAIM_DENIED_REDIRECT, CLAIM_GRANTED_REDIRECT, LOGIN_DENIED_ACCOUNT_AGE_PREFIX,
    LOGIN_DENIED_REDIRECT, POST_LOGIN_REDIRECT, SessionRoute, StatsRoute, WebRoute,
};
use crate::{
    auth, breaker, claim, error, governor, governor_client, names, notification_email,
    notifications, quota, session, signup, source, sql, stats, user_api,
};

/// The one identity provider policy admits today; the `identities`
/// schema stays provider-neutral.
const GITHUB_PROVIDER: &str = "github";

/// Routes one OAuth request; the method check happens here, the path
/// already matched in [`crate::routes::match_web_route`].
pub async fn respond_web(
    req: &Request,
    env: &Env,
    route: WebRoute<'_>,
) -> worker::Result<Response> {
    let db = env.d1("DB")?;
    match (route, req.method()) {
        (WebRoute::Login, Method::Get) => login(env),
        (WebRoute::Callback, Method::Get) => callback(req, env, &db).await,
        (WebRoute::Claim { scope }, Method::Get) => claim_start(req, env, scope),
        _ => json_error(405, error::METHOD_NOT_ALLOWED),
    }
}

/// Routes one session-plane request: JSON in, JSON out. The session is
/// verified before anything else - method checks included - so an
/// unauthenticated request always gets the plain 401 envelope, never a
/// redirect (sending the browser to a sign-in page is the website
/// frontend's job) and never the Bearer plane's `WWW-Authenticate`
/// challenge (the planes stay distinguishable on purpose).
pub async fn respond_session(
    req: &mut Request,
    env: &Env,
    route: SessionRoute<'_>,
) -> worker::Result<Response> {
    let Some(session) = session_from_request(req, env)? else {
        return json_error(401, error::AUTH_REQUIRED);
    };
    let db = env.d1("DB")?;
    // Logout must work even when the session is already gone (logged
    // out elsewhere, or the post-wipe ghost), where the endpoints below
    // answer 401: a validly sealed cookie presented for logout is always
    // cleared.
    if route == SessionRoute::Logout {
        return match req.method() {
            Method::Post => logout(req, &db, &session).await,
            _ => json_error(405, error::METHOD_NOT_ALLOWED),
        };
    }
    // The allowlist admitted the id, but its session may be logged out
    // or its identity row gone (the post-wipe scenario): every endpoint
    // answers the same 401 as no session, never a phantom empty listing
    // or a foreign-key 500.
    let Some(user) = session_user(&db, &session).await? else {
        return json_error(401, error::AUTH_REQUIRED);
    };
    match (route, req.method()) {
        (SessionRoute::User, Method::Get) => json_response(&user_api::user_json(
            session.github_id,
            &user.login_snapshot,
            &user.quota_class,
            user.notification_email.as_deref(),
        )),
        (SessionRoute::Usage, Method::Get) => usage(&db, user).await,
        (SessionRoute::Packages, Method::Get) => list_packages(&db, user.user_id).await,
        (SessionRoute::Search, Method::Get) => search(req, &db).await,
        (SessionRoute::PackageDetail { scope, name }, Method::Get) => {
            let (scope, name) = (scope.to_owned(), name.to_owned());
            package_detail(&db, &scope, &name).await
        }
        (SessionRoute::ReverseDependencies { scope, name }, Method::Get) => {
            let (scope, name) = (scope.to_owned(), name.to_owned());
            reverse_dependencies(&db, &scope, &name).await
        }
        (
            SessionRoute::PackageSource {
                scope,
                name,
                version,
            },
            Method::Get,
        ) => {
            let (scope, name, version) = (scope.to_owned(), name.to_owned(), version.to_owned());
            package_source(req, env, &db, &user, &scope, &name, &version).await
        }
        (SessionRoute::ScopeMembers { scope }, Method::Get) => {
            let scope = scope.to_owned();
            list_scope_members(&db, user.user_id, &scope).await
        }
        (SessionRoute::ScopeInvitations { scope }, Method::Get) => {
            let scope = scope.to_owned();
            list_scope_invitations(&db, user.user_id, &scope).await
        }
        (SessionRoute::ScopeInvitations { scope }, Method::Post) => {
            let scope = scope.to_owned();
            invite_scope_member(req, &db, &session, user.user_id, &scope).await
        }
        (SessionRoute::RevokeScopeInvitation { scope, github_id }, Method::Post) => {
            let scope = scope.to_owned();
            revoke_scope_invitation(req, &db, &session, user.user_id, &scope, github_id).await
        }
        (SessionRoute::ScopeHistory { scope }, Method::Get) => {
            let scope = scope.to_owned();
            scope_history(&db, user.user_id, &scope).await
        }
        (SessionRoute::Invitations, Method::Get) => list_invitations(&db, user.user_id).await,
        (SessionRoute::AcceptInvitation { scope }, Method::Post) => {
            let scope = scope.to_owned();
            accept_invitation(req, &db, &session, user.user_id, &scope).await
        }
        (SessionRoute::DeclineInvitation { scope }, Method::Post) => {
            let scope = scope.to_owned();
            decline_invitation(req, &db, &session, user.user_id, &scope).await
        }
        (SessionRoute::RemoveScopeMember { scope, github_id }, Method::Post) => {
            let scope = scope.to_owned();
            remove_scope_member(req, &db, &session, user.user_id, &scope, github_id).await
        }
        _ => json_error(405, error::METHOD_NOT_ALLOWED),
    }
}

/// The stats plane, reached only by an admitted bearer caller during
/// the private alpha (`glue::bearer`). Unknown paths under the subtree
/// are 404s, and non-GET is 405.
pub async fn respond_stats(req: &Request, env: &Env, path: &str) -> worker::Result<Response> {
    let Some(route) = crate::routes::match_stats_route(path) else {
        return json_error(404, error::NOT_FOUND);
    };
    if req.method() != Method::Get {
        return json_error(405, error::METHOD_NOT_ALLOWED);
    }
    match route {
        StatsRoute::Summary => stats_summary(env).await,
        StatsRoute::Package { scope, name } => package_stats(env, scope, name).await,
    }
}

#[derive(Deserialize)]
struct PackageDownloads {
    versions: i64,
    downloads: i64,
}

#[derive(Deserialize)]
struct DayDownloads {
    day: String,
    downloads: i64,
}

/// `GET /api/v1/stats/packages/<scope>/<name>`: a 404 for a package
/// with no served version.
async fn package_stats(env: &Env, scope: &str, name: &str) -> worker::Result<Response> {
    let db = env.d1("DB")?;
    let total: Option<PackageDownloads> = db
        .prepare(sql::PACKAGE_DOWNLOADS)
        .bind(&[scope.into(), name.into()])?
        .first(None)
        .await?;
    let Some(total) = total.filter(|total| total.versions > 0) else {
        return json_error(404, error::NOT_FOUND);
    };
    let days: Vec<(String, u64)> = db
        .prepare(sql::PACKAGE_DAILY_DOWNLOADS)
        .bind(&[scope.into(), name.into(), now_iso8601().into()])?
        .all()
        .await?
        .results::<DayDownloads>()?
        .into_iter()
        .map(|row| (row.day, non_negative(row.downloads)))
        .collect();
    json_response(&stats::package_json(non_negative(total.downloads), &days))
}

#[derive(Deserialize)]
struct StatsRecord {
    packages: i64,
    versions: i64,
    downloads: i64,
}

/// The summary's edge-cache TTL. The `STATS_CACHE_TTL_SECS` env var
/// overrides it; 0 disables caching entirely (the smoke test pins 0 so
/// a fresh download's count is immediately observable).
const STATS_CACHE_TTL_SECS: u64 = 300;

/// `GET /api/v1/stats`: the registry-wide totals, served through the
/// Cache API under one fixed, query-less key - a synthetic `/__cache`
/// URL that is no route, like the package documents' - so a request's
/// own query string can never bust the edge cache.
async fn stats_summary(env: &Env) -> worker::Result<Response> {
    let ttl_secs = env
        .var("STATS_CACHE_TTL_SECS")
        .ok()
        .and_then(|var| var.to_string().parse::<u64>().ok())
        .unwrap_or(STATS_CACHE_TTL_SECS);
    let cache_url = "https://registry.cabinpkg.com/__cache/stats";
    let cache = worker::Cache::default();
    if ttl_secs > 0
        && let Some(mut cached) = cache.get(cache_url, false).await?
    {
        // Rebuilt so the outward answer is `no-store`, never the stored
        // copy's `public` freshness: a shared cache must not re-serve
        // authenticated data to anyone else.
        return json_response(&cached.text().await?);
    }

    let db = env.d1("DB")?;
    let record: Option<StatsRecord> = db.prepare(sql::REGISTRY_STATS).first(None).await?;
    let totals = record.map_or(
        stats::RegistryTotals {
            packages: 0,
            versions: 0,
            downloads: 0,
        },
        |record| stats::RegistryTotals {
            packages: non_negative(record.packages),
            versions: non_negative(record.versions),
            downloads: non_negative(record.downloads),
        },
    );
    let mut response = json_response(&stats::summary_json(&totals))?;
    if ttl_secs > 0 {
        // The stored copy alone overrides the blanket no-store (which
        // the Cache API refuses to store); its max-age sets the TTL.
        let mut for_cache = response.cloned()?;
        for_cache
            .headers_mut()
            .set("cache-control", &format!("public, max-age={ttl_secs}"))?;
        cache.put(cache_url, for_cache).await?;
    }
    Ok(response)
}

/// `POST /api/v1/user/logout`: revoke this cookie's session and clear
/// the cookie. Only a `Set-Cookie` can remove it (it is `HttpOnly`), so
/// signing out is a session-plane mutation like any other, CSRF
/// discipline included. Deleting the `browser_sessions` row is what
/// makes a copy of the cookie stop authenticating; the user's other
/// sessions keep theirs. A failed delete answers 500 with the cookie
/// kept, so the user can retry rather than believe a live session ended.
async fn logout(
    req: &Request,
    db: &D1Database,
    session: &session::Session,
) -> worker::Result<Response> {
    if !csrf_ok(req)? {
        return json_error(403, error::CSRF_REQUIRED);
    }
    db.prepare(sql::DELETE_BROWSER_SESSION)
        .bind(&[
            session.id.as_str().into(),
            session.github_id.to_string().into(),
        ])?
        .run()
        .await?;
    let clear = session::set_cookie(session::SESSION_COOKIE, "", 0, session::SESSION_COOKIE_PATH);
    let mut response = json_response(r#"{"ok":true}"#)?;
    response.headers_mut().append("set-cookie", &clear)?;
    Ok(response)
}

/// `GET /api/auth/login`: mint a random `state`, seal it into a short-lived cookie,
/// and send the browser to GitHub's authorize page. The one OAuth scope
/// asked for is `user:email`: the callback reads the public profile and
/// the account's verified primary address ([`notification_email`]).
fn login(env: &Env) -> worker::Result<Response> {
    let client_id = env.secret("GITHUB_CLIENT_ID")?.to_string();
    let state = auth::hex(&random_bytes::<16>()?);
    let sealed = session::seal_state(
        &session_secret(env)?,
        &state,
        now_secs() + session::STATE_MAX_AGE_SECS,
    );
    let cookie = session::set_cookie(
        session::STATE_COOKIE,
        &sealed,
        session::STATE_MAX_AGE_SECS,
        session::STATE_COOKIE_PATH,
    );
    // The explicit redirect_uri (recommended by GitHub, echoed in the
    // token exchange) pins the callback to the website origin.
    let location = format!(
        "{oauth_base}/login/oauth/authorize?client_id={client_id}&scope={scope}&state={state}\
         &redirect_uri={redirect_uri}",
        oauth_base = github_oauth_base(env),
        client_id = url_encode(&client_id),
        scope = url_encode(notification_email::SCOPE),
        redirect_uri = url_encode(&callback_url(env)?),
    );
    redirect_response(302, &location, &[cookie])
}

/// `GET /api/auth/claim/<scope>`: start a scope claim's dedicated OAuth
/// roundtrip. Mirrors the sign-in start, except that the sealed state also carries the
/// scope being claimed (so the callback grants exactly what this route
/// validated), and the authorize request asks for
/// `read:org` - the org-claim check reads the user's own membership -
/// while ordinary sign-in asks only for `user:email`.
///
/// A cross-site navigation refuses before anything is sealed
/// ([`session::navigation_is_user_initiated`]): the callback's state
/// check compares the request against a cookie *this* route minted, so
/// it proves only that one browser walked the whole roundtrip - never
/// that its user asked to. Without that refusal an attacker page could
/// navigate a signed-in victim's tab here and spend one of their three
/// permanent, unreleasable scope claims. Accepting `none` is what keeps
/// the residual open: it covers every navigation handed to the browser
/// from outside it, so one click in a mail client - or on an external
/// protocol handler an attacker page invokes - still starts the
/// roundtrip. That stays open deliberately, because typing the URL is
/// the only way to reach this route until the dashboard grows a claim
/// form to POST from, at which point `same-origin` becomes the only
/// value worth accepting.
fn claim_start(req: &Request, env: &Env, scope: &str) -> worker::Result<Response> {
    let headers = req.headers();
    if !session::navigation_is_user_initiated(
        headers.get(session::FETCH_SITE_HEADER)?.as_deref(),
        headers.get(session::FETCH_MODE_HEADER)?.as_deref(),
        headers.get(session::FETCH_PURPOSE_HEADER)?.as_deref(),
    ) {
        return claim_denied(&[]);
    }
    let client_id = env.secret("GITHUB_CLIENT_ID")?.to_string();
    let state = auth::hex(&random_bytes::<16>()?);
    let sealed = session::seal_claim_state(
        &session_secret(env)?,
        scope,
        &state,
        now_secs() + session::STATE_MAX_AGE_SECS,
    );
    let cookie = session::set_cookie(
        session::STATE_COOKIE,
        &sealed,
        session::STATE_MAX_AGE_SECS,
        session::STATE_COOKIE_PATH,
    );
    let location = format!(
        "{oauth_base}/login/oauth/authorize?client_id={client_id}&state={state}\
         &redirect_uri={redirect_uri}&scope={oauth_scope}",
        oauth_base = github_oauth_base(env),
        client_id = url_encode(&client_id),
        redirect_uri = url_encode(&callback_url(env)?),
        oauth_scope = url_encode("read:org"),
    );
    redirect_response(302, &location, &[cookie])
}

/// `<WEB_ORIGIN>/api/auth/callback`: the callback URL registered with
/// the GitHub OAuth app, and both flows' exact `redirect_uri`.
fn callback_url(env: &Env) -> worker::Result<String> {
    let origin = env.var("WEB_ORIGIN")?.to_string();
    Ok(format!(
        "{}/api/auth/callback",
        origin.trim_end_matches('/')
    ))
}

/// GitHub's OAuth and API endpoints, overridable for the local smoke
/// test only; deployed environments use the real hosts.
fn github_oauth_base(env: &Env) -> String {
    env.var("GITHUB_OAUTH_BASE")
        .map_or_else(|_| "https://github.com".to_owned(), |var| var.to_string())
}

pub(crate) fn github_api_base(env: &Env) -> String {
    env.var("GITHUB_API_BASE").map_or_else(
        |_| "https://api.github.com".to_owned(),
        |var| var.to_string(),
    )
}

/// `GET /api/auth/callback`: the one OAuth callback, for sign-in and
/// for scope claims. The sealed state cookie names the flow that is
/// returning ([`session::open_flow_state`]) - never the path or a query
/// parameter, which a crafted link could choose - and the `state` must
/// be that cookie's before the flow's half runs ([`sign_in`],
/// [`claim_scope`]). A return without a `code` (GitHub sends
/// `error=access_denied` when the visitor cancels) or with another
/// state is refused as its cookie's flow; a request without a usable
/// cookie belongs to no flow and gets the sign-in refusal.
async fn callback(req: &Request, env: &Env, db: &D1Database) -> worker::Result<Response> {
    let secret = session_secret(env)?;
    // The state cookie is one-shot: cleared on every outcome.
    let clear_state = session::set_cookie(session::STATE_COOKIE, "", 0, session::STATE_COOKIE_PATH);

    let url = req.url()?;
    let mut code = None;
    let mut state_param = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "code" => code = Some(value.into_owned()),
            "state" => state_param = Some(value.into_owned()),
            _ => {}
        }
    }
    let opened = req
        .headers()
        .get("cookie")?
        .as_deref()
        .and_then(|header| session::cookie_value(header, session::STATE_COOKIE))
        .and_then(|sealed| session::open_flow_state(&secret, sealed, now_secs()));
    let Some((flow, expected_state)) = opened else {
        console_log!("sign-in refused: no valid state cookie");
        return denied(&[clear_state]);
    };
    let code = code.filter(|_| state_param.as_deref() == Some(expected_state.as_str()));
    // The code exchange is an outbound call under the OAuth client
    // secret, so it is admitted like the other pre-credential work.
    if code.is_some() && !oidc_admitted(req, env).await? {
        console_log!("sign-in refused: the client is over its admission budget");
        return match flow {
            session::Flow::Login => denied(&[clear_state]),
            session::Flow::Claim { .. } => claim_denied(&[clear_state]),
        };
    }
    match (flow, code) {
        (session::Flow::Login, Some(code)) => sign_in(env, db, &secret, &code, clear_state).await,
        (session::Flow::Claim { scope }, Some(code)) => {
            claim_scope(env, db, &code, &scope, clear_state).await
        }
        (session::Flow::Login, None) => {
            console_log!("sign-in refused: no code, or the state is not the cookie's");
            denied(&[clear_state])
        }
        (session::Flow::Claim { .. }, None) => claim_denied(&[clear_state]),
    }
}

/// The sign-in half of the callback: trade
/// the `code` for an access token, read the numeric GitHub id, admit
/// only allowlisted ids, and - when the id has no Cabin account yet -
/// hold account creation to the sign-up age gate ([`crate::signup`]).
/// The access token is used for that `/user` call and the notification
/// address read ([`notification_email_lookup`]) and dropped.
/// Every refusal is the same redirect to the website's `/login/denied/`
/// page with no account details, and logs the check that refused and
/// nothing of the account; the exception is the age refusal, which
/// appends the first eligible UTC date for the page to render and logs
/// nothing. Success redirects to `/dashboard/`. All targets are fixed relative paths
/// ([`crate::routes::POST_LOGIN_REDIRECT`]), never derived from request
/// input, so the callback cannot be turned into an open redirect.
async fn sign_in(
    env: &Env,
    db: &D1Database,
    secret: &[u8],
    code: &str,
    clear_state: String,
) -> worker::Result<Response> {
    let refused = |check: &str| {
        console_log!("sign-in refused: {check}");
        denied(std::slice::from_ref(&clear_state))
    };

    let Some(grant) = github_access_token(env, code, &callback_url(env)?).await? else {
        return refused("the GitHub code exchange failed");
    };
    let Some(user) = github_user(env, &grant.access_token).await? else {
        return refused("the GitHub user read failed");
    };
    // The numeric id is the identity; the login name is display-only.
    if !github_id_allowed(env, user.id)? {
        return refused("the account is not allowlisted");
    }
    // A first sign-in is also account creation, which the sign-up gate
    // holds to a minimum GitHub account age; a returning user has an
    // identity row already and proceeds unexamined ([`crate::signup`]).
    let existing_user = user_record(db, user.id).await?;
    match signup::gate(
        existing_user.is_some(),
        user.created_at.as_deref(),
        now_secs(),
    ) {
        signup::Gate::Proceed => {}
        signup::Gate::IneligibleUntil(date) => {
            return redirect_response(
                302,
                &format!("{LOGIN_DENIED_ACCOUNT_AGE_PREFIX}{date}"),
                &[clear_state],
            );
        }
        signup::Gate::Deny => return refused("the account's creation time is unusable"),
    }

    // The notification address is read with the sign-in's own token
    // and never decides the sign-in.
    let lookup = notification_email_lookup(
        env,
        &grant.access_token,
        notification_email::scope_granted(&grant.scope),
    )
    .await;
    let stored_email = existing_user
        .as_ref()
        .and_then(|existing| existing.notification_email.as_deref());

    // The identity upsert and the new session row: one transaction,
    // user-creation first - the identity insert reads its
    // `last_insert_rowid()`. The account id is bound as text on purpose
    // (the column is TEXT, and a numeric D1 bind rides as a float, which
    // would store "26405363.0").
    let account_id = user.id.to_string();
    let now = now_secs();
    let created_at = now_iso8601();
    let expires_at = now + session::SESSION_MAX_AGE_SECS;
    let session_id = auth::hex(&random_bytes::<16>()?);
    let secs = |at: u64| js_int(i64::try_from(at).expect("Unix seconds fit i64"));
    let mut statements = vec![
        db.prepare(sql::INSERT_USER_FOR_NEW_IDENTITY).bind(&[
            created_at.as_str().into(),
            GITHUB_PROVIDER.into(),
            account_id.as_str().into(),
        ])?,
        db.prepare(sql::UPSERT_IDENTITY).bind(&[
            GITHUB_PROVIDER.into(),
            account_id.as_str().into(),
            user.login.as_str().into(),
        ])?,
    ];
    // The sign-in that creates the account owes it the mail of that,
    // recorded with it. It follows the identity upsert, which reads
    // the user insert's `last_insert_rowid()`.
    if existing_user.is_none() {
        statements.push(db.prepare(sql::NOTIFY_ACCOUNT_CREATED).bind(&[
            GITHUB_PROVIDER.into(),
            account_id.as_str().into(),
            notifications::account_created(&user.login).into(),
            created_at.as_str().into(),
        ])?);
    }
    statements.extend(notification_email_statement(
        db,
        &account_id,
        stored_email,
        &lookup,
    )?);
    statements.extend([
        db.prepare(sql::PRUNE_EXPIRED_BROWSER_SESSIONS)
            .bind(&[secs(now)])?,
        db.prepare(sql::INSERT_BROWSER_SESSION).bind(&[
            session_id.as_str().into(),
            account_id.as_str().into(),
            secs(expires_at),
        ])?,
    ]);
    db.batch(statements).await?;

    let sealed = session::seal_session(secret, user.id, &session_id, expires_at);
    let cookie = session::set_cookie(
        session::SESSION_COOKIE,
        &sealed,
        session::SESSION_MAX_AGE_SECS,
        session::SESSION_COOKIE_PATH,
    );
    redirect_response(302, POST_LOGIN_REDIRECT, &[cookie, clear_state])
}

/// The claim half of the callback, for the `scope` the claim's start
/// route validated and sealed into the state cookie. Proves, with the
/// transient access token, control of the same-named GitHub account:
/// self-claim when the scope equals the authenticated user's lowercased
/// login, org claim when the user is an active admin of the same-named
/// organization ([`crate::claim`]). A granted claim freezes the scope to
/// the account's numeric id and seeds the claiming user as the first
/// `owner`, in one D1 batch; claims are permanent, so an already-claimed
/// scope refuses whoever asks - the original claimant included. Every
/// refusal is the same redirect to the denied target with no detail, and
/// the token is dropped at the end of this scope, never stored -
/// membership was proved *now*; the registry never holds GitHub
/// credentials.
async fn claim_scope(
    env: &Env,
    db: &D1Database,
    code: &str,
    scope: &str,
    clear_state: String,
) -> worker::Result<Response> {
    let Some(Grant { access_token, .. }) =
        github_access_token(env, code, &callback_url(env)?).await?
    else {
        return claim_denied(&[clear_state]);
    };
    let Some(user) = github_user(env, &access_token).await? else {
        return claim_denied(&[clear_state]);
    };
    // Claiming is for signed-up users: the allowlist gate mirrors
    // sign-in, and the claimant must already have a registry account -
    // the seeded owner row needs its registry-native user id.
    if !github_id_allowed(env, user.id)? {
        return claim_denied(&[clear_state]);
    }
    let Some(claimant) = user_record(db, user.id).await? else {
        return claim_denied(&[clear_state]);
    };

    // The numeric account id the scope string freezes to, from
    // `GET /users/<scope>` - bound before it is trusted: a self-claim
    // must resolve to the authenticated user themself, and an org claim
    // to the same organization the membership response proved the
    // claimant administers. Logins can be renamed and reassigned
    // between any two of these calls; the id equalities close that gap.
    let resolved = github_get(env, &access_token, &format!("/users/{scope}"))
        .await?
        .and_then(|body| claim::account_id(&body));
    let Some(proof_account_id) = resolved else {
        return claim_denied(&[clear_state]);
    };
    let bound = if claim::is_self_claim(scope, &user.login) {
        proof_account_id == user.id
    } else {
        let membership_path = format!(
            "/orgs/{scope}/memberships/{login}",
            login = url_encode(&user.login)
        );
        github_get(env, &access_token, &membership_path)
            .await?
            .and_then(|body| claim::org_membership_grant(&body, user.id))
            == Some(proof_account_id)
    };
    if !bound {
        return claim_denied(&[clear_state]);
    }

    // Permanence pre-check: an already-claimed scope refuses before
    // touching anything, whoever asks.
    if scope_exists(db, scope).await? {
        return claim_denied(&[clear_state]);
    }
    // Name fidelity (`claim::scope_refusal`): reserved vocabulary and
    // skeleton-confusable scopes refuse exactly like every other claim
    // failure. This preflight read answers early; the batch below
    // repeats the skeleton guard in SQL so two confusable claims racing
    // through their separate OAuth roundtrips cannot both land.
    let exempt = names::parse_scope_list(
        &env.var("CLAIM_SKELETON_EXEMPT_SCOPES")
            .map_or_default(|value| value.to_string()),
    );
    if claim::scope_refusal(scope, &claimed_scope_names(db).await?, &exempt) {
        return claim_denied(&[clear_state]);
    }
    let skeleton = if exempt.iter().any(|exempt| exempt == scope) {
        JsValue::NULL
    } else {
        names::skeleton(scope).into()
    };

    let account_id = proof_account_id.to_string();
    if !persist_claim_grant(db, scope, skeleton, &account_id, &claimant).await? {
        return claim_denied(&[clear_state]);
    }
    redirect_response(302, CLAIM_GRANTED_REDIRECT, &[clear_state])
}

/// Persists one granted claim - the scope row, the seeded first owner,
/// and the two append-only history rows - in one D1 batch. The claimant's
/// lifetime claim limit rides inside the batch's guards rather than a
/// preflight read, so two concurrent claims by the same user cannot
/// both slip under it. `Ok(false)` refuses: either a guard suppressed
/// the whole batch (each statement repeats the limit and skeleton
/// guards, so zero changed rows on the scope insert means nothing was
/// written), or an exact-name race was lost - the
/// primary-key insert fails and rolls the batch back, seeding no owner
/// and consuming no claim capacity. `skeleton` is the scope's
/// confusability skeleton for the in-SQL fidelity guard, `NULL` for
/// an operator-exempted scope.
async fn persist_claim_grant(
    db: &D1Database,
    scope: &str,
    skeleton: JsValue,
    account_id: &str,
    claimant: &UserRecord,
) -> worker::Result<bool> {
    let claimed_at = now_iso8601();
    let claim_limit = js_int(
        i64::try_from(quota::quotas_for_class(&claimant.quota_class).max_scope_claims_total)
            .unwrap_or(i64::MAX),
    );
    let batch = db
        .batch(vec![
            db.prepare(sql::CLAIM_SCOPE).bind(&[
                scope.into(),
                GITHUB_PROVIDER.into(),
                account_id.into(),
                claimed_at.as_str().into(),
                js_int(claimant.user_id),
                claim_limit.clone(),
                skeleton.clone(),
            ])?,
            db.prepare(sql::SEED_CLAIM_OWNER).bind(&[
                scope.into(),
                js_int(claimant.user_id),
                claim_limit.clone(),
                skeleton.clone(),
            ])?,
            db.prepare(sql::RECORD_SCOPE_CLAIM).bind(&[
                scope.into(),
                js_int(claimant.user_id),
                claimed_at.as_str().into(),
                claim_limit,
                skeleton,
            ])?,
            db.prepare(sql::RECORD_CLAIM_EVENT).bind(&[
                scope.into(),
                js_int(claimant.user_id),
                claimed_at.as_str().into(),
            ])?,
            db.prepare(sql::NOTIFY_SCOPE_CLAIMED).bind(&[
                scope.into(),
                js_int(claimant.user_id),
                claimed_at.as_str().into(),
            ])?,
        ])
        .await;
    let results = match batch {
        Ok(results) => results,
        Err(err) => {
            // A lost claim race is a refusal like any other claim of a
            // taken scope; anything else is a real error.
            if scope_exists(db, scope).await? {
                return Ok(false);
            }
            return Err(err);
        }
    };
    let scope_insert = results
        .first()
        .ok_or_else(|| worker::Error::RustError("missing claim batch result 0".to_owned()))?;
    Ok(changed_rows(scope_insert.meta()?) > 0)
}

/// The uniform claim refusal: whatever failed, the same redirect with no
/// detail.
fn claim_denied(cookies: &[String]) -> worker::Result<Response> {
    redirect_response(302, CLAIM_DENIED_REDIRECT, cookies)
}

#[derive(Deserialize)]
pub(crate) struct UserRecord {
    pub(crate) user_id: i64,
    login_snapshot: String,
    quota_class: String,
    pub(crate) notification_email: Option<String>,
}

#[derive(Deserialize)]
struct CountRecord {
    n: i64,
}

#[derive(Deserialize)]
struct ScopeNameRecord {
    name: String,
}

/// Every claimed scope name, for the claim callback's skeleton
/// confusability refusal.
async fn claimed_scope_names(db: &D1Database) -> worker::Result<Vec<String>> {
    let records: Vec<ScopeNameRecord> = db.prepare(sql::LIST_SCOPE_NAMES).all().await?.results()?;
    Ok(records.into_iter().map(|record| record.name).collect())
}

/// Whether the scope is already claimed: the claim callback's
/// permanence check.
async fn scope_exists(db: &D1Database, scope: &str) -> worker::Result<bool> {
    let record: Option<CountRecord> = db
        .prepare(sql::SCOPE_EXISTS)
        .bind(&[scope.into()])?
        .first(None)
        .await?;
    Ok(record.is_some_and(|record| record.n > 0))
}

/// Whether the user holds the `owner` role in the scope: the gate on
/// every membership-management endpoint.
async fn scope_owner(db: &D1Database, scope: &str, user_id: i64) -> worker::Result<bool> {
    let record: Option<CountRecord> = db
        .prepare(sql::SCOPE_OWNER_MEMBERSHIP)
        .bind(&[scope.into(), js_int(user_id)])?
        .first(None)
        .await?;
    Ok(record.is_some_and(|record| record.n > 0))
}

#[derive(Deserialize)]
struct UsageRecord {
    stored_bytes: i64,
    upload_bytes_today: i64,
    uploads_today: i64,
    verified_count: i64,
    pending_count: i64,
    rejected_count: i64,
}

#[derive(Deserialize)]
struct PackageCountRecord {
    n: i64,
}

/// `GET /api/v1/user/usage`: the usage-and-quotas payload.
async fn usage(db: &D1Database, user: UserRecord) -> worker::Result<Response> {
    // "Today" is the UTC calendar day, the same lexicographic window the
    // publish quotas use; a non-ISO clock (impossible in practice) only
    // zeroes the today counters. The package count matches the quota
    // semantics: packages the user created, not merely published into.
    let now = now_iso8601();
    let day_prefix = quota::utc_day_prefix(&now).unwrap_or(&now);
    // Rejected versions keep their row (the verdict trail and the
    // republish carve-out live there) but their bytes were refunded, so
    // they are excluded from the stored sum; the per-status counts show
    // where everything the user published stands.
    let usage_record: Option<UsageRecord> = db
        .prepare(sql::USER_USAGE)
        .bind(&[js_int(user.user_id), day_prefix.into()])?
        .first(None)
        .await?;
    let usage_record = usage_record.unwrap_or(UsageRecord {
        stored_bytes: 0,
        upload_bytes_today: 0,
        uploads_today: 0,
        verified_count: 0,
        pending_count: 0,
        rejected_count: 0,
    });
    let package_record: Option<PackageCountRecord> = db
        .prepare(sql::USER_CREATED_PACKAGE_COUNT)
        .bind(&[js_int(user.user_id)])?
        .first(None)
        .await?;
    let claim_record: Option<CountRecord> = db
        .prepare(sql::USER_SCOPE_CLAIM_COUNT)
        .bind(&[js_int(user.user_id)])?
        .first(None)
        .await?;
    let usage = user_api::UsageInfo {
        quotas: quota::quotas_for_class(&user.quota_class),
        quota_class: user.quota_class,
        package_count: non_negative(package_record.map_or(0, |record| record.n)),
        scope_claims: non_negative(claim_record.map_or(0, |record| record.n)),
        stored_bytes: non_negative(usage_record.stored_bytes),
        upload_bytes_today: non_negative(usage_record.upload_bytes_today),
        uploads_today: non_negative(usage_record.uploads_today),
        verified_count: non_negative(usage_record.verified_count),
        pending_count: non_negative(usage_record.pending_count),
        rejected_count: non_negative(usage_record.rejected_count),
    };
    json_response(&user_api::usage_json(&usage))
}

#[derive(Deserialize)]
struct PackageVersionRecord {
    scope: String,
    name: String,
    version: String,
    revision: String,
    verification: String,
    yanked: i64,
    published_at: String,
    downloads: i64,
    is_current: i64,
}

/// `GET /api/v1/user/packages`: the packages the user created in scopes
/// it is still a member of, every version's verification and yanked
/// state included. Each package is listed under its canonical
/// `<scope>/<name>` name. The ORDER BY keeps the payload deterministic
/// and the rows grouped by name for [`user_api::packages_json`];
/// versions run newest first.
async fn list_packages(db: &D1Database, user_id: i64) -> worker::Result<Response> {
    let records: Vec<PackageVersionRecord> = db
        .prepare(sql::LIST_USER_PACKAGES)
        .bind(&[js_int(user_id)])?
        .all()
        .await?
        .results()?;
    let rows: Vec<user_api::PackageVersionRow> = records
        .into_iter()
        .map(|record| user_api::PackageVersionRow {
            name: format!("{}/{}", record.scope, record.name),
            version: record.version,
            revision: record.revision,
            verification: record.verification,
            yanked: record.yanked != 0,
            published_at: record.published_at,
            downloads: non_negative(record.downloads),
            is_current: record.is_current != 0,
        })
        .collect();
    json_response(&user_api::packages_json(&rows))
}

#[derive(Deserialize)]
struct SearchVersionRecord {
    scope: String,
    name: String,
    version: String,
    yanked: i64,
    published_at: String,
    downloads: i64,
}

/// `GET /api/v1/user/search?q=<term>`: substring search over the
/// visible (verified) packages for the dashboard. The query is
/// validated and the rows are grouped, ranked, and truncated in
/// [`user_api`]; visibility is the SQL statement's verified filter,
/// so pending and rejected versions can never influence a hit, its
/// newest version, or its download total.
async fn search(req: &Request, db: &D1Database) -> worker::Result<Response> {
    let url = req.url()?;
    let q = url
        .query_pairs()
        .find_map(|(key, value)| (key == "q").then(|| value.into_owned()));
    let query = match user_api::parse_search_query(q.as_deref()) {
        Ok(query) => query,
        Err(detail) => return json_error(400, detail),
    };
    let records: Vec<SearchVersionRecord> = db
        .prepare(sql::SEARCH_VERIFIED_VERSIONS)
        .bind(&[query.as_str().into()])?
        .all()
        .await?
        .results()?;
    let rows: Vec<user_api::SearchVersionRow> = records
        .into_iter()
        .map(|record| user_api::SearchVersionRow {
            scope: record.scope,
            name: record.name,
            version: record.version,
            yanked: record.yanked != 0,
            published_at: record.published_at,
            downloads: non_negative(record.downloads),
        })
        .collect();
    json_response(&user_api::search_json(&rows, &query))
}

/// Whether the package is visible on the session plane (at least one
/// verified version): the gate shared by the package-detail and
/// reverse-dependencies routes, so their authenticated 404s are
/// identical by construction.
async fn package_visible(db: &D1Database, scope: &str, name: &str) -> worker::Result<bool> {
    let record: Option<CountRecord> = db
        .prepare(sql::HAS_VERIFIED_VERSION)
        .bind(&[scope.into(), name.into()])?
        .first(None)
        .await?;
    Ok(record.is_some_and(|record| record.n > 0))
}

#[derive(Deserialize)]
struct PackageDetailRecord {
    version: String,
    revision: String,
    metadata_json: String,
    yanked: i64,
    published_at: String,
    downloads: i64,
}

/// `GET /api/v1/user/package/<scope>/<name>`: one visible package's
/// verified versions and its newest version's runtime dependencies.
async fn package_detail(db: &D1Database, scope: &str, name: &str) -> worker::Result<Response> {
    if !package_visible(db, scope, name).await? {
        return json_error(404, error::NOT_FOUND);
    }
    let records: Vec<PackageDetailRecord> = db
        .prepare(sql::VERIFIED_VERSION_DETAILS)
        .bind(&[scope.into(), name.into()])?
        .all()
        .await?
        .results()?;
    let rows: Vec<user_api::PackageDetailRow> = records
        .into_iter()
        .map(|record| user_api::PackageDetailRow {
            version: record.version,
            revision: record.revision,
            metadata_json: record.metadata_json,
            yanked: record.yanked != 0,
            published_at: record.published_at,
            downloads: non_negative(record.downloads),
        })
        .collect();
    match user_api::package_detail_json(scope, name, &rows) {
        Ok(body) => json_response(&body),
        Err(detail) => {
            console_error!("package detail for {scope}/{name}: {detail}");
            json_error(500, error::INTERNAL)
        }
    }
}

#[derive(Deserialize)]
struct DependentVersionRecord {
    scope: String,
    name: String,
    version: String,
    published_at: String,
}

/// `GET /api/v1/user/package/<scope>/<name>/reverse-dependencies`:
/// the visible packages with a verified version depending on the
/// target, grouped and ordered in [`user_api`]. The target gate runs
/// first, so an invisible target answers 404 without the dependents
/// scan.
async fn reverse_dependencies(
    db: &D1Database,
    scope: &str,
    name: &str,
) -> worker::Result<Response> {
    if !package_visible(db, scope, name).await? {
        return json_error(404, error::NOT_FOUND);
    }
    let key = format!("{scope}/{name}");
    let records: Vec<DependentVersionRecord> = db
        .prepare(sql::REVERSE_DEPENDENCIES)
        .bind(&[key.as_str().into()])?
        .all()
        .await?
        .results()?;
    let rows: Vec<user_api::DependentVersionRow> = records
        .into_iter()
        .map(|record| user_api::DependentVersionRow {
            scope: record.scope,
            name: record.name,
            version: record.version,
            published_at: record.published_at,
        })
        .collect();
    json_response(&user_api::reverse_dependencies_json(&rows))
}

#[derive(Deserialize)]
struct SourceVersionRecord {
    revision: String,
    archive_size: i64,
}

/// `GET /api/v1/user/source/<scope>/<name>/<version>`: a ranged read of
/// a verified version's archive for the website's source viewer. Any
/// verified version is readable - not only the session user's own
/// packages, and yanked stays viewable, both matching the artifact
/// route - while pending, rejected, corrupt-status, and missing rows
/// are all the same 404 by construction (the verified filter sits in
/// the query). The `Range` header is required (`400` without one),
/// capped at [`source::MAX_RANGE_BYTES`] (`416` otherwise), and
/// resolved against the row's stored archive size before R2 is
/// consulted, so R2 never sees an unsatisfiable range. A source read is
/// never counted as a download and never consults the service mode: the
/// session plane is exempt from the read-side budget gate. It is
/// **not** exempt from the cost governor: every ranged read is a
/// billable R2 operation, so the viewer draws from its own `b_source`
/// pool with a per-user daily fairness cap, and fails closed - a
/// refusal or an unreachable governor answers before R2 is consulted.
#[allow(clippy::too_many_arguments)] // the route triple plus the session plumbing
async fn package_source(
    req: &Request,
    env: &Env,
    db: &D1Database,
    user: &UserRecord,
    scope: &str,
    name: &str,
    version: &str,
) -> worker::Result<Response> {
    let range = match source::parse_range(req.headers().get("range")?.as_deref()) {
        Ok(range) => range,
        Err(refusal) => return json_error(refusal.status, refusal.detail),
    };
    let record: Option<SourceVersionRecord> = db
        .prepare(sql::SOURCE_VERSION_LOOKUP)
        .bind(&[scope.into(), name.into(), version.into()])?
        .first(None)
        .await?;
    let Some(record) = record else {
        return json_error(404, error::NOT_FOUND);
    };
    let size = non_negative(record.archive_size);
    let Some(resolved) = source::resolve_range(range, size) else {
        let mut response = json_error(416, source::RANGE_UNSATISFIABLE)?;
        response
            .headers_mut()
            .set("content-range", &source::unsatisfiable_content_range(size))?;
        return Ok(response);
    };

    let quotas = quota::quotas_for_class(&user.quota_class);
    let decision = governor::Decision {
        consume: vec![governor::Consume {
            pool: governor::OpPool::BSource,
            n: 1,
            principal: Some(user.user_id.to_string()),
            principal_cap: Some(quotas.source_reads_per_day),
        }],
    };
    match governor_client::decide(env, &decision).await {
        governor_client::Gate::Allowed => {}
        governor_client::Gate::Refused(refusal) => {
            return source_read_refusal(refusal.as_ref());
        }
    }

    let key = crate::publication::archive_key(scope, name, version, &record.revision);
    let object = env
        .bucket("ARCHIVES")?
        .get(&key)
        .range(worker::Range::OffsetWithLength {
            offset: resolved.offset,
            length: resolved.length,
        })
        .execute()
        .await?;
    let Some(object) = object else {
        console_error!("blob {key} for {scope}/{name}@{version} is missing from R2");
        return json_error(500, error::INTERNAL);
    };
    // The row's archive_size resolved the range; if the object
    // disagrees, the headers below would lie about the bytes, so refuse
    // instead.
    if object.size() != size {
        console_error!(
            "blob {key} for {scope}/{name}@{version} is {} bytes but the row says {size}",
            object.size()
        );
        return json_error(500, error::INTERNAL);
    }
    let Some(body) = object.body() else {
        console_error!("blob {key} for {scope}/{name}@{version} has no body");
        return json_error(500, error::INTERNAL);
    };
    // Buffered, not streamed: the cap keeps a slice comfortably in
    // memory, and only a fixed-length body makes the runtime emit the
    // exact Content-Length (a generic stream is re-framed as chunked).
    // The byte count doubles as the integrity check on the R2 read.
    let bytes = body.bytes().await?;
    if usize::try_from(resolved.length) != Ok(bytes.len()) {
        console_error!(
            "blob {key} for {scope}/{name}@{version} returned {} bytes for a {}-byte range",
            bytes.len(),
            resolved.length
        );
        return json_error(500, error::INTERNAL);
    }
    let mut response = Response::from_bytes(bytes)?.with_status(206);
    let headers = response.headers_mut();
    headers.set("content-type", "application/octet-stream")?;
    headers.set("accept-ranges", "bytes")?;
    headers.set("content-range", &source::content_range(resolved, size))?;
    web_headers(headers)?;
    Ok(response)
}

/// Reads a session-plane mutation under the shared JSON-body cap.
async fn session_body(req: &mut Request) -> worker::Result<Option<Vec<u8>>> {
    crate::glue::bounded_body(req, crate::glue::MAX_MUTATION_BODY_BYTES).await
}

#[derive(Deserialize)]
struct MemberRecord {
    provider_account_id: String,
    login_snapshot: String,
    role: String,
}

/// `GET /api/v1/user/scopes/<scope>/members`: the scope's members with
/// their GitHub ids and display logins. Owner-gated like every
/// membership-management endpoint, behind the uniform 403.
async fn list_scope_members(
    db: &D1Database,
    user_id: i64,
    scope: &str,
) -> worker::Result<Response> {
    if !scope_owner(db, scope, user_id).await? {
        return json_error(403, error::SCOPE_OWNER_REQUIRED);
    }
    let records: Vec<MemberRecord> = db
        .prepare(sql::LIST_SCOPE_MEMBERS)
        .bind(&[scope.into(), GITHUB_PROVIDER.into()])?
        .all()
        .await?
        .results()?;
    let rows: Vec<user_api::MemberRow> = records
        .into_iter()
        .map(|record| user_api::MemberRow {
            // Written from an i64 on sign-in; 0 would only make a
            // corrupted row visible, never hide it.
            github_id: record.provider_account_id.parse().unwrap_or(0),
            login: record.login_snapshot,
            role: record.role,
        })
        .collect();
    json_response(&user_api::members_json(&rows))
}

/// The target member's registry user and current role in the scope, by
/// GitHub id: members are managed by the external identity the claim
/// proofs speak, resolved through `identities` like the session itself.
async fn member_state(
    db: &D1Database,
    scope: &str,
    github_id: i64,
) -> worker::Result<Option<(i64, Option<String>)>> {
    let Some(target) = user_record(db, github_id).await? else {
        return Ok(None);
    };
    let role: Option<RoleRecord> = db
        .prepare(sql::SCOPE_MEMBER_ROLE)
        .bind(&[scope.into(), js_int(target.user_id)])?
        .first(None)
        .await?;
    Ok(Some((target.user_id, role.map(|record| record.role))))
}

#[derive(Deserialize)]
struct RoleRecord {
    role: String,
}

/// The statement that records the mails of a change to `scope`'s
/// members (`sql::NOTIFY_MEMBERSHIP`): `member` added with `role`
/// under an invitation `by` sent or, with no role, removed by `by`. It
/// goes in the batch that makes the change, after it.
fn membership_mail(
    db: &D1Database,
    scope: &str,
    member: i64,
    by: i64,
    now: &str,
    role: Option<&str>,
) -> worker::Result<D1PreparedStatement> {
    db.prepare(sql::NOTIFY_MEMBERSHIP).bind(&[
        scope.into(),
        js_int(member),
        js_int(by),
        GITHUB_PROVIDER.into(),
        now.into(),
        role.map_or(JsValue::NULL, JsValue::from),
    ])
}

#[derive(Deserialize)]
struct InvitationListRecord {
    provider_account_id: String,
    login_snapshot: String,
    role: String,
    invited_by: String,
    created_at: String,
    expires_at: String,
}

/// `GET /api/v1/user/scopes/<scope>/invitations`: the scope's open
/// invitations. Owner-gated behind the uniform 403.
async fn list_scope_invitations(
    db: &D1Database,
    user_id: i64,
    scope: &str,
) -> worker::Result<Response> {
    if !scope_owner(db, scope, user_id).await? {
        return json_error(403, error::SCOPE_OWNER_REQUIRED);
    }
    let records: Vec<InvitationListRecord> = db
        .prepare(sql::LIST_SCOPE_INVITATIONS)
        .bind(&[scope.into(), GITHUB_PROVIDER.into(), now_iso8601().into()])?
        .all()
        .await?
        .results()?;
    let rows: Vec<user_api::InvitationRow> = records
        .into_iter()
        .map(|record| user_api::InvitationRow {
            github_id: record.provider_account_id.parse().unwrap_or(0),
            login: record.login_snapshot,
            role: record.role,
            invited_by: record.invited_by,
            created_at: record.created_at,
            expires_at: record.expires_at,
        })
        .collect();
    json_response(&user_api::scope_invitations_json(&rows))
}

#[derive(Deserialize)]
struct InvitationRecord {
    role: String,
    invited_by: i64,
    expires_at: String,
}

/// `POST /api/v1/user/scopes/<scope>/invitations`: invite an account by
/// GitHub numeric id; it becomes a member only when it accepts. The
/// account must already have signed in - membership rows key on the
/// registry-native user - and a member keeps their role (there is no
/// role-change endpoint). An invitation answers `429` once the scope's
/// invitations of the UTC day owe `quota::SCOPE_GRANT_MAILS_PER_DAY`
/// mails.
async fn invite_scope_member(
    req: &mut Request,
    db: &D1Database,
    session: &session::Session,
    user_id: i64,
    scope: &str,
) -> worker::Result<Response> {
    if !csrf_ok(req)? {
        return json_error(403, error::CSRF_REQUIRED);
    }
    if !scope_owner(db, scope, user_id).await? {
        return json_error(403, error::SCOPE_OWNER_REQUIRED);
    }
    let Some(body) = session_body(req).await? else {
        return json_error(400, user_api::INVALID_INVITATION_BODY);
    };
    let parsed = match user_api::parse_invite(&body) {
        Ok(parsed) => parsed,
        Err(detail) => return json_error(400, detail),
    };
    let Some((target_user_id, existing_role)) = member_state(db, scope, parsed.github_id).await?
    else {
        return json_error(400, error::MEMBER_HAS_NO_ACCOUNT);
    };
    if let Some(role) = existing_role {
        return json_response(&user_api::invitation_sent_json(
            parsed.github_id,
            &role,
            None,
            false,
        ));
    }
    let now = now_iso8601();
    let target = [scope.into(), js_int(target_user_id)];
    let results = db
        .batch(vec![
            db.prepare(sql::INVITE_SCOPE_MEMBER).bind(&[
                scope.into(),
                js_int(target_user_id),
                parsed.role.as_str().into(),
                js_int(user_id),
                now.as_str().into(),
                quota::INVITATION_LIFETIME.into(),
                quota::SCOPE_GRANT_MAILS_PER_DAY.into(),
                session.id.as_str().into(),
            ])?,
            db.prepare(sql::RECORD_INVITATION_EVENT).bind(&target)?,
            db.prepare(sql::NOTIFY_INVITATION).bind(&[
                scope.into(),
                js_int(target_user_id),
                GITHUB_PROVIDER.into(),
            ])?,
            db.prepare(sql::SCOPE_INVITATION).bind(&[
                scope.into(),
                js_int(target_user_id),
                now.as_str().into(),
            ])?,
            db.prepare(sql::SCOPE_MEMBER_ROLE).bind(&target)?,
        ])
        .await?;
    let [invite, _, _, invitation, member] = results.as_slice() else {
        return Err(worker::Error::RustError(
            "missing invitation batch results".to_owned(),
        ));
    };
    let sent = changed_rows(invite.meta()?) > 0;
    // Nothing written means the caller's session or ownership is gone,
    // the account became a member or holds an open invitation already,
    // or else the scope's daily limit refused it.
    if !sent {
        if let Some(refused) = lapsed_owner(db, session, scope, user_id).await? {
            return Ok(refused);
        }
        if let Some(RoleRecord { role }) = member.results::<RoleRecord>()?.pop() {
            return json_response(&user_api::invitation_sent_json(
                parsed.github_id,
                &role,
                None,
                false,
            ));
        }
    }
    let Some(open) = invitation.results::<InvitationRecord>()?.pop() else {
        return scope_rate_limited(&now);
    };
    json_response(&user_api::invitation_sent_json(
        parsed.github_id,
        &open.role,
        Some(&open.expires_at),
        sent,
    ))
}

/// The `429` of a change the scope's daily limit refused at `now`.
fn scope_rate_limited(now: &str) -> worker::Result<Response> {
    let denial = &quota::SCOPE_RATE_LIMITED;
    let mut response = json_response(&error::envelope_with_code(denial.detail, denial.code))?
        .with_status(denial.status);
    response.headers_mut().set(
        "retry-after",
        &governor::secs_to_next_utc_day(now).to_string(),
    )?;
    Ok(response)
}

/// `POST /api/v1/user/scopes/<scope>/invitations/<github_id>/revoke`:
/// idempotent (no open invitation is a `changed: false` no-op).
async fn revoke_scope_invitation(
    req: &Request,
    db: &D1Database,
    session: &session::Session,
    user_id: i64,
    scope: &str,
    github_id: i64,
) -> worker::Result<Response> {
    if !csrf_ok(req)? {
        return json_error(403, error::CSRF_REQUIRED);
    }
    if !scope_owner(db, scope, user_id).await? {
        return json_error(403, error::SCOPE_OWNER_REQUIRED);
    }
    let Some(target) = user_record(db, github_id).await? else {
        return json_response(&user_api::invitation_revoked_json(github_id, false));
    };
    let results = db
        .batch(vec![
            db.prepare(sql::RECORD_REVOKE_EVENT).bind(&[
                scope.into(),
                js_int(target.user_id),
                js_int(user_id),
                now_iso8601().into(),
                session.id.as_str().into(),
            ])?,
            db.prepare(sql::DELETE_SCOPE_INVITATION)
                .bind(&[scope.into(), js_int(target.user_id)])?,
        ])
        .await?;
    let revoked = first_changed(&results)?;
    if !revoked && let Some(refused) = lapsed_owner(db, session, scope, user_id).await? {
        return Ok(refused);
    }
    json_response(&user_api::invitation_revoked_json(github_id, revoked))
}

/// Whether a batch's first statement, which the ones after it follow,
/// changed a row.
fn first_changed(results: &[D1Result]) -> worker::Result<bool> {
    let first = results
        .first()
        .ok_or_else(|| worker::Error::RustError("missing batch result 0".to_owned()))?;
    Ok(changed_rows(first.meta()?) > 0)
}

#[derive(Deserialize)]
struct HistoryRecord {
    event: String,
    role: String,
    created_at: String,
    provider_account_id: String,
    login_snapshot: String,
    actor_account_id: String,
    actor_login: String,
}

/// `GET /api/v1/user/scopes/<scope>/history`: the newest
/// `user_api::HISTORY_LIMIT` membership events. Owner-gated behind the
/// uniform 403.
async fn scope_history(db: &D1Database, user_id: i64, scope: &str) -> worker::Result<Response> {
    if !scope_owner(db, scope, user_id).await? {
        return json_error(403, error::SCOPE_OWNER_REQUIRED);
    }
    let records: Vec<HistoryRecord> = db
        .prepare(sql::LIST_SCOPE_HISTORY)
        .bind(&[
            scope.into(),
            GITHUB_PROVIDER.into(),
            user_api::HISTORY_LIMIT.into(),
        ])?
        .all()
        .await?
        .results()?;
    let rows: Vec<user_api::HistoryRow> = records
        .into_iter()
        .map(|record| user_api::HistoryRow {
            event: record.event,
            github_id: record.provider_account_id.parse().unwrap_or(0),
            login: record.login_snapshot,
            role: record.role,
            actor_github_id: record.actor_account_id.parse().unwrap_or(0),
            actor_login: record.actor_login,
            at: record.created_at,
        })
        .collect();
    json_response(&user_api::history_json(&rows))
}

/// `GET /api/v1/user/invitations`.
async fn list_invitations(db: &D1Database, user_id: i64) -> worker::Result<Response> {
    let rows: Vec<user_api::ReceivedInvitationRow> = db
        .prepare(sql::LIST_USER_INVITATIONS)
        .bind(&[
            js_int(user_id),
            GITHUB_PROVIDER.into(),
            now_iso8601().into(),
        ])?
        .all()
        .await?
        .results()?;
    json_response(&user_api::invitations_json(&rows))
}

/// The answer to an accept or decline that changed nothing: `401` once
/// the session no longer stands, else `404` - there is no such
/// invitation for this account to answer, whether or not the scope
/// exists.
async fn unanswerable(db: &D1Database, session: &session::Session) -> worker::Result<Response> {
    if session.expires_at <= now_secs() || session_user(db, session).await?.is_none() {
        return json_error(401, error::AUTH_REQUIRED);
    }
    json_error(404, error::NOT_FOUND)
}

/// `POST /api/v1/user/invitations/<scope>/accept`: the session's
/// account becomes a member with the role its body names.
async fn accept_invitation(
    req: &mut Request,
    db: &D1Database,
    session: &session::Session,
    user_id: i64,
    scope: &str,
) -> worker::Result<Response> {
    if !csrf_ok(req)? {
        return json_error(403, error::CSRF_REQUIRED);
    }
    let Some(body) = session_body(req).await? else {
        return json_error(400, user_api::INVALID_ACCEPT_BODY);
    };
    let role = match user_api::parse_accept(&body) {
        Ok(role) => role,
        Err(detail) => return json_error(400, detail),
    };
    let now = now_iso8601();
    let open: Option<InvitationRecord> = db
        .prepare(sql::SCOPE_INVITATION)
        .bind(&[scope.into(), js_int(user_id), now.as_str().into()])?
        .first(None)
        .await?;
    let Some(open) = open else {
        return unanswerable(db, session).await;
    };
    let target = [scope.into(), js_int(user_id)];
    let results = db
        .batch(vec![
            db.prepare(sql::ACCEPT_SCOPE_INVITATION).bind(&[
                scope.into(),
                js_int(user_id),
                role.as_str().into(),
                js_int(open.invited_by),
                now.as_str().into(),
                session.id.as_str().into(),
            ])?,
            db.prepare(sql::RECORD_ACCEPT_EVENT).bind(&[
                scope.into(),
                js_int(user_id),
                now.as_str().into(),
            ])?,
            db.prepare(sql::DELETE_SCOPE_INVITATION).bind(&target)?,
            membership_mail(db, scope, user_id, open.invited_by, &now, Some(&role))?,
        ])
        .await?;
    if !first_changed(&results)? {
        return unanswerable(db, session).await;
    }
    json_response(&user_api::invitation_answered_json(scope, Some(&role)))
}

/// `POST /api/v1/user/invitations/<scope>/decline`.
async fn decline_invitation(
    req: &Request,
    db: &D1Database,
    session: &session::Session,
    user_id: i64,
    scope: &str,
) -> worker::Result<Response> {
    if !csrf_ok(req)? {
        return json_error(403, error::CSRF_REQUIRED);
    }
    let results = db
        .batch(vec![
            db.prepare(sql::RECORD_DECLINE_EVENT).bind(&[
                scope.into(),
                js_int(user_id),
                now_iso8601().into(),
                session.id.as_str().into(),
            ])?,
            db.prepare(sql::DELETE_SCOPE_INVITATION)
                .bind(&[scope.into(), js_int(user_id)])?,
        ])
        .await?;
    if !first_changed(&results)? {
        return unanswerable(db, session).await;
    }
    json_response(&user_api::invitation_answered_json(scope, None))
}

/// The refusal for a membership write that changed nothing because the
/// caller's session no longer stands or the caller no longer owns
/// `scope`; `None` while both hold.
async fn lapsed_owner(
    db: &D1Database,
    session: &session::Session,
    scope: &str,
    user_id: i64,
) -> worker::Result<Option<Response>> {
    if session.expires_at <= now_secs() || session_user(db, session).await?.is_none() {
        return json_error(401, error::AUTH_REQUIRED).map(Some);
    }
    if !scope_owner(db, scope, user_id).await? {
        return json_error(403, error::SCOPE_OWNER_REQUIRED).map(Some);
    }
    Ok(None)
}

/// `POST /api/v1/user/scopes/<scope>/members/<github_id>/remove`:
/// idempotent (an unknown account or a non-member is a `changed: false`
/// no-op), except that removing the last owner is refused - the SQL
/// guard enforces it under concurrency, and a removal it blocked answers
/// 409.
async fn remove_scope_member(
    req: &Request,
    db: &D1Database,
    session: &session::Session,
    user_id: i64,
    scope: &str,
    github_id: i64,
) -> worker::Result<Response> {
    if !csrf_ok(req)? {
        return json_error(403, error::CSRF_REQUIRED);
    }
    if !scope_owner(db, scope, user_id).await? {
        return json_error(403, error::SCOPE_OWNER_REQUIRED);
    }
    let Some((target_user_id, existing_role)) = member_state(db, scope, github_id).await? else {
        return json_response(&user_api::member_removed_json(github_id, false));
    };
    if existing_role.is_none() {
        return json_response(&user_api::member_removed_json(github_id, false));
    }
    let now = now_iso8601();
    let removal = [
        scope.into(),
        js_int(target_user_id),
        js_int(user_id),
        session.id.as_str().into(),
        now.as_str().into(),
    ];
    db.batch(vec![
        db.prepare(sql::RECORD_REMOVE_EVENT).bind(&removal)?,
        db.prepare(sql::REMOVE_SCOPE_MEMBER).bind(&removal)?,
        membership_mail(db, scope, target_user_id, user_id, &now, None)?,
        db.prepare(sql::RECORD_LAPSED_INVITATION_EVENTS).bind(&[
            scope.into(),
            js_int(target_user_id),
            js_int(user_id),
            now.as_str().into(),
        ])?,
        db.prepare(sql::DELETE_LAPSED_INVITATIONS)
            .bind(&[scope.into(), js_int(target_user_id)])?,
    ])
    .await?;
    // The membership after the guarded DELETE is the outcome: still
    // present means the caller's session or ownership is gone, or else
    // the last-owner rule blocked it.
    let remaining: Option<RoleRecord> = db
        .prepare(sql::SCOPE_MEMBER_ROLE)
        .bind(&[scope.into(), js_int(target_user_id)])?
        .first(None)
        .await?;
    if remaining.is_some() {
        if let Some(refused) = lapsed_owner(db, session, scope, user_id).await? {
            return Ok(refused);
        }
        return json_error(409, error::LAST_OWNER);
    }
    json_response(&user_api::member_removed_json(github_id, true))
}

/// GitHub's access-token endpoint answers errors as 200s with an error
/// body; a missing `access_token` field means the code was refused.
#[derive(Deserialize)]
struct AccessTokenResponse {
    access_token: Option<String>,
    scope: Option<String>,
}

/// A code exchange's access token with the scopes GitHub granted it,
/// comma-separated: what the user approved, which can be less than the
/// authorize request asked for.
struct Grant {
    access_token: String,
    scope: String,
}

/// The `/user` fields the callback reads. The numeric `id` - stable
/// across renames, unlike `login` - is the identity the allowlist keys
/// on. `created_at` is optional so that only the sign-up gate, its one
/// consumer, can fail on it ([`crate::signup`]): an existing user's
/// sign-in and the claim flow parse the same shape and must not gain a
/// new failure mode from a field they never read.
#[derive(Deserialize)]
struct GithubUser {
    id: i64,
    login: String,
    created_at: Option<String>,
}

/// Trades the OAuth `code` for an access token. `None` is the uniform
/// "GitHub said no" answer; only infrastructure errors surface as `Err`.
/// Callers hold the token for their few verification reads and drop it -
/// it is never stored and never logged.
async fn github_access_token(
    env: &Env,
    code: &str,
    redirect_uri: &str,
) -> worker::Result<Option<Grant>> {
    let client_id = env.secret("GITHUB_CLIENT_ID")?.to_string();
    let client_secret = env.secret("GITHUB_CLIENT_SECRET")?.to_string();
    // GitHub requires the exchange's redirect_uri to match the one the
    // authorize request carried.
    let body = format!(
        "client_id={}&client_secret={}&code={}&redirect_uri={}",
        url_encode(&client_id),
        url_encode(&client_secret),
        url_encode(code),
        url_encode(redirect_uri),
    );
    let headers = Headers::new();
    headers.set("accept", "application/json")?;
    headers.set("content-type", "application/x-www-form-urlencoded")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(body.into()));
    let url = format!("{}/login/oauth/access_token", github_oauth_base(env));
    let request = Request::new_with_init(&url, &init)?;
    let mut response = Fetch::Request(request).send().await?;
    if response.status_code() != 200 {
        return Ok(None);
    }
    let AccessTokenResponse {
        access_token,
        scope,
    } = response.json().await?;
    Ok(access_token.map(|access_token| Grant {
        access_token,
        scope: scope.unwrap_or_default(),
    }))
}

/// One authenticated read against the GitHub API: the body on a 200,
/// `None` on any refusal.
pub(crate) async fn github_get(
    env: &Env,
    access_token: &str,
    path: &str,
) -> worker::Result<Option<Vec<u8>>> {
    let headers = Headers::new();
    headers.set("authorization", &format!("Bearer {access_token}"))?;
    headers.set("accept", "application/vnd.github+json")?;
    // GitHub's API rejects requests without a User-Agent.
    headers.set("user-agent", "cabin-registry")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let url = format!("{}{path}", github_api_base(env));
    let request = Request::new_with_init(&url, &init)?;
    let mut response = Fetch::Request(request).send().await?;
    if response.status_code() != 200 {
        return Ok(None);
    }
    Ok(Some(response.bytes().await?))
}

/// GitHub's check-token endpoint, authenticated with the registry's own
/// OAuth client credentials: the body on a 200, `None` on any refusal.
/// Unlike a plain `GET /user`, a 200 here proves the presented access
/// token was issued by THIS OAuth app - a token some other authorized
/// app holds for the same account, or a personal access token, is a
/// 404 - so a third party's GitHub grant can never become a registry
/// login.
pub(crate) async fn github_check_token(
    env: &Env,
    access_token: &str,
) -> worker::Result<Option<Vec<u8>>> {
    use base64ct::{Base64, Encoding as _};
    let client_id = env.secret("GITHUB_CLIENT_ID")?.to_string();
    let client_secret = env.secret("GITHUB_CLIENT_SECRET")?.to_string();
    let basic = Base64::encode_string(format!("{client_id}:{client_secret}").as_bytes());
    let headers = Headers::new();
    headers.set("authorization", &format!("Basic {basic}"))?;
    headers.set("accept", "application/vnd.github+json")?;
    headers.set("content-type", "application/json")?;
    // GitHub's API rejects requests without a User-Agent.
    headers.set("user-agent", "cabin-registry")?;
    let body = serde_json::json!({ "access_token": access_token }).to_string();
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(body.into()));
    let url = format!("{}/applications/{client_id}/token", github_api_base(env));
    let request = Request::new_with_init(&url, &init)?;
    let mut response = Fetch::Request(request).send().await?;
    if response.status_code() != 200 {
        return Ok(None);
    }
    Ok(Some(response.bytes().await?))
}

/// Reads the account's notification address with the GitHub access
/// token a sign-in or a session mint holds ([`notification_email`]);
/// `scope_granted` is whether GitHub granted that token the read.
/// Never an `Err`, and never longer than
/// [`notification_email::DEADLINE`]: a read GitHub does not answer in
/// time is [`notification_email::Lookup::Failed`], so the address can
/// neither fail nor stall its caller.
pub(crate) async fn notification_email_lookup(
    env: &Env,
    access_token: &str,
    scope_granted: bool,
) -> notification_email::Lookup {
    use notification_email::{DEADLINE, Lookup};
    if !scope_granted {
        return Lookup::NoScope;
    }
    let listing = pin!(notification_email_listing(env, access_token));
    let deadline = pin!(Delay::from(DEADLINE));
    match select(listing, deadline).await {
        Either::Left((lookup, _)) => lookup,
        Either::Right(_) => Lookup::Failed,
    }
}

/// The primary entry of the token user's e-mail listing. Each page is
/// asked for by number rather than by following a `Link` header, so
/// the token only ever goes to the API base.
async fn notification_email_listing(env: &Env, access_token: &str) -> notification_email::Lookup {
    use notification_email::{Lookup, MAX_PAGES, PAGE_SIZE, Page};
    for page in 1..=MAX_PAGES {
        let path = format!("/user/emails?per_page={PAGE_SIZE}&page={page}");
        let Ok(Some(body)) = github_get(env, access_token, &path).await else {
            return Lookup::Failed;
        };
        if let Page::Settled(lookup) = notification_email::read_page(&body) {
            return lookup;
        }
    }
    Lookup::Failed
}

/// What a sign-in or a session mint adds to its batch for the GitHub
/// account's notification address: nothing while the `stored` one
/// stands ([`notification_email::change`]). Logs why no address was
/// read, and never an address.
pub(crate) fn notification_email_statement(
    db: &D1Database,
    account_id: &str,
    stored: Option<&str>,
    lookup: &notification_email::Lookup,
) -> worker::Result<Option<D1PreparedStatement>> {
    if let Some(reason) = lookup.unavailable() {
        console_log!("no notification address read: {reason}");
    }
    notification_email::change(stored, lookup)
        .map(|address| {
            db.prepare(sql::SET_NOTIFICATION_EMAIL).bind(&[
                GITHUB_PROVIDER.into(),
                account_id.into(),
                address.map_or(JsValue::NULL, JsValue::from),
            ])
        })
        .transpose()
}

/// The authenticated user's numeric id and login; `None` covers both a
/// refused read and a body that does not parse.
async fn github_user(env: &Env, access_token: &str) -> worker::Result<Option<GithubUser>> {
    Ok(github_get(env, access_token, "/user")
        .await?
        .and_then(|body| serde_json::from_slice(&body).ok()))
}

/// The verified session presented by the request's cookie, if any. The
/// secret is only consulted once there is a cookie to verify, so a
/// session-less request never needs it. The allowlist is re-checked on
/// every request, so removing an id from `ALLOWED_GITHUB_IDS` locks its
/// sessions out immediately rather than at expiry.
fn session_from_request(req: &Request, env: &Env) -> worker::Result<Option<session::Session>> {
    let Some(header) = req.headers().get("cookie")? else {
        return Ok(None);
    };
    let Some(sealed) = session::cookie_value(&header, session::SESSION_COOKIE) else {
        return Ok(None);
    };
    let Some(current) = session::open_session(&session_secret(env)?, sealed, now_secs()) else {
        return Ok(None);
    };
    Ok(github_id_allowed(env, current.github_id)?.then_some(current))
}

/// The registry-native user a live browser session resolves to
/// ([`sql::SESSION_USER`]); `None` once the session is logged out, or
/// for an identity that never signed in (the post-wipe ghost).
async fn session_user(
    db: &D1Database,
    session: &session::Session,
) -> worker::Result<Option<UserRecord>> {
    db.prepare(sql::SESSION_USER)
        .bind(&[
            GITHUB_PROVIDER.into(),
            session.github_id.to_string().into(),
            session.id.as_str().into(),
        ])?
        .first(None)
        .await
}

/// The registry-native user a GitHub id resolves to through
/// `identities`; `None` for an account that never signed in, which the
/// claim and membership planes refuse.
pub(crate) async fn user_record(
    db: &D1Database,
    github_id: i64,
) -> worker::Result<Option<UserRecord>> {
    db.prepare(sql::USER_BY_IDENTITY)
        .bind(&[GITHUB_PROVIDER.into(), github_id.to_string().into()])?
        .first(None)
        .await
}

fn session_secret(env: &Env) -> worker::Result<Vec<u8>> {
    let secret = env.secret("SESSION_SECRET")?.to_string().into_bytes();
    if !session::secret_has_minimum_length(&secret) {
        return Err(worker::Error::RustError(format!(
            "SESSION_SECRET must contain at least {} bytes",
            session::MIN_SECRET_BYTES
        )));
    }
    Ok(secret)
}

/// The JSON API's CSRF discipline ([`session::csrf_headers_ok`]).
fn csrf_ok(req: &Request) -> worker::Result<bool> {
    let content_type = req.headers().get("content-type")?;
    let csrf = req.headers().get(session::CSRF_HEADER)?;
    Ok(session::csrf_headers_ok(
        content_type.as_deref(),
        csrf.as_deref(),
    ))
}

/// Security headers on every browser-plane response: scripts and external
/// resources are locked out wholesale, and every outward answer is
/// `no-store` (the stats summary's Cache API copy alone is not).
fn web_headers(headers: &mut Headers) -> worker::Result<()> {
    headers.set(
        "content-security-policy",
        "default-src 'none'; style-src 'unsafe-inline'",
    )?;
    headers.set("x-content-type-options", "nosniff")?;
    headers.set("referrer-policy", "no-referrer")?;
    headers.set("cache-control", "no-store")?;
    Ok(())
}

fn json_response(body: &str) -> worker::Result<Response> {
    let mut response = Response::ok(body)?;
    let headers = response.headers_mut();
    headers.set("content-type", "application/json")?;
    web_headers(headers)?;
    Ok(response)
}

fn json_error(status: u16, detail: &str) -> worker::Result<Response> {
    Ok(json_response(&error::envelope(detail))?.with_status(status))
}

/// Renders a governor refusal for the source viewer's charged reads:
/// the per-user fairness refusal is a coded `429` whose `Retry-After`
/// reaches the next UTC day; everything else - pool exhausted or an
/// unreachable governor - is the breaker's coded `503`, mirroring the
/// bearer plane's rendering with the session plane's headers.
fn source_read_refusal(refusal: Option<&governor::Refusal>) -> worker::Result<Response> {
    let (status, detail, code, retry_after_secs) = match refusal {
        Some(governor::Refusal::PrincipalExhausted {
            retry_after_secs, ..
        }) => (
            quota::READ_RATE_LIMITED.status,
            quota::READ_RATE_LIMITED.detail,
            quota::READ_RATE_LIMITED.code,
            *retry_after_secs,
        ),
        Some(_) => (
            breaker::OVER_BUDGET_STATUS,
            breaker::OVER_BUDGET_READS_DETAIL,
            breaker::OVER_BUDGET_CODE,
            breaker::OVER_BUDGET_RETRY_AFTER_SECS,
        ),
        None => (
            breaker::OVER_BUDGET_STATUS,
            breaker::GOVERNOR_UNAVAILABLE_DETAIL,
            breaker::OVER_BUDGET_CODE,
            breaker::GOVERNOR_UNAVAILABLE_RETRY_AFTER_SECS,
        ),
    };
    let mut response = json_response(&error::envelope_with_code(detail, code))?.with_status(status);
    response
        .headers_mut()
        .set("retry-after", &retry_after_secs.to_string())?;
    Ok(response)
}

fn redirect_response(status: u16, location: &str, cookies: &[String]) -> worker::Result<Response> {
    let mut response = Response::empty()?.with_status(status);
    let headers = response.headers_mut();
    headers.set("location", location)?;
    web_headers(headers)?;
    for cookie in cookies {
        headers.append("set-cookie", cookie)?;
    }
    Ok(response)
}

/// The uniform sign-in refusal: a redirect to the website's
/// `/login/denied/` page with no account details.
fn denied(cookies: &[String]) -> worker::Result<Response> {
    redirect_response(302, LOGIN_DENIED_REDIRECT, cookies)
}

/// `N` bytes from the runtime CSPRNG (`crypto.getRandomValues`).
pub(crate) fn random_bytes<const N: usize>() -> worker::Result<[u8; N]> {
    use worker::js_sys::{Function, Reflect, Uint8Array};
    use worker::wasm_bindgen::{JsCast, JsValue};

    let crypto = Reflect::get(&worker::js_sys::global(), &JsValue::from_str("crypto"))?;
    let get_random_values: Function =
        Reflect::get(&crypto, &JsValue::from_str("getRandomValues"))?.dyn_into()?;
    let array = Uint8Array::new_with_length(u32::try_from(N).expect("length fits u32"));
    get_random_values.call1(&crypto, &array)?;
    let mut bytes = [0u8; N];
    array.copy_to(&mut bytes);
    Ok(bytes)
}

fn url_encode(value: &str) -> String {
    String::from(worker::js_sys::encode_uri_component(value))
}

fn now_secs() -> u64 {
    worker::Date::now().as_millis() / 1000
}
