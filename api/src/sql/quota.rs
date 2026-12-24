//! quota: the publish rate limit and the per-user quota counts.

statements! {
    /// The current token-bucket state straight from the user row.
    USER_BUCKET = "SELECT rl_tokens, rl_updated_at FROM users WHERE id = ?1";

    /// Persists a bucket take iff the row still holds the state the take
    /// was computed from (`IS` keeps the comparison NULL-safe).
    CAS_USER_BUCKET =
        "UPDATE users SET rl_tokens = ?1, rl_updated_at = ?2 \
         WHERE id = ?3 AND rl_tokens IS ?4 AND rl_updated_at IS ?5";

    /// The publisher's stored bytes; rejected rows were refunded.
    /// Superseded revisions keep charging - they stay fetchable.
    USER_STORED_BYTES = "SELECT stored_bytes FROM users WHERE id = ?1";

    /// The creator's total and created-today package counts. Only a new
    /// package spends the daily quota, so a publish into an existing
    /// `(?3, ?4)` skips the day count (zero); otherwise it is an index
    /// range bounded by that quota itself.
    USER_PACKAGE_COUNTS =
        "SELECT package_count, \
         CASE WHEN EXISTS (SELECT 1 FROM packages WHERE scope = ?3 AND name = ?4) THEN 0 \
         ELSE (SELECT COUNT(*) FROM packages WHERE created_by = ?1 \
               AND created_at >= ?2 AND created_at < substr(?2, 1, 10) || 'U') END \
         AS new_today FROM users WHERE id = ?1";

    /// Charges an archive to its publisher, directly after the gate
    /// that made an existing row live again
    /// ([`REVIVE_REJECTED_UPLOAD`](super::admission::REVIVE_REJECTED_UPLOAD)
    /// or
    /// [`RESUME_RELEASED_UPLOAD`](super::admission::RESUME_RELEASED_UPLOAD);
    /// the `changes()` coupling of `sql::admission`). The bytes are the
    /// row's own, so `?2` is its `archive_size`.
    COUNT_USER_STORED_BYTES =
        "UPDATE users SET stored_bytes = stored_bytes + ?2 \
         WHERE id = ?1 AND (SELECT changes()) = 1";

    /// Refunds an archive to the row's publisher, directly after the
    /// statement that turned the row `rejected`
    /// ([`MARK_REVISION_REJECTED`](super::packages::MARK_REVISION_REJECTED),
    /// [`RELEASE_EXPIRED_RESERVATION`](super::admission::RELEASE_EXPIRED_RESERVATION),
    /// or
    /// [`REJECT_UNARCHIVED_REVISION`](super::publication::REJECT_UNARCHIVED_REVISION)).
    REFUND_USER_STORED_BYTES =
        "UPDATE users SET stored_bytes = stored_bytes - \
         (SELECT archive_size FROM revisions \
          WHERE scope = ?1 AND name = ?2 AND version = ?3 AND revision = ?4) \
         WHERE id = (SELECT published_by FROM revisions \
                     WHERE scope = ?1 AND name = ?2 AND version = ?3 AND revision = ?4) \
         AND (SELECT changes()) = 1";

    /// Revisions published into one package on the UTC day `?3`
    /// (`crate::quota::utc_day_prefix`) - the daily per-package version
    /// quota; a respin spends it like a new version, both store a new
    /// archive.
    COUNT_PACKAGE_VERSIONS_ON_DAY =
        "SELECT COUNT(*) AS n FROM revisions \
         WHERE scope = ?1 AND name = ?2 AND published_at >= ?3 \
               AND published_at < substr(?3, 1, 10) || 'U'";

    /// The metadata bytes of every revision of `(?1, ?2)`, whatever its
    /// state, apart from the one `(?3, ?4)` names, whose metadata a
    /// publish of it would replace
    /// (`crate::quota::MAX_PACKAGE_METADATA_BYTES`, which the admission
    /// gates re-enforce). It reads all of the package's revisions.
    PACKAGE_METADATA_BYTES =
        "SELECT COALESCE(SUM(length(CAST(metadata_json AS BLOB))), 0) AS n FROM revisions \
         WHERE scope = ?1 AND name = ?2 AND (version <> ?3 OR revision <> ?4)";

    /// Whether the package row already exists (new-package quotas).
    PACKAGE_EXISTS = "SELECT COUNT(*) AS n FROM packages WHERE scope = ?1 AND name = ?2";

    /// Whether creating `(scope, name)` would collide with an existing
    /// same-scope package under `-`/`_` folding: the deterministic
    /// publish reject (`docs/remote-registry.md`, "Publish").
    /// `REPLACE` in the query, not a normalized column: the
    /// `packages_folded_name` expression index serves it. The
    /// self-exclusion keeps the predicate identical to the in-batch
    /// guard of [`ADMIT_NEW_UPLOAD`](super::admission::ADMIT_NEW_UPLOAD).
    TWIN_PACKAGE_EXISTS =
        "SELECT COUNT(*) AS n FROM packages WHERE scope = ?1 AND name != ?2 \
         AND REPLACE(name, '_', '-') = REPLACE(?2, '_', '-')";

    /// The bytes charged to every publisher: the breaker's storage
    /// metric.
    TOTAL_STORED_BYTES = "SELECT COALESCE(SUM(stored_bytes), 0) AS n FROM users";

    /// The dashboard usage aggregate over everything the user published,
    /// with what the user's upload allowance of the UTC day (`?2`, its
    /// `YYYY-MM-DDT` prefix) has been charged.
    USER_USAGE =
        "SELECT COALESCE(SUM(CASE WHEN verification != 'rejected' \
         THEN archive_size ELSE 0 END), 0) AS stored_bytes, \
         COALESCE(SUM(verification = 'verified'), 0) AS verified_count, \
         COALESCE(SUM(verification = 'pending'), 0) AS pending_count, \
         COALESCE(SUM(verification = 'rejected'), 0) AS rejected_count, \
         COALESCE((SELECT bytes FROM user_daily_upload_usage \
                   WHERE usage_date = substr(?2, 1, 10) AND user_id = ?1), 0) \
             AS upload_bytes_today, \
         COALESCE((SELECT uploads FROM user_daily_upload_usage \
                   WHERE usage_date = substr(?2, 1, 10) AND user_id = ?1), 0) \
             AS uploads_today \
         FROM revisions WHERE published_by = ?1";

    /// The dashboard's created-package count (quota semantics: created,
    /// not merely published into).
    USER_CREATED_PACKAGE_COUNT = "SELECT COUNT(*) AS n FROM packages WHERE created_by = ?1";

    /// The user's lifetime successful-claim count, for the usage
    /// payload (the enforcement itself lives inside the claim batch's
    /// guards, never on this read).
    USER_SCOPE_CLAIM_COUNT = "SELECT COUNT(*) AS n FROM scope_claims WHERE claimed_by = ?1";
}
