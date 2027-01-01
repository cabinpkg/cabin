//! Shared fixtures: the migrated in-memory database and the helpers
//! more than one statement module exercises.

use std::sync::atomic::{AtomicU64, Ordering};

use cabin_api_worker::{publication, quota, sql, upload};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension as _, Params, Row, StatementStatus};

#[path = "../../src/test_db.rs"]
mod test_db;

pub use test_db::{connection, migrated_connection, migration_files};

/// One class's limits as the publish glue binds them into the admission
/// gates: D1 binds every number as a REAL.
#[derive(Clone, Copy)]
pub struct Limits {
    pub bytes: f64,
    pub versions_daily: f64,
    pub packages_daily: f64,
    pub packages_total: f64,
    pub upload_bytes_daily: f64,
    pub uploads_daily: f64,
    pub shared_bytes_daily: f64,
    pub shared_uploads_daily: f64,
    pub pending: f64,
    /// Not a class's: one for every package.
    pub package_metadata: f64,
}

impl Limits {
    #[allow(clippy::cast_precision_loss)]
    pub fn of(class: &str) -> Self {
        let quotas = quota::quotas_for_class(class);
        Self {
            bytes: quotas.max_total_bytes_per_user as f64,
            versions_daily: quotas.max_versions_per_package_per_day as f64,
            packages_daily: quotas.max_new_packages_per_day as f64,
            packages_total: quotas.max_packages_total as f64,
            upload_bytes_daily: quotas.max_upload_bytes_per_day as f64,
            uploads_daily: quotas.max_uploads_per_day as f64,
            shared_bytes_daily: quotas.shared_upload_bytes_per_day as f64,
            shared_uploads_daily: quotas.shared_uploads_per_day as f64,
            pending: quotas.max_pending_uploads as f64,
            package_metadata: quota::MAX_PACKAGE_METADATA_BYTES as f64,
        }
    }
}

/// One upload operation as the publish glue binds it into an admission
/// batch. `revision` doubles as the checksum, as it does in the seeds.
#[derive(Clone, Copy)]
pub struct Op<'a> {
    pub user: f64,
    /// The token's quota class: the shared allowance it is charged to.
    pub class: &'a str,
    pub scope: &'a str,
    pub name: &'a str,
    pub version: &'a str,
    pub revision: &'a str,
    pub metadata: &'a str,
    pub size: f64,
    pub opt_in: bool,
    /// The `skip-existing` mode, `ADMIT_NEW_UPLOAD`'s `?21`.
    pub skip_existing: bool,
    /// The request's clock sample.
    pub stamp: &'a str,
    pub upload_id: &'a str,
}

/// An upload id no other call returned.
pub fn fresh_upload_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("{:032x}", NEXT.fetch_add(1, Ordering::Relaxed))
}

pub fn text(value: &str) -> Value {
    Value::Text(value.to_owned())
}

/// A user id as D1 binds it: every number as a REAL.
pub fn id(user: i64) -> Value {
    Value::Real(f64::from(i32::try_from(user).expect("a small id")))
}

/// The time `minutes` after the first pass, as the cron's clock writes it.
pub fn at(minutes: u32) -> String {
    format!(
        "2026-07-{:02}T{:02}:{:02}:00.000Z",
        16 + minutes / 1440,
        minutes % 1440 / 60,
        minutes % 60
    )
}

/// Runs one batch's statements, in order, as one transaction; each
/// statement's changed rows and VM steps.
pub fn batch(conn: &Connection, statements: Vec<(&str, Vec<Value>)>) -> Vec<(usize, i32)> {
    let tx = conn.unchecked_transaction().expect("begin");
    let results = statements
        .into_iter()
        .map(|(statement, values)| {
            let mut prepared = tx.prepare(statement).expect("prepare");
            let changed = prepared
                .execute(rusqlite::params_from_iter(values))
                .expect(statement);
            (changed, prepared.get_status(StatementStatus::VmStep))
        })
        .collect();
    tx.commit().expect("commit");
    results
}

/// [`batch`], with each statement's changed rows alone.
pub fn changed(conn: &Connection, statements: Vec<(&str, Vec<Value>)>) -> Vec<usize> {
    batch(conn, statements)
        .into_iter()
        .map(|(changed, _)| changed)
        .collect()
}

/// The token `user` publishes and yanks `scope` with at `stamp`, live
/// for an hour past it. The membership is granted with the token, so a
/// test that then removes either keeps it removed.
pub fn authorize(conn: &Connection, user: f64, scope: &str, stamp: &str) -> String {
    let id = format!("tok-{user}-{scope}-{stamp}");
    let inserted = conn
        .execute(
            "INSERT OR IGNORE INTO tokens \
             (id, user_id, name, token_hash, scopes, created_at, expires_at, kind) \
             VALUES (?1, ?2, 'test', ?1, 'publish,yank', ?3, \
                     strftime('%Y-%m-%dT%H:%M:%fZ', ?3, '+1 hour'), 'session')",
            rusqlite::params![id, user, stamp],
        )
        .expect("seed the token");
    if inserted == 1 {
        conn.execute(
            "INSERT OR IGNORE INTO scopes (name, proof_provider, proof_account_id, claimed_at) \
             VALUES (?1, 'github', '1', ?2)",
            [scope, stamp],
        )
        .expect("seed the scope");
        conn.execute(
            "INSERT OR IGNORE INTO scope_members (scope_name, user_id, role) \
             VALUES (?1, ?2, 'member')",
            rusqlite::params![scope, user],
        )
        .expect("seed the membership");
    }
    id
}

/// The bind list the three admission gates share, as
/// `glue::bearer::package::admit_upload` builds it; `slot_14` is the
/// one position whose meaning differs between them.
fn gate(op: &Op, limits: &Limits, slot_14: Value) -> Vec<Value> {
    vec![
        text(op.stamp),
        op.user.into(),
        op.size.into(),
        text(op.scope),
        text(op.name),
        text(op.version),
        text(op.revision),
        text(op.revision),
        f64::from(u8::from(op.opt_in)).into(),
        text(op.upload_id),
        text(quota::shared_class(op.class)),
        limits.bytes.into(),
        limits.versions_daily.into(),
        slot_14,
        limits.packages_total.into(),
        limits.upload_bytes_daily.into(),
        limits.uploads_daily.into(),
        limits.shared_bytes_daily.into(),
        limits.shared_uploads_daily.into(),
        limits.pending.into(),
    ]
}

fn charge_shared<'a>(op: &Op) -> (&'a str, Vec<Value>) {
    (
        sql::CHARGE_SHARED_DAILY_UPLOAD,
        vec![
            text(op.stamp),
            text(quota::shared_class(op.class)),
            op.size.into(),
        ],
    )
}

fn count_stored_bytes<'a>(op: &Op) -> (&'a str, Vec<Value>) {
    (
        sql::COUNT_USER_STORED_BYTES,
        vec![op.user.into(), op.size.into()],
    )
}

/// The admission batch of a new revision, in the glue's statement
/// order. Its last statement's changed row is the admission.
pub fn admit_new(conn: &Connection, op: &Op, limits: &Limits) -> Vec<(usize, i32)> {
    let mut gate = gate(op, limits, limits.packages_daily.into());
    gate.push(f64::from(u8::from(op.skip_existing)).into());
    gate.push(text(&authorize(conn, op.user, op.scope, op.stamp)));
    gate.push(text(op.metadata));
    gate.push(limits.package_metadata.into());
    batch(
        conn,
        vec![
            (sql::ADMIT_NEW_UPLOAD, gate),
            charge_shared(op),
            (
                sql::COUNT_ADMITTED_UPLOAD,
                vec![
                    op.user.into(),
                    op.size.into(),
                    text(op.scope),
                    text(op.name),
                ],
            ),
            (
                sql::ENSURE_PACKAGE,
                vec![
                    text(op.scope),
                    text(op.name),
                    text(op.stamp),
                    op.user.into(),
                ],
            ),
            (
                sql::ENSURE_VERSION,
                vec![text(op.scope), text(op.name), text(op.version)],
            ),
            (
                sql::INSERT_ADMITTED_REVISION,
                vec![
                    text(op.scope),
                    text(op.name),
                    text(op.version),
                    text(op.revision),
                    text(op.revision),
                    text(op.metadata),
                    text(op.stamp),
                    op.size.into(),
                    op.user.into(),
                    text(op.upload_id),
                    text(quota::shared_class(op.class)),
                ],
            ),
        ],
    )
}

/// The admission batch of a revival. Its first statement's changed row
/// is the admission.
pub fn admit_revival(conn: &Connection, op: &Op, limits: &Limits) -> Vec<(usize, i32)> {
    let mut gate = gate(op, limits, limits.packages_daily.into());
    gate.push(text(op.metadata));
    gate.push(f64::from(u8::from(op.skip_existing)).into());
    gate.push(text(&authorize(conn, op.user, op.scope, op.stamp)));
    gate.push(limits.package_metadata.into());
    batch(
        conn,
        vec![
            (sql::REVIVE_REJECTED_UPLOAD, gate),
            (
                sql::CHARGE_USER_DAILY_UPLOAD,
                vec![text(op.stamp), op.user.into(), op.size.into()],
            ),
            charge_shared(op),
            count_stored_bytes(op),
        ],
    )
}

/// The admission batch of a resumed operation. Its first statement's
/// changed row is the admission.
pub fn admit_resumed(conn: &Connection, op: &Op, limits: &Limits) -> Vec<(usize, i32)> {
    let mut gate = gate(op, limits, text(upload::RETRY_WINDOW));
    gate.push(text(&authorize(conn, op.user, op.scope, op.stamp)));
    batch(
        conn,
        vec![(sql::RESUME_RELEASED_UPLOAD, gate), count_stored_bytes(op)],
    )
}

/// One store confirmation of the generation stamped `published_at`;
/// its changed rows.
pub fn confirm(conn: &Connection, op: &Op, published_at: &str, stored_at: &str) -> usize {
    conn.execute(
        sql::CONFIRM_UPLOAD_STORED,
        rusqlite::params![
            stored_at,
            op.scope,
            op.name,
            op.version,
            op.revision,
            op.upload_id,
            published_at
        ],
    )
    .expect("CONFIRM_UPLOAD_STORED")
}

fn refund<'a>(op: &Op) -> (&'a str, Vec<Value>) {
    (
        sql::REFUND_USER_STORED_BYTES,
        vec![
            text(op.scope),
            text(op.name),
            text(op.version),
            text(op.revision),
        ],
    )
}

/// The verifier's rejection batch against the generation stamped
/// `published_at`; the flip's changed rows.
pub fn reject(conn: &Connection, op: &Op, published_at: &str, now: &str) -> usize {
    batch(
        conn,
        vec![
            (
                sql::MARK_REVISION_REJECTED,
                vec![
                    text("bad"),
                    text(op.scope),
                    text(op.name),
                    text(op.version),
                    text(op.revision),
                    text(published_at),
                    text(op.revision),
                    text(now),
                ],
            ),
            refund(op),
        ],
    )[0]
    .0
}

/// The verifier's verified verdict on the generation of `[scope, name,
/// version, revision]` stamped `published_at`; its changed rows.
pub fn verify(conn: &Connection, revision: [&str; 4], published_at: &str, now: &str) -> usize {
    let [scope, name, version, revision] = revision;
    conn.execute(
        sql::MARK_REVISION_VERIFIED,
        [now, scope, name, version, revision, published_at, revision],
    )
    .expect("MARK_REVISION_VERIFIED")
}

/// The cron's release batch for one expired reservation of the
/// generation stamped `published_at`; the flip's changed rows.
pub fn release(conn: &Connection, op: &Op, published_at: &str, now: &str) -> usize {
    batch(
        conn,
        vec![
            (
                sql::RELEASE_EXPIRED_RESERVATION,
                vec![
                    text(now),
                    text(op.scope),
                    text(op.name),
                    text(op.version),
                    text(op.revision),
                    text(published_at),
                ],
            ),
            refund(op),
        ],
    )[0]
    .0
}

/// The cron's sweep batch (`glue::cron::sweep_uploads`) at `now`.
pub fn sweep(conn: &Connection, now: &str) {
    let timeout = || vec![text(now), text(upload::PENDING_TIMEOUT)];
    batch(
        conn,
        vec![
            (sql::REFUND_TIMED_OUT_UPLOADS, timeout()),
            (sql::TIME_OUT_PENDING_UPLOADS, timeout()),
            (sql::PRUNE_USER_DAILY_UPLOADS, vec![text(now)]),
            (sql::PRUNE_SHARED_DAILY_UPLOADS, vec![text(now)]),
            (
                sql::PRUNE_SETTLED_UPLOAD_IDS,
                vec![text(now), text(upload::UPLOAD_ID_RETENTION)],
            ),
            (
                sql::PRUNE_COMPLETED_PUBLICATION_JOBS,
                vec![text(now), text(publication::JOB_RETENTION)],
            ),
        ],
    );
}

/// What `read` makes of each row that `statement` returns with `params`.
pub fn query<T>(
    conn: &Connection,
    statement: &str,
    params: impl Params,
    read: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> Vec<T> {
    conn.prepare(statement)
        .expect("prepare")
        .query_map(params, read)
        .expect(statement)
        .collect::<Result<_, _>>()
        .expect(statement)
}

/// The rows of `statement`, one string each.
pub fn rows(conn: &Connection, statement: &str) -> Vec<String> {
    query(conn, statement, [], |row| {
        (0..row.as_ref().column_count())
            .map(|column| row.get::<_, Value>(column).map(|cell| format!("{cell:?}")))
            .collect::<Result<Vec<_>, _>>()
            .map(|cells| cells.join(" | "))
    })
}

/// Every row an admission, a verdict, or a sweep can write.
pub fn footprint(conn: &Connection) -> Vec<String> {
    [
        "SELECT * FROM packages",
        "SELECT * FROM versions",
        "SELECT * FROM revisions",
        "SELECT * FROM user_daily_upload_usage",
        "SELECT * FROM shared_daily_upload_usage",
        "SELECT id, package_count, stored_bytes FROM users",
    ]
    .iter()
    .flat_map(|query| rows(conn, query))
    .collect()
}

/// One sign-in's identity upsert, exactly as the OAuth callback runs it:
/// both statements back-to-back on one connection, user creation first
/// (a D1 batch is one transaction on one connection, so the
/// `last_insert_rowid()` coupling behaves identically there).
pub fn sign_in(conn: &Connection, provider: &str, account_id: &str, login: &str, now: &str) {
    conn.execute(
        sql::INSERT_USER_FOR_NEW_IDENTITY,
        rusqlite::params![now, provider, account_id],
    )
    .expect("insert user for new identity");
    conn.execute(
        sql::UPSERT_IDENTITY,
        rusqlite::params![provider, account_id, login],
    )
    .expect("upsert identity");
}

/// The `(user_id, login_snapshot, quota_class)` the session plane
/// resolves for an identity, if any.
pub fn resolve(
    conn: &Connection,
    provider: &str,
    account_id: &str,
) -> Option<(i64, String, String)> {
    conn.query_row(
        sql::USER_BY_IDENTITY,
        rusqlite::params![provider, account_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .expect("resolve identity")
}

pub fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .expect("count rows")
}

/// Records every verified revision's archive as placed, as the
/// placement pass would: a seed's verified rows are served ones unless
/// the test says otherwise.
pub fn archive_verified(conn: &Connection) {
    conn.execute(
        "UPDATE revisions SET archived_at = '2026-07-19T00:00:00.000Z' \
         WHERE verification = 'verified' AND archived_at IS NULL",
        [],
    )
    .expect("archive the verified revisions");
}

/// Seeds one user, two scopes the user is a member of, and the same
/// `(name, version)` under both, each with one stored revision - the
/// collision the scoped statements must keep apart. alpha's is served,
/// beta's pending.
pub fn seed_scope_collision(conn: &Connection) {
    conn.execute_batch(
        "INSERT INTO users (id, created_at) VALUES (2, '2026-07-15T00:00:00.000Z');
         INSERT INTO scopes (name, proof_provider, proof_account_id, claimed_at)
           VALUES ('alpha', 'github', '1', '2026-07-15T00:00:00.000Z'),
                  ('beta', 'github', '2', '2026-07-15T00:00:00.000Z');
         INSERT INTO scope_members (scope_name, user_id, role) VALUES ('alpha', 2, 'owner');
         INSERT INTO packages (scope, name, created_at, created_by)
           VALUES ('alpha', 'pkg', '2026-07-15T00:00:00.000Z', 2),
                  ('beta', 'pkg', '2026-07-15T00:00:00.000Z', 2);
         INSERT INTO versions (scope, name, version) VALUES ('alpha', 'pkg', '1.0.0'),
                  ('beta', 'pkg', '1.0.0');
         INSERT INTO revisions (scope, name, version, revision, checksum, metadata_json, \
                                published_at, archive_size, published_by, verification, \
                                upload_id, stored_at)
           VALUES ('alpha', 'pkg', '1.0.0', 'aa', 'aa', '{}', '2026-07-15T00:00:00.000Z', 10, 2,
                   'verified', 'seed-aa', '2026-07-15T00:00:00.000Z'),
                  ('beta', 'pkg', '1.0.0', 'bb', 'bb', '{}', '2026-07-15T00:00:00.000Z', 20, 2,
                   'pending', 'seed-bb', '2026-07-15T00:00:00.000Z');
         UPDATE users SET package_count = 2, stored_bytes = 30 WHERE id = 2;",
    )
    .expect("seed the cross-scope collision");
    archive_verified(conn);
}

/// Turns [`seed_scope_collision`]'s pending `beta/pkg@1.0.0#bb` (20
/// bytes, upload `seed-bb`) verified, as the verdict does.
pub fn verify_beta(conn: &Connection) {
    let (published_at, now) = ("2026-07-15T00:00:00.000Z", "2026-07-16T00:00:00.000Z");
    let beta = ["beta", "pkg", "1.0.0", "bb"];
    assert_eq!(verify(conn, beta, published_at, now), 1);
}

/// A live browser session of `user`, who must have a GitHub identity.
pub fn sign_in_session(conn: &Connection, user: i64) -> String {
    let id = format!("session-{user}");
    conn.execute(
        "INSERT OR IGNORE INTO browser_sessions (id, provider_account_id, expires_at) \
         SELECT ?1, provider_account_id, 4102444800 FROM identities WHERE user_id = ?2",
        rusqlite::params![id, user],
    )
    .expect("seed the session");
    id
}

/// The binds of `user`'s yank or un-yank of `scope/pkg@1.0.0`.
pub fn yank_binds(yanked: bool, scope: &str, user: i64, now: &str, token: &str) -> Vec<Value> {
    vec![
        f64::from(u8::from(yanked)).into(),
        text(scope),
        text("pkg"),
        text("1.0.0"),
        text(now),
        f64::from(quota::SCOPE_GRANT_MAILS_PER_DAY).into(),
        id(user),
        f64::from(quota::SCOPE_UNYANK_MAILS_PER_DAY).into(),
        text(token),
    ]
}

/// The statements `glue::publication::document_changed` puts after a
/// change to what `scope/name`'s document says.
pub fn document_changed(scope: &str, name: &str, now: &str) -> [(&'static str, Vec<Value>); 3] {
    [
        (sql::ADVANCE_CATALOG_GENERATION, vec![]),
        (sql::STAMP_PACKAGE_GENERATION, vec![text(scope), text(name)]),
        (
            sql::RECORD_PUBLICATION_JOB,
            vec![text(scope), text(name), text(now)],
        ),
    ]
}

/// The invitation batch of `target` to `scope` with `role`, sent by
/// `by` at `now`; the changed rows of the invitation, its event, and
/// its mails.
pub fn invite(
    conn: &Connection,
    scope: &str,
    target: i64,
    role: &str,
    by: i64,
    now: &str,
) -> Vec<usize> {
    let session = sign_in_session(conn, by);
    changed(
        conn,
        vec![
            (
                sql::INVITE_SCOPE_MEMBER,
                vec![
                    text(scope),
                    id(target),
                    text(role),
                    id(by),
                    text(now),
                    text(quota::INVITATION_LIFETIME),
                    Value::Real(f64::from(quota::SCOPE_GRANT_MAILS_PER_DAY)),
                    text(&session),
                ],
            ),
            (sql::RECORD_INVITATION_EVENT, vec![text(scope), id(target)]),
            (
                sql::NOTIFY_INVITATION,
                vec![text(scope), id(target), text("github")],
            ),
        ],
    )
}

/// One accept request of `user` for `scope`, naming `role` and the
/// sender `inviter`; the changed rows of the membership, its event, the
/// invitation's removal, and the mails.
pub fn accept(
    conn: &Connection,
    scope: &str,
    user: i64,
    role: &str,
    inviter: i64,
    session: &str,
    now: &str,
) -> Vec<usize> {
    changed(
        conn,
        vec![
            (
                sql::ACCEPT_SCOPE_INVITATION,
                vec![
                    text(scope),
                    id(user),
                    text(role),
                    id(inviter),
                    text(now),
                    text(session),
                ],
            ),
            (
                sql::RECORD_ACCEPT_EVENT,
                vec![text(scope), id(user), text(now)],
            ),
            (sql::DELETE_SCOPE_INVITATION, vec![text(scope), id(user)]),
            (
                sql::NOTIFY_MEMBERSHIP,
                vec![
                    text(scope),
                    id(user),
                    id(inviter),
                    text("github"),
                    text(now),
                    text(role),
                ],
            ),
        ],
    )
}

/// The decline batch; the changed rows of the event and the removal.
pub fn decline(conn: &Connection, scope: &str, user: i64, session: &str, now: &str) -> Vec<usize> {
    changed(
        conn,
        vec![
            (
                sql::RECORD_DECLINE_EVENT,
                vec![text(scope), id(user), text(now), text(session)],
            ),
            (sql::DELETE_SCOPE_INVITATION, vec![text(scope), id(user)]),
        ],
    )
}

/// The revocation batch of `user`'s invitation by owner `by`; the
/// changed rows of the event and the removal.
pub fn revoke(
    conn: &Connection,
    scope: &str,
    user: i64,
    by: i64,
    session: &str,
    now: &str,
) -> Vec<usize> {
    changed(
        conn,
        vec![
            (
                sql::RECORD_REVOKE_EVENT,
                vec![text(scope), id(user), id(by), text(now), text(session)],
            ),
            (sql::DELETE_SCOPE_INVITATION, vec![text(scope), id(user)]),
        ],
    )
}

/// The removal batch of member `user` by `by`; the changed rows of the
/// event, the removal, the mails, and the invitations the removal ends
/// with their events.
pub fn remove(
    conn: &Connection,
    scope: &str,
    user: i64,
    by: i64,
    session: &str,
    now: &str,
) -> Vec<usize> {
    let removal = || vec![text(scope), id(user), id(by), text(session), text(now)];
    changed(
        conn,
        vec![
            (sql::RECORD_REMOVE_EVENT, removal()),
            (sql::REMOVE_SCOPE_MEMBER, removal()),
            (
                sql::NOTIFY_MEMBERSHIP,
                vec![
                    text(scope),
                    id(user),
                    id(by),
                    text("github"),
                    text(now),
                    Value::Null,
                ],
            ),
            (
                sql::RECORD_LAPSED_INVITATION_EVENTS,
                vec![text(scope), id(user), id(by), text(now)],
            ),
            (sql::DELETE_LAPSED_INVITATIONS, vec![text(scope), id(user)]),
        ],
    )
}

/// What a rejection leaves of an upload: its checksum and size, its
/// publisher, and its times.
pub fn upload_records(conn: &Connection) -> Vec<String> {
    rows(
        conn,
        "SELECT scope, name, version, revision, checksum, archive_size, published_by, \
         published_at, stored_at FROM revisions ORDER BY revision",
    )
}
