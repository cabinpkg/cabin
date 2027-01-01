//! The website origin's Bearer mutation and admin planes: the route
//! dispatch and the helpers more than one plane needs. The planes
//! themselves: [`package`] (publish, yank, and the publish write
//! phase), [`search`] (package search), [`tokens`] (the
//! trusted-publishing exchange, the session mint, self-revocation),
//! [`verifier`] (the verifier's work lists and verdict, and the cron's
//! state it checks), and [`governor`] (the operator's ledger surface).

mod governor;
mod package;
mod search;
mod tokens;
mod verifier;

use worker::{Context, Env, Method, Request, Response};

use crate::error;
use crate::routes::{ApiRoute, match_api_route, match_web_route};
use crate::web_glue;
use crate::{quota, sql, trustpub};

use super::{
    Authn, authenticate, error_response, error_response_with_code, oidc_admitted,
    private_alpha_response, unauthorized, web_origin,
};

use governor::admin_governor_usage_response;
use package::{publish_response, yank_response};
use search::search_response;
use tokens::{self_revoke_response, session_mint_response, trustpub_exchange_response};
use verifier::{
    admin_cron_response, admin_packages_response, admin_versions_response, verdict_authn,
    verdict_response,
};

/// The website origin: the OAuth plane (`/api/auth/login`,
/// `/api/auth/callback`, and the claim flow's
/// `/api/auth/claim/<scope>`), matched first so no Bearer check ever
/// sees it; the session-only `/api/v1/user` subtree; and the Bearer
/// mutation plane.
/// The read plane does not exist here - nothing outside those planes
/// matches a data route, so this origin never serves `/config.json`,
/// `/packages/*`, or `/archives/*`.
#[allow(clippy::too_many_lines)] // one dispatch ladder, one route per arm
pub(super) async fn handle_website(
    req: &mut Request,
    env: &Env,
    ctx: &Context,
    path: &str,
) -> worker::Result<(Response, Option<String>)> {
    if let Some(web_route) = match_web_route(path) {
        return Ok((web_glue::respond_web(req, env, web_route).await?, None));
    }
    // The whole subtree is session-only: a bearer token never reaches
    // it, and unknown paths under it answer as the session plane rather
    // than falling through to the bearer plane.
    if crate::routes::is_session_path(path) {
        let Some(session_route) = crate::routes::match_session_route(path) else {
            return Ok((error_response(404, error::NOT_FOUND)?, None));
        };
        let response = web_glue::respond_session(req, env, session_route).await?;
        return Ok((response, None));
    }
    // Everything else is the Bearer plane: deny by default. But for the
    // three routes below, a caller gets the uniform 401 before the route
    // or any data decides the answer.
    let db = env.d1("DB")?;
    let route = match_api_route(path);
    match (req.method(), &route) {
        // The mints: each PUT's credential travels in its body (the
        // exchange's OIDC JWT, the session mint's GitHub access token).
        // Admission control and the breaker's write gate run inside each
        // handler: the gate on the exchange's config arm only, each past
        // the private-alpha admission of the account the token would back.
        (Method::Put, Some(ApiRoute::TrustPubTokens)) => {
            return trustpub_exchange_response(req, env, &db).await;
        }
        (Method::Put, Some(ApiRoute::SessionTokens)) => {
            return session_mint_response(req, env, &db).await;
        }
        // The verdict's credential is a GitHub Actions OIDC JWT in the
        // Authorization header, not a registry token. No token row exists
        // to tie the request log to; the refusal reasons are logged by the
        // authn itself.
        (
            Method::Patch,
            Some(ApiRoute::AdminVerdict {
                scope,
                name,
                version,
            }),
        ) => {
            // The same pre-verification admission gate as the exchange,
            // ahead of `verdict_authn`'s JWT work.
            let response = if let Some(refusal) = oidc_admission(req, env).await? {
                refusal
            } else if verdict_authn(req, env, &db).await? {
                verdict_response(req, env, &db, scope, name, version).await?
            } else {
                unauthorized(env)?
            };
            return Ok((response, None));
        }
        _ => {}
    }
    let auth = match authenticate(req, env, &db, ctx).await? {
        Authn::Admitted(auth) => auth,
        Authn::NotAdmitted => return Ok((private_alpha_response(403)?, None)),
        Authn::Invalid => return Ok((unauthorized(env)?, None)),
    };
    // The stats subtree answers as its own plane - unknown paths under
    // it are 404s, never the API's - but only to an admitted caller:
    // registry-wide totals are registry data, closed during the private
    // alpha like the read plane.
    if crate::routes::is_stats_path(path) {
        let response = web_glue::respond_stats(req, env, path).await?;
        return Ok((response, Some(auth.token_id)));
    }

    let response = match (req.method(), route) {
        (Method::Get, Some(ApiRoute::Search)) => search_response(req, env, &db, &auth).await?,
        (Method::Get, Some(ApiRoute::AdminVersions)) => {
            admin_versions_response(req, &db, &auth).await?
        }
        (Method::Get, Some(ApiRoute::AdminPackages)) => admin_packages_response(&db, &auth).await?,
        (Method::Get, Some(ApiRoute::AdminGovernor)) => {
            admin_governor_usage_response(env, &auth).await?
        }
        (Method::Get, Some(ApiRoute::AdminCron)) => admin_cron_response(&db, &auth).await?,
        (
            Method::Put,
            Some(ApiRoute::Publish {
                scope,
                name,
                version,
            }),
        ) => publish_response(req, env, &db, &auth, scope, name, version).await?,
        (
            Method::Patch,
            Some(ApiRoute::Yank {
                scope,
                name,
                version,
            }),
        ) => yank_response(req, env, &db, &auth, scope, name, version).await?,
        (Method::Delete, Some(ApiRoute::TrustPubTokens)) => {
            self_revoke_response(env, db.prepare(sql::DELETE_TRUSTPUB_TOKEN), &auth).await?
        }
        (Method::Delete, Some(ApiRoute::SessionTokens)) => {
            self_revoke_response(env, db.prepare(sql::DELETE_SESSION_TOKEN), &auth).await?
        }
        // A GET of a route that only takes writes is a 404 too.
        (Method::Get, _) | (Method::Put | Method::Delete | Method::Patch, None) => {
            error_response(404, error::NOT_FOUND)?
        }
        _ => error_response(405, error::METHOD_NOT_ALLOWED)?,
    };

    Ok((response, Some(auth.token_id)))
}

/// [`oidc_admitted`] as the two OIDC endpoints (the exchange PUT and
/// the verdict PATCH) and the session mint PUT refuse it: one fixed 429,
/// decided before any credential is read, so it carries no validity
/// signal; its `Retry-After` mirrors the binding's period.
async fn oidc_admission(req: &Request, env: &Env) -> worker::Result<Option<Response>> {
    if oidc_admitted(req, env).await? {
        return Ok(None);
    }
    denial_response(env, &quota::OIDC_RATE_LIMITED, Some(60)).map(Some)
}

/// The pinned verifier identity from the four `VERIFIER_*` wrangler
/// vars; `None` - any var missing or unparsable - refuses every
/// verdict and disables the exchange's verifier arm (fail closed,
/// never a default).
fn verifier_pins(env: &Env) -> Option<trustpub::VerifierPins> {
    let var = |name: &str| env.var(name).ok().map(|value| value.to_string());
    trustpub::VerifierPins::parse(
        &var("VERIFIER_REPOSITORY_OWNER_ID")?,
        &var("VERIFIER_REPOSITORY_ID")?,
        &var("VERIFIER_WORKFLOW_FILENAME")?,
        &var("VERIFIER_GIT_REF")?,
    )
}

/// Renders a quota or rate-limit [`quota::Denial`]; the quota family's
/// detail embeds the dashboard URL built from `WEB_ORIGIN`
/// ([`quota::detail_with_usage_url`]).
fn denial_response(
    env: &Env,
    denial: &quota::Denial,
    retry_after_secs: Option<u64>,
) -> worker::Result<Response> {
    let detail = quota::detail_with_usage_url(denial, &web_origin(env)?);
    error_response_with_code(denial.status, &detail, denial.code, retry_after_secs)
}
