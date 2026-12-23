//! The cron step that dispatches the verifier
//! ([`crate::verifier_dispatch`]).

use std::pin::pin;

use base64ct::{Base64UrlUnpadded, Encoding as _};
use futures_util::future::{Either, select};
use serde::Deserialize;
use worker::js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use worker::wasm_bindgen::{JsCast, JsValue};
use worker::wasm_bindgen_futures::JsFuture;
use worker::{
    D1Database, Delay, Env, Fetch, Headers, Method, Request, RequestInit, Response, console_error,
    console_log,
};

use crate::sql;
use crate::verifier_dispatch::{self, Pending};
use crate::web_glue::github_api_base;

use super::{changed_rows, now_iso8601, read_meta};

/// Where to dispatch and as which App. The workflow is the one the
/// `VERIFIER_*` pins admit verdicts from.
struct Target {
    app_id: u64,
    installation_id: u64,
    repository: String,
    repository_id: u64,
    workflow: String,
    git_ref: String,
}

impl Target {
    /// `None` while a var is unset or still its empty placeholder.
    fn from_env(env: &Env) -> Option<Self> {
        let var = |name| {
            env.var(name)
                .ok()
                .map(|var| var.to_string())
                .filter(|value| !value.is_empty())
        };
        let git_ref = var("VERIFIER_GIT_REF")?;
        Some(Self {
            app_id: var("VERIFIER_APP_ID")?.parse().ok()?,
            installation_id: var("VERIFIER_APP_INSTALLATION_ID")?.parse().ok()?,
            repository: var("VERIFIER_REPOSITORY")?,
            repository_id: var("VERIFIER_REPOSITORY_ID")?.parse().ok()?,
            workflow: var("VERIFIER_WORKFLOW_FILENAME")?,
            git_ref: git_ref
                .strip_prefix("refs/heads/")
                .unwrap_or(&git_ref)
                .to_owned(),
        })
    }
}

/// Dispatches the verifier while uploads are pending, dormant until the
/// `VERIFIER_APP_PRIVATE_KEY` secret and the App's vars are set.
/// Failures only log; the next pass tries again.
pub(super) async fn dispatch_verifier(env: &Env, db: &D1Database) {
    let Ok(key) = env.secret("VERIFIER_APP_PRIVATE_KEY") else {
        return;
    };
    let Some(target) = Target::from_env(env) else {
        return;
    };
    if let Err(err) = try_dispatch(env, db, &target, &key.to_string()).await {
        console_error!("verifier dispatch: {err}");
    }
}

async fn try_dispatch(
    env: &Env,
    db: &D1Database,
    target: &Target,
    key: &str,
) -> worker::Result<()> {
    let pending: Pending = db
        .prepare(sql::PENDING_FINGERPRINT)
        .first(None)
        .await?
        .ok_or_else(|| failed("empty pending fingerprint result"))?;
    if pending.count == 0 {
        return Ok(());
    }
    let stored = read_meta(db, verifier_dispatch::META_KEY).await?;
    let Some(next) = verifier_dispatch::next_dispatch(stored.as_deref(), &pending, &now_iso8601())
    else {
        console_log!(
            "verifier dispatch: {} pending revision(s) unchanged after {} dispatches; \
             leaving them to the schedule",
            pending.count,
            verifier_dispatch::MAX_DISPATCHES
        );
        return Ok(());
    };
    // Claimed before the calls: of two passes that read the same value,
    // one dispatches.
    let claim = db
        .prepare(sql::SWAP_META)
        .bind(&[
            verifier_dispatch::META_KEY.into(),
            next.as_str().into(),
            stored.as_deref().map_or(JsValue::NULL, JsValue::from_str),
        ])?
        .run()
        .await?;
    if changed_rows(claim.meta()?) == 0 {
        return Ok(());
    }
    let calls = pin!(start_workflow(env, target, key));
    let deadline = pin!(Delay::from(verifier_dispatch::DEADLINE));
    let outcome = match select(calls, deadline).await {
        Either::Left((outcome, _)) => outcome,
        Either::Right(_) => Err(failed("GitHub did not answer in time")),
    };
    if let Err(err) = outcome {
        // Only an accepted dispatch counts.
        db.prepare(sql::SWAP_META)
            .bind(&[
                verifier_dispatch::META_KEY.into(),
                stored.unwrap_or_default().into(),
                next.into(),
            ])?
            .run()
            .await?;
        return Err(err);
    }
    console_log!(
        "verifier dispatch: started {} for {} pending revision(s)",
        target.workflow,
        pending.count
    );
    Ok(())
}

#[derive(Deserialize)]
struct InstallationToken {
    token: String,
}

/// Mints an installation token narrowed to this repository and
/// `actions: write`, and dispatches the workflow with it. No error
/// carries the key, the JWT, the token or a response body.
async fn start_workflow(env: &Env, target: &Target, key: &str) -> worker::Result<()> {
    let der = verifier_dispatch::pkcs8_der(key)
        .ok_or_else(|| failed("VERIFIER_APP_PRIVATE_KEY is not a PKCS#8 PEM"))?;
    let input =
        verifier_dispatch::jwt_signing_input(target.app_id, worker::Date::now().as_millis() / 1000);
    let signature = sign_rs256(&der, input.as_bytes())
        .await
        .map_err(|_| failed("VERIFIER_APP_PRIVATE_KEY did not sign"))?;
    let jwt = format!("{input}.{}", Base64UrlUnpadded::encode_string(&signature));

    let mut minted = github_post(
        env,
        &format!(
            "/app/installations/{}/access_tokens",
            target.installation_id
        ),
        &jwt,
        &serde_json::json!({
            "repository_ids": [target.repository_id],
            "permissions": { "actions": "write" },
        }),
        "token request",
    )
    .await?;
    let token: InstallationToken = minted
        .bytes()
        .await
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| failed("the token answer did not parse"))?;
    github_post(
        env,
        &format!(
            "/repos/{}/actions/workflows/{}/dispatches",
            target.repository, target.workflow
        ),
        &token.token,
        &serde_json::json!({ "ref": target.git_ref }),
        "workflow dispatch",
    )
    .await?;
    Ok(())
}

async fn github_post(
    env: &Env,
    path: &str,
    bearer: &str,
    body: &serde_json::Value,
    what: &str,
) -> worker::Result<Response> {
    let send = async {
        let headers = Headers::new();
        headers.set("authorization", &format!("Bearer {bearer}"))?;
        headers.set("accept", "application/vnd.github+json")?;
        headers.set("content-type", "application/json")?;
        // GitHub's API rejects requests without a User-Agent.
        headers.set("user-agent", "cabin-registry")?;
        let mut init = RequestInit::new();
        init.with_method(Method::Post)
            .with_headers(headers)
            .with_body(Some(body.to_string().into()));
        let url = format!("{}{path}", github_api_base(env));
        Fetch::Request(Request::new_with_init(&url, &init)?)
            .send()
            .await
    };
    let response = send
        .await
        .map_err(|_: worker::Error| failed(&format!("the {what} failed")))?;
    let status = response.status_code();
    if !(200..300).contains(&status) {
        return Err(failed(&format!("the {what} answered {status}")));
    }
    Ok(response)
}

/// RSASSA-PKCS1-v1_5 with SHA-256 by the runtime's `SubtleCrypto`; the
/// `rsa` crate's private-key operations have a timing advisory.
async fn sign_rs256(pkcs8: &[u8], data: &[u8]) -> Result<Vec<u8>, JsValue> {
    let crypto = Reflect::get(&worker::js_sys::global(), &"crypto".into())?;
    let subtle = Reflect::get(&crypto, &"subtle".into())?;
    let call = async |method: &str, args: &[JsValue]| {
        let function: Function = Reflect::get(&subtle, &method.into())?.dyn_into()?;
        let promise: Promise = function
            .apply(&subtle, &args.iter().collect::<Array>())?
            .dyn_into()?;
        JsFuture::from(promise).await
    };
    let algorithm = Object::new();
    Reflect::set(&algorithm, &"name".into(), &"RSASSA-PKCS1-v1_5".into())?;
    Reflect::set(&algorithm, &"hash".into(), &"SHA-256".into())?;
    let key = call(
        "importKey",
        &[
            "pkcs8".into(),
            Uint8Array::from(pkcs8).into(),
            algorithm.clone().into(),
            false.into(),
            Array::of1(&"sign".into()).into(),
        ],
    )
    .await?;
    let signature = call(
        "sign",
        &[algorithm.into(), key, Uint8Array::from(data).into()],
    )
    .await?;
    Ok(Uint8Array::new(&signature).to_vec())
}

fn failed(what: &str) -> worker::Error {
    worker::Error::RustError(what.to_owned())
}
