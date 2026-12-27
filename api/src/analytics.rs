//! Cloudflare GraphQL Analytics API shapes for the budget breaker's cron
//! pass: dataset names, query construction, and response parsing, and
//! the pass's record of each metric's failed reads ([`Health`]). Pure and
//! host-testable; the wasm32 glue performs the HTTP calls.
//!
//! Dataset and field names below are external contracts - verify them
//! against the current Cloudflare GraphQL Analytics documentation
//! (<https://developers.cloudflare.com/analytics/graphql-api/>) when a
//! query starts coming back rejected. On the cron path a rejected
//! dataset yields `None` for that metric.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const GRAPHQL_ENDPOINT: &str = "https://api.cloudflare.com/client/v4/graphql";

/// Workers request counts (account-wide, matching the account-wide free
/// limit), summed as `sum.requests`.
pub const WORKERS_DATASET: &str = "workersInvocationsAdaptive";
/// R2 operation counts by `actionType`, summed as `sum.requests`.
pub const R2_DATASET: &str = "r2OperationsAdaptiveGroups";
/// D1 query analytics, summed as `sum.rowsRead`.
pub const D1_DATASET: &str = "d1AnalyticsAdaptiveGroups";

/// The R2 action types billed as Class A (write/list) operations, per the
/// R2 pricing docs.
pub const R2_CLASS_A_ACTIONS: &[&str] = &[
    "ListBuckets",
    "PutBucket",
    "ListObjects",
    "PutObject",
    "CopyObject",
    "CompleteMultipartUpload",
    "CreateMultipartUpload",
    "ListMultipartUploads",
    "UploadPart",
    "UploadPartCopy",
    "LifecycleStorageTierTransition",
    "ListParts",
    "PutBucketEncryption",
    "PutBucketCors",
    "PutBucketLifecycleConfiguration",
];

/// The R2 action types billed as Class B (read) operations, per the R2
/// pricing docs; the artifact route's `GetObject` dominates here. The
/// free allowance is 10x Class A's, so the matching budget defaults to
/// warn-only visibility (`src/breaker.rs`,
/// [`crate::breaker::Budgets::r2_class_b_ceiling`]).
pub const R2_CLASS_B_ACTIONS: &[&str] = &[
    "HeadBucket",
    "HeadObject",
    "GetObject",
    "UsageSummary",
    "GetBucketEncryption",
    "GetBucketLocation",
    "GetBucketCors",
    "GetBucketLifecycleConfiguration",
];

/// Guards values interpolated into a GraphQL document: account tags are
/// hex, timestamps are ISO 8601. Anything else never reaches the API.
fn graphql_safe(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b':' | b'.' | b'T' | b'Z'))
}

/// Wraps one dataset selection in the account-scoped query envelope and
/// serializes it as the POST body.
fn query_body(account: &str, selection: &str) -> String {
    serde_json::json!({
        "query": format!(
            "query {{ viewer {{ accounts(filter: {{accountTag: \"{account}\"}}) {{ {selection} }} }} }}"
        )
    })
    .to_string()
}

/// POST body for today's account-wide Workers request count.
pub fn workers_requests_query(account: &str, day_start_iso: &str) -> Option<String> {
    (graphql_safe(account) && graphql_safe(day_start_iso)).then(|| {
        query_body(
            account,
            &format!(
                "{WORKERS_DATASET}(limit: 100, filter: {{datetime_geq: \"{day_start_iso}\"}}) \
                 {{ sum {{ requests }} }}"
            ),
        )
    })
}

/// POST body for this calendar month's Class A R2 operation count.
pub fn r2_class_a_query(account: &str, month_start_iso: &str) -> Option<String> {
    r2_operations_query(account, month_start_iso, R2_CLASS_A_ACTIONS)
}

/// POST body for this calendar month's Class B R2 operation count.
pub fn r2_class_b_query(account: &str, month_start_iso: &str) -> Option<String> {
    r2_operations_query(account, month_start_iso, R2_CLASS_B_ACTIONS)
}

fn r2_operations_query(
    account: &str,
    month_start_iso: &str,
    action_types: &[&str],
) -> Option<String> {
    (graphql_safe(account) && graphql_safe(month_start_iso)).then(|| {
        let actions = action_types
            .iter()
            .map(|action| format!("\"{action}\""))
            .collect::<Vec<_>>()
            .join(", ");
        query_body(
            account,
            &format!(
                "{R2_DATASET}(limit: 100, filter: {{datetime_geq: \"{month_start_iso}\", \
                 actionType_in: [{actions}]}}) {{ sum {{ requests }} }}"
            ),
        )
    })
}

/// POST body for today's D1 rows-read count.
pub fn d1_rows_read_query(account: &str, date: &str) -> Option<String> {
    (graphql_safe(account) && graphql_safe(date)).then(|| {
        query_body(
            account,
            &format!(
                "{D1_DATASET}(limit: 100, filter: {{date_geq: \"{date}\"}}) \
                 {{ sum {{ rowsRead }} }}"
            ),
        )
    })
}

/// Extracts and sums `sum.<metric>` across a dataset's groups from one
/// GraphQL response body. `None` on GraphQL errors, a missing dataset, or
/// a shape mismatch - the caller treats that metric as unavailable. An
/// empty group list is genuine zero usage.
pub fn parse_sum(body: &str, dataset: &str, metric: &str) -> Option<u64> {
    let value: Value = serde_json::from_str(body).ok()?;
    if let Some(errors) = value.get("errors")
        && !errors.is_null()
        && !errors.as_array()?.is_empty()
    {
        return None;
    }
    let groups = value
        .get("data")?
        .get("viewer")?
        .get("accounts")?
        .as_array()?
        .first()?
        .get(dataset)?
        .as_array()?;
    let mut total: u64 = 0;
    for group in groups {
        total = total.checked_add(group.get("sum")?.get(metric)?.as_u64()?)?;
    }
    Some(total)
}

/// `YYYY-MM-DDT00:00:00Z` for the UTC day of an ISO 8601 timestamp.
pub fn utc_day_start(now_iso: &str) -> Option<String> {
    crate::quota::utc_day_prefix(now_iso).map(|prefix| format!("{prefix}00:00:00Z"))
}

/// `YYYY-MM-01T00:00:00Z` for the UTC month of an ISO 8601 timestamp.
pub fn utc_month_start(now_iso: &str) -> Option<String> {
    let month = now_iso.get(..7)?;
    (crate::quota::utc_day_prefix(now_iso).is_some()).then(|| format!("{month}-01T00:00:00Z"))
}

/// `YYYY-MM-DD` for the UTC day of an ISO 8601 timestamp.
pub fn utc_date(now_iso: &str) -> Option<&str> {
    crate::quota::utc_day_prefix(now_iso).map(|prefix| &prefix[..10])
}

/// The passes in a row a metric's query must fail before its alert
/// fires ([`outage_alert`]): fewer can be one transient API error.
pub const OUTAGE_PASSES: u32 = 3;

/// What the cron last saw of one metric's query, kept as JSON in `meta`
/// under the metric's alert kind (`alerts::analytics`): a metric read
/// as zero has `failed_passes` 0 and `last_read` 0, one that could not
/// be read has `failed_passes` above 0.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    /// The passes in a row whose query gave no value.
    pub failed_passes: u32,
    /// The last value read, and when.
    pub last_read: Option<u64>,
    pub last_read_at: Option<String>,
}

impl Health {
    /// The health after the pass at `now` read `used` (`None`: its
    /// query failed), from the one `stored` before it. A stored value
    /// that does not parse counts the failures from zero.
    #[must_use]
    pub fn next(stored: Option<&str>, used: Option<u64>, now: &str) -> Health {
        if used.is_some() {
            return Health {
                failed_passes: 0,
                last_read: used,
                last_read_at: Some(now.to_owned()),
            };
        }
        let last: Health = stored
            .and_then(|value| serde_json::from_str(value).ok())
            .unwrap_or_default();
        Health {
            failed_passes: last.failed_passes.saturating_add(1),
            ..last
        }
    }

    /// Whether the pass records the metric's alert: a read clears it and
    /// a failure fires it from [`OUTAGE_PASSES`] on, while the failures
    /// before that leave it as it is, so a count that started over (a
    /// `meta` row lost or unreadable) never reads as a recovery.
    #[must_use]
    pub fn records_alert(&self) -> bool {
        self.failed_passes == 0 || self.failed_passes >= OUTAGE_PASSES
    }

    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// The alert of a metric whose query has failed [`OUTAGE_PASSES`]
/// passes in a row, at `level`; none once it reads again.
#[must_use]
pub fn outage_alert(health: &Health, level: u8) -> Option<(u8, String)> {
    (health.failed_passes >= OUTAGE_PASSES).then(|| {
        let last = match (health.last_read, &health.last_read_at) {
            (Some(used), Some(at)) => format!("last read {used} at {at}"),
            _ => "no read recorded".to_owned(),
        };
        (
            level,
            format!(
                "no analytics data for {} passes in a row; {last}",
                health.failed_passes
            ),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-07-09T12:34:56.789Z";

    #[test]
    fn window_helpers_slice_the_utc_timestamp() {
        assert_eq!(utc_day_start(NOW).as_deref(), Some("2026-07-09T00:00:00Z"));
        assert_eq!(
            utc_month_start(NOW).as_deref(),
            Some("2026-07-01T00:00:00Z")
        );
        assert_eq!(utc_date(NOW), Some("2026-07-09"));
        for helper in [utc_day_start, utc_month_start] {
            assert_eq!(helper("garbage"), None);
        }
        assert_eq!(utc_date("garbage"), None);
    }

    #[test]
    fn queries_embed_the_account_window_and_dataset() {
        let body = workers_requests_query("abc123", "2026-07-09T00:00:00Z").unwrap();
        assert!(body.contains(r#"accountTag: \"abc123\""#), "body: {body}");
        assert!(body.contains(WORKERS_DATASET), "body: {body}");
        assert!(
            body.contains(r#"datetime_geq: \"2026-07-09T00:00:00Z\""#),
            "body: {body}"
        );

        let body = r2_class_a_query("abc123", "2026-07-01T00:00:00Z").unwrap();
        assert!(body.contains(R2_DATASET), "body: {body}");
        assert!(body.contains(r#"\"PutObject\""#), "body: {body}");
        assert!(!body.contains("GetObject"), "body: {body}");

        let body = r2_class_b_query("abc123", "2026-07-01T00:00:00Z").unwrap();
        assert!(body.contains(R2_DATASET), "body: {body}");
        assert!(body.contains(r#"\"GetObject\""#), "body: {body}");
        assert!(!body.contains("PutObject"), "body: {body}");

        let body = d1_rows_read_query("abc123", "2026-07-09").unwrap();
        assert!(body.contains(D1_DATASET), "body: {body}");
        assert!(body.contains("rowsRead"), "body: {body}");
    }

    #[test]
    fn queries_refuse_hostile_interpolations() {
        for hostile in ["", "a\"b", "a{b}", "a b"] {
            assert_eq!(
                workers_requests_query(hostile, "2026-07-09T00:00:00Z"),
                None
            );
            assert_eq!(r2_class_a_query("abc", hostile), None);
            assert_eq!(r2_class_b_query("abc", hostile), None);
            assert_eq!(d1_rows_read_query(hostile, "2026-07-09"), None);
        }
    }

    fn response(dataset: &str, groups: &str) -> String {
        format!(
            r#"{{"data":{{"viewer":{{"accounts":[{{"{dataset}":[{groups}]}}]}}}},"errors":null}}"#
        )
    }

    #[test]
    fn parse_sum_totals_the_groups() {
        let body = response(
            WORKERS_DATASET,
            r#"{"sum":{"requests":120}},{"sum":{"requests":3}}"#,
        );
        assert_eq!(parse_sum(&body, WORKERS_DATASET, "requests"), Some(123));

        let mut partial: Value = serde_json::from_str(&body).unwrap();
        partial["errors"] = serde_json::json!([]);
        let total =
            |response: &Value| parse_sum(&response.to_string(), WORKERS_DATASET, "requests");
        assert_eq!(total(&partial), Some(123));
        partial["errors"] = serde_json::json!([{"message": "partial data"}]);
        assert_eq!(total(&partial), None);
    }

    #[test]
    fn parse_sum_accepts_the_largest_total_but_rejects_overflow() {
        let total = |last: u64| {
            let groups = format!(
                r#"{{"sum":{{"requests":{}}}}},{{"sum":{{"requests":{last}}}}}"#,
                u64::MAX - 1
            );
            parse_sum(
                &response(WORKERS_DATASET, &groups),
                WORKERS_DATASET,
                "requests",
            )
        };
        assert_eq!(total(1), Some(u64::MAX));
        assert_eq!(total(2), None);
    }

    #[test]
    fn an_invalid_later_count_cannot_return_a_partial_total() {
        let total = |groups: &str| parse_sum(&response(R2_DATASET, groups), R2_DATASET, "requests");
        let first = r#"{"sum":{"requests":17}}"#;
        assert_eq!(
            total(&format!(r#"{first},{{"sum":{{"requests":4}}}}"#)),
            Some(21)
        );
        for group in [
            "{}",
            r#"{"sum":{}}"#,
            r#"{"sum":{"requests":null}}"#,
            r#"{"sum":{"requests":-1}}"#,
            r#"{"sum":{"requests":1.5}}"#,
        ] {
            assert_eq!(total(&format!("{first},{group}")), None, "{group}");
        }
        assert_eq!(total(r#"{"sum":{"requests":18446744073709551616}}"#), None);
    }

    #[test]
    fn parse_sum_treats_an_empty_group_list_as_zero_usage() {
        let body = response(D1_DATASET, "");
        assert_eq!(parse_sum(&body, D1_DATASET, "rowsRead"), Some(0));
    }

    #[test]
    fn a_malformed_errors_field_makes_the_metric_unavailable() {
        let mut body: Value =
            serde_json::from_str(&response(D1_DATASET, r#"{"sum":{"rowsRead":7}}"#)).unwrap();
        body["errors"] = Value::Null;
        assert_eq!(
            parse_sum(&body.to_string(), D1_DATASET, "rowsRead"),
            Some(7)
        );

        body["errors"] = serde_json::json!({"message": "incomplete"});
        assert_eq!(parse_sum(&body.to_string(), D1_DATASET, "rowsRead"), None);
    }

    #[test]
    fn parse_sum_rejects_errors_and_shape_mismatches() {
        // A rejected dataset: GraphQL errors present.
        let rejected = r#"{"data":null,"errors":[{"message":"unknown field"}]}"#;
        assert_eq!(parse_sum(rejected, WORKERS_DATASET, "requests"), None);
        // The wrong dataset key.
        let body = response(WORKERS_DATASET, r#"{"sum":{"requests":1}}"#);
        assert_eq!(parse_sum(&body, R2_DATASET, "requests"), None);
        // A group missing the metric.
        let body = response(WORKERS_DATASET, r#"{"sum":{"errors":1}}"#);
        assert_eq!(parse_sum(&body, WORKERS_DATASET, "requests"), None);
        assert_eq!(parse_sum("<html>", WORKERS_DATASET, "requests"), None);
    }

    #[test]
    fn health_counts_the_failed_passes_since_the_last_read() {
        let at = |minutes: u32| format!("2026-07-09T12:{minutes:02}:00.000Z");
        let pass = |stored: &Health, used, minutes| {
            Health::next(Some(&stored.to_json()), used, &at(minutes))
        };
        // A zero read is usage, not missing data.
        let zero = Health::next(None, Some(0), &at(0));
        assert_eq!(
            zero,
            Health {
                failed_passes: 0,
                last_read: Some(0),
                last_read_at: Some(at(0)),
            }
        );
        // Failed passes count up and keep the last read.
        let failed = pass(&pass(&zero, None, 15), None, 30);
        assert_eq!(
            failed,
            Health {
                failed_passes: 2,
                ..zero
            }
        );
        // A read resets the count.
        assert_eq!(
            pass(&failed, Some(7), 45),
            Health {
                failed_passes: 0,
                last_read: Some(7),
                last_read_at: Some(at(45)),
            }
        );
        // No row, or one that does not parse, counts from zero.
        for stored in [None, Some(""), Some(r#"{"failed_passes":"x"}"#)] {
            assert_eq!(Health::next(stored, None, &at(0)).failed_passes, 1);
        }
    }

    #[test]
    fn the_outage_alert_fires_from_the_third_failed_pass() {
        let failing = |failed_passes| Health {
            failed_passes,
            last_read: Some(0),
            last_read_at: Some("2026-07-09T12:00:00.000Z".to_owned()),
        };
        assert_eq!(outage_alert(&failing(0), 2), None);
        assert_eq!(outage_alert(&failing(OUTAGE_PASSES - 1), 2), None);
        let recorded = [0, 1, OUTAGE_PASSES - 1, OUTAGE_PASSES, OUTAGE_PASSES + 1]
            .map(|failed_passes| failing(failed_passes).records_alert());
        assert_eq!(recorded, [true, false, false, true, true]);
        assert_eq!(
            outage_alert(&failing(OUTAGE_PASSES), 2),
            Some((
                2,
                "no analytics data for 3 passes in a row; \
                 last read 0 at 2026-07-09T12:00:00.000Z"
                    .to_owned()
            ))
        );
        let never = Health {
            failed_passes: 5,
            ..Health::default()
        };
        assert_eq!(
            outage_alert(&never, 1),
            Some((
                1,
                "no analytics data for 5 passes in a row; no read recorded".to_owned()
            ))
        );
    }
}
