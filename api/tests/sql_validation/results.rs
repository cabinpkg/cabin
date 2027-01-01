//! Executed-semantics tests for what the statements of several domains
//! hand their callers: which rows a read picks among others like them,
//! the values under its column names, and the rows a deletion leaves.

use cabin_api_worker::verifier_dispatch::{self, Pending};
use cabin_api_worker::{publication, sql, upload, user_api, verify};
use rusqlite::Connection;
use rusqlite::types::Value;
use serde_json::{Value as Json, json};

use crate::common::{
    Limits, Op, admit_new, at, authorize, fresh_upload_id, id, invite, migrated_connection, remove,
    sign_in_session, sweep, text,
};

/// The rows `statement` returns for `binds`, each an object of its
/// columns.
fn read(conn: &Connection, statement: &str, binds: &[Value]) -> Vec<Json> {
    let mut prepared = conn.prepare(statement).expect("prepare");
    let columns: Vec<String> = prepared.column_names().map(str::to_owned).collect();
    prepared
        .query_map(rusqlite::params_from_iter(binds), |row| {
            columns
                .iter()
                .enumerate()
                .map(|(at, column)| {
                    let cell = match row.get::<_, Value>(at)? {
                        Value::Null => Json::Null,
                        Value::Integer(number) => number.into(),
                        Value::Real(number) => number.into(),
                        Value::Text(text) => text.into(),
                        Value::Blob(_) => panic!("{column} is a blob"),
                    };
                    Ok((column.clone(), cell))
                })
                .collect()
        })
        .expect(statement)
        .collect::<Result<_, _>>()
        .expect(statement)
}

/// The values of `column`, in the order of `rows`.
fn column(rows: &[Json], column: &str) -> Vec<Json> {
    rows.iter().map(|row| row[column].clone()).collect()
}

/// Checks the rows of a read, in whatever order they come.
fn assert_holds(mut rows: Vec<Json>, expected: &[Json]) {
    for row in expected {
        let found = rows.iter().position(|read| read == row);
        rows.swap_remove(found.unwrap_or_else(|| panic!("no {row} in {rows:?}")));
    }
    assert!(rows.is_empty(), "{rows:?}");
}

/// Accounts 2 to 5 (GitHub ids 1002 to 1005). 2 and 3 own `alpha`, and
/// 2 owns `beta`.
fn seeded() -> Connection {
    let conn = migrated_connection();
    conn.execute_batch(
        "INSERT INTO users (id, created_at)
           VALUES (2, '2026-07-15T00:00:00.000Z'), (3, '2026-07-15T00:00:00.000Z'),
                  (4, '2026-07-15T00:00:00.000Z'), (5, '2026-07-15T00:00:00.000Z');
         INSERT INTO identities (provider, provider_account_id, login_snapshot, user_id)
           VALUES ('github', '1002', 'ada', 2), ('github', '1003', 'bob', 3),
                  ('github', '1004', 'cleo', 4), ('github', '1005', 'dan', 5);
         INSERT INTO scopes (name, proof_provider, proof_account_id, claimed_at)
           VALUES ('alpha', 'github', '1002', '2026-07-15T00:00:00.000Z'),
                  ('beta', 'github', '1002', '2026-07-15T00:00:00.000Z');
         INSERT INTO scope_members (scope_name, user_id, role)
           VALUES ('alpha', 2, 'owner'), ('alpha', 3, 'owner'), ('beta', 2, 'owner');",
    )
    .expect("seed the accounts and the scopes");
    conn
}

/// Adds the revision `[scope, name, version, revision]`, published by
/// `by` at `at(minute)`. `state` is `reserved`, or what became of the
/// stored archive: `pending`, `rejected`, `verified` (not placed yet),
/// or `served`. Each later step is a minute after the one before. The
/// accounts' tallies follow.
fn publish(conn: &Connection, key: [&str; 4], state: &str, minute: u32, by: i64, size: i64) {
    let [scope, name, version, revision] = key;
    let verification = match state {
        "reserved" => "pending",
        "served" => "verified",
        other => other,
    };
    let after = |minutes, reached: bool| reached.then(|| at(minute + minutes));
    conn.execute(
        "INSERT OR IGNORE INTO packages (scope, name, created_at, created_by) \
         VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![scope, name, at(minute), by],
    )
    .expect("seed the package");
    conn.execute(
        "INSERT OR IGNORE INTO versions (scope, name, version) VALUES (?1, ?2, ?3)",
        [scope, name, version],
    )
    .expect("seed the version");
    conn.execute(
        "INSERT INTO revisions (scope, name, version, revision, checksum, metadata_json, \
         published_at, archive_size, published_by, verification, upload_id, charged_at, \
         charged_class, stored_at, verified_at, rejected_at, archived_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?7, 'default', ?12, ?13, ?14, ?15)",
        rusqlite::params![
            scope,
            name,
            version,
            revision,
            checksum(revision),
            metadata(revision, verification),
            at(minute),
            size,
            by,
            verification,
            format!("upload-{name}-{version}-{revision}"),
            after(1, state != "reserved"),
            after(2, verification == "verified"),
            after(2, state == "rejected"),
            after(3, state == "served"),
        ],
    )
    .expect("seed the revision");
    conn.execute_batch(
        "UPDATE users SET
           package_count = (SELECT COUNT(*) FROM packages WHERE created_by = users.id),
           stored_bytes = (SELECT COALESCE(SUM(archive_size), 0) FROM revisions
                           WHERE published_by = users.id AND verification != 'rejected')",
    )
    .expect("keep the tallies");
}

fn checksum(revision: &str) -> String {
    format!("sha256:{revision}")
}

/// The metadata stored for a revision: the verifier's rejection drops it.
fn metadata(revision: &str, verification: &str) -> String {
    if verification == "rejected" {
        "{}".to_owned()
    } else {
        json!({"license": "MIT", "description": revision}).to_string()
    }
}

/// `alpha/pkg@1.0.0` has revisions in several states, `a0` being the
/// current one, and has neighbors in its package and in `beta`.
fn respun() -> Connection {
    let conn = seeded();
    for (version, revision, state, minute, by, size) in [
        ("1.0.0", "a1", "served", 10, 2, 100),
        ("3.0.0", "c1", "served", 5, 2, 30),
        ("1.0.0", "a3", "verified", 40, 2, 400),
        ("1.0.0", "a0", "served", 20, 3, 200),
        ("2.0.0", "b1", "rejected", 50, 2, 600),
        ("1.0.0", "a2", "pending", 30, 2, 300),
    ] {
        let key = ["alpha", "pkg", version, revision];
        publish(&conn, key, state, minute, by, size);
    }
    publish(&conn, ["beta", "pkg", "1.0.0", "d1"], "served", 25, 3, 25);
    conn.execute_batch(
        "UPDATE versions SET yanked = 1, downloads = 7 WHERE scope = 'alpha' AND version = '1.0.0';
         UPDATE versions SET downloads = 5 WHERE scope = 'alpha' AND version = '3.0.0';
         UPDATE versions SET downloads = 9 WHERE scope = 'beta';",
    )
    .expect("yank and count");
    conn
}

/// The yank and the downloads are the version's, so a respin keeps
/// both.
#[test]
fn a_respin_keeps_its_versions_yank_and_downloads() {
    let conn = seeded();
    publish(&conn, ["alpha", "pkg", "1.0.0", "aa"], "served", 0, 2, 10);
    conn.execute_batch("UPDATE versions SET yanked = 1, downloads = 7")
        .expect("yank and count");
    let (stamp, upload_ids) = (at(60), [fresh_upload_id(), fresh_upload_id()]);
    let respin = Op {
        user: 2.0,
        class: "default",
        scope: "alpha",
        name: "pkg",
        version: "1.0.0",
        revision: "bb",
        metadata: "{}",
        size: 1.0,
        opt_in: true,
        skip_existing: false,
        stamp: &stamp,
        upload_id: &upload_ids[0],
    };
    let new_version = Op {
        version: "1.1.0",
        revision: "cc",
        opt_in: false,
        upload_id: &upload_ids[1],
        ..respin
    };
    for op in [respin, new_version] {
        let changed = admit_new(&conn, &op, &Limits::of("default"));
        assert_eq!(
            changed.last().expect("the admission").0,
            1,
            "{}",
            op.version
        );
    }
    assert_eq!(
        read(
            &conn,
            "SELECT version, yanked, downloads FROM versions ORDER BY version",
            &[]
        ),
        [
            json!({"version": "1.0.0", "yanked": 1, "downloads": 7}),
            json!({"version": "1.1.0", "yanked": 0, "downloads": 0}),
        ]
    );
}

/// A reservation is as old as its `published_at`, which a resume
/// renews.  The time at which it was first charged stays.
#[test]
fn expired_reservations_are_listed_oldest_first() {
    let conn = seeded();
    let keys = [
        ["beta", "zip", "1.1.0", "r2"],
        ["alpha", "pkg", "2.0.0", "r3"],
        ["alpha", "pkg", "1.0.0", "r1"],
    ];
    for (key, minute) in [(keys[2], 20), (keys[0], 5), (keys[1], 12)] {
        publish(&conn, key, "reserved", minute, 2, 10);
    }
    conn.execute(
        "UPDATE revisions SET charged_at = ?1 WHERE revision = 'r1'",
        [at(1)],
    )
    .expect("charge the upload earlier");
    let binds = [text(&at(600)), text(upload::RESERVATION_TTL)];
    let expected: Vec<_> = keys
        .into_iter()
        .zip([5, 12, 20])
        .map(|([scope, name, version, revision], minute)| {
            json!({
                "scope": scope,
                "name": name,
                "version": version,
                "revision": revision,
                "upload_id": format!("upload-{name}-{version}-{revision}"),
                "published_at": at(minute),
            })
        })
        .collect();
    assert_eq!(read(&conn, sql::EXPIRED_RESERVATIONS, &binds), expected);
}

#[test]
fn the_sweep_keeps_the_classes_usage_of_today_and_yesterday() {
    let conn = seeded();
    conn.execute_batch(
        "INSERT INTO shared_daily_upload_usage (usage_date, quota_class, bytes, uploads)
           VALUES ('2026-07-18', 'default', 1, 1), ('2026-07-16', 'default', 2, 1),
                  ('2026-07-17', 'default', 3, 1), ('2026-07-16', 'operator', 4, 1),
                  ('2026-07-17', 'operator', 5, 1);",
    )
    .expect("seed three days");
    sweep(&conn, "2026-07-18T00:00:00.000Z");
    assert_eq!(
        read(
            &conn,
            "SELECT usage_date, quota_class, bytes FROM shared_daily_upload_usage \
             ORDER BY usage_date, quota_class",
            &[]
        ),
        [
            json!({"usage_date": "2026-07-17", "quota_class": "default", "bytes": 3}),
            json!({"usage_date": "2026-07-17", "quota_class": "operator", "bytes": 5}),
            json!({"usage_date": "2026-07-18", "quota_class": "default", "bytes": 1}),
        ]
    );
}

#[test]
fn an_alerts_level_is_read_by_its_kind() {
    let conn = migrated_connection();
    for (kind, level) in [("shared_uploads", 2), ("download_logs", 1)] {
        conn.execute(
            sql::FIRE_ALERT,
            rusqlite::params![kind, level, at(0), "summary"],
        )
        .expect("FIRE_ALERT");
    }
    for (kind, level) in [("shared_uploads", 2), ("download_logs", 1)] {
        let rows = read(&conn, sql::ALERT_LEVEL, &[text(kind)]);
        assert_eq!(rows, [json!({"level": level})]);
    }
    // The caller reads a missing row as level 0.
    let quiet = read(&conn, sql::ALERT_LEVEL, &[text("verification")]);
    assert!(quiet.iter().all(|row| row["level"] == 0), "{quiet:?}");
}

/// Each token expires an hour after `at(0)`. Its hash is not its id.
#[test]
fn a_token_is_live_until_it_is_revoked_or_expires() {
    let conn = seeded();
    let [kept, revoked] = [2.0, 3.0].map(|user| authorize(&conn, user, "alpha", &at(0)));
    conn.execute(
        "UPDATE tokens SET revoked_at = ?1 WHERE id = ?2",
        [&at(30), &revoked],
    )
    .expect("revoke");
    conn.execute("UPDATE tokens SET token_hash = 'hash-' || id", [])
        .expect("tell the hashes apart");
    let hash = format!("hash-{kept}");
    let live = |token: &str, now: &str| read(&conn, sql::LIVE_TOKEN, &[text(token), text(now)]);
    for (token, now, count) in [
        (kept.as_str(), "2026-07-16T00:59:59.999Z", 1),
        (kept.as_str(), "2026-07-16T01:00:00.000Z", 0),
        (revoked.as_str(), "2026-07-16T00:30:00.000Z", 0),
        (hash.as_str(), "2026-07-16T00:30:00.000Z", 0),
    ] {
        assert_eq!(live(token, now), [json!({"n": count})], "{token} {now}");
    }
}

/// A file that could not be counted is told from one that was.
#[test]
fn a_settled_log_file_is_read_with_its_status() {
    let conn = migrated_connection();
    conn.execute_batch(
        "INSERT INTO processed_log_files (key, status, at, uploaded, error)
           VALUES ('20260716/c', 'done', '2026-07-16T00:30:00.000Z', '2026-07-16T00:20:00.000Z', NULL),
                  ('20260716/b', 'error', '2026-07-16T00:30:00.000Z', '2026-07-16T00:10:00.000Z', 'e'),
                  ('20260716/a', 'done', '2026-07-16T00:30:00.000Z', '2026-07-16T00:00:00.000Z', NULL),
                  ('20260715/z', 'done', '2026-07-16T00:30:00.000Z', '2026-07-15T23:50:00.000Z', NULL);",
    )
    .expect("seed the files");
    let range = [text("20260716/a"), text("20260716/b")];
    assert_holds(
        read(&conn, sql::SETTLED_LOG_FILES, &range),
        &[
            json!({"key": "20260716/a", "status": "done"}),
            json!({"key": "20260716/b", "status": "error"}),
        ],
    );
}

#[test]
fn the_source_viewer_reads_the_current_revision_and_its_size() {
    let conn = respun();
    publish(&conn, ["alpha", "zip", "1.0.0", "f0"], "served", 15, 2, 10);
    let source = |scope: &str, name: &str, version: &str| {
        let binds = [scope, name, version].map(text);
        read(&conn, sql::SOURCE_VERSION_LOOKUP, &binds)
    };
    for (scope, name, version, revision, size) in [
        ("alpha", "pkg", "1.0.0", "a0", 200),
        ("alpha", "pkg", "3.0.0", "c1", 30),
        ("alpha", "zip", "1.0.0", "f0", 10),
        ("beta", "pkg", "1.0.0", "d1", 25),
    ] {
        assert_eq!(
            source(scope, name, version),
            [json!({"revision": revision, "archive_size": size})]
        );
    }
    let rejected = source("alpha", "pkg", "2.0.0");
    assert!(rejected.is_empty(), "{rejected:?}");
}

#[test]
fn a_meta_value_is_read_by_its_key() {
    let conn = migrated_connection();
    for (key, value) in [("verifier_seen_at", "one"), ("verifier_dispatch", "two")] {
        conn.execute(sql::UPSERT_META, [key, value])
            .expect("UPSERT_META");
    }
    let value = |key| read(&conn, sql::META_VALUE, &[text(key)]);
    assert_eq!(value("verifier_seen_at"), [json!({"value": "one"})]);
    assert_eq!(value("verifier_dispatch"), [json!({"value": "two"})]);
    assert!(value("unknown").is_empty());
}

/// The fields and the order of `docs/remote-registry.md`, "Admin API
/// (scope `verify`)".
#[test]
fn the_verifiers_listing_has_each_revisions_fields_in_order() {
    let conn = respun();
    conn.execute_batch(
        "INSERT INTO scopes (name, proof_provider, proof_account_id, claimed_at)
           VALUES ('alpha-two', 'github', '1002', '2026-07-15T00:00:00.000Z')",
    )
    .expect("seed a scope");
    // As text, `alpha-two/abc` comes before `alpha/pkg`.
    for (key, state, minute, by) in [
        (["alpha-two", "abc", "1.0.0", "e1"], "pending", 1, 2),
        (["alpha", "zip", "1.0.0", "f1"], "pending", 2, 3),
        (["alpha", "pkg", "3.0.0", "00"], "pending", 3, 3),
        (["alpha", "pkg", "1.0.0", "a9"], "pending", 4, 3),
        (["alpha", "pkg", "1.0.0", "a8"], "reserved", 5, 2),
    ] {
        publish(&conn, key, state, minute, by, 10);
    }
    let entry = |key: [&str; 4], status: &str, minute: u32, by: i64| {
        let [scope, name, version, revision] = key;
        json!({
            "scope": scope,
            "name": name,
            "version": version,
            "revision": revision,
            "checksum": checksum(revision),
            "published_by": by,
            "published_at": at(minute),
            "metadata_json": metadata(revision, status),
        })
    };
    let listed = |status: &str| {
        read(
            &conn,
            sql::REVISIONS_BY_VERIFICATION_STATUS,
            &[text(status)],
        )
    };
    assert_eq!(
        listed("pending"),
        [
            entry(["alpha", "pkg", "1.0.0", "a2"], "pending", 30, 2),
            entry(["alpha", "pkg", "1.0.0", "a9"], "pending", 4, 3),
            entry(["alpha", "pkg", "3.0.0", "00"], "pending", 3, 3),
            entry(["alpha", "zip", "1.0.0", "f1"], "pending", 2, 3),
            entry(["alpha-two", "abc", "1.0.0", "e1"], "pending", 1, 2),
        ]
    );
    assert_eq!(
        listed("rejected"),
        [entry(["alpha", "pkg", "2.0.0", "b1"], "rejected", 50, 2)]
    );
    assert_eq!(
        column(&listed("verified"), "revision"),
        ["a0", "a1", "a3", "c1", "d1"]
    );
}

#[test]
fn a_verdict_is_given_on_the_named_revisions_state_and_generation() {
    let conn = respun();
    // The same bytes may be published under several names and versions.
    publish(
        &conn,
        ["alpha", "zip", "1.0.0", "a2"],
        "verified",
        41,
        2,
        300,
    );
    publish(
        &conn,
        ["alpha", "pkg", "3.0.0", "a2"],
        "rejected",
        42,
        2,
        300,
    );
    for (name, version, revision, verification, minute) in [
        ("pkg", "1.0.0", "a2", "pending", 30),
        ("pkg", "3.0.0", "a2", "rejected", 42),
        ("zip", "1.0.0", "a2", "verified", 41),
        ("pkg", "1.0.0", "a3", "verified", 40),
        ("pkg", "2.0.0", "b1", "rejected", 50),
    ] {
        let binds = ["alpha", name, version, revision].map(text);
        assert_eq!(
            read(&conn, sql::VERDICT_TARGET, &binds),
            [json!({
                "verification": verification,
                "checksum": checksum(revision),
                "published_at": at(minute),
            })]
        );
    }
    let elsewhere = ["beta", "pkg", "1.0.0", "a2"].map(text);
    assert!(read(&conn, sql::VERDICT_TARGET, &elsewhere).is_empty());
}

/// What `upload::dispose` decides on: every revision of the one
/// version.
#[test]
fn a_publish_reads_what_each_revision_of_its_version_recorded() {
    let conn = respun();
    publish(&conn, ["alpha", "zip", "1.0.0", "f0"], "served", 15, 2, 10);
    let binds = ["alpha", "pkg", "1.0.0", &at(60), upload::RETRY_WINDOW].map(text);
    let existing = |revision: &str, verification: &str, minute: u32, by: i64| {
        json!({
            "revision": revision,
            "checksum": checksum(revision),
            "verification": verification,
            "upload_id": format!("upload-pkg-1.0.0-{revision}"),
            "published_at": at(minute),
            "published_by": by,
            "stored": 1,
            "resumable": 1,
        })
    };
    assert_holds(
        read(&conn, sql::EXISTING_REVISIONS, &binds),
        &[
            existing("a0", "verified", 20, 3),
            existing("a1", "verified", 10, 2),
            existing("a2", "pending", 30, 2),
            existing("a3", "verified", 40, 2),
        ],
    );
}

/// A version's time is its current revision's.
#[test]
fn a_search_reads_each_versions_yank_time_and_downloads() {
    let conn = respun();
    let found = |scope: &str, version: &str, yanked: i64, minute: u32, downloads: i64| {
        json!({
            "scope": scope,
            "name": "pkg",
            "version": version,
            "yanked": yanked,
            "published_at": at(minute),
            "downloads": downloads,
        })
    };
    assert_holds(
        read(&conn, sql::SEARCH_VERIFIED_VERSIONS, &[text("pkg")]),
        &[
            found("alpha", "1.0.0", 1, 20, 7),
            found("alpha", "3.0.0", 0, 5, 5),
            found("beta", "1.0.0", 0, 25, 9),
        ],
    );
}

#[test]
fn a_packages_details_are_its_versions_current_revisions() {
    let conn = respun();
    let binds = ["alpha", "pkg"].map(text);
    let detail = |version: &str, revision: &str, yanked: i64, minute: u32, downloads: i64| {
        json!({
            "version": version,
            "revision": revision,
            "metadata_json": metadata(revision, "verified"),
            "yanked": yanked,
            "published_at": at(minute),
            "downloads": downloads,
        })
    };
    assert_holds(
        read(&conn, sql::VERIFIED_VERSION_DETAILS, &binds),
        &[
            detail("1.0.0", "a0", 1, 20, 7),
            detail("3.0.0", "c1", 0, 5, 5),
        ],
    );
}

/// The order that `user_api::packages_json` states. `beta/pkg` is
/// another account's.
#[test]
fn the_dashboard_lists_each_package_together_and_newest_first() {
    let conn = respun();
    publish(&conn, ["alpha", "zip", "1.0.0", "f0"], "served", 15, 2, 10);
    publish(&conn, ["alpha", "zip", "1.1.0", "f1"], "pending", 45, 2, 10);
    let expected = [
        ("pkg", "2.0.0", "b1", 50, "rejected", (0, 0), 0),
        ("pkg", "1.0.0", "a3", 40, "verified", (1, 7), 0),
        ("pkg", "1.0.0", "a2", 30, "pending", (1, 7), 0),
        ("pkg", "1.0.0", "a0", 20, "verified", (1, 7), 1),
        ("pkg", "1.0.0", "a1", 10, "verified", (1, 7), 0),
        ("pkg", "3.0.0", "c1", 5, "verified", (0, 5), 1),
        ("zip", "1.1.0", "f1", 45, "pending", (0, 0), 0),
        ("zip", "1.0.0", "f0", 15, "verified", (0, 0), 1),
    ]
    .map(
        |(name, version, revision, minute, verification, (yanked, downloads), is_current)| {
            json!({
                "scope": "alpha",
                "name": name,
                "version": version,
                "revision": revision,
                "verification": verification,
                "yanked": yanked,
                "published_at": at(minute),
                "downloads": downloads,
                "is_current": is_current,
            })
        },
    );
    assert_eq!(read(&conn, sql::LIST_USER_PACKAGES, &[id(2)]), expected);
}

/// The order of the verdicts is neither that of the publishes nor its reverse.
#[test]
fn a_placement_pass_takes_the_oldest_verdicts_first() {
    let conn = seeded();
    for (i, verdict) in [(0, 20), (1, 5), (2, 12)] {
        let (version, revision) = (format!("1.0.{i}"), format!("r{i}"));
        let key = ["alpha", "pkg", &version, &revision];
        publish(&conn, key, "verified", i, 2, 100 + i64::from(i));
        conn.execute(
            "UPDATE revisions SET verified_at = ?1 WHERE revision = ?2",
            [&at(verdict), &revision],
        )
        .expect("date the verdict");
    }
    let placed = |i: u32| {
        json!({
            "scope": "alpha",
            "name": "pkg",
            "version": format!("1.0.{i}"),
            "revision": format!("r{i}"),
            "checksum": checksum(&format!("r{i}")),
            "archive_size": 100 + i,
            "upload_id": format!("upload-pkg-1.0.{i}-r{i}"),
            "published_at": at(i),
        })
    };
    assert_eq!(
        read(&conn, sql::UNARCHIVED_REVISIONS, &[]),
        [1, 2, 0].map(placed)
    );
}

/// Every package has a second, later change, and the oldest changes are
/// those of the packages added last.
#[test]
fn a_publish_pass_takes_the_packages_with_the_oldest_changes_first() {
    let conn = seeded();
    for i in 0..3 {
        let (name, revision) = (format!("p{i}"), format!("r{i}"));
        let key = ["alpha", &name, "1.0.0", &revision];
        publish(&conn, key, "served", 0, 2, 1);
        for generation in [3 - i, 10 + i] {
            conn.execute(
                "INSERT INTO publication_jobs (generation, scope, name, created_at) \
                 VALUES (?1, 'alpha', ?2, ?3)",
                rusqlite::params![generation, name, at(0)],
            )
            .expect("record the change");
        }
    }
    assert_eq!(
        read(&conn, sql::UNPUBLISHED_PACKAGES, &[]),
        ["p2", "p1", "p0"].map(|name| json!({"scope": "alpha", "name": name}))
    );
}

#[test]
fn the_health_read_has_the_verifiers_last_exchange_and_dispatch() {
    let conn = migrated_connection();
    let pending = Pending {
        count: 1,
        oldest: Some(at(1)),
        newest: Some(at(1)),
    };
    let dispatch = verifier_dispatch::next_dispatch(None, &pending, &at(7)).expect("a dispatch");
    for (key, value) in [
        ("verifier_seen_at", &at(5)),
        (verifier_dispatch::META_KEY, &dispatch),
    ] {
        conn.execute(sql::UPSERT_META, [key, value])
            .expect("UPSERT_META");
    }
    let binds = [&at(10), verify::STALE_PENDING, publication::STALL].map(text);
    let health = read(&conn, sql::PIPELINE_HEALTH, &binds);
    assert_eq!(column(&health, "verifier_seen_at"), [at(5)]);
    assert_eq!(column(&health, "verifier_dispatch"), [dispatch.as_str()]);
    assert_eq!(verifier_dispatch::last_dispatched(&dispatch), Some(at(7)));
}

/// Among a served revision, stored earlier, and a reservation.
#[test]
fn the_fingerprint_spans_the_stored_pending_revisions() {
    let conn = seeded();
    for (revision, state, minute) in [
        ("r1", "pending", 20),
        ("r2", "pending", 30),
        ("r3", "pending", 10),
        ("r4", "served", 1),
        ("r5", "reserved", 50),
    ] {
        let key = ["alpha", "pkg", "1.0.0", revision];
        publish(&conn, key, state, minute, 2, 10);
    }
    assert_eq!(
        read(&conn, sql::PENDING_FINGERPRINT, &[]),
        [json!({"count": 3, "oldest": at(11), "newest": at(31)})],
        "each is stored a minute after its publish"
    );
}

#[test]
fn a_package_exists_in_its_own_scope_only() {
    let conn = seeded();
    publish(&conn, ["alpha", "one", "1.0.0", "aa"], "served", 0, 2, 1);
    publish(&conn, ["beta", "two", "1.0.0", "bb"], "served", 0, 2, 1);
    for (scope, name, count) in [
        ("alpha", "one", 1),
        ("alpha", "two", 0),
        ("beta", "one", 0),
        ("beta", "two", 1),
    ] {
        assert_eq!(
            read(&conn, sql::PACKAGE_EXISTS, &[text(scope), text(name)]),
            [json!({"n": count})],
            "{scope}/{name}"
        );
    }
}

#[test]
fn the_stored_bytes_are_summed_over_the_accounts() {
    let conn = seeded();
    for (version, revision, state, by, size) in [
        ("1.0.0", "r0", "served", 2, 30),
        ("1.1.0", "r1", "pending", 3, 12),
        ("1.2.0", "r2", "rejected", 3, 500),
    ] {
        let key = ["alpha", "pkg", version, revision];
        publish(&conn, key, state, 0, by, size);
    }
    assert_eq!(
        read(&conn, sql::TOTAL_STORED_BYTES, &[]),
        [json!({"n": 42})]
    );
}

/// Account 2's revisions, two of a version, beside one of account 3's in
/// each state.
#[test]
fn the_usage_counts_an_accounts_revisions_by_state() {
    let conn = seeded();
    for (at, (state, by, size)) in [
        ("served", 2, 1),
        ("verified", 2, 20),
        ("served", 2, 300),
        ("pending", 2, 4_000),
        ("pending", 2, 50_000),
        ("rejected", 2, 600_000),
        ("served", 3, 7_000_000),
        ("pending", 3, 7_000_000),
        ("rejected", 3, 7_000_000),
    ]
    .into_iter()
    .enumerate()
    {
        let (version, revision) = (format!("1.0.{}", at / 2), format!("r{at}"));
        publish(
            &conn,
            ["alpha", "pkg", &version, &revision],
            state,
            0,
            by,
            size,
        );
    }
    let usage = read(&conn, sql::USER_USAGE, &[id(2), text("2026-07-16T")]);
    assert_eq!(column(&usage, "stored_bytes"), [54_321]);
    assert_eq!(column(&usage, "verified_count"), [3]);
    assert_eq!(column(&usage, "pending_count"), [2]);
    assert_eq!(column(&usage, "rejected_count"), [1]);
}

/// Account 2 created a package in each scope, has left `beta`, and
/// published into a package that account 3 created.
#[test]
fn the_created_packages_are_counted_whatever_the_membership() {
    let conn = seeded();
    for (key, by) in [
        (["alpha", "one", "1.0.0", "aa"], 2),
        (["beta", "two", "1.0.0", "bb"], 2),
        (["alpha", "three", "1.0.0", "cc"], 3),
        (["alpha", "three", "1.1.0", "dd"], 2),
    ] {
        publish(&conn, key, "served", 0, by, 1);
    }
    conn.execute("DELETE FROM scope_members WHERE scope_name = 'beta'", [])
        .expect("leave the scope");
    for (user, created) in [(2, 2), (3, 1), (4, 0)] {
        assert_eq!(
            read(&conn, sql::USER_CREATED_PACKAGE_COUNT, &[id(user)]),
            [json!({"n": created})],
            "{user}"
        );
    }
}

/// An invitation is open for seven days (`docs/remote-registry.md`,
/// "Scopes").
#[test]
fn a_standing_invitation_names_its_sender() {
    let conn = seeded();
    assert_eq!(invite(&conn, "alpha", 4, "member", 3, &at(0))[0], 1);
    assert_eq!(invite(&conn, "alpha", 5, "owner", 2, &at(0))[0], 1);
    let binds = [text("alpha"), id(4), text(&at(1))];
    assert_eq!(
        read(&conn, sql::SCOPE_INVITATION, &binds),
        [json!({
            "role": "member",
            "invited_by": 3,
            "expires_at": "2026-07-23T00:00:00.000Z",
        })]
    );
    let elsewhere = [text("beta"), id(4), text(&at(1))];
    assert!(read(&conn, sql::SCOPE_INVITATION, &elsewhere).is_empty());
}

/// `user_api` expects the rows of both listings in a deterministic order
/// and does not say which.  With `reverse_unordered_selects` SQLite can
/// return the rows of a read without `ORDER BY` in reverse.
#[test]
fn the_invitation_listings_have_an_order_of_their_own() {
    let conn = seeded();
    for (scope, user) in [("alpha", 4), ("alpha", 5), ("beta", 4)] {
        assert_eq!(invite(&conn, scope, user, "member", 2, &at(0))[0], 1);
    }
    let listings = |backwards: bool| {
        conn.pragma_update(None, "reverse_unordered_selects", backwards)
            .expect("turn unordered reads around");
        let list =
            |statement, subject| read(&conn, statement, &[subject, text("github"), text(&at(1))]);
        [
            list(sql::LIST_SCOPE_INVITATIONS, text("alpha")),
            list(sql::LIST_USER_INVITATIONS, id(4)),
        ]
    };
    let listed = listings(false);
    assert_eq!(listed.each_ref().map(Vec::len), [2, 2]);
    assert_eq!(listed, listings(true));
}

/// Removing an owner ends the invitations that owner sent to the scope,
/// not another owner's and not those to another scope.
#[test]
fn a_removed_owners_invitations_end_in_that_scope_only() {
    let conn = seeded();
    for (scope, user, by) in [("alpha", 4, 2), ("alpha", 5, 3), ("beta", 4, 2)] {
        assert_eq!(invite(&conn, scope, user, "member", by, &at(0))[0], 1);
    }
    let session = sign_in_session(&conn, 3);
    assert_eq!(remove(&conn, "alpha", 2, 3, &session, &at(1))[1], 1);
    assert_eq!(
        read(
            &conn,
            "SELECT scope_name, user_id, invited_by FROM scope_invitations ORDER BY scope_name",
            &[]
        ),
        [
            json!({"scope_name": "alpha", "user_id": 5, "invited_by": 3}),
            json!({"scope_name": "beta", "user_id": 4, "invited_by": 2}),
        ]
    );
}

/// The newest hundred events, newest first (`docs/remote-registry.md`,
/// "Scopes"), each with the account it is about and the one that acted.
#[test]
fn a_scopes_history_is_its_newest_hundred_events() {
    for count in [100, 101] {
        let conn = seeded();
        for i in 0..count {
            let (user, actor, event) = if i % 2 == 0 {
                (4, 2, "invited")
            } else {
                (5, 3, "removed")
            };
            conn.execute(
                "INSERT INTO scope_member_events \
                 (scope_name, user_id, actor, event, role, created_at) \
                 VALUES ('alpha', ?1, ?2, ?3, 'member', ?4), ('beta', 4, 2, 'invited', 'owner', ?4)",
                rusqlite::params![user, actor, event, at(i)],
            )
            .expect("record the event");
        }
        let expected: Vec<Json> = (0..count)
            .rev()
            .take(100)
            .map(|i| {
                let (event, account, login, actor, actor_login) = if i % 2 == 0 {
                    ("invited", "1004", "cleo", "1002", "ada")
                } else {
                    ("removed", "1005", "dan", "1003", "bob")
                };
                json!({
                    "event": event,
                    "role": "member",
                    "created_at": at(i),
                    "provider_account_id": account,
                    "login_snapshot": login,
                    "actor_account_id": actor,
                    "actor_login": actor_login,
                })
            })
            .collect();
        let limit = f64::from(user_api::HISTORY_LIMIT).into();
        let binds = [text("alpha"), text("github"), limit];
        assert_eq!(read(&conn, sql::LIST_SCOPE_HISTORY, &binds), expected);
    }
}

/// Configs of the same repository id under another owner, and of the
/// same owner's other repository, are not the repository's.
#[test]
fn trusted_publishing_configs_are_selected_by_owner_and_repository() {
    let conn = seeded();
    conn.execute_batch(
        "INSERT INTO trustpub_configs (scope, repository_owner_id, repository_id, \
                                       workflow_filename, git_ref, environment, quota_class, \
                                       created_at)
           VALUES ('alpha', 10, 20, 'a.yml', 'refs/heads/main', NULL, 'default', '2026-07-15T00:00:00.000Z'),
                  ('alpha', 10, 21, 'b.yml', NULL, NULL, 'default', '2026-07-15T00:00:00.000Z'),
                  ('beta', 11, 20, 'c.yml', NULL, NULL, 'default', '2026-07-15T00:00:00.000Z'),
                  ('beta', 10, 20, 'd.yml', NULL, 'release', 'operator', '2026-07-15T00:00:00.000Z');",
    )
    .expect("seed the configs");
    assert_holds(
        read(
            &conn,
            sql::TRUSTPUB_CONFIGS_BY_REPOSITORY,
            &[id(10), id(20)],
        ),
        &[
            json!({
                "scope": "alpha",
                "workflow_filename": "a.yml",
                "git_ref": "refs/heads/main",
                "environment": null,
                "quota_class": "default",
            }),
            json!({
                "scope": "beta",
                "workflow_filename": "d.yml",
                "git_ref": null,
                "environment": "release",
                "quota_class": "operator",
            }),
        ],
    );
}
