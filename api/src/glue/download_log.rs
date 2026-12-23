//! The download-log pass (`crate::download_log`; `README.md`,
//! "Download statistics"): each cron run lists `DOWNLOAD_LOGS`, reads
//! the files that have no row, oldest upload first, and adds each
//! file's downloads in one batch. Each run first asks the archives host
//! for a path that is no archive, so the job always has a request to
//! write and a bucket with no new file means the logs stopped coming,
//! not the downloads.
//!
//! The pass records the `download_logs` alert from its listing, before
//! it reads, so that no failure of a read keeps the alert from being
//! recorded; the next run's alert pass mails it. A failure that a later
//! read can mend - a governor refusal, an R2 or D1 error - ends the
//! listing or the reads without an error row; the next run starts over
//! from the listing. Only a file whose bytes cannot be counted gets an
//! error row. The object is read whole before it is decompressed, so a
//! read that breaks off is told apart from a file that is not gzip.
//!
//! The runtime's `DecompressionStream` has no backpressure: one write
//! decompresses all of its input into memory before a read takes any.
//! A file is therefore refused unread when its gzip trailer states more
//! than the limit. That bounds the memory of a file the job wrote: R2
//! keeps an object whole or not at all, a read shorter than the object
//! is a failed read, and only the job and the operators write to the
//! bucket. A file whose last four bytes understate its size - one cut
//! short or made so - is decompressed whole before the limit on what
//! the stream gives out stops it.

use std::collections::HashMap;

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use worker::js_sys::{Array, Function, Reflect, Uint8Array};
use worker::wasm_bindgen::{JsCast, JsValue};
use worker::web_sys::ReadableStream;
use worker::{
    Bucket, ByteStream, D1Database, Env, Fetch, Headers, Method, Object, Request, RequestInit,
    console_error, console_log,
};

use crate::download_log::{self, File, LIMITS, PAYLOAD_BYTES, Rule, State, Tally};
use crate::governor::OpPool;
use crate::governor_client::{self, Gate};
use crate::{alerts, sql};

use super::cron::observe;
use super::{changed_rows, consume_one, iso8601_from_ms, now_iso8601, read_meta, upsert_meta};

/// Pages of a thousand keys a pass lists: nine files a minute over
/// `download_log::LATE_MS`, which every pass lists again. D1 reads a row
/// for each key listed, so this bounds the pass at 1.92 million of the
/// day's `BUDGET_D1_ROWS_READ_DAY`. This and [`FILES_PER_PASS`] are part
/// of the infrastructure pools' sizing (`crate::governor::Limits`).
const LIST_PAGES: usize = 20;

/// Files a pass reads: ten a minute between two passes.
const FILES_PER_PASS: usize = 150;

/// The `meta` row that holds the key a pass lists after
/// (`download_log::progress`).
const PROGRESS: &str = "download_log_progress";

#[derive(Deserialize)]
struct KeyRecord {
    key: String,
    status: String,
}

/// A log file in the bucket.
struct Listed {
    key: String,
    uploaded_ms: u64,
    size: u64,
    state: State,
}

/// Runs the pass once `ARCHIVES_ORIGIN` names the host the logs count
/// downloads on. Failures only log; the next pass retries.
pub(super) async fn count_downloads(env: &Env, db: &D1Database) {
    let Ok(origin) = env.var("ARCHIVES_ORIGIN") else {
        return;
    };
    let origin = origin.to_string();
    if let Err(err) = heartbeat(&origin).await {
        console_error!("download-log pass: the heartbeat to {origin}: {err}");
    }
    if let Err(err) = try_count_downloads(env, db, &origin).await {
        console_error!("download-log pass: {err}; the next pass reads again");
    }
}

/// A request the job writes to the bucket like any other. Its user
/// agent is not the client's, and it is the Worker's own request, so it
/// is no download either way (`crate::download_log`).
async fn heartbeat(origin: &str) -> worker::Result<()> {
    let headers = Headers::new();
    headers.set("user-agent", "cabin-registry-heartbeat")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Head).with_headers(headers);
    Fetch::Request(Request::new_with_init(
        &format!("{origin}/heartbeat"),
        &init,
    )?)
    .send()
    .await?;
    Ok(())
}

async fn try_count_downloads(env: &Env, db: &D1Database, origin: &str) -> worker::Result<()> {
    let host = worker::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .ok_or_else(|| worker::Error::RustError(format!("ARCHIVES_ORIGIN {origin} has no host")))?;
    let now = now_iso8601();
    db.batch(vec![
        db.prepare(sql::DROP_OLD_LOG_FILES)
            .bind(&[now.as_str().into()])?,
        db.prepare(sql::DROP_OLD_DAILY_DOWNLOADS)
            .bind(&[now.as_str().into()])?,
    ])
    .await?;
    let start = read_meta(db, "downloads_cutoff")
        .await?
        .ok_or_else(|| worker::Error::RustError("meta has no downloads_cutoff".to_owned()))?;
    let start_ms = worker::js_sys::Date::parse(&start);
    if start_ms.is_nan() {
        return Err(worker::Error::RustError(format!(
            "downloads_cutoff {start} is not a time"
        )));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cutoff_ms = start_ms as u64;

    let bucket = env.bucket("DOWNLOAD_LOGS")?;
    let now_ms = worker::Date::now().as_millis();
    let after = read_meta(db, PROGRESS).await?;
    let mut files = Vec::new();
    let reached_end = list_files(env, db, &bucket, after, &mut files)
        .await
        .inspect_err(|err| console_error!("download-log pass: listing DOWNLOAD_LOGS: {err}"))
        .ok();
    let states = files.iter().map(|file| (file.key.as_str(), file.state));
    if let Some(key) = download_log::progress(states, now_ms, reached_end == Some(false)) {
        upsert_meta(db, PROGRESS, key)?.run().await?;
    }
    let whole = reached_end == Some(true);
    let uploads = |state| -> Vec<u64> {
        let in_state = files.iter().filter(|file| file.state == state);
        in_state.map(|file| file.uploaded_ms).collect()
    };
    let newest = files.iter().map(|file| file.uploaded_ms).max();
    let firing = download_log::backlog_alert(
        now_ms,
        &uploads(State::Unread),
        &uploads(State::Uncountable),
        newest,
        !whole,
    );
    let held = if whole {
        0
    } else {
        db.prepare(sql::ALERT_LEVEL)
            .bind(&[alerts::Kind::DownloadLogs.as_str().into()])?
            .first::<i64>(Some("level"))
            .await?
            .unwrap_or(0)
    };
    if download_log::records(held, firing.as_ref(), whole) {
        observe(db, &now, alerts::Kind::DownloadLogs, firing)?
            .run()
            .await?;
    }

    files.retain(|file| {
        file.state == State::Unread && download_log::readable(file.uploaded_ms, now_ms)
    });
    files.sort_unstable_by_key(|file| file.uploaded_ms);
    let due = files.into_iter().take(FILES_PER_PASS);
    for Listed {
        key,
        uploaded_ms,
        size,
        ..
    } in due
    {
        let uploaded = iso8601_from_ms(uploaded_ms);
        if size > LIMITS.bytes {
            let error = format!("the object is {size} bytes, more than {}", LIMITS.bytes);
            refuse(db, &key, &now, &uploaded, &error).await?;
            continue;
        }
        if !admitted(env, OpPool::BInfra).await {
            return Ok(());
        }
        let rule = Rule {
            host: &host,
            cutoff_ms,
        };
        match read(&bucket, &key, rule).await? {
            None => {}
            Some(Ok(tally)) => add(db, &key, &now, &uploaded, &start, &tally).await?,
            Some(Err(error)) => refuse(db, &key, &now, &uploaded, &error).await?,
        }
    }
    Ok(())
}

/// Lists the bucket's log files whose keys sort past `after` into
/// `files`, in the order of their keys. Whether the listing reached the
/// bucket's end, or stopped at [`LIST_PAGES`]; what it did not see is
/// not taken to be healthy. On an error, `files` holds what was listed
/// before it.
async fn list_files(
    env: &Env,
    db: &D1Database,
    bucket: &Bucket,
    after: Option<String>,
    files: &mut Vec<Listed>,
) -> worker::Result<bool> {
    let mut cursor = None;
    for _ in 0..LIST_PAGES {
        if !admitted(env, OpPool::AInfra).await {
            return Err(worker::Error::RustError("not admitted".to_owned()));
        }
        let mut list = bucket.list().limit(1000);
        if let Some(cursor) = cursor.take() {
            list = list.cursor(cursor);
        } else if let Some(after) = &after {
            list = list.start_after(after);
        }
        let listed = list.execute().await?;
        let objects = listed.objects();
        let key = |object: Option<&Object>| object.map_or_default(Object::key);
        let rows: HashMap<String, String> = db
            .prepare(sql::SETTLED_LOG_FILES)
            .bind(&[key(objects.first()).into(), key(objects.last()).into()])?
            .all()
            .await?
            .results::<KeyRecord>()?
            .into_iter()
            .map(|record| (record.key, record.status))
            .collect();
        for object in &objects {
            if download_log::is_destination_check(&object.key()) {
                continue;
            }
            files.push(Listed {
                key: object.key(),
                uploaded_ms: object.uploaded().as_millis(),
                size: object.size(),
                state: match rows.get(&object.key()).map(String::as_str) {
                    None => State::Unread,
                    Some("error") => State::Uncountable,
                    Some(_) => State::Counted,
                },
            });
        }
        cursor = listed.cursor();
        if !listed.truncated() || cursor.is_none() {
            return Ok(true);
        }
    }
    console_error!(
        "download-log pass: listing DOWNLOAD_LOGS takes more than {LIST_PAGES} pages; the later keys wait for a later pass"
    );
    Ok(false)
}

/// The tally of the file under `key`, or why it has none; nothing when
/// the object is gone, as R2 ends its lifetime.
async fn read(
    bucket: &Bucket,
    key: &str,
    rule: Rule<'_>,
) -> worker::Result<Option<Result<Tally, String>>> {
    let Some(object) = bucket.get(key).execute().await? else {
        return Ok(None);
    };
    let Some(body) = object.body() else {
        return Ok(None);
    };
    let gzip = body.bytes().await?;
    if gzip.len() as u64 != object.size() {
        return Err(worker::Error::RustError(format!(
            "read {} of the {} bytes of {key}",
            gzip.len(),
            object.size()
        )));
    }
    if let Some(stated) = download_log::stated_size(&gzip)
        && stated > LIMITS.bytes
    {
        return Ok(Some(Err(format!(
            "the file decompresses to {stated} bytes, more than {}",
            LIMITS.bytes
        ))));
    }
    Ok(Some(tally(gunzip(&gzip)?, rule).await))
}

/// Whether the governor admits one more operation of `pool`; a refusal
/// ends the listing or the reads.
async fn admitted(env: &Env, pool: OpPool) -> bool {
    if let Gate::Refused(_) = governor_client::decide(env, &consume_one(pool)).await {
        console_error!(
            "download-log pass: the governor refused {}; stopping",
            pool.as_str()
        );
        return false;
    }
    true
}

/// The decompressed bytes of `gzip` as the runtime's
/// `DecompressionStream` gives them out (web-sys binds it only among
/// its unstable APIs). With every byte already here, an error of the
/// stream is the file's own.
fn gunzip(gzip: &[u8]) -> worker::Result<ByteStream> {
    let global = worker::js_sys::global();
    let class = |name: &str| -> worker::Result<Function> {
        Ok(Reflect::get(&global, &JsValue::from_str(name))?.dyn_into()?)
    };
    let response = Reflect::construct(&class("Response")?, &Array::of1(&Uint8Array::from(gzip)))?;
    let body = Reflect::get(&response, &JsValue::from_str("body"))?;
    let decompressor = Reflect::construct(
        &class("DecompressionStream")?,
        &Array::of1(&JsValue::from_str("gzip")),
    )?;
    let pipe_through: Function =
        Reflect::get(&body, &JsValue::from_str("pipeThrough"))?.dyn_into()?;
    let stream: ReadableStream = pipe_through.call1(&body, &decompressor)?.dyn_into()?;
    Ok(ByteStream::from(stream))
}

/// The tally of one file, or why it has none.
async fn tally(mut chunks: ByteStream, rule: Rule<'_>) -> Result<Tally, String> {
    let mut file = File::new(rule, LIMITS);
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|err| format!("not gzip: {err}"))?;
        file = file.feed(&chunk).map_err(|err| err.to_string())?;
    }
    file.finish().map_err(|err| err.to_string())
}

async fn add(
    db: &D1Database,
    key: &str,
    now: &str,
    uploaded: &str,
    start: &str,
    tally: &Tally,
) -> worker::Result<()> {
    // At most `LIMITS.records`, far below 2^53, where f64 is exact.
    #[allow(clippy::cast_precision_loss)]
    let records = JsValue::from_f64(tally.records as f64);
    let excluded = json!(tally.excluded).to_string();
    let mut statements = vec![db.prepare(sql::REGISTER_LOG_FILE).bind(&[
        key.into(),
        now.into(),
        uploaded.into(),
        records,
        excluded.into(),
        start.into(),
    ])?];
    for payload in tally.payloads(PAYLOAD_BYTES) {
        let file = [key.into(), payload.as_str().into()];
        statements.push(db.prepare(sql::ADD_LOG_DOWNLOADS).bind(&file)?);
        statements.push(db.prepare(sql::ADD_LOG_DAILY_DOWNLOADS).bind(&[
            key.into(),
            payload.as_str().into(),
            now.into(),
        ])?);
        statements.push(db.prepare(sql::COUNT_UNKNOWN_LOG_DOWNLOADS).bind(&file)?);
    }
    // Last in every batch: a row committed `adding` would let a later
    // batch add the file again (`sql::download_log`).
    statements.push(db.prepare(sql::FINISH_LOG_FILE).bind(&[key.into()])?);
    let results = db.batch(statements).await?;
    let registered = match results.first() {
        Some(result) => changed_rows(result.meta()?),
        None => 0,
    };
    if registered == 0 {
        console_log!("download-log pass: {key} has a row, or the start moved; it added nothing");
    }
    Ok(())
}

/// Records a file that cannot be counted; it is not read again until
/// an operator deletes its row.
async fn refuse(
    db: &D1Database,
    key: &str,
    now: &str,
    uploaded: &str,
    error: &str,
) -> worker::Result<()> {
    db.prepare(sql::REFUSE_LOG_FILE)
        .bind(&[key.into(), now.into(), uploaded.into(), error.into()])?
        .run()
        .await?;
    console_error!("download-log pass: {key} cannot be counted: {error}");
    Ok(())
}
