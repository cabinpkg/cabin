//! Package search: [`crate::search`] over the catalog in INDEX. A
//! search makes no D1 statement of its own; the token check and the
//! service mode are the plane's.

use std::cell::RefCell;
use std::rc::Rc;

use worker::{Bucket, D1Database, Env, Request, Response, console_error};

use crate::auth::AuthContext;
use crate::glue::read::{charge_read, package_cache_ttl_secs};
use crate::glue::{error_response, json_response, now_epoch_ms, read_gate};
use crate::publication;
use crate::search::{self, Package};

thread_local! {
    /// The last good catalog this isolate read, and until when (epoch
    /// ms) it answers from that without another read: one bucket read
    /// and one parse serve every search in between.
    static CATALOG: RefCell<Option<(Rc<[Package]>, f64)>> = const { RefCell::new(None) };
}

/// `GET /api/v1/packages?q=<text>&limit=<n>`, for any admitted token,
/// like a read of the packages themselves.
pub(super) async fn search_response(
    req: &Request,
    env: &Env,
    db: &D1Database,
    auth: &AuthContext,
) -> worker::Result<Response> {
    let url = req.url()?;
    let param = |name: &str| {
        url.query_pairs()
            .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
    };
    let query = match search::parse_query(param("q").as_deref(), param("limit").as_deref()) {
        Ok(query) => query,
        Err(detail) => return error_response(400, detail),
    };
    if let Some(refusal) = read_gate(env, db, false).await? {
        return Ok(refusal);
    }
    match catalog(env, auth).await? {
        Ok(packages) => json_response(&search::search_json(&packages, &query)),
        Err(refusal) => Ok(refusal),
    }
}

/// The catalog's packages. An isolate that has read a good catalog
/// answers from it for as long as a later read is refused or fails;
/// without one, that is the refusal, or a 503.
async fn catalog(env: &Env, auth: &AuthContext) -> worker::Result<Result<Rc<[Package]>, Response>> {
    let now = now_epoch_ms();
    let held = || CATALOG.with_borrow(Clone::clone);
    if let Some((packages, until)) = held()
        && now < until
    {
        return Ok(Ok(packages));
    }
    if let Some(refusal) = charge_read(env, Some(auth), None).await? {
        // The copy stays due: the next caller may have a read left.
        return Ok(held().map(|(packages, _)| packages).ok_or(refusal));
    }
    let index = env.bucket("INDEX")?;
    let packages = match read_catalog(&index).await {
        Ok(packages) => packages,
        Err(err) => {
            console_error!("search: {err}");
            let Some((packages, _)) = held() else {
                return error_response(503, search::CATALOG_UNAVAILABLE).map(Err);
            };
            packages
        }
    };
    #[allow(clippy::cast_precision_loss)]
    let until = now + package_cache_ttl_secs(env) as f64 * 1000.0;
    CATALOG.set(Some((Rc::clone(&packages), until)));
    Ok(Ok(packages))
}

/// The packages of the catalog INDEX holds. That none is stored is an
/// error: the publish pass stores the first with the first package, and
/// replaces it by one without packages once every version is yanked.
async fn read_catalog(index: &Bucket) -> worker::Result<Rc<[Package]>> {
    let unusable = |why: &str| worker::Error::RustError(format!("the stored catalog {why}"));
    let catalog = index
        .get(publication::CATALOG_KEY)
        .execute()
        .await?
        .ok_or_else(|| unusable("is missing"))?;
    let size = catalog.size();
    if size > search::MAX_CATALOG_BYTES {
        return Err(unusable(&format!("has {size} bytes, too many to search")));
    }
    let body = catalog.body().ok_or_else(|| unusable("has no body"))?;
    let packages = search::packages(&body.bytes().await?)
        .map_err(|err| unusable(&format!("is bad: {err}")))?;
    Ok(packages.into())
}
