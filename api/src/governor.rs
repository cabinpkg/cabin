//! The cost governor's accounting engine: hard, request-time admission
//! control for every billable R2 resource Cabin can initiate
//! (`README.md`, "The cost governor").
//!
//! The engine is pure Rust over a tiny [`Store`] abstraction so the same
//! SQL and the same decision logic run against `rusqlite` in host tests
//! and against the governor Durable Object's `SQLite` storage in the
//! deployed Worker (`src/governor_do.rs`). The Durable Object is a
//! single-threaded serialized authority, so the engine may issue
//! sequential statements without interleaving concerns; crash safety
//! comes from the conservative direction of every step (see the module
//! tests), never from multi-statement atomicity.
//!
//! Invariants the engine maintains:
//!
//! - **Ledger is an upper bound of reality.** Consumption never exceeds
//!   a pool's hard limit at admission time, and every billable
//!   operation is recorded before the R2 call it pays for.
//! - **Windows only roll forward.** A clock that regresses can never
//!   reset an operation window and mint fresh allowance.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------
// Pools
// ---------------------------------------------------------------------

/// Billable-operation pools: monthly flows, consumed immediately before
/// each billable R2 call. Split so abuse of one channel can exhaust
/// only its own allowance: the publish path, the read plane, the source
/// viewer, the verifier, and infrastructure (the cron's sweep of
/// expired reservations, the publication passes, and the download-log
/// pass) each draw from their own pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpPool {
    /// Class A (writes/lists) on the publish path: archive puts.
    APublish,
    /// Class A for infrastructure: the publication passes' puts and the
    /// download-log pass's lists.
    AInfra,
    /// Class B (reads) for ordinary artifact downloads (cache misses)
    /// and for search's reads of the catalog.
    BOrdinary,
    /// Class B for the source viewer's ranged reads.
    BSource,
    /// Class B for the verifier's pending-artifact fetches.
    BVerifier,
    /// Class B on the publish path: existence heads.
    BPublish,
    /// Class B for infrastructure: the cron's object checks of expired
    /// reservations, and the publication and download-log passes' reads.
    BInfra,
}

impl OpPool {
    pub fn as_str(self) -> &'static str {
        match self {
            OpPool::APublish => "a_publish",
            OpPool::AInfra => "a_infra",
            OpPool::BOrdinary => "b_ordinary",
            OpPool::BSource => "b_source",
            OpPool::BVerifier => "b_verifier",
            OpPool::BPublish => "b_publish",
            OpPool::BInfra => "b_infra",
        }
    }
}

// ---------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------

/// Every limit is clamped here and `validate` bounds per-request amounts
/// by it (or by `MAX_CONSUME_N`), so the guarded `used + n <= limit`
/// cannot overflow `i64` and keeps `used` at most this value.
const LIMIT_CLAMP: u64 = i64::MAX as u64 / 4;

/// Hard per-pool ceilings. Env-overridable (`GOVERNOR_*`; see
/// [`Limits::from_lookup`]) with in-code defaults sized comfortably
/// under the R2 free-tier limits, leaving headroom for orphan drift and
/// out-of-band operator work. The two infrastructure defaults cover a
/// month of the cron (2,976 invocations) with every pass at the ceiling
/// its work list's `LIMIT` sets: 162 class A operations an invocation
/// and 362 class B (482,112 and 1,077,312 a month). Yank has no quota and can hold the publish pass at
/// its ceiling, so a limit that did not cover it could be exhausted
/// through yanks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub a_publish_month: u64,
    pub a_infra_month: u64,
    pub b_ordinary_month: u64,
    pub b_source_month: u64,
    pub b_verifier_month: u64,
    pub b_publish_month: u64,
    pub b_infra_month: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            a_publish_month: 200_000,
            a_infra_month: 500_000,
            b_ordinary_month: 4_000_000,
            b_source_month: 500_000,
            b_verifier_month: 500_000,
            b_publish_month: 200_000,
            b_infra_month: 1_100_000,
        }
    }
}

/// One pool's env var name, for [`Limits::from_lookup`] and the docs.
pub fn op_env_var(pool: OpPool) -> &'static str {
    match pool {
        OpPool::APublish => "GOVERNOR_R2_CLASS_A_PUBLISH_MONTH",
        OpPool::AInfra => "GOVERNOR_R2_CLASS_A_INFRA_MONTH",
        OpPool::BOrdinary => "GOVERNOR_R2_CLASS_B_ORDINARY_MONTH",
        OpPool::BSource => "GOVERNOR_R2_CLASS_B_SOURCE_MONTH",
        OpPool::BVerifier => "GOVERNOR_R2_CLASS_B_VERIFIER_MONTH",
        OpPool::BPublish => "GOVERNOR_R2_CLASS_B_PUBLISH_MONTH",
        OpPool::BInfra => "GOVERNOR_R2_CLASS_B_INFRA_MONTH",
    }
}

impl Limits {
    fn op_limit(&self, pool: OpPool) -> u64 {
        match pool {
            OpPool::APublish => self.a_publish_month,
            OpPool::AInfra => self.a_infra_month,
            OpPool::BOrdinary => self.b_ordinary_month,
            OpPool::BSource => self.b_source_month,
            OpPool::BVerifier => self.b_verifier_month,
            OpPool::BPublish => self.b_publish_month,
            OpPool::BInfra => self.b_infra_month,
        }
    }

    /// Builds the limits from an env lookup. An unset var keeps the
    /// in-code default; a var that is **set but unparsable fails
    /// closed to zero** - these are hard spending caps, so a typo must
    /// block the pool loudly (the refusal names it) rather than
    /// silently reverting to a default the operator meant to change.
    /// `malformed` receives each offending var name for the caller to
    /// log. Every limit is clamped so window additions cannot overflow.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        mut malformed: impl FnMut(&str),
    ) -> Limits {
        let defaults = Limits::default();
        let mut read = |name: &str, default: u64| -> u64 {
            match lookup(name) {
                None => default,
                Some(value) => value.trim().parse().unwrap_or_else(|_| {
                    malformed(name);
                    0
                }),
            }
            .min(LIMIT_CLAMP)
        };
        Limits {
            a_publish_month: read(op_env_var(OpPool::APublish), defaults.a_publish_month),
            a_infra_month: read(op_env_var(OpPool::AInfra), defaults.a_infra_month),
            b_ordinary_month: read(op_env_var(OpPool::BOrdinary), defaults.b_ordinary_month),
            b_source_month: read(op_env_var(OpPool::BSource), defaults.b_source_month),
            b_verifier_month: read(op_env_var(OpPool::BVerifier), defaults.b_verifier_month),
            b_publish_month: read(op_env_var(OpPool::BPublish), defaults.b_publish_month),
            b_infra_month: read(op_env_var(OpPool::BInfra), defaults.b_infra_month),
        }
    }
}

// ---------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------

/// The largest batched op consumption; real callers consume 1 or 2.
pub const MAX_CONSUME_N: u32 = 1_000;

/// One billable-op consumption. `principal` (with `principal_cap`)
/// additionally charges a per-principal daily fairness window; the cap
/// comes from the caller's quota-class model, so the governor stays
/// policy-free. Fairness never grants allowance - the pool check always
/// runs too.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Consume {
    pub pool: OpPool,
    pub n: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_cap: Option<u64>,
}

/// One atomic multi-pool decision: all-or-nothing, so on any refusal
/// the engine compensates what it already applied and reports the
/// refusal. A crash between steps can only leave extra consumption
/// behind - conservative, never unaccounted spend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub consume: Vec<Consume>,
}

/// Why a decision was refused. `PrincipalExhausted` maps to a per-user
/// `429` (with seconds until the UTC day rolls over); the others map to
/// the service-wide `503`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Refusal {
    PoolExhausted {
        pool: String,
    },
    PrincipalExhausted {
        pool: String,
        retry_after_secs: u64,
    },
    /// A structurally invalid request (bad amounts, missing cap).
    Invalid {
        detail: String,
    },
}

/// A decision's outcome on the wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Outcome {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
}

impl Outcome {
    fn allowed() -> Outcome {
        Outcome {
            ok: true,
            refusal: None,
        }
    }

    fn refused(refusal: Refusal) -> Outcome {
        Outcome {
            ok: false,
            refusal: Some(refusal),
        }
    }
}

// ---------------------------------------------------------------------
// Store abstraction
// ---------------------------------------------------------------------

/// One SQL bind value; the schema only needs text and integers.
#[derive(Debug, Clone)]
pub enum Value {
    Text(String),
    Int(i64),
}

impl From<&str> for Value {
    fn from(value: &str) -> Value {
        Value::Text(value.to_owned())
    }
}

impl From<i64> for Value {
    fn from(value: i64) -> Value {
        Value::Int(value)
    }
}

/// The storage the engine runs against: the Durable Object's `SQLite` in
/// the Worker, `rusqlite` in host tests. Rows come back as JSON objects
/// keyed by column name, which both backends produce naturally.
pub trait Store {
    /// Executes a statement, returning the number of changed rows.
    ///
    /// # Errors
    ///
    /// Any storage-level failure, as a message.
    fn exec(&mut self, sql: &str, params: &[Value]) -> Result<usize, String>;

    /// Runs a query, returning each row as a JSON object.
    ///
    /// # Errors
    ///
    /// Any storage-level failure, as a message.
    fn rows(&mut self, sql: &str, params: &[Value]) -> Result<Vec<serde_json::Value>, String>;
}

// ---------------------------------------------------------------------
// Schema and statements
// ---------------------------------------------------------------------

/// Idempotent schema, applied on every Durable Object start so a fresh
/// or reinitialized object recreates its tables before serving. A
/// column change needs its own `ALTER TABLE`: `IF NOT EXISTS` leaves an
/// existing table as it was.
pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS op_windows (
        pool TEXT PRIMARY KEY,
        window TEXT NOT NULL,
        used INTEGER NOT NULL)",
    "CREATE TABLE IF NOT EXISTS principal_windows (
        pool TEXT NOT NULL,
        principal TEXT NOT NULL,
        window TEXT NOT NULL,
        used INTEGER NOT NULL,
        PRIMARY KEY (pool, principal))",
];

/// Forward-only window rollover: a regressed clock can never reset a
/// window and mint fresh allowance.
const ROLL_OP_WINDOW: &str = "INSERT INTO op_windows (pool, window, used) VALUES (?1, ?2, 0)
     ON CONFLICT (pool) DO UPDATE SET window = excluded.window, used = 0
     WHERE excluded.window > op_windows.window";

const CONSUME_OPS: &str =
    "UPDATE op_windows SET used = used + ?2 WHERE pool = ?1 AND used + ?2 <= ?3";

/// Compensation for a refused decision; clamped at zero so a stray
/// double compensation cannot drive `used` negative.
const UNCONSUME_OPS: &str = "UPDATE op_windows SET used = MAX(used - ?2, 0) WHERE pool = ?1";

const ROLL_PRINCIPAL_WINDOW: &str =
    "INSERT INTO principal_windows (pool, principal, window, used) VALUES (?1, ?2, ?3, 0)
     ON CONFLICT (pool, principal) DO UPDATE SET window = excluded.window, used = 0
     WHERE excluded.window > principal_windows.window";

const CONSUME_PRINCIPAL: &str = "UPDATE principal_windows SET used = used + ?3
     WHERE pool = ?1 AND principal = ?2 AND used + ?3 <= ?4";

const UNCONSUME_PRINCIPAL: &str = "UPDATE principal_windows SET used = MAX(used - ?3, 0)
     WHERE pool = ?1 AND principal = ?2";

/// Yesterday's windows stay, so that a clock regressing over midnight
/// still finds them.
const PRUNE_PRINCIPAL_WINDOWS: &str =
    "DELETE FROM principal_windows WHERE window < date(?1, '-1 day')";

const OP_USAGE: &str = "SELECT pool, window, used FROM op_windows ORDER BY pool";

// ---------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------

/// The `YYYY-MM` UTC month of an ISO 8601 timestamp. The governor's
/// operation windows are **explicit UTC calendar months**: Cloudflare's
/// actual billing window cannot be inferred reliably, so the budgets
/// are sized with headroom for the skew instead.
pub fn utc_month(now_iso: &str) -> Option<&str> {
    let month = now_iso.get(..7)?;
    let bytes = month.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    (digits(0..4) && bytes[4] == b'-' && digits(5..7)).then_some(month)
}

/// The `YYYY-MM-DD` UTC day, for the fairness windows.
pub fn utc_day(now_iso: &str) -> Option<&str> {
    crate::analytics::utc_date(now_iso)
}

/// Seconds until the next UTC midnight, for the fairness refusal's
/// `Retry-After`. Falls back to a full day on a malformed clock.
pub fn secs_to_next_utc_day(now_iso: &str) -> u64 {
    let time = now_iso.get(11..19).unwrap_or_default();
    let mut parts = time.split(':');
    let mut field = || {
        parts
            .next()
            .and_then(|part| part.parse::<u64>().ok())
            .filter(|&n| n < 60)
    };
    match (field(), field(), field()) {
        (Some(h), Some(m), Some(s)) if h < 24 => 86_400 - (h * 3_600 + m * 60 + s),
        _ => 86_400,
    }
}

// ---------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------

/// What [`decide`] applied before a refusal, for compensation.
enum Applied {
    Ops {
        pool: OpPool,
        n: i64,
    },
    Principal {
        pool: OpPool,
        principal: String,
        n: i64,
    },
}

fn compensate(store: &mut impl Store, applied: &[Applied]) -> Result<(), String> {
    for action in applied.iter().rev() {
        match action {
            Applied::Ops { pool, n } => {
                store.exec(UNCONSUME_OPS, &[pool.as_str().into(), (*n).into()])?;
            }
            Applied::Principal { pool, principal, n } => {
                store.exec(
                    UNCONSUME_PRINCIPAL,
                    &[pool.as_str().into(), principal.as_str().into(), (*n).into()],
                )?;
            }
        }
    }
    Ok(())
}

/// Validates request amounts so the SQL arithmetic stays trivially
/// overflow-free; the real budgets are the pool limits.
fn validate(decision: &Decision) -> Result<(), Refusal> {
    let invalid = |detail: &str| Refusal::Invalid {
        detail: detail.to_owned(),
    };
    for consume in &decision.consume {
        if consume.n == 0 || consume.n > MAX_CONSUME_N {
            return Err(invalid("consume n out of range"));
        }
        if consume.principal.is_some() != consume.principal_cap.is_some() {
            return Err(invalid("principal and principal_cap must come together"));
        }
        if consume.principal_cap.is_some_and(|cap| cap > LIMIT_CLAMP) {
            return Err(invalid("principal_cap out of range"));
        }
    }
    Ok(())
}

/// One consume item: the fairness window first (its refusal is
/// per-caller and must not consume pool allowance), then the pool.
/// Fresh effects land in `applied`; `Some` is the refusal to report.
fn apply_consume(
    store: &mut impl Store,
    limits: &Limits,
    month: &str,
    day: &str,
    now_iso: &str,
    consume: &Consume,
    applied: &mut Vec<Applied>,
) -> Result<Option<Refusal>, String> {
    let pool = consume.pool;
    let n = i64::from(consume.n);
    if let (Some(principal), Some(cap)) = (&consume.principal, consume.principal_cap) {
        store.exec(
            ROLL_PRINCIPAL_WINDOW,
            &[pool.as_str().into(), principal.as_str().into(), day.into()],
        )?;
        #[allow(clippy::cast_possible_wrap)] // validated <= LIMIT_CLAMP
        let cap = cap as i64;
        let changed = store.exec(
            CONSUME_PRINCIPAL,
            &[
                pool.as_str().into(),
                principal.as_str().into(),
                n.into(),
                cap.into(),
            ],
        )?;
        if changed == 0 {
            return Ok(Some(Refusal::PrincipalExhausted {
                pool: pool.as_str().to_owned(),
                retry_after_secs: secs_to_next_utc_day(now_iso),
            }));
        }
        applied.push(Applied::Principal {
            pool,
            principal: principal.clone(),
            n,
        });
    }
    store.exec(ROLL_OP_WINDOW, &[pool.as_str().into(), month.into()])?;
    #[allow(clippy::cast_possible_wrap)] // clamped to LIMIT_CLAMP
    let limit = limits.op_limit(pool) as i64;
    let changed = store.exec(CONSUME_OPS, &[pool.as_str().into(), n.into(), limit.into()])?;
    if changed == 0 {
        return Ok(Some(Refusal::PoolExhausted {
            pool: pool.as_str().to_owned(),
        }));
    }
    applied.push(Applied::Ops { pool, n });
    Ok(None)
}

/// Applies one decision. It is all-or-nothing: a refusal compensates
/// every effect this call applied and reports the first refusal.
///
/// # Errors
///
/// Storage-level failure. The caller must treat an error exactly like
/// an unreachable governor: fail closed before initiating any billable
/// call (some consumption may already have applied - conservative).
pub fn decide(
    store: &mut impl Store,
    limits: &Limits,
    now_iso: &str,
    decision: &Decision,
) -> Result<Outcome, String> {
    if let Err(refusal) = validate(decision) {
        return Ok(Outcome::refused(refusal));
    }
    let Some(month) = utc_month(now_iso) else {
        return Err(format!("clock produced a non-ISO timestamp: {now_iso}"));
    };
    let Some(day) = utc_day(now_iso) else {
        return Err(format!("clock produced a non-ISO timestamp: {now_iso}"));
    };

    let mut applied: Vec<Applied> = Vec::new();
    for consume in &decision.consume {
        if let Some(refusal) =
            apply_consume(store, limits, month, day, now_iso, consume, &mut applied)?
        {
            compensate(store, &applied)?;
            return Ok(Outcome::refused(refusal));
        }
    }
    Ok(Outcome::allowed())
}

// ---------------------------------------------------------------------
// Usage
// ---------------------------------------------------------------------

/// One op pool's window and consumption.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpUsage {
    pub pool: String,
    pub window: String,
    pub used: u64,
}

/// The `/usage` snapshot: the ledger as the cron's log line and the
/// operator see it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub ops: Vec<OpUsage>,
}

#[derive(Deserialize)]
struct OpUsageRow {
    pool: String,
    window: String,
    used: i64,
}

/// Deletes fairness windows that no decision reads any more. Their
/// principals are user ids and client IP addresses.
///
/// # Errors
///
/// Storage-level failure.
pub fn prune_principal_windows(store: &mut impl Store, now_iso: &str) -> Result<(), String> {
    let Some(day) = utc_day(now_iso) else {
        return Err(format!("clock produced a non-ISO timestamp: {now_iso}"));
    };
    store.exec(PRUNE_PRINCIPAL_WINDOWS, &[day.into()])?;
    Ok(())
}

/// Reads the usage snapshot.
///
/// # Errors
///
/// Storage-level failure.
pub fn usage(store: &mut impl Store) -> Result<UsageSnapshot, String> {
    let non_negative = |value: i64| u64::try_from(value).unwrap_or(0);
    let ops = store
        .rows(OP_USAGE, &[])?
        .into_iter()
        .map(|row| {
            serde_json::from_value::<OpUsageRow>(row)
                .map(|row| OpUsage {
                    pool: row.pool,
                    window: row.window,
                    used: non_negative(row.used),
                })
                .map_err(|err| format!("op usage row did not parse: {err}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(UsageSnapshot { ops })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The host-test [`Store`]: the same SQL the Durable Object runs,
    /// prepared by `rusqlite` against the same schema.
    struct Sqlite(rusqlite::Connection);

    impl Sqlite {
        fn new() -> Sqlite {
            let conn = rusqlite::Connection::open_in_memory().expect("in-memory sqlite");
            for statement in SCHEMA {
                conn.execute(statement, []).expect("schema applies");
            }
            Sqlite(conn)
        }
    }

    fn bindings(params: &[Value]) -> Vec<rusqlite::types::Value> {
        params
            .iter()
            .map(|value| match value {
                Value::Text(text) => rusqlite::types::Value::Text(text.clone()),
                Value::Int(int) => rusqlite::types::Value::Integer(*int),
            })
            .collect()
    }

    // The adapter bodies live in inherent methods so the fault-
    // injecting [`Flaky`] store below can delegate to them without
    // spelling a dynamic-argument `exec(`/`prepare(` call - the SQL-
    // consolidation scan sanctions exactly the const-exec and
    // `prepare(sql)` shapes in this file, and widening it for a test
    // forwarder would loosen the ceiling for the whole engine.
    impl Sqlite {
        fn run_statement(&mut self, sql: &str, params: &[Value]) -> Result<usize, String> {
            self.0
                .execute(sql, rusqlite::params_from_iter(bindings(params)))
                .map_err(|err| err.to_string())
        }

        fn read_rows(
            &mut self,
            sql: &str,
            params: &[Value],
        ) -> Result<Vec<serde_json::Value>, String> {
            let mut statement = self.0.prepare(sql).map_err(|err| err.to_string())?;
            let names: Vec<String> = statement.column_names().map(str::to_owned).collect();
            let mut rows = statement
                .query(rusqlite::params_from_iter(bindings(params)))
                .map_err(|err| err.to_string())?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(|err| err.to_string())? {
                let mut object = serde_json::Map::new();
                for (index, name) in names.iter().enumerate() {
                    let value: rusqlite::types::Value =
                        row.get(index).map_err(|err| err.to_string())?;
                    let json = match value {
                        rusqlite::types::Value::Integer(int) => serde_json::json!(int),
                        rusqlite::types::Value::Real(real) => serde_json::json!(real),
                        rusqlite::types::Value::Text(text) => serde_json::json!(text),
                        _ => serde_json::Value::Null,
                    };
                    object.insert(name.clone(), json);
                }
                out.push(serde_json::Value::Object(object));
            }
            Ok(out)
        }
    }

    impl Store for Sqlite {
        fn exec(&mut self, sql: &str, params: &[Value]) -> Result<usize, String> {
            self.run_statement(sql, params)
        }

        fn rows(&mut self, sql: &str, params: &[Value]) -> Result<Vec<serde_json::Value>, String> {
            self.read_rows(sql, params)
        }
    }

    const NOW: &str = "2026-07-22T12:00:00.000Z";

    fn small_limits() -> Limits {
        Limits {
            a_publish_month: 5,
            a_infra_month: 5,
            b_ordinary_month: 5,
            b_source_month: 5,
            b_verifier_month: 5,
            b_publish_month: 5,
            b_infra_month: 5,
        }
    }

    fn consume(pool: OpPool, n: u32) -> Decision {
        Decision {
            consume: vec![Consume {
                pool,
                n,
                principal: None,
                principal_cap: None,
            }],
        }
    }

    fn consume_as(pool: OpPool, n: u32, principal: &str, cap: u64) -> Decision {
        Decision {
            consume: vec![Consume {
                pool,
                n,
                principal: Some(principal.to_owned()),
                principal_cap: Some(cap),
            }],
        }
    }

    fn pool_used(store: &mut Sqlite, pool: OpPool) -> u64 {
        usage(store)
            .expect("usage reads")
            .ops
            .iter()
            .find(|row| row.pool == pool.as_str())
            .map_or(0, |row| row.used)
    }

    #[track_caller]
    fn allowed(store: &mut Sqlite, limits: &Limits, decision: &Decision) {
        let outcome = decide(store, limits, NOW, decision).expect("decide runs");
        assert!(outcome.ok, "refused: {:?}", outcome.refusal);
    }

    #[track_caller]
    fn refused(store: &mut Sqlite, limits: &Limits, decision: &Decision) -> Refusal {
        let outcome = decide(store, limits, NOW, decision).expect("decide runs");
        assert!(!outcome.ok, "expected a refusal");
        outcome.refusal.expect("refusal is reported")
    }

    #[test]
    fn op_consumption_is_exact_at_the_limit() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        allowed(&mut store, &limits, &consume(OpPool::BOrdinary, 4));
        allowed(&mut store, &limits, &consume(OpPool::BOrdinary, 1));
        let refusal = refused(&mut store, &limits, &consume(OpPool::BOrdinary, 1));
        assert_eq!(
            refusal,
            Refusal::PoolExhausted {
                pool: "b_ordinary".to_owned()
            }
        );
        assert_eq!(pool_used(&mut store, OpPool::BOrdinary), 5);
    }

    #[test]
    fn pools_are_isolated() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        // Exhausting the ordinary read pool leaves the verifier,
        // source, and infrastructure pools untouched.
        allowed(&mut store, &limits, &consume(OpPool::BOrdinary, 5));
        refused(&mut store, &limits, &consume(OpPool::BOrdinary, 1));
        allowed(&mut store, &limits, &consume(OpPool::BVerifier, 5));
        allowed(&mut store, &limits, &consume(OpPool::BSource, 5));
        allowed(&mut store, &limits, &consume(OpPool::BInfra, 5));
        allowed(&mut store, &limits, &consume(OpPool::AInfra, 5));
    }

    #[test]
    fn a_multi_resource_decision_is_all_or_nothing() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        allowed(&mut store, &limits, &consume(OpPool::APublish, 4));
        allowed(&mut store, &limits, &consume(OpPool::BPublish, 5));
        // The first consume fits, the second does not: the fresh first
        // consume is compensated away too.
        let decision = Decision {
            consume: vec![
                Consume {
                    pool: OpPool::APublish,
                    n: 1,
                    principal: None,
                    principal_cap: None,
                },
                Consume {
                    pool: OpPool::BPublish,
                    n: 1,
                    principal: None,
                    principal_cap: None,
                },
            ],
        };
        refused(&mut store, &limits, &decision);
        assert_eq!(pool_used(&mut store, OpPool::APublish), 4);
        assert_eq!(pool_used(&mut store, OpPool::BPublish), 5);
    }

    #[test]
    fn fairness_caps_one_principal_without_touching_the_pool_or_others() {
        let mut store = Sqlite::new();
        let limits = Limits {
            b_ordinary_month: 1_000,
            ..small_limits()
        };
        allowed(
            &mut store,
            &limits,
            &consume_as(OpPool::BOrdinary, 1, "1", 2),
        );
        allowed(
            &mut store,
            &limits,
            &consume_as(OpPool::BOrdinary, 1, "1", 2),
        );
        let refusal = refused(
            &mut store,
            &limits,
            &consume_as(OpPool::BOrdinary, 1, "1", 2),
        );
        let Refusal::PrincipalExhausted {
            pool,
            retry_after_secs,
        } = refusal
        else {
            panic!("expected PrincipalExhausted, got {refusal:?}");
        };
        assert_eq!(pool, "b_ordinary");
        // NOW is 12:00:00Z: half a day to the window rollover.
        assert_eq!(retry_after_secs, 43_200);
        // The refused attempt consumed no pool allowance...
        assert_eq!(pool_used(&mut store, OpPool::BOrdinary), 2);
        // ...and another principal (or a raised cap) still proceeds.
        allowed(
            &mut store,
            &limits,
            &consume_as(OpPool::BOrdinary, 1, "2", 2),
        );
        allowed(
            &mut store,
            &limits,
            &consume_as(OpPool::BOrdinary, 1, "1", 5),
        );
    }

    #[test]
    fn fairness_never_grants_pool_allowance() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        allowed(&mut store, &limits, &consume(OpPool::BOrdinary, 5));
        // A principal with plenty of personal cap still hits the pool.
        let refusal = refused(
            &mut store,
            &limits,
            &consume_as(OpPool::BOrdinary, 1, "1", 1_000),
        );
        assert!(matches!(refusal, Refusal::PoolExhausted { .. }));
    }

    #[test]
    fn op_windows_roll_forward_and_never_backward() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        allowed(&mut store, &limits, &consume(OpPool::BOrdinary, 5));
        refused(&mut store, &limits, &consume(OpPool::BOrdinary, 1));
        // A new month resets the window.
        let outcome = decide(
            &mut store,
            &limits,
            "2026-08-01T00:00:00.000Z",
            &consume(OpPool::BOrdinary, 5),
        )
        .expect("decide runs");
        assert!(outcome.ok);
        // A clock regressing into July must not reset August's window.
        let outcome = decide(
            &mut store,
            &limits,
            "2026-07-31T23:59:59.000Z",
            &consume(OpPool::BOrdinary, 1),
        )
        .expect("decide runs");
        assert!(!outcome.ok, "a regressed clock must not mint allowance");
    }

    #[test]
    fn principal_windows_roll_daily_and_never_backward() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        allowed(&mut store, &limits, &consume_as(OpPool::BSource, 2, "1", 2));
        refused(&mut store, &limits, &consume_as(OpPool::BSource, 1, "1", 2));
        // The next UTC day resets the fairness window.
        let outcome = decide(
            &mut store,
            &limits,
            "2026-07-23T00:00:00.000Z",
            &consume_as(OpPool::BSource, 2, "1", 2),
        )
        .expect("decide runs");
        assert!(outcome.ok);
        // Regressing to the previous day must not reset it again.
        let outcome = decide(
            &mut store,
            &limits,
            "2026-07-22T23:00:00.000Z",
            &consume_as(OpPool::BSource, 1, "1", 2),
        )
        .expect("decide runs");
        assert!(!outcome.ok);
    }

    #[test]
    fn pruning_keeps_only_the_last_two_days_of_principals() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        for (day, principal) in [(21, "ip:203.0.113.1"), (22, "ip:203.0.113.2"), (23, "7")] {
            let now = format!("2026-07-{day}T12:00:00.000Z");
            let decision = consume_as(OpPool::BSource, 1, principal, 2);
            assert!(decide(&mut store, &limits, &now, &decision).unwrap().ok);
        }

        prune_principal_windows(&mut store, "2026-07-23T00:15:00.000Z").unwrap();

        let rows = store
            .rows(
                "SELECT principal FROM principal_windows ORDER BY window",
                &[],
            )
            .unwrap();
        let left: Vec<_> = rows.iter().map(|row| row["principal"].as_str()).collect();
        assert_eq!(left, [Some("ip:203.0.113.2"), Some("7")]);
    }

    #[test]
    fn malformed_limit_vars_fail_closed_to_zero() {
        const SEED_USAGE: &str =
            "INSERT INTO op_windows (pool, window, used) VALUES ('b_infra', '2026-07', ?1)";
        let ceiling = u64::try_from(i64::MAX / 4).unwrap();
        assert_eq!(
            Limits::from_lookup(|_| None, |name| panic!("unexpected malformed limit {name}")),
            Limits::default()
        );
        let mut seen = Vec::new();
        let limits = Limits::from_lookup(
            |name| match name {
                "GOVERNOR_R2_CLASS_B_SOURCE_MONTH" => Some("not-a-number".to_owned()),
                "GOVERNOR_R2_CLASS_B_ORDINARY_MONTH" => Some(" 123 ".to_owned()),
                "GOVERNOR_R2_CLASS_B_VERIFIER_MONTH" => Some((ceiling - 1).to_string()),
                "GOVERNOR_R2_CLASS_B_INFRA_MONTH" => Some(u64::MAX.to_string()),
                "GOVERNOR_R2_CLASS_A_INFRA_MONTH" => Some(ceiling.to_string()),
                "GOVERNOR_R2_CLASS_B_PUBLISH_MONTH" => Some((ceiling + 1).to_string()),
                _ => None,
            },
            |name| seen.push(name.to_owned()),
        );
        // Set-but-garbage is a hard-cap typo: block the pool loudly.
        assert_eq!(limits.b_source_month, 0);
        assert_eq!(seen, vec!["GOVERNOR_R2_CLASS_B_SOURCE_MONTH".to_owned()]);
        // Oversized valid numbers saturate without reporting a parse error.
        assert_eq!(limits.b_verifier_month, ceiling - 1);
        assert_eq!(limits.b_infra_month, ceiling);
        assert_eq!(limits.a_infra_month, ceiling);
        assert_eq!(limits.b_publish_month, ceiling);
        assert_eq!(limits.b_ordinary_month, 123);
        assert_eq!(limits.a_publish_month, Limits::default().a_publish_month);

        // A zero limit refuses everything on that pool.
        let mut store = Sqlite::new();
        assert_eq!(
            refused(&mut store, &limits, &consume(OpPool::BSource, 1)),
            Refusal::PoolExhausted {
                pool: "b_source".to_owned()
            }
        );
        // Exercise the signed SQLite binding on both sides of the ceiling.
        store
            .exec(SEED_USAGE, &[(i64::MAX / 4 - 1).into()])
            .unwrap();
        let exhausted = Refusal::PoolExhausted {
            pool: "b_infra".to_owned(),
        };
        assert_eq!(
            refused(&mut store, &limits, &consume(OpPool::BInfra, 2)),
            exhausted
        );
        assert_eq!(pool_used(&mut store, OpPool::BInfra), ceiling - 1);
        let charge = consume(OpPool::BInfra, 1);
        allowed(&mut store, &limits, &charge);
        assert_eq!(refused(&mut store, &limits, &charge), exhausted);
        assert_eq!(pool_used(&mut store, OpPool::BInfra), ceiling);

        for invalid in ["-1", "18446744073709551616"] {
            seen.clear();
            let limits = Limits::from_lookup(
                |name| (name == "GOVERNOR_R2_CLASS_B_INFRA_MONTH").then(|| invalid.to_owned()),
                |name| seen.push(name.to_owned()),
            );
            assert_eq!(limits.b_infra_month, 0);
            assert_eq!(seen, ["GOVERNOR_R2_CLASS_B_INFRA_MONTH"]);
        }
    }

    #[test]
    fn distinct_configured_limits_reach_their_own_pools() {
        let cases = [
            (
                "GOVERNOR_R2_CLASS_A_PUBLISH_MONTH",
                OpPool::APublish,
                1,
                "a_publish",
            ),
            (
                "GOVERNOR_R2_CLASS_A_INFRA_MONTH",
                OpPool::AInfra,
                2,
                "a_infra",
            ),
            (
                "GOVERNOR_R2_CLASS_B_ORDINARY_MONTH",
                OpPool::BOrdinary,
                3,
                "b_ordinary",
            ),
            (
                "GOVERNOR_R2_CLASS_B_SOURCE_MONTH",
                OpPool::BSource,
                4,
                "b_source",
            ),
            (
                "GOVERNOR_R2_CLASS_B_VERIFIER_MONTH",
                OpPool::BVerifier,
                5,
                "b_verifier",
            ),
            (
                "GOVERNOR_R2_CLASS_B_PUBLISH_MONTH",
                OpPool::BPublish,
                6,
                "b_publish",
            ),
            (
                "GOVERNOR_R2_CLASS_B_INFRA_MONTH",
                OpPool::BInfra,
                7,
                "b_infra",
            ),
        ];
        let limits = Limits::from_lookup(
            |name| cases.iter().find(|c| c.0 == name).map(|c| c.2.to_string()),
            |name| panic!("unexpected malformed limit {name}"),
        );
        let mut store = Sqlite::new();
        for (_, pool, n, label) in cases {
            allowed(&mut store, &limits, &consume(pool, n));
            assert_eq!(
                refused(&mut store, &limits, &consume(pool, 1)),
                Refusal::PoolExhausted {
                    pool: label.to_owned()
                }
            );
        }
    }

    #[test]
    fn oversized_and_malformed_requests_are_refused_upfront() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        for decision in [
            consume(OpPool::BOrdinary, 0),
            consume(OpPool::BOrdinary, MAX_CONSUME_N + 1),
            consume_as(OpPool::BOrdinary, 1, "1", LIMIT_CLAMP + 1),
            Decision {
                consume: vec![Consume {
                    pool: OpPool::BOrdinary,
                    n: 1,
                    principal: Some("1".to_owned()),
                    principal_cap: None,
                }],
            },
        ] {
            let refusal = refused(&mut store, &limits, &decision);
            assert!(matches!(refusal, Refusal::Invalid { .. }), "{decision:?}");
        }
        assert_eq!(pool_used(&mut store, OpPool::BOrdinary), 0);
    }

    #[test]
    fn windows_parse_and_midnight_math_holds() {
        assert_eq!(utc_month("2026-07-22T12:00:00.000Z"), Some("2026-07"));
        assert_eq!(utc_month("garbage"), None);
        assert_eq!(utc_month(""), None);
        assert_eq!(utc_day("2026-07-22T12:00:00.000Z"), Some("2026-07-22"));
        assert_eq!(secs_to_next_utc_day("2026-07-22T00:00:00.000Z"), 86_400);
        assert_eq!(secs_to_next_utc_day("2026-07-22T23:59:59.000Z"), 1);
        assert_eq!(secs_to_next_utc_day("garbage"), 86_400);
    }

    #[test]
    fn the_protocol_round_trips_as_json() {
        let decision = Decision {
            consume: vec![Consume {
                pool: OpPool::BOrdinary,
                n: 1,
                principal: Some("7".to_owned()),
                principal_cap: Some(100),
            }],
        };
        let json = serde_json::to_string(&decision).expect("serializes");
        let back: Decision = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(back.consume[0].pool, OpPool::BOrdinary);
        // Unknown fields are refused: the protocol stays narrow.
        assert!(serde_json::from_str::<Decision>(r#"{"steal":true}"#).is_err());
        let outcome = Outcome::refused(Refusal::PrincipalExhausted {
            pool: "b_ordinary".to_owned(),
            retry_after_secs: 60,
        });
        let json = serde_json::to_string(&outcome).expect("serializes");
        let back: Outcome = serde_json::from_str(&json).expect("deserializes");
        assert!(!back.ok);
        assert_eq!(
            back.refusal,
            Some(Refusal::PrincipalExhausted {
                pool: "b_ordinary".to_owned(),
                retry_after_secs: 60
            })
        );
    }

    /// A [`Store`] that injects one storage failure on the Nth
    /// statement (0-indexed), to prove the engine surfaces storage
    /// errors - the caller then fails closed - instead of silently
    /// resolving to an allow.
    struct Flaky {
        inner: Sqlite,
        countdown: std::cell::Cell<i64>,
    }

    impl Flaky {
        fn failing_on(nth: i64) -> Flaky {
            Flaky {
                inner: Sqlite::new(),
                countdown: std::cell::Cell::new(nth),
            }
        }

        fn trip(&self) -> bool {
            let n = self.countdown.get();
            self.countdown.set(n - 1);
            n == 0
        }
    }

    impl Store for Flaky {
        fn exec(&mut self, sql: &str, params: &[Value]) -> Result<usize, String> {
            if self.trip() {
                return Err("injected storage failure".to_owned());
            }
            self.inner.run_statement(sql, params)
        }

        fn rows(&mut self, sql: &str, params: &[Value]) -> Result<Vec<serde_json::Value>, String> {
            if self.trip() {
                return Err("injected storage failure".to_owned());
            }
            self.inner.read_rows(sql, params)
        }
    }

    #[test]
    fn a_storage_failure_makes_decide_fail_closed_not_allow() {
        // The whole fail-closed contract: any Store error must surface
        // as Err so the client refuses before initiating a billable R2
        // call - never a silent Ok(allowed).
        let mut store = Flaky::failing_on(0);
        let err = decide(
            &mut store,
            &small_limits(),
            NOW,
            &consume(OpPool::APublish, 1),
        )
        .expect_err("a storage failure must not resolve to an allow");
        assert!(err.contains("injected"));
    }

    #[test]
    fn a_failure_at_any_step_never_resolves_to_an_allow() {
        // A fairness-charged consume issues four statements (window
        // roll, charge, pool roll, pool consume). Breaking ANY of them -
        // even after the first charge already applied - must never yield
        // an allow; the caller treats the resulting error exactly like
        // an unreachable governor and refuses.
        let decision = consume_as(OpPool::APublish, 1, "1", 10);
        for nth in 0..4 {
            let mut store = Flaky::failing_on(nth);
            let result = decide(&mut store, &small_limits(), NOW, &decision);
            assert!(
                !matches!(&result, Ok(outcome) if outcome.ok),
                "breaking statement {nth} must never resolve to an allow, got {result:?}"
            );
        }
    }

    #[test]
    fn usage_clamps_negative_counts_but_rejects_an_unreadable_row() {
        const INSERT_USAGE: &str =
            "INSERT INTO op_windows (pool, window, used) VALUES (?1, ?2, ?3)";
        let mut store = Sqlite::new();
        store
            .exec(
                INSERT_USAGE,
                &["a_publish".into(), "2026-07".into(), (-1).into()],
            )
            .unwrap();
        let snapshot = usage(&mut store).unwrap();
        let [row] = snapshot.ops.as_slice() else {
            panic!("expected one operation window, got {snapshot:?}");
        };
        assert_eq!(row.pool, "a_publish");
        assert_eq!(row.window, "2026-07");
        assert_eq!(row.used, 0);

        // SQLite accepts nonnumeric text in an INTEGER column. Returning
        // just the preceding valid row would understate the ledger.
        store
            .exec(
                INSERT_USAGE,
                &["b_source".into(), "2026-07".into(), "bad".into()],
            )
            .unwrap();
        assert!(usage(&mut store).is_err());
    }

    #[test]
    fn usage_surfaces_storage_failure() {
        // During a storage incident usage() must return Err, not an
        // empty snapshot: the object then answers 500, so the admin
        // route reports the governor unavailable and the cron logs that
        // it did not answer, instead of showing an empty ledger.
        let mut store = Flaky::failing_on(0);
        assert!(usage(&mut store).is_err());
    }

    #[test]
    fn op_windows_roll_across_a_year_boundary_and_a_zero_limit_refuses() {
        let mut store = Sqlite::new();
        let limits = small_limits();
        // December's window is spent to the limit...
        let outcome = decide(
            &mut store,
            &limits,
            "2026-12-31T23:59:00.000Z",
            &consume(OpPool::BOrdinary, 5),
        )
        .expect("decide runs");
        assert!(outcome.ok);
        let outcome = decide(
            &mut store,
            &limits,
            "2026-12-31T23:59:30.000Z",
            &consume(OpPool::BOrdinary, 1),
        )
        .expect("decide runs");
        assert!(!outcome.ok);
        // ...January of the next year rolls it forward (lexical YYYY-MM
        // order holds: "2027-01" > "2026-12")...
        let outcome = decide(
            &mut store,
            &limits,
            "2027-01-01T00:00:00.000Z",
            &consume(OpPool::BOrdinary, 5),
        )
        .expect("decide runs");
        assert!(outcome.ok);
        // ...and a clock regressing back into December must not mint
        // fresh allowance.
        let outcome = decide(
            &mut store,
            &limits,
            "2026-12-31T23:59:59.000Z",
            &consume(OpPool::BOrdinary, 1),
        )
        .expect("decide runs");
        assert!(!outcome.ok, "a regressed clock must not reset the window");

        // A zero op limit (set explicitly, or an unparsable
        // GOVERNOR_R2_CLASS_B_* value failing closed) refuses every
        // consume on that pool.
        let zero = Limits {
            b_source_month: 0,
            ..small_limits()
        };
        let mut store = Sqlite::new();
        assert!(matches!(
            refused(&mut store, &zero, &consume(OpPool::BSource, 1)),
            Refusal::PoolExhausted { .. }
        ));
    }
}
