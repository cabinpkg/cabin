//! Executed-semantics tests for the cron's verifier dispatch:
//! `sql::PENDING_FINGERPRINT` and `sql::SWAP_META`.

use cabin_api_worker::sql;
use rusqlite::Connection;
use rusqlite::types::Value;

use crate::common::{migrated_connection, rows, seed_scope_collision};

#[test]
fn the_fingerprint_counts_stored_pending_revisions_only() {
    let conn = migrated_connection();
    let fingerprint = || rows(&conn, sql::PENDING_FINGERPRINT);
    assert_eq!(fingerprint(), ["Integer(0) | Null | Null"]);

    // One stored pending revision, beside a verified one; then a
    // reservation, which is not yet the verifier's.
    seed_scope_collision(&conn);
    conn.execute_batch(
        "INSERT INTO versions (scope, name, version) VALUES ('alpha', 'pkg', '2.0.0');
         INSERT INTO revisions (scope, name, version, revision, checksum, metadata_json,
                                published_at, archive_size, published_by, verification,
                                upload_id)
           VALUES ('alpha', 'pkg', '2.0.0', 'cc', 'cc', '{}', '2026-07-15T00:01:00.000Z',
                   1, 2, 'pending', 'seed-cc');",
    )
    .expect("reservation");
    let stored = r#"Text("2026-07-15T00:00:00.000Z")"#;
    assert_eq!(fingerprint(), [format!("Integer(1) | {stored} | {stored}")]);
}

fn swap(conn: &Connection, value: &str, expected: Option<&str>) -> usize {
    let expected = expected.map_or(Value::Null, |text| Value::Text(text.to_owned()));
    conn.execute(sql::SWAP_META, rusqlite::params!["k", value, expected])
        .expect("SWAP_META")
}

#[test]
fn of_two_passes_that_read_the_same_value_one_changes_it() {
    let conn = migrated_connection();
    // Both read no row.
    assert_eq!(swap(&conn, "first", None), 1);
    assert_eq!(swap(&conn, "second", None), 0);
    // Both read "first".
    assert_eq!(swap(&conn, "third", Some("first")), 1);
    assert_eq!(swap(&conn, "fourth", Some("first")), 0);
    assert_eq!(
        rows(&conn, "SELECT value FROM meta WHERE key = 'k'"),
        [r#"Text("third")"#]
    );
}
