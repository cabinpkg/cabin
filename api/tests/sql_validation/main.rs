//! Host-target schema validation for every SQL statement the Worker
//! executes: apply every file in `migrations/` in filename order (a
//! from-zero migration test in itself), then `prepare` each statement
//! in [`cabin_api_worker::sql::ALL`] against the migrated schema.
//! `prepare` validates syntax and table/column existence without
//! executing and accepts D1's `?N` placeholders, so a typo, a wrong
//! column name, or schema drift fails here instead of in production -
//! the assurance an ORM's typed columns would give at compile time,
//! without one.
//!
//! Semantics `prepare` cannot check - in-statement guards, the
//! `changes()` and `last_insert_rowid()` couplings - are executed by the
//! tests in the other modules, most of them grouped by `src/sql/`
//! statement domain; the every-statement guarantee stays here, global.
#![cfg(not(target_arch = "wasm32"))]

mod admission;
mod alerts;
mod auth;
mod common;
mod download_log;
mod downloads;
mod notifications;
mod packages;
mod publication;
mod quota;
mod results;
mod scopes;
mod trustpub;
mod verifier_dispatch;

use cabin_api_worker::sql;

use crate::common::migrated_connection;

#[test]
fn every_executed_statement_prepares_against_the_migrated_schema() {
    let conn = migrated_connection();
    for statement in sql::ALL.iter().flat_map(|group| group.iter()) {
        if let Err(err) = conn.prepare(statement) {
            panic!("statement does not prepare against the migrated schema: {err}\n  {statement}");
        }
    }
}
