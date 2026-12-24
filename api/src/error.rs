//! The crates.io-style error envelope: every non-2xx response body is
//! `{"errors":[{"detail":"..."}]}` (`docs/remote-registry.md`, "Error
//! envelope").

/// The one detail string the client contract fixes verbatim: every
/// unauthenticated response carries exactly this envelope, so callers cannot
/// probe package existence without a token.
pub const AUTH_REQUIRED: &str = "authentication required";
/// The private-alpha refusal (`docs/remote-registry.md`, "Error
/// envelope"): the hosted registry admits only the `ALLOWED_GITHUB_IDS`
/// accounts and the automation they back. Every registry-host `401` and
/// every `403` for a valid credential whose account is not admitted
/// carries it, with [`PRIVATE_ALPHA_CODE`], so the client can explain
/// the service's status instead of advising a login that cannot help.
pub const PRIVATE_ALPHA: &str =
    "the hosted Cabin registry is in private alpha and restricted to its maintainer";
pub const PRIVATE_ALPHA_CODE: &str = "registry_private_alpha";
pub const NOT_FOUND: &str = "not found";
pub const METHOD_NOT_ALLOWED: &str = "method not allowed";
pub const INTERNAL: &str = "internal error";
pub const PUBLISH_SCOPE_REQUIRED: &str = "the token does not have the publish scope";
pub const YANK_SCOPE_REQUIRED: &str = "the token does not have the yank scope";
/// The write plane's uniform authorization refusal, byte-identical for a
/// scope that does not exist and one the user is not a member of, so
/// authenticated writes are no scope-existence oracle.
pub const SCOPE_MEMBERSHIP_REQUIRED: &str =
    "the scope does not exist or the token's user is not a member of it";
/// The membership-management analogue of [`SCOPE_MEMBERSHIP_REQUIRED`]:
/// byte-identical for a scope that does not exist and one the session's
/// user does not own, so the session plane is no scope-existence oracle
/// either.
pub const SCOPE_OWNER_REQUIRED: &str = "the scope does not exist or you are not an owner of it";
pub const MEMBER_HAS_NO_ACCOUNT: &str =
    "the github account has no registry account; it must sign in once first";
pub const LAST_OWNER: &str = "cannot remove a scope's last owner";
pub const VERSION_IMMUTABLE: &str = "published versions are immutable";
pub const INVALID_YANK_BODY: &str = r#"the yank body must be exactly {"yanked": <bool>}"#;
pub const VERIFY_SCOPE_REQUIRED: &str = "the token does not have the verify scope";
pub const INVALID_VERDICT_BODY: &str =
    r#"the verdict body must be {"verdict": "verified" | "rejected", "reason": <string>}"#;
pub const VERDICT_REASON_REQUIRED: &str = "a rejection verdict requires a non-empty reason";
pub const VERDICT_BINDING_REQUIRED: &str = "a verdict requires the checksum and published_at the admin listing reported; the checksum \
     names the revision and published_at pins the publish event a revival would regenerate";
pub const NEW_REVISION_REQUIRED: &str = "the version is already published with different bytes; published revisions are immutable - \
     pass `--new-revision` to publish the changed bytes as a new packaging revision of this \
     version, or bump the version";
pub const REVISION_COLLISION: &str =
    "a packaging revision with this id already exists with different bytes";
pub const INVALID_NEW_REVISION_QUERY: &str =
    "the new-revision query parameter accepts only the value \"true\"";
pub const INVALID_SKIP_EXISTING_QUERY: &str = "the skip-existing query parameter accepts only the value \"true\", and not beside \
     new-revision";
/// A `skip-existing` publish of a version that already has a revision.
/// It names no verification state: a pending or rejected revision is
/// not the publisher's to learn of here.
pub const VERSION_EXISTS: &str = "the registry already holds this version; `--skip-existing` publishes only versions it \
     holds none of";
pub const VERSION_EXISTS_CODE: &str = "version_exists";
pub const VERSION_REJECTED_REVERDICT: &str =
    "the version was rejected; republishing it is the recovery path";
pub const VERDICT_TARGET_CHANGED: &str =
    "the version changed since it was listed; fetch the pending list again";
pub const INVALID_STATUS_QUERY: &str =
    "the status query parameter must be pending, verified, or rejected";
pub const GOVERNOR_UNAVAILABLE: &str = "the governor did not answer; try again";
pub const CSRF_REQUIRED: &str = "the request must declare Content-Type: application/json and \
     carry the X-CSRF-Protection header";

/// The `WWW-Authenticate` challenge every Bearer-plane 401 carries,
/// mirroring Cargo's `login_url` challenge: byte-identical on every path
/// and failure reason, so unauthenticated responses stay
/// indistinguishable and leak nothing about package existence.
///
/// The page it names is the registry docs on the origin holding the
/// browser plane (`../docs/remote-registry.md`, "One role per
/// hostname"), where the `cabin login` credential flow is described -
/// but `cabin login` never depends on the URL resolving, only on the
/// grammar.
pub fn www_authenticate(web_origin: &str) -> String {
    format!(
        "Cabin login_url=\"{origin}/docs/remote-registry\"",
        origin = web_origin.trim_end_matches('/'),
    )
}

/// Renders `detail` into the error envelope.
pub fn envelope(detail: &str) -> String {
    serde_json::json!({ "errors": [{ "detail": detail }] }).to_string()
}

/// Renders `detail` plus a machine-readable `code` into the envelope:
/// `{"errors":[{"detail":"...","code":"..."}]}`. Quota, rate-limit, and
/// budget refusals carry codes; the other errors are detail-only
/// (clients ignore the extra field either way).
pub fn envelope_with_code(detail: &str, code: &str) -> String {
    envelope_with_fields(detail, code, Vec::new())
}

/// [`envelope_with_code`] plus further machine-readable fields on the
/// same error object (`docs/remote-registry.md`, "Error envelope":
/// clients ignore fields they do not know).
pub fn envelope_with_fields(
    detail: &str,
    code: &str,
    fields: Vec<(&str, serde_json::Value)>,
) -> String {
    let mut error = serde_json::Map::new();
    error.insert("detail".to_owned(), detail.into());
    error.insert("code".to_owned(), code.into());
    for (key, value) in fields {
        error.insert(key.to_owned(), value);
    }
    serde_json::json!({ "errors": [error] }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn www_authenticate_matches_the_challenge_grammar() {
        assert_eq!(
            www_authenticate("https://cabinpkg.com"),
            r#"Cabin login_url="https://cabinpkg.com/docs/remote-registry""#
        );
        // A trailing slash on the env var never doubles the separator.
        assert_eq!(
            www_authenticate("https://cabinpkg.com/"),
            r#"Cabin login_url="https://cabinpkg.com/docs/remote-registry""#
        );
    }

    #[test]
    fn envelope_matches_the_contract_byte_for_byte() {
        assert_eq!(
            envelope(AUTH_REQUIRED),
            r#"{"errors":[{"detail":"authentication required"}]}"#
        );
    }

    #[test]
    fn private_alpha_envelope_matches_the_contract_byte_for_byte() {
        assert_eq!(
            envelope_with_code(PRIVATE_ALPHA, PRIVATE_ALPHA_CODE),
            r#"{"errors":[{"detail":"the hosted Cabin registry is in private alpha and restricted to its maintainer","code":"registry_private_alpha"}]}"#
        );
    }

    #[test]
    fn envelope_escapes_details() {
        assert_eq!(
            envelope(r#"a "quoted" detail"#),
            r#"{"errors":[{"detail":"a \"quoted\" detail"}]}"#
        );
    }

    #[test]
    fn envelope_with_code_appends_the_code_field() {
        assert_eq!(
            envelope_with_code(
                "archive exceeds the per-archive size limit",
                "archive_too_large"
            ),
            r#"{"errors":[{"detail":"archive exceeds the per-archive size limit","code":"archive_too_large"}]}"#
        );
    }

    #[test]
    fn envelope_with_fields_appends_them_after_the_code() {
        assert_eq!(
            envelope_with_fields(
                "too many",
                "pending_limit_exceeded",
                vec![("limit", 3.into()), ("used", 3.into())]
            ),
            r#"{"errors":[{"detail":"too many","code":"pending_limit_exceeded","limit":3,"used":3}]}"#
        );
    }

    #[test]
    fn refusal_envelopes_carry_the_documented_status_and_code() {
        use crate::{breaker, quota};

        let denials = [
            (&quota::RATE_LIMITED, 429, "rate_limited"),
            (&quota::ARCHIVE_TOO_LARGE, 413, "archive_too_large"),
            (&quota::QUOTA_STORAGE, 403, "quota_storage"),
            (&quota::QUOTA_PACKAGES_DAILY, 403, "quota_packages_daily"),
            (&quota::QUOTA_PACKAGES_TOTAL, 403, "quota_packages_total"),
            (&quota::QUOTA_VERSIONS_DAILY, 403, "quota_versions_daily"),
            (
                &quota::QUOTA_PACKAGE_METADATA,
                403,
                "quota_package_metadata",
            ),
        ];
        for (denial, status, code) in denials {
            assert_eq!(denial.status, status, "code: {code}");
            assert_eq!(denial.code, code);
            assert_eq!(
                envelope_with_code(denial.detail, denial.code),
                format!(
                    r#"{{"errors":[{{"detail":"{}","code":"{}"}}]}}"#,
                    denial.detail, denial.code
                ),
                "details are fixed strings that never need escaping"
            );
        }
        // The budget refusals use the same envelope shape, one code and
        // one status for both planes.
        assert_eq!(breaker::OVER_BUDGET_STATUS, 503);
        assert_eq!(
            envelope_with_code(breaker::OVER_BUDGET_DETAIL, breaker::OVER_BUDGET_CODE),
            r#"{"errors":[{"detail":"registry writes are temporarily disabled: the free-plan budget is exhausted","code":"registry_over_budget"}]}"#
        );
        assert_eq!(
            envelope_with_code(breaker::OVER_BUDGET_READS_DETAIL, breaker::OVER_BUDGET_CODE),
            r#"{"errors":[{"detail":"registry downloads are temporarily disabled: the registry's read budget is exhausted","code":"registry_over_budget"}]}"#
        );
    }
}
