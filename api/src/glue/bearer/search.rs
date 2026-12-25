//! Package search: [`crate::search`] over the catalog in INDEX. A
//! search makes no D1 statement of its own; the token check and the
//! service mode are the plane's.

use std::cell::RefCell;
use std::rc::Rc;

use worker::{D1Database, Env, Request, Response};

use crate::auth::AuthContext;
use crate::glue::read::{charge_read, package_cache_ttl_secs};
use crate::glue::{error_response, json_response, now_epoch_ms, read_gate};
use crate::publication;
use crate::search::{self, Package};

thread_local! {
    /// What this isolate last read of the catalog, and until when
    /// (epoch ms) it answers from that: one bucket read and one parse
    /// serve every search in between.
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

/// The catalog's packages, or the refusal of the bucket read they need.
async fn catalog(env: &Env, auth: &AuthContext) -> worker::Result<Result<Rc<[Package]>, Response>> {
    let now = now_epoch_ms();
    if let Some((packages, until)) = CATALOG.with_borrow(Clone::clone)
        && now < until
    {
        return Ok(Ok(packages));
    }
    if let Some(refusal) = charge_read(env, Some(auth), None).await? {
        return Ok(Err(refusal));
    }
    let catalog = env
        .bucket("INDEX")?
        .get(publication::CATALOG_KEY)
        .execute()
        .await?;
    // No catalog is stored before the first package is served.
    let packages: Rc<[Package]> = match catalog {
        None => Rc::default(),
        Some(catalog) => {
            let size = catalog.size();
            if size > search::MAX_CATALOG_BYTES {
                return Err(worker::Error::RustError(format!(
                    "the stored catalog has {size} bytes, too many to search"
                )));
            }
            let Some(body) = catalog.body() else {
                return Err(worker::Error::RustError(
                    "the stored catalog has no body".to_owned(),
                ));
            };
            search::packages(&body.bytes().await?)
                .map_err(worker::Error::RustError)?
                .into()
        }
    };
    #[allow(clippy::cast_precision_loss)]
    let until = now + package_cache_ttl_secs(env) as f64 * 1000.0;
    CATALOG.set(Some((Rc::clone(&packages), until)));
    Ok(Ok(packages))
}
