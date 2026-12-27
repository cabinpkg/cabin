//! The registry domain's machine read plane: the read routes, the edge
//! blob cache, and download counting.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::Deserialize;
use worker::{Context, D1Database, Delay, Env, Method, Request, Response, console_error};

use crate::auth::AuthContext;
use crate::documents::{self, VersionRow};
use crate::error;
use crate::governor::{Consume, Decision, OpPool};
use crate::governor_client::{self, Gate};
use crate::routes::{Route, match_route};
use crate::{breaker, publication, quota, search, sql, telemetry, upload, verify};

use super::{
    Authn, authenticate, error_response, governor_refusal_response, has_verify_scope, js_int,
    json_response, now_epoch_ms, private_alpha_response, read_gate, registry_unauthorized,
    service_mode, web_origin,
};

#[derive(Deserialize)]
pub(super) struct VersionRecord {
    version: String,
    revision: String,
    metadata_json: String,
    yanked: i64,
}

#[derive(Deserialize)]
pub(super) struct RevisionListRecord {
    version: String,
    revision: String,
    checksum: String,
    published_at: String,
    metadata_json: String,
}

#[derive(Deserialize)]
struct ArtifactRecord {
    verification: String,
    upload_id: Option<String>,
    archived: i64,
}

/// The registry custom domain: only the machine read plane exists here.
/// During the private alpha it is closed to everyone the allowlist does
/// not admit: only `/healthz` and `/config.json` (the discovery
/// `cabin login` bootstraps from) answer without a credential. Every
/// other path - including all of `/api/*` - answers the uniform
/// private-alpha 401 without consulting the `Authorization` header at
/// all, so a misdirected credential or a probe of the mutation routes
/// is indistinguishable from any unknown path.
pub(super) async fn handle_registry(
    req: &Request,
    env: &Env,
    ctx: &Context,
    path: &str,
) -> worker::Result<(Response, Option<String>)> {
    // The only bodyless health route; 200 with no body.
    if path == "/healthz" {
        return Ok((Response::empty()?, None));
    }
    let Some(route) = match_route(path) else {
        return Ok((registry_unauthorized(env)?, None));
    };

    let db = env.d1("DB")?;
    // Private alpha (`docs/remote-registry.md`, "Read routes"): beyond
    // an anonymous `GET /config.json`, every request needs a live token
    // whose account the allowlist admits, checked before the method,
    // data, cache, or service state is consulted. `config.json` is
    // answered the same way to a caller that presents a token, so the
    // verifier's fetches fail loudly on a rotated token instead of
    // reading as missing rows.
    let anonymous = route.is_public()
        && req.method() == Method::Get
        && req.headers().get("authorization")?.is_none();
    let auth = if anonymous {
        None
    } else {
        match authenticate(req, env, &db, ctx).await? {
            Authn::Admitted(auth) => Some(auth),
            Authn::NotAdmitted => return Ok((private_alpha_response(403)?, None)),
            Authn::Invalid => return Ok((registry_unauthorized(env)?, None)),
        }
    };
    if req.method() != Method::Get {
        let response = error_response(405, error::METHOD_NOT_ALLOWED)?;
        return Ok((response, auth.map(|auth| auth.token_id)));
    }

    // The read-side budget gate, past authentication, so this plane
    // tells the service mode only to admitted callers: the public
    // `config.json` is static and exempt. The verifier's artifact
    // fetches - never the package documents - are exempt too: it must be
    // able to drain the pending queue while reads are blocked, and its
    // spend is negligible.
    let exempt = matches!(route, Route::Config)
        || (auth.as_ref().is_some_and(has_verify_scope) && matches!(route, Route::Artifact { .. }));
    let response = if let Some(refusal) = read_gate(env, &db, exempt).await? {
        refusal
    } else {
        match route {
            Route::Config => json_response(&documents::config_json(&web_origin(env)?))?,
            Route::Catalog => {
                let client_ip = req.headers().get("cf-connecting-ip")?;
                catalog_response(env, auth.as_ref(), client_ip.as_deref()).await?
            }
            Route::Package { scope, name } => {
                let cache_url = documents::package_cache_url(scope, name);
                cached_document(env, &cache_url, package_response(&db, scope, name)).await?
            }
            Route::Artifact {
                scope,
                name,
                version,
                revision,
            } => {
                // Cloudflare stamps `CF-Connecting-IP` on every edge
                // request (it overwrites any client-supplied value),
                // so it is the one caller identity an anonymous
                // reader has - see `quota::artifact_read_fairness`.
                let client_ip = req.headers().get("cf-connecting-ip")?;
                artifact_response(
                    env,
                    &db,
                    ctx,
                    auth.as_ref(),
                    client_ip.as_deref(),
                    scope,
                    name,
                    version,
                    revision,
                )
                .await?
            }
            // Answered above before the credential check.
            Route::Healthz => Response::empty()?,
        }
    };

    Ok((response, auth.map(|auth| auth.token_id)))
}

/// After admission, the document depends only on validated route
/// components. A hit avoids the package queries or catalog read.
/// Concurrent misses each pay for a fill, as on a cache error.
async fn cached_document(
    env: &Env,
    cache_url: &str,
    load: impl Future<Output = worker::Result<Response>>,
) -> worker::Result<Response> {
    let ttl_secs = package_cache_ttl_secs(env);
    let cache = worker::Cache::default();
    if ttl_secs > 0
        && let Ok(Some(cached)) = cache.get(cache_url, false).await
    {
        return thaw_cached(cached);
    }
    let mut response = load.await?;
    if let Some(cache_control) = documents::package_cache_control(response.status_code(), ttl_secs)
    {
        let mut for_cache = response.cloned()?;
        for_cache
            .headers_mut()
            .set("cache-control", &cache_control)?;
        if let Err(err) = cache.put(cache_url, for_cache).await {
            console_error!("caching {cache_url} failed: {err}");
        }
    }
    response.headers_mut().set("cache-control", "no-store")?;
    Ok(response)
}

/// How long the edge may answer with a composed document, and search
/// with the catalog it read.
pub(super) fn package_cache_ttl_secs(env: &Env) -> u64 {
    env.var("PACKAGE_CACHE_TTL_SECS")
        .ok()
        .and_then(|var| var.to_string().parse().ok())
        .unwrap_or(documents::PACKAGE_CACHE_TTL_SECS)
}

/// `GET /packages/<scope>/<name>.json`: composed from **verified**
/// revisions only - each version's entry carries its current
/// revision's metadata plus the full verified `revisions` map, so
/// pending and rejected rows never reach composition (a pending respin
/// leaves the served revision untouched) and a package with no
/// verified revisions is indistinguishable from an unknown one (fail
/// safe: if the verifier never runs, nothing new ever becomes
/// resolvable).
async fn package_response(db: &D1Database, scope: &str, name: &str) -> worker::Result<Response> {
    let records: Vec<VersionRecord> = db
        .prepare(sql::CURRENT_REVISIONS_BY_PACKAGE)
        .bind(&[scope.into(), name.into()])?
        .all()
        .await?
        .results()?;
    if records.is_empty() {
        return error_response(404, error::NOT_FOUND);
    }
    let revision_records: Vec<RevisionListRecord> = db
        .prepare(sql::VERIFIED_REVISIONS_BY_PACKAGE)
        .bind(&[scope.into(), name.into()])?
        .all()
        .await?
        .results()?;
    match package_document(scope, name, records, revision_records) {
        Ok(body) => json_response(&body),
        Err(detail) => {
            console_error!("package document for {scope}/{name}: {detail}");
            error_response(500, error::INTERNAL)
        }
    }
}

/// A package's document from its [`sql::CURRENT_REVISIONS_BY_PACKAGE`]
/// and [`sql::VERIFIED_REVISIONS_BY_PACKAGE`] rows.
pub(super) fn package_document(
    scope: &str,
    name: &str,
    records: Vec<VersionRecord>,
    revision_records: Vec<RevisionListRecord>,
) -> Result<String, String> {
    let rows: Vec<VersionRow> = records
        .into_iter()
        .map(|record| VersionRow {
            version: record.version,
            revision: record.revision,
            metadata_json: record.metadata_json,
            yanked: record.yanked != 0,
        })
        .collect();
    let revisions: Vec<documents::RevisionRow> = revision_records
        .into_iter()
        .map(|record| documents::RevisionRow {
            version: record.version,
            revision: record.revision,
            checksum: record.checksum,
            published_at: record.published_at,
            metadata_json: record.metadata_json,
        })
        .collect();
    documents::package_json(scope, name, &rows, &revisions)
}

/// The last published catalog, also the website build's input. Only the
/// publish pass may scan the corpus, even before its first success.
pub(super) async fn catalog_response(
    env: &Env,
    auth: Option<&AuthContext>,
    client_ip: Option<&str>,
) -> worker::Result<Response> {
    cached_document(env, documents::CATALOG_CACHE_URL, async {
        if let Some(refusal) = charge_read(env, auth, client_ip).await? {
            return Ok(refusal);
        }
        let bytes = match stored_catalog(env).await {
            Ok((bytes, _)) => bytes,
            Err(err) => {
                console_error!("catalog: {err}");
                return error_response(503, "the package catalog is unavailable");
            }
        };
        let mut response = Response::from_bytes(bytes)?;
        response
            .headers_mut()
            .set("content-type", "application/json")?;
        Ok(response)
    })
    .await
}

/// Both callers charge one ordinary read before this GET. Check the
/// same object's size before buffering it, never a separate HEAD that
/// might have seen a different generation. Require a readable search
/// projection before caching or requesting a website build. The site
/// validates its own fields against the same bytes it hashes.
pub(super) async fn stored_catalog(env: &Env) -> worker::Result<(Vec<u8>, Vec<search::Package>)> {
    let catalog = env
        .bucket("INDEX")?
        .get(publication::CATALOG_KEY)
        .execute()
        .await?
        .ok_or_else(|| worker::Error::RustError("the stored catalog is missing".to_owned()))?;
    documents::check_catalog_bytes(catalog.size()).map_err(worker::Error::RustError)?;
    let bytes = catalog
        .body()
        .ok_or_else(|| worker::Error::RustError("the stored catalog has no body".to_owned()))?
        .bytes()
        .await?;
    let packages = search::packages(&bytes)
        .map_err(|_| worker::Error::RustError("the stored catalog is invalid".to_owned()))?;
    Ok((bytes, packages))
}

/// The synthetic edge-cache identity for immutable verified archives:
/// derived from the stored object's key only, never from the outward
/// URL or query string, so no request input can alias or bust an entry.
/// The path exists on no route (the registry host answers its uniform
/// 401 there), and the Worker runs on every request to its hostnames,
/// so the entry is reachable only through this handler, after the D1
/// verified-version gate.
fn blob_cache_url(key: &str) -> String {
    format!("https://registry.cabinpkg.com/__cache/{key}")
}

/// The stored copy's freshness. Archives are immutable, but the TTL is
/// one day, not forever: an operator
/// takedown (direct R2/D1 surgery) cannot purge warm colos, so the
/// entry must age out on its own within an operationally useful
/// window. Re-fills are governor-bounded and cheap at one charged
/// read per blob per colo per day.
const BLOB_CACHE_CONTROL: &str = "public, max-age=86400, immutable";

/// Only archives up to this size are buffered and cached: `cache.put`
/// needs a fixed-length body to store reliably, but buffering is
/// isolate memory, and the publish protocol admits bodies past the
/// default 16 MiB archive quota (raised quota classes, the 64 MiB
/// frame cap). Twice the default quota covers everything the registry
/// actually serves today; anything larger streams straight from R2 -
/// charged and admission-controlled like any miss, just uncached.
const BLOB_CACHE_MAX_BYTES: u64 = 32 * 1024 * 1024;

thread_local! {
    /// Object keys with an R2 read in flight in this isolate, for the
    /// cache-stampede single-flight ([`artifact_response`]).
    static INFLIGHT_BLOB_READS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

#[allow(clippy::too_many_arguments)] // the revision quad plus the request plumbing
async fn artifact_response(
    env: &Env,
    db: &D1Database,
    ctx: &Context,
    auth: Option<&AuthContext>,
    client_ip: Option<&str>,
    scope: &str,
    name: &str,
    version: &str,
    revision: &str,
) -> worker::Result<Response> {
    let record: Option<ArtifactRecord> = db
        .prepare(sql::ARTIFACT_BY_REVISION)
        .bind(&[scope.into(), name.into(), version.into(), revision.into()])?
        .first(None)
        .await?;
    let Some(record) = record else {
        return error_response(404, error::NOT_FOUND);
    };
    // Verified revisions download for everyone once their archive is in
    // ARCHIVES; pending ones only with the `verify` scope (the verifier
    // fetches the bytes it inspects); rejected ones and rows with an
    // unreadable status gate like missing rows.
    let status = verify::Status::parse(&record.verification);
    let readable = status.is_some_and(|status| {
        verify::artifact_readable(
            status,
            record.archived != 0,
            auth.is_some_and(has_verify_scope),
        )
    });
    if !readable {
        return error_response(404, error::NOT_FOUND);
    }

    // Archives are immutable; yanked versions stay downloadable on
    // purpose (docs/remote-registry.md, "Yank").
    if status == Some(verify::Status::Verified) {
        let key = publication::archive_key(scope, name, version, revision);
        let response =
            verified_artifact_response(env, auth, client_ip, &key, scope, name, version).await?;
        if response.status_code() == 200 {
            count_download(env, ctx, scope, name, version);
        }
        return Ok(response);
    }

    // A pending row always names its upload: the id is cleared only
    // after the row turned terminal.
    let Some(key) = record.upload_id.as_deref().map(upload::object_key) else {
        console_error!("{scope}/{name}@{version} no longer names a stored object");
        return error_response(500, error::INTERNAL);
    };

    // Pending is readable only with the `verify` scope, so a credential
    // is present here by construction; gate like a missing row if not.
    let Some(auth) = auth else {
        return error_response(404, error::NOT_FOUND);
    };

    // The verifier's pending fetch: never cached (the bytes are not yet
    // part of the registry), charged to the isolated verifier pool so
    // ordinary traffic can never starve verification - and vice versa.
    // The per-user cap rides along: every verify-scoped credential -
    // the operator's session, the trustpub verify arm - resolves to the
    // operator's own account today, and one account must not be able
    // to drain the whole verifier pool either.
    let quotas = quota::quotas_for_class(&auth.quota_class);
    let decision = Decision {
        consume: vec![Consume {
            pool: OpPool::BVerifier,
            n: 1,
            principal: Some(auth.user_id.to_string()),
            principal_cap: Some(quotas.artifact_reads_per_day),
        }],
    };
    match governor_client::decide(env, &decision).await {
        Gate::Allowed => {}
        Gate::Refused(refusal) => return governor_refusal_response(refusal.as_ref(), false),
    }
    let Some(object) = env.bucket("UPLOADS")?.get(&key).execute().await? else {
        console_error!("blob {key} for {scope}/{name}@{version} is missing from R2");
        return error_response(500, error::INTERNAL);
    };
    let size = object.size();
    let Some(body) = object.body() else {
        console_error!("blob {key} for {scope}/{name}@{version} has no body");
        return error_response(500, error::INTERNAL);
    };
    let mut response = Response::from_stream(body.stream()?)?;
    response
        .headers_mut()
        .set("content-type", "application/zip")?;
    response
        .headers_mut()
        .set("content-length", &size.to_string())?;
    Ok(response)
}

/// A cache-matched response carries immutable headers; rebuild a
/// mutable response around the cached body and headers so the
/// `cache-control` rewrite below can write to it.
fn thaw_cached(mut cached: Response) -> worker::Result<Response> {
    let status = cached.status_code();
    let headers = cached.headers().clone();
    let mut response = Response::from_stream(cached.stream()?)?
        .with_status(status)
        .with_headers(headers);
    // The stored copy carries the internal `public` freshness header;
    // the outward answer must not: a downstream re-serve would bypass
    // the Worker, dropping an archive's download count, and would
    // stack its own TTL on a package document's freshness bound.
    response.headers_mut().set("cache-control", "no-store")?;
    Ok(response)
}

/// A verified archive download: edge cache first (a hit costs no R2
/// operation and no governor call), then a single-flighted, governor-
/// charged R2 read that fills the cache for everyone else. On a
/// governor refusal or outage the R2 read is never initiated - only
/// already-cached bodies keep serving.
async fn verified_artifact_response(
    env: &Env,
    auth: Option<&AuthContext>,
    client_ip: Option<&str>,
    key: &str,
    scope: &str,
    name: &str,
    version: &str,
) -> worker::Result<Response> {
    let cache_url = blob_cache_url(key);
    let cache = worker::Cache::default();
    // Cache errors read as misses: the charged path is admission-
    // controlled, so failing open here risks one governed R2 read, not
    // unbounded spend - while failing the request would take downloads
    // down with the cache.
    if let Ok(Some(cached)) = cache.get(cache_url.as_str(), false).await {
        return thaw_cached(cached);
    }

    // In-isolate single-flight: one uncached archive must not fan out
    // into simultaneous R2 reads. The first request becomes the loader;
    // the rest poll the cache briefly and fall through to their own
    // (charged, admission-controlled) read once the loader vanished or
    // the bounded wait ran out. Only the marker's OWNER removes it: a
    // timed-out follower proceeding alongside a still-active loader
    // must not clear the loader's marker, or later requests would stop
    // waiting entirely. Cross-isolate concurrency stays possible and
    // stays correct: every actual R2 read is charged.
    let mut owns_marker = INFLIGHT_BLOB_READS.with(|set| set.borrow_mut().insert(key.to_owned()));
    if !owns_marker {
        for _ in 0..20 {
            Delay::from(Duration::from_millis(100)).await;
            if let Ok(Some(cached)) = cache.get(cache_url.as_str(), false).await {
                return thaw_cached(cached);
            }
            let gone = INFLIGHT_BLOB_READS.with(|set| !set.borrow().contains(key));
            if gone {
                break;
            }
        }
        owns_marker = INFLIGHT_BLOB_READS.with(|set| set.borrow_mut().insert(key.to_owned()));
    }
    let result =
        charged_blob_read(env, auth, client_ip, key, &cache_url, scope, name, version).await;
    if owns_marker {
        INFLIGHT_BLOB_READS.with(|set| set.borrow_mut().remove(key));
    }
    result
}

/// Charges one ordinary Class B read, immediately before its R2 `get`;
/// `Some` is the refusal to answer with instead. Every read lands in a
/// per-caller daily fairness window - the token's user for a tokened
/// caller, the edge client IP for an anonymous one
/// ([`quota::artifact_read_fairness`]) - so no single caller can drain
/// the shared pool and turn everyone else's uncached downloads into
/// `503`s.
pub(super) async fn charge_read(
    env: &Env,
    auth: Option<&AuthContext>,
    client_ip: Option<&str>,
) -> worker::Result<Option<Response>> {
    let quotas = quota::quotas_for_class(
        auth.map_or(quota::DEFAULT_CLASS_NAME, |auth| auth.quota_class.as_str()),
    );
    let (principal, principal_cap) =
        quota::artifact_read_fairness(auth.map(|auth| auth.user_id), &quotas, client_ip);
    let decision = Decision {
        consume: vec![Consume {
            pool: OpPool::BOrdinary,
            n: 1,
            principal: Some(principal),
            principal_cap: Some(principal_cap),
        }],
    };
    match governor_client::decide(env, &decision).await {
        Gate::Allowed => Ok(None),
        Gate::Refused(refusal) => governor_refusal_response(refusal.as_ref(), false).map(Some),
    }
}

/// The cache-miss path: charge the read ([`charge_read`]), then serve
/// and fill the edge cache.
#[allow(clippy::too_many_arguments)] // the caller identity plus the artifact triple
async fn charged_blob_read(
    env: &Env,
    auth: Option<&AuthContext>,
    client_ip: Option<&str>,
    key: &str,
    cache_url: &str,
    scope: &str,
    name: &str,
    version: &str,
) -> worker::Result<Response> {
    if let Some(refusal) = charge_read(env, auth, client_ip).await? {
        return Ok(refusal);
    }

    let Some(object) = env.bucket("ARCHIVES")?.get(key).execute().await? else {
        console_error!("blob {key} for {scope}/{name}@{version} is missing from R2");
        return error_response(500, error::INTERNAL);
    };
    let size = object.size();
    let Some(body) = object.body() else {
        console_error!("blob {key} for {scope}/{name}@{version} has no body");
        return error_response(500, error::INTERNAL);
    };
    if size > BLOB_CACHE_MAX_BYTES {
        // Too large to buffer: stream it out uncached. The read was
        // charged like any miss, so oversized archives simply keep
        // paying per download instead of pressuring isolate memory.
        let mut response = Response::from_stream(body.stream()?)?;
        let headers = response.headers_mut();
        headers.set("content-type", "application/zip")?;
        headers.set("content-length", &size.to_string())?;
        headers.set("cache-control", "no-store")?;
        return Ok(response);
    }
    // Buffered, not streamed, for everything cacheable: a fixed body
    // is what lets the runtime tee one copy into the cache without a
    // second R2 read (a plain stream does not store reliably).
    let bytes = body.bytes().await?;
    let mut response = Response::from_bytes(bytes)?;
    response
        .headers_mut()
        .set("content-type", "application/zip")?;
    // The freshness directives go on the internal cache copy ONLY. An
    // outward `public` would license Cloudflare's own edge layer (and
    // any shared cache) to re-serve the body without running the
    // Worker, which would stop counting downloads and bypass the
    // verified-version gate; the Worker-internal Cache API copy is the
    // one caching layer that keeps both.
    let mut for_cache = response.cloned()?;
    for_cache
        .headers_mut()
        .set("cache-control", BLOB_CACHE_CONTROL)?;
    response.headers_mut().set("cache-control", "no-store")?;
    if let Err(err) = worker::Cache::default().put(cache_url, for_cache).await {
        console_error!("caching blob {key} failed: {err}");
    }
    Ok(response)
}

thread_local! {
    /// Buffered download counts per served verified version, flushed
    /// to D1 in one batch under `crate::telemetry`'s policy.
    static PENDING_DOWNLOADS: RefCell<HashMap<(String, String, String), u32>> =
        RefCell::new(HashMap::new());
    static LAST_DOWNLOAD_FLUSH_MS: Cell<f64> = const { Cell::new(0.0) };
}

/// Buffers one served verified download and flushes the buffer when the
/// batching policy (`crate::telemetry`) says so. Called only once a 200
/// artifact response is constructed - refusals and missing-blob 500s
/// never count. The counter is approximate telemetry, never the hard
/// accounting ledger: counts buffered in an isolate that dies are lost,
/// a failed flush is logged and dropped, and nothing here can fail or
/// delay a download. The flush - the breaker-mode read included - runs
/// off the response path and is suppressed while the breaker blocks
/// writes, treating an unreadable mode as blocked (the write plane's
/// fail-closed direction).
fn count_download(env: &Env, ctx: &Context, scope: &str, name: &str, version: &str) {
    let pending = PENDING_DOWNLOADS.with(|map| {
        let mut map = map.borrow_mut();
        *map.entry((scope.to_owned(), name.to_owned(), version.to_owned()))
            .or_insert(0) += 1;
        map.len()
    });
    let now = now_epoch_ms();
    let interval_ms = env
        .var("DOWNLOAD_FLUSH_INTERVAL_MS")
        .ok()
        .and_then(|var| var.to_string().parse().ok())
        .unwrap_or(telemetry::FLUSH_INTERVAL_MS);
    if !telemetry::should_flush(
        pending,
        now - LAST_DOWNLOAD_FLUSH_MS.with(Cell::get),
        interval_ms,
    ) {
        return;
    }
    LAST_DOWNLOAD_FLUSH_MS.with(|cell| cell.set(now));
    let batch: Vec<((String, String, String), u32)> =
        PENDING_DOWNLOADS.with(|map| map.borrow_mut().drain().collect());
    let env = env.clone();
    ctx.wait_until(async move {
        let Ok(db) = env.d1("DB") else {
            return;
        };
        let mode = service_mode(&env, &db)
            .await
            .unwrap_or(breaker::Mode::WritesBlocked);
        if mode >= breaker::Mode::WritesBlocked {
            return;
        }
        let statements: Vec<_> = batch
            .iter()
            .filter_map(|((scope, name, version), count)| {
                db.prepare(sql::ADD_VERSION_DOWNLOADS)
                    .bind(&[
                        scope.as_str().into(),
                        name.as_str().into(),
                        version.as_str().into(),
                        js_int(i64::from(*count)),
                    ])
                    .ok()
            })
            .collect();
        if statements.is_empty() {
            return;
        }
        if let Err(err) = db.batch(statements).await {
            console_error!(
                "download-count flush of {} versions failed: {err}",
                batch.len()
            );
        }
    });
}
