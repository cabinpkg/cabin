//! Cloudflare-specific glue: binding access, D1/R2 I/O, and response
//! plumbing. Everything with behavior worth testing lives in the host-target
//! modules; keep this module thin. This file holds the entrypoints, the
//! hostname-role dispatch, authentication, and the helpers every plane
//! shares; the planes live in [`read`] (registry domain), [`bearer`]
//! (website-origin mutation/admin), and [`cron`] (breaker budgets and
//! the upload lifecycle).

mod bearer;
mod cron;
mod download_log;
mod publication;
mod read;
mod verifier_dispatch;

use std::cell::Cell;
use std::str::FromStr;

use futures_util::StreamExt;
use serde::Deserialize;
use worker::wasm_bindgen::JsValue;
use worker::{
    Context, D1Database, Env, Fetch, Headers, Method, Request, RequestInit, Response,
    ScheduleContext, ScheduledEvent, console_error, console_log, event,
};

use crate::auth::{self, AuthContext, Scope};
use crate::error;
use crate::governor::{Consume, Decision, OpPool, Refusal};
use crate::{allowlist, breaker, quota, sql};

use bearer::handle_website;
use cron::{
    deliver_notifications, evaluate_budgets, log_governor_usage, refresh_website, settle_uploads,
};
use download_log::count_downloads;
pub(crate) use publication::result as batch_result;
use publication::{place_archives, publish_documents};
use read::handle_registry;
use verifier_dispatch::dispatch_verifier;

/// Mutation JSON is tiny. This shared cap covers the bearer and session
/// planes; publish passes its larger protocol limit to [`bounded_body`].
pub(crate) const MAX_MUTATION_BODY_BYTES: usize = 4 * 1024;

#[derive(Deserialize)]
struct TokenRecord {
    id: String,
    user_id: i64,
    scopes: String,
    quota_class: String,
    scope_limit: Option<String>,
    user_quota_class: String,
    rl_tokens: Option<f64>,
    rl_updated_at: Option<String>,
    github_id: Option<String>,
    last_used_at: Option<String>,
}

#[derive(Deserialize)]
struct MetaRecord {
    value: String,
}

#[event(fetch)]
pub async fn fetch(mut req: Request, env: Env, ctx: Context) -> worker::Result<Response> {
    let request_id = request_id(&req);
    let method = req.method();
    let path = req.path();

    let (response, token_id) = match handle(&mut req, &env, &ctx).await {
        Ok(handled) => handled,
        Err(err) => {
            console_error!("req={request_id} internal error: {err}");
            (error_response(500, error::INTERNAL)?, None)
        }
    };
    // The token row id is safe to log; the token and its hash never are.
    console_log!(
        "req={request_id} method={method} path={path} status={status} token={token}",
        method = method.as_ref(),
        status = response.status_code(),
        token = token_id.as_deref().unwrap_or("-"),
    );
    Ok(response)
}

/// Routes one request by hostname role (`docs/remote-registry.md`, "One
/// role per hostname"): the registry custom domain serves only the
/// machine read plane; the website origin serves the OAuth, session, and
/// Bearer mutation planes. Returns the response plus the authenticated
/// token row id for logging.
async fn handle(
    req: &mut Request,
    env: &Env,
    ctx: &Context,
) -> worker::Result<(Response, Option<String>)> {
    let path = req.path();
    // The Host header, not `req.url()`: the edge routes on it, and the
    // local `wrangler dev` proxy rewrites the URL's authority while
    // preserving the header (which is how `cargo registry-smoke`
    // exercises both roles on one server).
    let host = req.headers().get("host")?.unwrap_or_default();
    let host = crate::routes::host_without_port(&host);
    match crate::routes::role_for_host(host, &web_host(env)) {
        crate::routes::Role::Registry => handle_registry(req, env, ctx, &path).await,
        crate::routes::Role::Website => handle_website(req, env, ctx, &path).await,
    }
}

/// Reads at most `limit` request-body bytes without asking the runtime to
/// materialize the complete body. The declared length is an early refusal;
/// the streaming count is authoritative for chunked or dishonest requests,
/// and a body either one refuses is still drained rather than abandoned.
pub(crate) async fn bounded_body(
    req: &mut Request,
    limit: usize,
) -> worker::Result<Option<Vec<u8>>> {
    let declared_over = req.headers().get("content-length")?.is_some_and(|length| {
        length
            .parse::<u64>()
            .is_ok_and(|length| usize::try_from(length).map_or(true, |length| length > limit))
    });
    if req.inner().body().is_none() {
        return Ok((!declared_over).then(Vec::new));
    }

    let mut body = Vec::new();
    let mut stream = req.stream()?;
    if declared_over {
        // Drained as below, so the client gets to read the refusal.
        while let Some(Ok(_)) = stream.next().await {}
        return Ok(None);
    }
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if chunk.len() > limit.saturating_sub(body.len()) {
            // Refused, but read to its end so the connection carrying it
            // stays usable: a chunked upload abandoned mid-stream cannot
            // be resynchronised by the server in front of the worker.
            // The local `wrangler dev` proxy shows the cost of abandoning
            // it: its next request hangs or fails on 4.112.0, and 4.128.0
            // exits wrangler outright. The accepted prefix is released
            // first so the discard holds no memory, and the drain is not
            // bounded: the edge caps the request body, and an under-cap
            // trickle already holds an invocation open just as long. A
            // stream error just ends the drain; the refusal is decided.
            drop(body);
            drop(chunk);
            while let Some(Ok(_)) = stream.next().await {}
            return Ok(None);
        }
        if chunk.len() > body.capacity() - body.len() {
            // Doubled, as `extend_from_slice` would, but not past the limit.
            body.reserve_exact(chunk.len().max(body.len()).min(limit - body.len()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// The website origin mutations and the browser plane live on
/// (`config.json`'s `api` field, the challenge's `login_url`, and the
/// quota details' usage URL all derive from it).
fn web_origin(env: &Env) -> worker::Result<String> {
    Ok(env.var("WEB_ORIGIN")?.to_string())
}

/// The website origin's host for the role dispatch. An unset or
/// unparsable `WEB_ORIGIN` yields an empty host, which grants nobody
/// the website role - deny by default.
fn web_host(env: &Env) -> String {
    web_origin(env)
        .ok()
        .and_then(|origin| worker::Url::parse(&origin).ok())
        .and_then(|url| url.host_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The uniform Bearer-plane 401: the fixed envelope plus the
/// byte-identical `WWW-Authenticate` challenge on every path and failure
/// reason (missing token, invalid token, unknown path), so
/// unauthenticated responses stay indistinguishable.
fn unauthorized(env: &Env) -> worker::Result<Response> {
    challenged(env, error_response(401, error::AUTH_REQUIRED)?)
}

/// The registry host's uniform 401: [`unauthorized`] with the
/// private-alpha envelope, on every path and failure reason there, so
/// an anonymous reader learns the service's status and nothing else.
fn registry_unauthorized(env: &Env) -> worker::Result<Response> {
    challenged(env, private_alpha_response(401)?)
}

fn challenged(env: &Env, mut response: Response) -> worker::Result<Response> {
    response.headers_mut().set(
        "www-authenticate",
        &error::www_authenticate(&web_origin(env)?),
    )?;
    Ok(response)
}

fn private_alpha_response(status: u16) -> worker::Result<Response> {
    error_response_with_code(
        status,
        error::PRIVATE_ALPHA,
        error::PRIVATE_ALPHA_CODE,
        None,
    )
}

/// What a request's bearer credential amounts to.
enum Authn {
    /// A live token whose account the private-alpha allowlist admits.
    Admitted(AuthContext),
    /// A live token whose account is not admitted: the `403`
    /// private-alpha refusal, whatever the route.
    NotAdmitted,
    /// No token, or one that does not validate: the plane's uniform
    /// `401`.
    Invalid,
}

/// Looks up the presented bearer token and applies the private-alpha
/// admission rule ([`allowlist::admits`]) to its account. Only
/// infrastructure errors surface as `Err`. The check fails closed: a
/// missing `ALLOWED_GITHUB_IDS` is such an error, and a malformed one
/// panics (`allowlist::parse_allowed_ids`).
async fn authenticate(
    req: &Request,
    env: &Env,
    db: &D1Database,
    ctx: &Context,
) -> worker::Result<Authn> {
    let Some(header) = req.headers().get("authorization")? else {
        return Ok(Authn::Invalid);
    };
    let Some(token) = auth::bearer_token(&header) else {
        return Ok(Authn::Invalid);
    };
    let hash = auth::token_hash(token);
    // One clock read: the instant the token is checked against is the
    // instant recorded as its use.
    let now_ms = worker::Date::now().as_millis();
    let now = iso8601_from_ms(now_ms);
    let record: Option<TokenRecord> = db
        .prepare(sql::AUTH_TOKEN_LOOKUP)
        .bind(&[hash.into(), now.as_str().into()])?
        .first(None)
        .await?;
    let Some(record) = record else {
        return Ok(Authn::Invalid);
    };
    if !allowlist::admits(&allowed_ids(env)?, record.github_id.as_deref()) {
        return Ok(Authn::NotAdmitted);
    }

    // Best-effort bookkeeping, at most once an interval per token: no
    // statement at all while the recorded use stands, and never a
    // failed or delayed request over it. A write that fails leaves the
    // row due, so a later use records.
    let cutoff = iso8601_from_ms(now_ms.saturating_sub(auth::LAST_USED_INTERVAL_MS));
    if auth::last_use_is_due(record.last_used_at.as_deref(), &cutoff)
        && let Ok(touch) = db.prepare(sql::TOUCH_TOKEN_LAST_USED).bind(&[
            now.into(),
            record.id.clone().into(),
            cutoff.into(),
        ])
    {
        ctx.wait_until(async move {
            if let Err(err) = touch.run().await {
                console_error!("recording a token's last use failed: {err}");
            }
        });
    }

    let bucket = bucket_from_columns(record.rl_tokens, record.rl_updated_at.as_deref());
    Ok(Authn::Admitted(AuthContext {
        token_id: record.id,
        user_id: record.user_id,
        scopes: auth::parse_scopes(&record.scopes),
        quota_class: record.quota_class,
        scope_limit: record.scope_limit,
        user_quota_class: record.user_quota_class,
        bucket,
    }))
}

fn has_verify_scope(auth: &AuthContext) -> bool {
    auth.scopes.contains(&Scope::Verify)
}

/// Both bucket columns must be present and coherent; anything else is a
/// fresh (full) bucket.
fn bucket_from_columns(tokens: Option<f64>, updated_at: Option<&str>) -> Option<quota::Bucket> {
    let tokens = tokens?;
    let updated_at_ms = updated_at?.parse::<f64>().ok()?;
    Some(quota::Bucket {
        tokens,
        updated_at_ms,
    })
}

/// Rows changed by a statement, from its result metadata.
pub(crate) fn changed_rows(meta: Option<worker::D1ResultMeta>) -> usize {
    meta.and_then(|meta| meta.changes).unwrap_or(0)
}

/// The `ALLOWED_GITHUB_IDS` allowlist: who may sign in and, during the
/// private alpha, use the registry at all.
pub(crate) fn allowed_ids(env: &Env) -> worker::Result<Vec<i64>> {
    Ok(allowlist::parse_allowed_ids(
        &env.var("ALLOWED_GITHUB_IDS")?.to_string(),
    ))
}

/// The env var `name`, or `default` when it is unset or does not parse.
pub(crate) fn env_or<T: FromStr>(env: &Env, name: &str, default: T) -> T {
    env.var(name)
        .ok()
        .and_then(|var| var.to_string().parse().ok())
        .unwrap_or(default)
}

/// Whether `id` is on the `ALLOWED_GITHUB_IDS` allowlist.
pub(crate) fn github_id_allowed(env: &Env, id: i64) -> worker::Result<bool> {
    Ok(allowed_ids(env)?.contains(&id))
}

/// Pre-credential admission for the public surfaces that spend work
/// before any credential is read - the trusted-publishing exchange, the
/// verdict PATCH, the session mint, and the OAuth callback's code
/// exchange: one per-client-IP budget from the `OIDC_LIMITER` ratelimit
/// binding (`wrangler.jsonc`), spent before the body, the JWT, or any
/// JWKS access is touched, so unauthenticated traffic cannot buy
/// verification work - in particular the unknown-kid JWKS refetch
/// (`trustpub::verify`) - or outbound GitHub calls beyond the budget. A
/// missing binding or a limiter error refuses too: the gate is
/// load-bearing for the JWKS refetch contract, so it fails closed
/// (`cargo check-deploy` requires the binding, so a healthy deploy never
/// takes that path).
pub(crate) async fn oidc_admitted(req: &Request, env: &Env) -> worker::Result<bool> {
    // Cloudflare stamps `CF-Connecting-IP` on every edge request (see
    // `quota::artifact_read_fairness`); a request without it - only
    // reachable off the edge, e.g. `wrangler dev` - shares one bucket.
    let key = req.headers().get("cf-connecting-ip")?.unwrap_or_default();
    Ok(match env.rate_limiter("OIDC_LIMITER") {
        Ok(limiter) => limiter
            .limit(key)
            .await
            .is_ok_and(|outcome| outcome.success),
        Err(_) => false,
    })
}

#[derive(Deserialize)]
pub(crate) struct CountRecord {
    pub(crate) n: i64,
}

/// Clamps a D1 aggregate to zero; the counters can never really go
/// negative.
pub(crate) fn non_negative(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

thread_local! {
    /// Isolate-memory service-mode cache: `(mode, expiry epoch ms)`.
    static MODE_CACHE: Cell<Option<(breaker::Mode, f64)>> = const { Cell::new(None) };
}

const SERVICE_MODE_TTL_SECS: f64 = 60.0;

/// The service mode, cached in isolate memory for ~60 s (one cheap D1
/// point read on expiry; the `SERVICE_MODE_TTL_SECS` env var overrides
/// the TTL, and the smoke test pins it to 0 via `.dev.vars` so it can
/// flip modes without waiting it out). The fail direction is the
/// caller's: writes fail closed - a missing or unknown
/// `meta.service_mode` parses to `WritesBlocked` here, and a D1 failure
/// propagates into [`write_gate`]'s 500 - while [`read_gate`] drops the
/// error with `.ok()` and refuses only on an affirmatively read
/// `ReadsBlocked` (`breaker::read_gate_refuses`), which the fail-closed
/// parse can never produce. `read::count_download`'s deferred task follows
/// the write direction, where any failure only skips a telemetry
/// increment, never a response.
async fn service_mode(env: &Env, db: &D1Database) -> worker::Result<breaker::Mode> {
    let now_ms = now_epoch_ms();
    if let Some((mode, expires_at_ms)) = MODE_CACHE.with(Cell::get)
        && now_ms < expires_at_ms
    {
        return Ok(mode);
    }
    let mode = read_meta(db, "service_mode")
        .await?
        .and_then(|value| breaker::Mode::parse(&value))
        .unwrap_or(breaker::Mode::WritesBlocked);
    let ttl_secs = env_or(env, "SERVICE_MODE_TTL_SECS", SERVICE_MODE_TTL_SECS);
    MODE_CACHE.with(|cell| cell.set(Some((mode, now_ms + ttl_secs * 1000.0))));
    Ok(mode)
}

/// `Some(503)` when the budget breaker has writes blocked.
/// `>=`, not `==`: `reads_blocked` sits above `writes_blocked` on the
/// ladder and blocks writes too.
async fn write_gate(env: &Env, db: &D1Database) -> worker::Result<Option<Response>> {
    if service_mode(env, db).await? >= breaker::Mode::WritesBlocked {
        return Ok(Some(error_response_with_code(
            breaker::OVER_BUDGET_STATUS,
            breaker::OVER_BUDGET_DETAIL,
            breaker::OVER_BUDGET_CODE,
            Some(breaker::OVER_BUDGET_RETRY_AFTER_SECS),
        )?));
    }
    Ok(None)
}

/// `Some(503)` when the budget breaker has reads blocked. Fail-open on
/// the mode lookup (`.ok()`): only an affirmatively read
/// `reads_blocked` refuses, so reads keep working through an outage of
/// the breaker itself.
async fn read_gate(env: &Env, db: &D1Database, exempt: bool) -> worker::Result<Option<Response>> {
    if breaker::read_gate_refuses(service_mode(env, db).await.ok(), exempt) {
        return Ok(Some(error_response_with_code(
            breaker::OVER_BUDGET_STATUS,
            breaker::OVER_BUDGET_READS_DETAIL,
            breaker::OVER_BUDGET_CODE,
            Some(breaker::OVER_BUDGET_RETRY_AFTER_SECS),
        )?));
    }
    Ok(None)
}

/// Renders a governor gate refusal for the Bearer plane: the per-user
/// fairness refusal is a `429` with its own code and a `Retry-After`
/// reaching the next UTC day; every other refusal - pool exhausted, key
/// conflict, or an unreachable governor - is the breaker's `503` +
/// `registry_over_budget` envelope, with the detail picking the plane.
fn governor_refusal_response(
    refusal: Option<&Refusal>,
    write_plane: bool,
) -> worker::Result<Response> {
    match refusal {
        Some(Refusal::PrincipalExhausted {
            retry_after_secs, ..
        }) => error_response_with_code(
            quota::READ_RATE_LIMITED.status,
            quota::READ_RATE_LIMITED.detail,
            quota::READ_RATE_LIMITED.code,
            Some(*retry_after_secs),
        ),
        Some(_) => error_response_with_code(
            breaker::OVER_BUDGET_STATUS,
            if write_plane {
                breaker::OVER_BUDGET_DETAIL
            } else {
                breaker::OVER_BUDGET_READS_DETAIL
            },
            breaker::OVER_BUDGET_CODE,
            Some(breaker::OVER_BUDGET_RETRY_AFTER_SECS),
        ),
        None => error_response_with_code(
            breaker::OVER_BUDGET_STATUS,
            breaker::GOVERNOR_UNAVAILABLE_DETAIL,
            breaker::OVER_BUDGET_CODE,
            Some(breaker::GOVERNOR_UNAVAILABLE_RETRY_AFTER_SECS),
        ),
    }
}

pub(crate) fn consume_one(pool: OpPool) -> Decision {
    Decision {
        consume: vec![Consume {
            pool,
            n: 1,
            principal: None,
            principal_cap: None,
        }],
    }
}

pub(crate) async fn read_meta(db: &D1Database, key: &str) -> worker::Result<Option<String>> {
    let record: Option<MetaRecord> = db
        .prepare(sql::META_VALUE)
        .bind(&[key.into()])?
        .first(None)
        .await?;
    Ok(record.map(|record| record.value))
}

pub(crate) fn upsert_meta(
    db: &D1Database,
    key: &str,
    value: &str,
) -> worker::Result<worker::D1PreparedStatement> {
    db.prepare(sql::UPSERT_META)
        .bind(&[key.into(), value.into()])
}

/// Stores `value` under `key`, unless a row there holds something other
/// than `expected`.  A missing row is always filled, so `None` succeeds
/// only then.
fn swap_meta(
    db: &D1Database,
    key: &str,
    value: &str,
    expected: Option<&str>,
) -> worker::Result<worker::D1PreparedStatement> {
    db.prepare(sql::SWAP_META).bind(&[
        key.into(),
        value.into(),
        expected.map_or(JsValue::NULL, JsValue::from_str),
    ])
}

/// The budget-breaker schedule (`wrangler.jsonc` `triggers`); the cron
/// entry point routes on this exact expression.
const BREAKER_CRON: &str = "*/15 * * * *";

/// The cron entry point. The breaker's [`BREAKER_CRON`] runs the budget
/// evaluation (every 15 minutes: gather usage, evaluate it against the
/// budgets, persist the resulting service mode - failed analytics
/// queries leave their metric unset, which can escalate but never
/// unblock writes, [`breaker::next_mode`]), then the upload lifecycle
/// pass, the archive placement pass, the publish pass, the verifier
/// dispatch, the website catalog refresh, the download-log pass, and the
/// account notifications.
/// A schedule no job is registered for runs nothing.
#[event(scheduled)]
pub async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    let cron = event.cron();
    if cron != BREAKER_CRON {
        console_error!("no job is registered for the schedule {cron}");
        return;
    }
    if let Err(err) = evaluate_budgets(&env).await {
        console_error!("budget evaluation failed; keeping the last service mode: {err}");
    }
    log_governor_usage(&env).await;
    match env.d1("DB") {
        Ok(db) => {
            settle_uploads(&env, &db).await;
            place_archives(&env, &db).await;
            publish_documents(&env, &db).await;
            dispatch_verifier(&env, &db).await;
            refresh_website(&env, &db).await;
            count_downloads(&env, &db).await;
            // Last: a mail service that stalls holds up nothing else.
            deliver_notifications(&env, &db).await;
        }
        Err(err) => console_error!("the cron found no DB binding: {err}"),
    }
}

/// A JSON POST, optionally with a bearer token; used for the analytics
/// queries and the edge purge.
pub(crate) async fn post_json(
    url: &str,
    body: &str,
    bearer: Option<&str>,
) -> worker::Result<Response> {
    let headers = Headers::new();
    headers.set("content-type", "application/json")?;
    if let Some(bearer) = bearer {
        headers.set("authorization", &format!("Bearer {bearer}"))?;
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(body.to_owned().into()));
    Fetch::Request(Request::new_with_init(url, &init)?)
        .send()
        .await
}

fn json_response(body: &str) -> worker::Result<Response> {
    let mut response = Response::ok(body)?;
    response
        .headers_mut()
        .set("content-type", "application/json")?;
    Ok(response)
}

fn json_response_with_status(status: u16, body: &str) -> worker::Result<Response> {
    Ok(json_response(body)?.with_status(status))
}

fn error_response(status: u16, detail: &str) -> worker::Result<Response> {
    error_body_response(status, error::envelope(detail), None)
}

fn error_response_with_code(
    status: u16,
    detail: &str,
    code: &str,
    retry_after_secs: Option<u64>,
) -> worker::Result<Response> {
    error_body_response(
        status,
        error::envelope_with_code(detail, code),
        retry_after_secs,
    )
}

/// An error response from an already-rendered envelope.
fn error_body_response(
    status: u16,
    envelope: String,
    retry_after_secs: Option<u64>,
) -> worker::Result<Response> {
    let mut response = Response::ok(envelope)?.with_status(status);
    response
        .headers_mut()
        .set("content-type", "application/json")?;
    if let Some(secs) = retry_after_secs {
        response
            .headers_mut()
            .set("retry-after", &secs.to_string())?;
    }
    Ok(response)
}

/// A numeric D1 binding. D1 has no `BigInt` support, so the value rides
/// as a float; everything bound this way (registry user ids, byte
/// counts, row counts) sits far below 2^53, where f64 is exact. Never
/// use it for `identities.provider_account_id`: that column is TEXT,
/// and a float bind would store "26405363.0".
#[allow(clippy::cast_precision_loss)]
pub(crate) fn js_int(value: i64) -> worker::wasm_bindgen::JsValue {
    worker::wasm_bindgen::JsValue::from_f64(value as f64)
}

/// Unix epoch milliseconds, exact in f64 until the year 287396.
#[allow(clippy::cast_precision_loss)]
fn now_epoch_ms() -> f64 {
    worker::Date::now().as_millis() as f64
}

pub(crate) fn now_iso8601() -> String {
    worker::js_sys::Date::new_0()
        .to_iso_string()
        .as_string()
        .unwrap_or_default()
}

/// Epoch milliseconds in the shape [`now_iso8601`] writes.
#[allow(clippy::cast_precision_loss)]
fn iso8601_from_ms(ms: u64) -> String {
    worker::js_sys::Date::new(&worker::wasm_bindgen::JsValue::from_f64(ms as f64))
        .to_iso_string()
        .as_string()
        .unwrap_or_default()
}

/// Correlation id for log lines: the edge's ray id, or a coarse local
/// fallback under `wrangler dev`.
fn request_id(req: &Request) -> String {
    req.headers()
        .get("cf-ray")
        .ok()
        .flatten()
        .unwrap_or_else(|| format!("local-{}", worker::Date::now().as_millis()))
}
