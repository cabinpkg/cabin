//! Starting the `registry-verify` workflow from the breaker cron while
//! an upload is pending: GitHub's schedule is best-effort and starts it
//! only a few times a day, so it is only the fallback. The cron
//! authenticates as a GitHub App and only asks for a run; a
//! revision's status changes through the verifier's verdict alone
//! (`crate::verify`).

use std::time::Duration;

use base64ct::{Base64, Base64UrlUnpadded, Encoding as _};
use serde::{Deserialize, Serialize};

/// The meta row recording the pending set the cron last dispatched the
/// verifier for, how often, and when; empty when GitHub never accepted
/// a dispatch.
pub const META_KEY: &str = "verifier_dispatch";

/// Dispatches per unchanged pending set: a revision left pending for the
/// operator would otherwise start a run every pass.
pub const MAX_DISPATCHES: u32 = 3;

/// How long one pass waits for GitHub, token and dispatch together,
/// before it goes on without them.
pub const DEADLINE: Duration = Duration::from_secs(10);

/// The fingerprint of the stored revisions awaiting a verdict
/// (`sql::PENDING_FINGERPRINT`). A run that judges part of a batch
/// changes it, so a large batch keeps being dispatched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub count: i64,
    pub oldest: Option<String>,
    pub newest: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    pending: Pending,
    dispatches: u32,
    dispatched_at: String,
}

fn record(stored: &str) -> Option<Record> {
    serde_json::from_str(stored).ok()
}

/// The meta value recording one more dispatch for `pending` at `now`, or
/// `None` when nothing is pending or `stored` already holds
/// [`MAX_DISPATCHES`] for it. Any other stored value starts the count
/// over.
pub fn next_dispatch(stored: Option<&str>, pending: &Pending, now: &str) -> Option<String> {
    if pending.count == 0 {
        return None;
    }
    let dispatches = stored
        .and_then(record)
        .filter(|last| last.pending == *pending)
        .map_or(0, |last| last.dispatches);
    (dispatches < MAX_DISPATCHES).then(|| {
        serde_json::json!(Record {
            pending: pending.clone(),
            dispatches: dispatches + 1,
            dispatched_at: now.to_owned(),
        })
        .to_string()
    })
}

/// When the cron last dispatched the verifier, from the stored value.
pub fn last_dispatched(stored: &str) -> Option<String> {
    record(stored).map(|record| record.dispatched_at)
}

/// The DER bytes of an unencrypted PKCS#8 PEM, the only key form
/// `SubtleCrypto` imports. GitHub hands out PKCS#1 (`RSA PRIVATE KEY`),
/// which is refused (`README.md`, "The verifier's GitHub App").
pub fn pkcs8_der(pem: &str) -> Option<Vec<u8>> {
    let body = pem
        .trim()
        .strip_prefix("-----BEGIN PRIVATE KEY-----")?
        .strip_suffix("-----END PRIVATE KEY-----")?;
    Base64::decode_vec(&body.split_whitespace().collect::<String>()).ok()
}

/// The part of the App's JWT that RS256 signs. `iat` is a minute back
/// for clock drift, and GitHub refuses an `exp` over ten minutes ahead.
pub fn jwt_signing_input(app_id: u64, now_secs: u64) -> String {
    let encode =
        |value: serde_json::Value| Base64UrlUnpadded::encode_string(value.to_string().as_bytes());
    format!(
        "{}.{}",
        encode(serde_json::json!({ "alg": "RS256", "typ": "JWT" })),
        encode(serde_json::json!({
            "iat": now_secs - 60,
            "exp": now_secs + 480,
            "iss": app_id.to_string(),
        }))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(count: i64) -> Pending {
        Pending {
            count,
            oldest: (count > 0).then(|| "2026-07-16T00:00:00.000Z".to_owned()),
            newest: (count > 0).then(|| "2026-07-16T00:05:00.000Z".to_owned()),
        }
    }

    #[test]
    fn nothing_pending_dispatches_nothing() {
        assert_eq!(next_dispatch(None, &pending(0), "T1"), None);
    }

    #[test]
    fn dispatches_are_bounded_per_pending_set() {
        let mut stored = None;
        for now in ["T1", "T2", "T3"] {
            let next = next_dispatch(stored.as_deref(), &pending(2), now).expect("under the bound");
            assert_eq!(last_dispatched(&next).as_deref(), Some(now));
            stored = Some(next);
        }
        assert_eq!(next_dispatch(stored.as_deref(), &pending(2), "T4"), None);
        // A changed set starts over.
        let changed = next_dispatch(stored.as_deref(), &pending(1), "T4").expect("a new set");
        assert!(changed.contains(r#""dispatches":1"#), "{changed}");
    }

    #[test]
    fn a_value_put_back_after_a_failed_dispatch_counts_as_before() {
        // The glue puts the old value back, so the failed claim is not
        // counted: the next pass claims the same value again.
        let first = next_dispatch(None, &pending(1), "T1").expect("first");
        let failed = next_dispatch(Some(&first), &pending(1), "T2").expect("second");
        assert_eq!(next_dispatch(Some(&first), &pending(1), "T2"), Some(failed));
        // With no accepted dispatch before it, the empty value is put back.
        assert_eq!(next_dispatch(Some(""), &pending(1), "T1"), Some(first));
        assert_eq!(last_dispatched(""), None);
    }

    #[test]
    fn a_malformed_stored_value_starts_over() {
        for stored in ["garbage", "{}", r#"{"dispatches":3}"#] {
            assert_eq!(
                next_dispatch(Some(stored), &pending(1), "T1"),
                next_dispatch(None, &pending(1), "T1"),
                "{stored}"
            );
            assert_eq!(last_dispatched(stored), None);
        }
    }

    #[test]
    fn the_jwt_is_rs256_from_the_app_and_short_lived() {
        let input = jwt_signing_input(4242, 1_000_000);
        let (header, claims) = input.split_once('.').expect("two parts");
        let decode = |part| {
            String::from_utf8(Base64UrlUnpadded::decode_vec(part).expect("base64url"))
                .expect("utf-8")
        };
        assert_eq!(decode(header), r#"{"alg":"RS256","typ":"JWT"}"#);
        assert_eq!(
            decode(claims),
            r#"{"iat":999940,"exp":1000480,"iss":"4242"}"#
        );
    }

    #[test]
    fn only_a_pkcs8_pem_is_a_key() {
        let pem = "-----BEGIN PRIVATE KEY-----\nAAEC\nAw==\n-----END PRIVATE KEY-----\n";
        assert_eq!(pkcs8_der(pem), Some(vec![0, 1, 2, 3]));
        let pkcs1 = pem.replace("PRIVATE KEY", "RSA PRIVATE KEY");
        assert_eq!(pkcs8_der(&pkcs1), None);
    }
}
