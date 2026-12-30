//! The breaker cron's budget evaluation, upload lifecycle pass, and
//! website catalog refresh.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use worker::wasm_bindgen::JsValue;
use worker::{
    D1Database, D1PreparedStatement, EmailAddress, Env, Fetch, Method, Request, RequestInit,
    SendEmailBuilder, console_error, console_log,
};

use crate::catalog_refresh::{self, Target};
use crate::governor::OpPool;
use crate::governor_client::{self, Gate};
use crate::notifications::Round;
use crate::routes::Route;
use crate::{
    alerts, analytics, auth, breaker, notifications, publication, quota, sql, upload,
    verifier_dispatch, verify,
};

use super::{
    CountRecord, changed_rows, consume_one, iso8601_from_ms, js_int, non_negative, now_iso8601,
    post_json, read_meta, upsert_meta, web_origin,
};

/// One summary line of the governor's operation windows per pass.
pub(super) async fn log_governor_usage(env: &Env) {
    let Some(snapshot) = governor_client::usage(env).await else {
        return;
    };
    let ops: Vec<String> = snapshot
        .ops
        .iter()
        .map(|row| format!("{}[{}]={}", row.pool, row.window, row.used))
        .collect();
    console_log!(
        "governor usage: ops {}",
        if ops.is_empty() {
            "-".to_owned()
        } else {
            ops.join(" ")
        },
    );
}

/// The upload lifecycle pass. Failures only log; the next pass retries.
pub(super) async fn settle_uploads(env: &Env, db: &D1Database) {
    let now = now_iso8601();
    // The sweeps that need only D1 run first, so an R2 or governor
    // outage in the reservation pass cannot hold them back.
    if let Err(err) = sweep_uploads(db, &now).await {
        console_error!("upload sweep: {err}");
    }
    if let Err(err) = settle_reservations(env, db, &now).await {
        console_error!("reservation pass: {err}");
    }
}

/// Times out the uploads whose objects are about to expire and prunes
/// what the admission and the publish pass no longer need.
async fn sweep_uploads(db: &D1Database, now: &str) -> worker::Result<()> {
    let timed_out = [now.into(), upload::PENDING_TIMEOUT.into()];
    db.batch(vec![
        db.prepare(sql::REFUND_TIMED_OUT_UPLOADS).bind(&timed_out)?,
        db.prepare(sql::TIME_OUT_PENDING_UPLOADS).bind(&timed_out)?,
        db.prepare(sql::PRUNE_USER_DAILY_UPLOADS)
            .bind(&[now.into()])?,
        db.prepare(sql::PRUNE_SHARED_DAILY_UPLOADS)
            .bind(&[now.into()])?,
        db.prepare(sql::PRUNE_SETTLED_UPLOAD_IDS)
            .bind(&[now.into(), upload::UPLOAD_ID_RETENTION.into()])?,
        db.prepare(sql::PRUNE_COMPLETED_PUBLICATION_JOBS)
            .bind(&[now.into(), publication::JOB_RETENTION.into()])?,
    ])
    .await?;
    Ok(())
}

#[derive(Deserialize)]
struct ReservationRecord {
    scope: String,
    name: String,
    version: String,
    revision: String,
    upload_id: String,
    published_at: String,
}

/// Settles the reservations whose request never confirmed its store:
/// one whose object is in UPLOADS becomes a stored upload, as of the
/// object's own upload time; one without an object is released and its
/// storage refunded. Both writes are guarded on the listed generation,
/// so a request that confirms or retakes the reservation meanwhile
/// wins.
async fn settle_reservations(env: &Env, db: &D1Database, now: &str) -> worker::Result<()> {
    let expired: Vec<ReservationRecord> = db
        .prepare(sql::EXPIRED_RESERVATIONS)
        .bind(&[now.into(), upload::RESERVATION_TTL.into()])?
        .all()
        .await?
        .results()?;
    if expired.is_empty() {
        return Ok(());
    }
    let bucket = env.bucket("UPLOADS")?;
    for reservation in &expired {
        if let Gate::Refused(_) = governor_client::decide(env, &consume_one(OpPool::BInfra)).await {
            console_error!("reservation pass: the governor refused the object check; stopping");
            return Ok(());
        }
        let ReservationRecord {
            scope,
            name,
            version,
            revision,
            upload_id,
            published_at,
        } = reservation;
        let settled = match bucket.head(upload::object_key(upload_id)).await? {
            Some(object) => {
                db.prepare(sql::CONFIRM_UPLOAD_STORED)
                    .bind(&[
                        iso8601_from_ms(object.uploaded().as_millis()).into(),
                        scope.into(),
                        name.into(),
                        version.into(),
                        revision.into(),
                        upload_id.into(),
                        published_at.into(),
                    ])?
                    .run()
                    .await?
            }
            None => db
                .batch(vec![
                    db.prepare(sql::RELEASE_EXPIRED_RESERVATION).bind(&[
                        now.into(),
                        scope.into(),
                        name.into(),
                        version.into(),
                        revision.into(),
                        published_at.into(),
                    ])?,
                    db.prepare(sql::REFUND_USER_STORED_BYTES).bind(&[
                        scope.into(),
                        name.into(),
                        version.into(),
                        revision.into(),
                    ])?,
                ])
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| worker::Error::RustError("missing batch result 0".to_owned()))?,
        };
        if changed_rows(settled.meta()?) == 0 {
            console_log!(
                "reservation pass: {scope}/{name}@{version}#{revision} moved on before it settled"
            );
        }
    }
    Ok(())
}

/// The website catalog refresh ([`catalog_refresh`]), dormant until the
/// `WEBSITE_DEPLOY_HOOK` secret (a Workers Builds deploy hook of
/// `website`) is set. Failures only log; the next pass retries.
pub(super) async fn refresh_website(env: &Env, db: &D1Database) {
    let Ok(hook) = env.secret("WEBSITE_DEPLOY_HOOK") else {
        return;
    };
    if let Err(err) = try_refresh_website(env, db, &hook.to_string()).await {
        console_error!("website refresh: {err}");
    }
}

async fn try_refresh_website(env: &Env, db: &D1Database, hook: &str) -> worker::Result<()> {
    // Read the counter before either asynchronous observation. A slow
    // catalog read must not clear a newer target's claim.
    let stored = read_meta(db, catalog_refresh::META_KEY).await?;
    // What the website's anonymous deploy fetch gets, by the read
    // plane's own admission rule.
    let target = if Route::Catalog.is_public() {
        if super::read_gate(env, db, false).await?.is_some() {
            return Ok(());
        }
        let mut catalog = super::read::catalog_response(env, None, None).await?;
        if catalog.status_code() != 200 {
            return Err(worker::Error::RustError(format!(
                "the catalog answered {}",
                catalog.status_code()
            )));
        }
        Target::Available(auth::hex(&Sha256::digest(catalog.bytes().await?)))
    } else {
        Target::Unavailable
    };
    let url = format!("{}/catalog-provenance.json", web_origin(env)?);
    let mut deployed = Fetch::Request(Request::new(&url, Method::Get)?)
        .send()
        .await?;
    let provenance = match deployed.status_code() {
        200 => deployed.text().await?,
        // A deployment from before the record existed is stale, not unreachable.
        404 => String::new(),
        status => {
            return Err(worker::Error::RustError(format!("{url} answered {status}")));
        }
    };
    let replace = |value: &str| {
        db.prepare(sql::SWAP_META).bind(&[
            catalog_refresh::META_KEY.into(),
            value.into(),
            stored.as_deref().map_or(JsValue::NULL, JsValue::from_str),
        ])
    };
    if catalog_refresh::is_current(&provenance, &target) {
        if stored.as_deref().is_some_and(|value| !value.is_empty()) {
            replace("")?.run().await?;
        }
        return Ok(());
    }
    let Some(next) = catalog_refresh::next_trigger(stored.as_deref(), &target) else {
        console_error!(
            "website refresh: the site still lacks the current catalog after {} trigger attempts; \
             waiting for the catalog to change or the site to catch up",
            catalog_refresh::MAX_TRIGGERS
        );
        return Ok(());
    };
    // Only the pass that advanced the counter may spend a build.
    let claim = replace(&next)?.run().await?;
    if changed_rows(claim.meta()?) == 0 {
        return Ok(());
    }
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    // The hook URL carries its token and request errors can quote the URL,
    // so they never reach the log.
    let failed = |_| worker::Error::RustError("the deploy hook POST failed".to_owned());
    let request = Request::new_with_init(hook, &init).map_err(failed)?;
    let triggered = Fetch::Request(request).send().await.map_err(failed)?;
    if !(200..300).contains(&triggered.status_code()) {
        return Err(worker::Error::RustError(format!(
            "the deploy hook answered {}",
            triggered.status_code()
        )));
    }
    console_log!("website refresh: triggered a rebuild ({next})");
    Ok(())
}

/// One usage snapshot: the self-accounted storage plus the
/// analytics-sourced metrics.
#[allow(clippy::similar_names)] // r2_class_{a,b}_month mirror the Usage fields
async fn gather_usage(env: &Env, db: &D1Database, now: &str) -> worker::Result<breaker::Usage> {
    // Storage is the sum of what every publisher is charged, never
    // analytics. A negative sum is corrupt, and reads as unavailable.
    let stored_bytes = db
        .prepare(sql::TOTAL_STORED_BYTES)
        .first::<CountRecord>(None)
        .await?
        .and_then(|record| u64::try_from(record.n).ok());

    let account = env
        .var("CF_ACCOUNT_ID")
        .map_or_default(|var| var.to_string());
    let workers_requests_today = match analytics::utc_day_start(now) {
        Some(start) => {
            fetch_metric(
                env,
                analytics::workers_requests_query(&account, &start),
                analytics::WORKERS_DATASET,
                "requests",
            )
            .await
        }
        None => None,
    };
    let r2_class_a_month = match analytics::utc_month_start(now) {
        Some(start) => {
            fetch_metric(
                env,
                analytics::r2_class_a_query(&account, &start),
                analytics::R2_DATASET,
                "requests",
            )
            .await
        }
        None => None,
    };
    let d1_rows_read_today = match analytics::utc_date(now) {
        Some(date) => {
            fetch_metric(
                env,
                analytics::d1_rows_read_query(&account, date),
                analytics::D1_DATASET,
                "rowsRead",
            )
            .await
        }
        None => None,
    };
    let r2_class_b_month = match analytics::utc_month_start(now) {
        Some(start) => {
            fetch_metric(
                env,
                analytics::r2_class_b_query(&account, &start),
                analytics::R2_DATASET,
                "requests",
            )
            .await
        }
        None => None,
    };

    Ok(breaker::Usage {
        stored_bytes,
        workers_requests_today,
        r2_class_a_month,
        d1_rows_read_today,
        r2_class_b_month,
    })
}

pub(super) async fn evaluate_budgets(env: &Env) -> worker::Result<()> {
    let db = env.d1("DB")?;
    let now = now_iso8601();

    let usage = gather_usage(env, &db, &now).await?;
    let defaults = breaker::Budgets::default();
    // Presence arms `reads_blocked`: an operator who set
    // BUDGET_R2_CLASS_B_MONTH meant to cap read spend, so a value that
    // does not parse still arms the breaker - loudly, at the built-in
    // default budget - rather than silently reverting to warn-only
    // monitoring, which on a paid plan would be uncapped spend behind a
    // typo.
    let r2_class_b_env: Option<u64> = env
        .var("BUDGET_R2_CLASS_B_MONTH")
        .ok()
        .map(|var| var.to_string())
        .map(|value| {
            value.parse().unwrap_or_else(|_| {
                console_error!(
                    "BUDGET_R2_CLASS_B_MONTH is not a number ({value}); \
                     keeping the read breaker armed with the default budget"
                );
                defaults.r2_class_b_month
            })
        });
    let budgets = breaker::Budgets {
        r2_storage_bytes: env_budget(env, "BUDGET_R2_STORAGE_BYTES", defaults.r2_storage_bytes),
        r2_class_a_month: env_budget(env, "BUDGET_R2_CLASS_A_MONTH", defaults.r2_class_a_month),
        workers_requests_day: env_budget(
            env,
            "BUDGET_WORKERS_REQ_DAY",
            defaults.workers_requests_day,
        ),
        d1_rows_read_day: env_budget(env, "BUDGET_D1_ROWS_READ_DAY", defaults.d1_rows_read_day),
        r2_class_b_month: r2_class_b_env.unwrap_or(defaults.r2_class_b_month),
        r2_class_b_ceiling: if r2_class_b_env.is_some() {
            breaker::Mode::ReadsBlocked
        } else {
            defaults.r2_class_b_ceiling
        },
    };

    let (candidate, reason) = breaker::evaluate(&usage, &budgets);
    // A missing or corrupt stored mode is WritesBlocked, matching the
    // request path's fail-closed reading: partial analytics data must
    // never flip such a state back to normal (complete data still wins
    // outright below).
    let current = read_meta(&db, "service_mode")
        .await?
        .and_then(|value| breaker::Mode::parse(&value))
        .unwrap_or(breaker::Mode::WritesBlocked);
    let class_b_armed = budgets.r2_class_b_ceiling == breaker::Mode::ReadsBlocked;
    let next = breaker::next_mode(
        current,
        candidate,
        usage.write_complete(),
        usage.read_complete(class_b_armed),
    );
    let reason = if next == candidate {
        reason
    } else {
        format!(
            "kept {} on incomplete analytics data (fresh evaluation said {}: {reason})",
            next.as_str(),
            candidate.as_str()
        )
    };

    // Persist mode and reason every pass so operators always see the
    // latest evaluation.
    db.batch(vec![
        upsert_meta(&db, "service_mode", next.as_str())?,
        upsert_meta(&db, "service_mode_reason", &reason)?,
    ])
    .await?;

    if next != current {
        console_log!(
            "service_mode {} -> {}: {reason}",
            current.as_str(),
            next.as_str()
        );
    }
    let metrics = alerts::analytics(&usage, class_b_armed);
    if let Err(err) = report_alerts(env, &db, &now, next, &reason, metrics).await {
        console_error!("alert pass failed: {err}");
    }
    Ok(())
}

/// Records what this pass observed of every alert kind and mails what
/// changed (`src/alerts.rs`; `README.md`, "Alerts"). The
/// pipeline's two kinds are here because they fail quietly: revisions
/// pending for over an hour mean the verifier is stuck or absent, a
/// verified archive that is not placed or a change that stays open
/// means the publication is, and no request errors over either. When
/// the health read fails, `publication` is not recorded and its row
/// keeps the level it had, while `verification` fires: an unreadable
/// count must not pass as healthy. A kind of one UTC day
/// (`alerts::DAILY`) starts over with its day before it is recorded,
/// and is not recorded when the day's usage could not be read. Each
/// analytics metric's kind is recorded with its count of failed passes
/// ([`observe_analytics`]). The batch that records the kinds
/// also records its own time (`alerts::PASS_META_KEY`), which is how a
/// check from outside learns that the pass has stopped. The claim,
/// last in that batch, counts the attempt
/// before the mail is sent, and only a mail the binding accepted is
/// recorded as delivered: a failed one, or one the `ALERT_RECIPIENT_EMAIL`
/// secret gives no address for, is tried again by the next passes.
async fn report_alerts(
    env: &Env,
    db: &D1Database,
    now: &str,
    mode: breaker::Mode,
    reason: &str,
    metrics: [(alerts::Kind, Option<u64>, u8); 4],
) -> worker::Result<()> {
    let health = read_health(db)
        .await
        .inspect_err(|err| console_error!("pipeline health read: {err}"))
        .ok();
    let health = health.as_ref();
    let mode_level = alerts::service_mode_level(mode);
    let verification = verify::stale_pending_alert(
        health.map(|health| non_negative(health.stale_pending)),
        health.and_then(|health| health.oldest_pending.as_deref()),
        health.and_then(|health| health.verifier_seen_at.as_deref()),
        health
            .and_then(|health| health.verifier_dispatch.as_deref())
            .and_then(verifier_dispatch::last_dispatched)
            .as_deref(),
    );
    let mut statements = vec![
        observe(
            db,
            now,
            alerts::Kind::ServiceMode,
            (mode_level > 0).then(|| (mode_level, format!("{}: {reason}", mode.as_str()))),
        )?,
        observe(
            db,
            now,
            alerts::Kind::Verification,
            verification.map(|alert| (alerts::WARNING, alert)),
        )?,
    ];
    if let Some(health) = health {
        let publication = publication::stall_alert(
            health.stalled_archive.as_deref(),
            health.stalled_job.as_deref(),
            health.last_completed_job.as_deref(),
        );
        statements.push(observe(
            db,
            now,
            alerts::Kind::Publication,
            publication.map(|alert| (alerts::CRITICAL, alert)),
        )?);
    }
    statements.extend(observe_daily(db, now).await?);
    statements.extend(observe_analytics(db, now, metrics).await?);
    statements.push(upsert_meta(db, alerts::PASS_META_KEY, now)?);
    statements.push(db.prepare(sql::CLAIM_ALERTS).bind(&[
        now.into(),
        alerts::RENOTIFY.into(),
        alerts::ATTEMPTS.into(),
        alerts::CRITICAL.into(),
    ])?);
    let results = db.batch(statements).await?;
    let claimed: Vec<alerts::Claimed> = match results.last() {
        Some(claim) => claim.results()?,
        None => Vec::new(),
    };
    if claimed.is_empty() {
        return Ok(());
    }
    // The errors name the secret and never its value.
    let recipient = env
        .secret("ALERT_RECIPIENT_EMAIL")
        .map_err(|_| {
            worker::Error::RustError("the ALERT_RECIPIENT_EMAIL secret is not set".to_owned())
        })?
        .to_string();
    if !alerts::is_address(&recipient) {
        return Err(worker::Error::RustError(
            "the ALERT_RECIPIENT_EMAIL secret is not one plain email address".to_owned(),
        ));
    }
    let mail = alerts::digest(&claimed);
    let message = SendEmailBuilder::builder_with_email_address_and_str(
        &EmailAddress::new(alerts::SENDER_NAME, alerts::SENDER),
        &recipient,
        &mail.subject,
    )
    .text(&mail.text)
    .build();
    env.send_email("NOTIFY_EMAIL")?
        .send_with_builder(&message)
        .await?;
    console_log!("alert mail sent: {}", mail.subject);
    let marks = claimed
        .iter()
        .map(|row| {
            db.prepare(sql::MARK_ALERT_NOTIFIED).bind(&[
                row.kind.as_str().into(),
                js_int(row.level),
                now.into(),
            ])
        })
        .collect::<worker::Result<Vec<_>>>()?;
    db.batch(marks).await?;
    Ok(())
}

/// Sends the mails the accounts are owed (`src/notifications.rs`;
/// `README.md`, "Notifications"). Failures only log; a later
/// pass tries what this one left.
pub(super) async fn deliver_notifications(env: &Env, db: &D1Database) {
    if let Err(err) = try_deliver_notifications(env, db).await {
        console_error!("notification pass: {err}");
    }
}

/// Gives up the rows of accounts with no address, then sends up to
/// `notifications::PER_PASS` mails, one row at a time, to the accounts
/// in turn (`notifications::Round`). It claims a row, sends its mail,
/// and records what the mail service answered before it claims the
/// next. The claim reads the address, so
/// a mail goes to the one on file as it is sent, and a pass that dies
/// holds one row. The record follows the send, so a pass that dies
/// between the two leaves a row whose next claim sends its mail again,
/// and never one recorded as sent that was not. A row whose send or
/// record fails does not stop the rows after it.
async fn try_deliver_notifications(env: &Env, db: &D1Database) -> worker::Result<()> {
    let settled = db
        .prepare(sql::SETTLE_UNADDRESSED_NOTIFICATIONS)
        .bind(&[now_iso8601().into()])?
        .run()
        .await?;
    let settled = changed_rows(settled.meta()?);
    if settled != 0 {
        console_log!("{settled} notifications given up: no_address");
    }
    // Read before the first claim, so a pass that cannot send spends
    // no row's attempt.
    let origin = web_origin(env)?;
    let binding = env.send_email("NOTIFY_EMAIL")?;
    let sender = EmailAddress::new(alerts::SENDER_NAME, alerts::SENDER);
    let stored = read_meta(db, notifications::ROUND_META_KEY).await?;
    let mut round = Round::resume(stored.as_deref());
    for _ in 0..notifications::PER_PASS {
        let mut claimed = claim_notification(db, &round).await?;
        if claimed.is_none() && round.end() {
            claimed = claim_notification(db, &round).await?;
        }
        let Some(row) = claimed else { break };
        round.serve(row.recipient);
        let outcome = match notifications::mail(&row.kind, &row.detail, &origin) {
            Some(mail) => {
                let message = SendEmailBuilder::builder_with_email_address_and_str(
                    &sender,
                    &row.address,
                    &mail.subject,
                )
                .text(&mail.text)
                .build();
                binding
                    .send_with_builder(&message)
                    .await
                    .map(|accepted| accepted.message_id())
                    .map_err(|err| send_failure(&err.into()))
            }
            None => Err(notifications::UNREADABLE.to_owned()),
        };
        let now = now_iso8601();
        let record = match &outcome {
            // The time goes in with the row, for the check from
            // outside the cron (`notifications::SENT_META_KEY`).
            Ok(message_id) => db
                .prepare(sql::MARK_NOTIFICATION_SENT)
                .bind(&[
                    js_int(row.id),
                    now.as_str().into(),
                    message_id.as_str().into(),
                ])
                .and_then(|sent| {
                    let at = upsert_meta(db, notifications::SENT_META_KEY, &now)?;
                    Ok(vec![sent, at])
                }),
            Err(failure) => {
                console_error!("notification {} ({}) not sent: {failure}", row.id, row.kind);
                db.prepare(sql::MARK_NOTIFICATION_FAILED)
                    .bind(&[
                        js_int(row.id),
                        failure.as_str().into(),
                        js_int(i64::from(notifications::is_permanent(failure))),
                        now.as_str().into(),
                    ])
                    .map(|failed| vec![failed])
            }
        };
        let recorded = match record {
            Ok(record) => db.batch(record).await.map(|_| ()),
            Err(err) => Err(err),
        };
        if let Err(err) = recorded {
            console_error!(
                "notification {}: its outcome was not recorded: {err}",
                row.id
            );
        }
    }
    let served = round.served();
    if stored.as_deref().unwrap_or("[]") != served {
        upsert_meta(db, notifications::ROUND_META_KEY, &served)?
            .run()
            .await?;
    }
    Ok(())
}

/// The next mail to send in `round` (`sql::CLAIM_NOTIFICATION`).
async fn claim_notification(
    db: &D1Database,
    round: &Round,
) -> worker::Result<Option<notifications::Claimed>> {
    db.prepare(sql::CLAIM_NOTIFICATION)
        .bind(&[
            now_iso8601().into(),
            notifications::ATTEMPTS.into(),
            notifications::BACKOFF_MINUTES.into(),
            round.served().into(),
        ])?
        .first(None)
        .await
}

/// The code a failed send is recorded and logged under. Never the
/// error's message, which can name the recipient.
fn send_failure(err: &worker::Error) -> String {
    let code = match err {
        worker::Error::EmailRecipientSuppressed(_) => "E_RECIPIENT_SUPPRESSED",
        worker::Error::EmailRecipientNotAllowed(_) => "E_RECIPIENT_NOT_ALLOWED",
        worker::Error::RateLimitExceeded(_) => "E_RATE_LIMIT_EXCEEDED",
        worker::Error::DailyLimitExceeded(_) => "E_DAILY_LIMIT_EXCEEDED",
        worker::Error::InternalError(_) => "E_INTERNAL_SERVER_ERROR",
        worker::Error::UnknownJsError { code, .. } => notifications::failure_code(code.as_deref()),
        _ => notifications::UNKNOWN,
    };
    code.to_owned()
}

/// The statement that records one kind as this pass saw it: firing at
/// a level with the line that says why, or healthy.
pub(super) fn observe(
    db: &D1Database,
    now: &str,
    kind: alerts::Kind,
    firing: Option<(u8, String)>,
) -> worker::Result<D1PreparedStatement> {
    match firing {
        Some((level, summary)) => {
            console_error!("alert {}: {summary}", kind.as_str());
            db.prepare(sql::FIRE_ALERT).bind(&[
                kind.as_str().into(),
                level.into(),
                now.into(),
                summary.into(),
            ])
        }
        None => db
            .prepare(sql::CLEAR_ALERT)
            .bind(&[kind.as_str().into(), now.into()]),
    }
}

/// The statements that record the kinds of one UTC day
/// (`alerts::DAILY`) as this pass saw them: each starts over with its
/// day, and is then recorded from what its class's shared allowance
/// has admitted today, unless that could not be read.
async fn observe_daily(db: &D1Database, now: &str) -> worker::Result<Vec<D1PreparedStatement>> {
    let uploads = db
        .prepare(sql::SHARED_DAILY_UPLOADS)
        .bind(&[now.into()])?
        .all()
        .await
        .and_then(|rows| rows.results::<SharedUploads>())
        .inspect_err(|err| console_error!("shared daily uploads read: {err}"))
        .ok();
    let mut statements = Vec::new();
    for (kind, class) in alerts::DAILY {
        statements.push(
            db.prepare(sql::START_ALERT_DAY)
                .bind(&[kind.as_str().into(), now.into()])?,
        );
        if let Some(uploads) = &uploads {
            // A class with no row has admitted nothing today.
            let firing = uploads
                .iter()
                .find(|row| row.quota_class == class)
                .and_then(|row| {
                    quota::shared_allowance_alert(
                        class,
                        &row.usage_date,
                        non_negative(row.bytes),
                        non_negative(row.uploads),
                    )
                });
            statements.push(observe(db, now, kind, firing)?);
        }
    }
    Ok(statements)
}

/// The statements that record each analytics metric's kind
/// (`alerts::analytics`) as this pass saw it, each with its `meta` row
/// (`analytics::Health`): what the metric last read, and the passes in
/// a row since that could not read it.
async fn observe_analytics(
    db: &D1Database,
    now: &str,
    metrics: [(alerts::Kind, Option<u64>, u8); 4],
) -> worker::Result<Vec<D1PreparedStatement>> {
    let mut statements = Vec::new();
    for (kind, used, level) in metrics {
        // A read needs no history; a failure whose history cannot be read
        // goes uncounted, which can delay the alert by a pass.
        let stored = match used {
            Some(_) => None,
            None => match read_meta(db, kind.as_str()).await {
                Ok(stored) => stored,
                Err(err) => {
                    console_error!("{} health read: {err}", kind.as_str());
                    continue;
                }
            },
        };
        let health = analytics::Health::next(stored.as_deref(), used, now);
        statements.push(upsert_meta(db, kind.as_str(), &health.to_json())?);
        if health.records_alert() {
            statements.push(observe(
                db,
                now,
                kind,
                analytics::outage_alert(&health, level),
            )?);
        }
    }
    Ok(statements)
}

/// One row of `sql::SHARED_DAILY_UPLOADS`.
#[derive(Deserialize)]
struct SharedUploads {
    quota_class: String,
    usage_date: String,
    bytes: i64,
    uploads: i64,
}

/// One row of `sql::PIPELINE_HEALTH`.
#[derive(Deserialize)]
struct Health {
    stale_pending: i64,
    oldest_pending: Option<String>,
    stalled_archive: Option<String>,
    stalled_job: Option<String>,
    last_completed_job: Option<String>,
    verifier_seen_at: Option<String>,
    verifier_dispatch: Option<String>,
}

/// The pipeline's health as of now. The cutoffs are rendered by
/// `SQLite` in the ISO 8601 shape the times are stored in (`%fZ` gives
/// the fractional seconds and the `Z` the JS clock writes), so the
/// comparisons stay lexicographic.
async fn read_health(db: &D1Database) -> worker::Result<Health> {
    db.prepare(sql::PIPELINE_HEALTH)
        .bind(&[
            now_iso8601().into(),
            verify::STALE_PENDING.into(),
            publication::STALL.into(),
        ])?
        .first(None)
        .await?
        .ok_or_else(|| worker::Error::RustError("empty pipeline health result".to_owned()))
}

fn env_budget(env: &Env, name: &str, default: u64) -> u64 {
    env.var(name)
        .ok()
        .and_then(|var| var.to_string().parse().ok())
        .unwrap_or(default)
}

/// One analytics metric via the GraphQL Analytics API; `None` (with a
/// log line) on any failure, so a rejected dataset or a missing token
/// degrades that metric instead of failing the whole cron pass.
async fn fetch_metric(
    env: &Env,
    query: Option<String>,
    dataset: &str,
    metric: &str,
) -> Option<u64> {
    let Ok(token) = env.secret("ANALYTICS_API_TOKEN") else {
        console_log!("ANALYTICS_API_TOKEN is not set; skipping {dataset}");
        return None;
    };
    let query = query?;
    let response = post_json(
        analytics::GRAPHQL_ENDPOINT,
        &query,
        Some(&token.to_string()),
    )
    .await;
    let Ok(mut response) = response else {
        console_error!("analytics {dataset} request failed");
        return None;
    };
    if response.status_code() != 200 {
        console_error!("analytics {dataset} answered {}", response.status_code());
        return None;
    }
    let body = response.text().await.ok()?;
    let sum = analytics::parse_sum(&body, dataset, metric);
    if sum.is_none() {
        console_error!("analytics {dataset} response did not parse; treating as unavailable");
    }
    sum
}
