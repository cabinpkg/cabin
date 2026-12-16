//! Wipe the registry's data and start it again from zero
//! (`api/README.md`, "Wipes"):
//!
//! ```text
//!   cargo registry-wipe            the deployed registry (asks to confirm)
//!   cargo registry-wipe --local    the local .wrangler/ state (smoke, dev)
//! ```
//!
//! Remote first empties the registry's four buckets - archives,
//! uploads, download logs and index - then empties the database in
//! place and reapplies every migration.  The database itself, its id
//! and the deployed Worker stay: `infra/core` owns the database, so no
//! command here deletes or creates one.
//! `--local` is the same reset of the local emulated state.  Once
//! `meta.launched` is `true`, neither runs.
//!
//! Pre-launch only: [`launch_guard`] refuses once `meta.launched` is
//! `true`.  It runs AFTER the confirmation prompt and immediately before
//! anything destructive, so a flag flipped while the prompt sat waiting
//! still refuses.  The guard reads, and the wipe empties, the database
//! through the same `DB` binding.
//!
//! **The guard is a function call.**  Spawning it through the
//! `registry-launch-guard` alias or `cargo run` would let the
//! environment replace what ran - `CARGO_ALIAS_<NAME>`, a `cargo`
//! earlier on `PATH`, `CARGO_TARGET_<TRIPLE>_RUNNER` - so the guard
//! could be made not to run at all.  [`launch_guard::run`] is called
//! directly, and no environment variable stands between the refusal and
//! the first destructive call.  What remains reachable through the
//! environment - `wrangler` through `node` on `PATH`, the R2 base
//! below - the guard does not defend against: it is a fail-safe
//! against a launched registry and a stale config, not against whoever
//! sets the environment.
//!
//! Properties:
//!
//! - **The `--local` reset deletes four subtrees and nothing else.**  The
//!   governor Durable Object's state and the emulated edge cache go with
//!   the D1 and R2 state: a wiped registry must not keep serving deleted
//!   archives.
//! - **The database is emptied by one `--command`**, which D1 runs as
//!   one transaction (it is how `wrangler d1 migrations apply` sends a
//!   file, and a failed migration rolls back whole): its drops all land
//!   or none does, and deferring foreign keys lets them run in any
//!   order.  `d1_migrations` goes with the rest, so every migration
//!   applies again from zero; `sqlite_*` and D1's own `_cf_*` stay.
//! - **The R2 sweeps run before the database is emptied**, so a sweep
//!   that fails partway - a token that cannot list or delete, a refused
//!   key - leaves the launch guard's flag readable and a re-run of this
//!   command resumes it.
//! - **A sweep ends only on an empty listing** - see `sweep` below.
//! - **The stamp is refreshed from [`migrations_pending::stamp`]**, the
//!   deploy gate's own reading of `migrations/*.sql`, so it cannot
//!   drift from the gate's or from `cargo registry-migrate`'s.  The
//!   stamp file is rewritten on every path, emptied when the stamp
//!   cannot be computed, so a failure never leaves the pre-wipe stamp
//!   in place - see `stamp` below.
//!
//! Diagnostics split as [`crate::migrate`]'s do: every refusal this
//! module makes itself is `FAIL: <message>` on stderr and exit 1,
//! through its own `fail`.  An *incidental* failure - a wrangler
//! invocation that will not run, an unreadable `wrangler.jsonc`, a
//! `migrations/` that will not list - carries no such text and reports
//! through this crate's `Result` and the shim's `error:` prefix instead.
//!
//! Ceilings:
//!
//! - the R2 sweep's `ureq` agent does not read a proxy named only in
//!   the environment;
//! - a key the delete URL cannot carry verbatim - one with a `.` or
//!   `..` path segment, which URL parsing resolves away - cannot be
//!   swept: the run names it and stops before sending its delete.  No
//!   registry writer produces such a key, so one is an incident, and
//!   `wrangler r2 object delete` builds the same URL;
//! - the base of that API is `CF_API_BASE`, defaulting to Cloudflare's,
//!   so the environment names where `CLOUDFLARE_API_TOKEN` is sent;
//! - `wrangler.jsonc` is read as UTF-8; a config carrying invalid bytes
//!   ends the run;
//! - the drop statement is built from the schema listing in one read,
//!   so an object created between that read and the drop survives it;
//! - the four local state directories are removed in order and the
//!   first failure ends the run;
//! - every abort exits 1, even when a failed wrangler call exited
//!   otherwise;
//! - the confirmation is read as UTF-8: an answer carrying invalid bytes
//!   refuses through the read's own error, and one carrying NUL bytes
//!   refuses as "not confirmed";
//! - a confirmation that ends at end of input rather than at a newline
//!   refuses saying `FAIL: not confirmed`.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::{Map, Value};
use xtask_workflow_guard::migrations_pending;

use crate::launch_guard::{self, Mode};
use crate::r2::Buckets;
use crate::{BUCKETS, declared_account_id, output, registry_root, results, status, step, wrangler};

/// The database this empties.
const DATABASE: &str = "registry";

/// Every view and table the wipe drops: all but SQLite's own `sqlite_*`
/// and D1's internal `_cf_*`.
const OBJECTS: &str = "SELECT type, name FROM sqlite_master WHERE type IN ('table', 'view') \
     AND substr(name, 1, 7) <> 'sqlite_' AND substr(name, 1, 4) <> '_cf_' ORDER BY name";

/// Where the download statistics of the emptied database start: the
/// cutoff its migration wrote (`api/README.md`, "Download
/// statistics").
const CUTOFF: &str = "SELECT value FROM meta WHERE key = 'downloads_cutoff'";

/// This module's own refusal text on stderr, exit 1.
///
/// Held apart from the `Result` the incidental failures take, because
/// the shim renders those with its own `error:` prefix and these carry
/// bytes an operator reads.
fn fail(message: &str) -> ! {
    eprintln!("FAIL: {message}");
    std::process::exit(1)
}

/// [`fail`] over a `Result` whose error is one of this module's own.
fn or_fail<T>(result: Result<T>) -> T {
    result.unwrap_or_else(|error| fail(&format!("{error:#}")))
}

/// Wipes the registry's data and starts it again from zero.
///
/// # Errors
///
/// On the incidental failures.  This module's own refusals leave
/// through `fail` instead.
pub fn run(mode: Mode) -> Result<()> {
    if matches!(mode, Mode::Remote) {
        // The one follow-up that must happen BEFORE the wipe, so it is
        // printed before the confirmation rather than with the others:
        // a ports publish landing after a bucket's sweep would leave an
        // object the emptied database has no row for.
        println!(
            "before wiping: gh workflow disable publish.yml -R cabin-ports/ports and gh \
             workflow disable registry-verify.yml, and cancel every queued or in-flight run of \
             either (api/README.md, \"Wipes\")"
        );
        or_fail(confirm());
    }

    step("launch guard");
    launch_guard::run(mode)?;

    match mode {
        Mode::Local => local(),
        Mode::Remote => remote(),
    }
}

/// The local analogue of the whole remote procedure: the emulated D1,
/// R2, Durable Object and cache state under `.wrangler/` goes away, and
/// migrations recreate the schema from zero.  No config ids, no deploy.
fn local() -> Result<()> {
    let root = registry_root();
    step("deleting the local D1, R2, Durable Object, and cache state");
    for state in ["d1", "r2", "do", "cache"] {
        let path = root.join(".wrangler/state/v3").join(state);
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {}
            // A directory that is not there is already reset.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("remove {}", path.display())),
        }
    }

    step("reapplying migrations from zero");
    wrangler_run(&["d1", "migrations", "apply", "DB", "--local"])?;

    println!("local wipe OK");
    Ok(())
}

fn remote() -> Result<()> {
    let root = registry_root();
    // The account id anchors the R2 REST calls below; it is a plain var
    // in `wrangler.jsonc` (not a secret - it is in every dashboard URL).
    let account = or_fail(account(&root));
    let token = std::env::var("CLOUDFLARE_API_TOKEN").unwrap_or_default();
    if token.is_empty() {
        bail!("CLOUDFLARE_API_TOKEN is required for the R2 sweep");
    }
    let buckets = Buckets::new(&api_base(), &account, token);

    // The buckets go first, while the database - and with it the launch
    // guard's flag - still exists: a sweep that fails partway, a token
    // that cannot list or delete included, leaves nothing a re-run of
    // this command cannot finish.
    let mut deleted = 0;
    for bucket in BUCKETS {
        step(&format!("deleting every object from {bucket}"));
        let swept = or_fail(sweep(&buckets, bucket));
        println!("    deleted {swept} object(s); none is listed any more");
        deleted += swept;
    }

    step(&format!("emptying the {DATABASE} database"));
    let listing = output(
        wrangler(&[
            "d1",
            "execute",
            "DB",
            "--remote",
            "--json",
            "--command",
            OBJECTS,
        ])
        .current_dir(&root),
    )?;
    let drop = or_fail(drops(&results(&listing)?));
    wrangler_run(&["d1", "execute", "DB", "--remote", "--command", &drop])?;

    step("applying all migrations from zero");
    wrangler_run(&["d1", "migrations", "apply", "DB", "--remote"])?;

    // The boundary a wipe run is checked by: no request that started
    // before it is counted, however late its log arrives.
    let answer = output(
        wrangler(&[
            "d1",
            "execute",
            "DB",
            "--remote",
            "--json",
            "--command",
            CUTOFF,
        ])
        .current_dir(&root),
    )?;
    let rows = results(&answer)?;
    let Some(cutoff) = rows
        .first()
        .and_then(|row| row.get("value"))
        .and_then(serde_json::Value::as_str)
    else {
        fail("the emptied database has no meta.downloads_cutoff");
    };

    // The database now runs exactly the files' content, so the deploy
    // gate's stamp is refreshed here rather than by hand (the pre-launch
    // policy edits migrations in place, which is exactly the state the
    // gate exists to block until a wipe like this one lands it).
    step("refreshing the migrations-applied stamp");
    stamp(&root)?;

    print!(
        r#"wipe OK ({deleted} object(s) deleted; downloads count from {cutoff})

Follow-ups, IN THIS ORDER (api/README.md, "Wipes"):
  1. if this wipe ran from a pull request's branch, merge it, with
     migrations-applied committed to it if it changed, and wait for its
     production deploy: until then the deployed Worker is the one built
     for what was wiped.  From main, a changed migrations-applied goes
     in a pull request of its own
  2. sign in again and re-claim scopes (/api/auth/claim/<scope>; a GitHub org's
     OAuth app grant survives the wipe, so re-claims grant immediately);
     the cabin-ports claim is what re-arms ports publishing - the
     trusted-publishing exchange refuses an unclaimed scope
  3. re-enable ports publishing (gh workflow enable publish.yml -R
     cabin-ports/ports), prove the binding with an exchange-check
     dispatch, then dispatch `new` from main to republish the set
     (cabin-ports/ports docs/publishing.md, "Registry wipe") - no
     publish token or secret to mint: each run's OIDC exchange is
     the credential; then, no sooner than 15 minutes after this
     wipe, delete whatever the registry-index bucket lists other
     than config.json and re-enable the verifier (gh workflow
     enable registry-verify.yml)
  4. rerun whatever main CI went red against the old registry
     (gh run rerun <id> --failed)
"#
    );
    Ok(())
}

/// The interactive confirmation, skipped when its escape hatch is set to
/// exactly `1`.  Remote only.
fn confirm() -> Result<()> {
    if std::env::var(cabin_env::CABIN_WIPE_YES).as_deref() == Ok("1") {
        return Ok(());
    }
    print!(
        "About to WIPE the deployed registry (the {DATABASE} database and every object in {}). \
         Type \"wipe\" to confirm: ",
        BUCKETS.join(", ")
    );
    std::io::stdout().flush().context("write the prompt")?;
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .context("read the confirmation")?;
    if !confirmed(&answer) {
        bail!("not confirmed");
    }
    Ok(())
}

/// Whether one line of input is the confirmation: an answer that is not
/// newline-terminated is end of input and refuses; otherwise leading and
/// trailing spaces and tabs are stripped - and nothing else, so a CRLF
/// line's `\r` still refuses.
fn confirmed(answer: &str) -> bool {
    let Some(answer) = answer.strip_suffix('\n') else {
        return false;
    };
    answer.trim_matches([' ', '\t']) == "wipe"
}

/// The account id.  A missing file and a config that binds no id carry
/// the same message.
fn account(root: &Path) -> Result<String> {
    std::fs::read_to_string(root.join("wrangler.jsonc"))
        .ok()
        .and_then(|text| declared_account_id(&text))
        .ok_or_else(|| anyhow!("CF_ACCOUNT_ID not found in wrangler.jsonc"))
}

/// One `--command` dropping every object [`OBJECTS`] listed.  The rows
/// are the registry's own schema, but a row of any other shape still
/// refuses rather than being guessed at.
fn drops(rows: &[Map<String, Value>]) -> Result<String> {
    let mut command = String::from("PRAGMA defer_foreign_keys = on;");
    for row in rows {
        let kind = match row.get("type").and_then(Value::as_str) {
            Some("table") => "TABLE",
            Some("view") => "VIEW",
            _ => bail!("unexpected schema row: {}", Value::Object(row.clone())),
        };
        let Some(name) = row.get("name").and_then(Value::as_str) else {
            bail!("unexpected schema row: {}", Value::Object(row.clone()));
        };
        write!(command, " DROP {kind} \"{}\";", name.replace('"', "\"\""))
            .expect("writing to a String cannot fail");
    }
    Ok(command)
}

/// Writes [`migrations_pending::stamp`] into `migrations-applied`.
///
/// The file is written on every path, emptied when the stamp cannot be
/// computed, and only then does the run end: a stamp that is never read
/// again beats one silently left describing the pre-wipe schema.
fn stamp(root: &Path) -> Result<()> {
    let stamp = migrations_pending::stamp(root);
    let path = root.join("migrations-applied");
    let line = stamp
        .as_ref()
        .map_or_else(|_| String::new(), |stamp| format!("{stamp}\n"));
    std::fs::write(&path, line).with_context(|| format!("write {}", path.display()))?;
    stamp.map(drop)
}

/// The sweep: list the bucket, delete every listed key, and list again
/// until a listing comes back empty - the only way it ends without an
/// error.
///
/// Deleting drains the listing, so the first page is re-fetched each
/// time and no cursor is handled (opaque cursors carry URL-hostile
/// characters).  A key listed again after its delete answered success
/// ends the run rather than looping: a writer is putting it back.
fn sweep(buckets: &Buckets, bucket: &str) -> Result<u64> {
    let mut deleted = HashSet::new();
    loop {
        let keys = buckets.keys(bucket)?;
        if keys.is_empty() {
            return Ok(deleted.len() as u64);
        }
        for key in keys {
            if deleted.contains(&key) {
                bail!("{key} is still listed in {bucket} after its delete succeeded");
            }
            buckets.delete(bucket, &key)?;
            deleted.insert(key);
        }
    }
}

/// The Cloudflare API base.  `CF_API_BASE` is the seam that points
/// Cloudflare API calls at a local server.
fn api_base() -> String {
    std::env::var("CF_API_BASE")
        .ok()
        .filter(|base| !base.is_empty())
        .unwrap_or_else(|| crate::r2::API_BASE.to_owned())
}

fn wrangler_run(arguments: &[&str]) -> Result<()> {
    status(wrangler(arguments).current_dir(registry_root()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bucket the sweep tests empty, and one they must leave alone.
    const SWEPT: &str = BUCKETS[1];
    const OTHER: &str = BUCKETS[0];

    #[test]
    fn the_confirmation_is_one_blank_trimmed_newline_terminated_line() {
        assert!(confirmed("wipe\n"));
        // Leading and trailing blanks are stripped.
        assert!(confirmed("  wipe  \n"));
        assert!(confirmed("\twipe\t\n"));

        assert!(!confirmed("Wipe\n"));
        assert!(!confirmed("wipe it\n"));
        assert!(!confirmed("\n"));
        // A CRLF line's `\r` is kept: it is not a blank.
        assert!(!confirmed("wipe\r\n"));
        // End of input.
        assert!(!confirmed(""));
        assert!(!confirmed("wipe"));
    }

    fn row(kind: &str, name: &str) -> Map<String, Value> {
        let mut row = Map::new();
        row.insert("type".to_owned(), kind.into());
        row.insert("name".to_owned(), name.into());
        row
    }

    #[test]
    fn the_drop_command_quotes_each_listed_object() {
        assert_eq!(
            drops(&[
                row("table", "meta"),
                row("view", "current_revisions"),
                row("table", "odd\"name"),
            ])
            .unwrap(),
            r#"PRAGMA defer_foreign_keys = on; DROP TABLE "meta"; DROP VIEW "current_revisions"; DROP TABLE "odd""name";"#
        );
    }

    /// A sweep over pages of two takes everything its bucket holds -
    /// keys under any prefix, keys that need escaping - and nothing
    /// another bucket holds, and a second sweep has nothing left.
    #[test]
    fn a_sweep_empties_its_bucket_and_no_other() {
        use crate::r2_mock::{Mock, State};
        let mock = Mock::start(State {
            page_cap: 2,
            ..State::holding(&[
                (SWEPT, "uploads/aa.zip"),
                (SWEPT, "uploads/bb.zip"),
                (SWEPT, "uploads/cc.zip"),
                (SWEPT, "rehearsal/notes.txt"),
                (SWEPT, "odd key/a+b%c?d#e&f=g;ü"),
                (SWEPT, "nested//empty/segment"),
                (SWEPT, "x"),
                (OTHER, "uploads/aa.zip"),
            ])
        });
        let buckets = mock.buckets();
        assert_eq!(sweep(&buckets, SWEPT).unwrap(), 7);
        assert_eq!(
            mock.remaining(),
            [(OTHER.to_owned(), "uploads/aa.zip".to_owned())]
        );
        assert_eq!(sweep(&buckets, SWEPT).unwrap(), 0);
    }

    /// No answer short of a successful empty last page ends a sweep, so
    /// a failed or malformed listing is never read as an emptied bucket.
    #[test]
    fn a_listing_that_proves_nothing_fails_the_sweep() {
        use crate::r2_mock::{Mock, State};
        for (status, body) in [
            (500, "boom"),
            (403, r#"{"success":false,"errors":[{"code":10000}]}"#),
            (200, "not json"),
            (200, ""),
            (200, r#"{"success":false,"result":[]}"#),
            (200, r#"{"success":true}"#),
            (200, r#"{"success":true,"result":[{"size":1}]}"#),
            (200, r#"{"success":true,"result":[{"key":42}]}"#),
            (
                200,
                r#"{"success":true,"result":[],"result_info":{"is_truncated":true}}"#,
            ),
            (
                200,
                r#"{"success":true,"result":[],"result_info":{"cursor":"next"}}"#,
            ),
            (200, r#"{"success":true,"result":[],"result_info":null}"#),
        ] {
            let mock = Mock::start(State {
                list_answer: Some((status, body.to_owned())),
                ..State::holding(&[(SWEPT, "uploads/aa.zip")])
            });
            assert!(sweep(&mock.buckets(), SWEPT).is_err(), "{status} {body}");
        }
    }

    /// A refused delete stops the sweep where it stands, and a re-run
    /// once the refusal clears finishes the job.
    #[test]
    fn a_refused_delete_stops_the_sweep_and_a_rerun_finishes_it() {
        use crate::r2_mock::{Mock, State};
        let mock = Mock::start(State {
            undeletable: Some("b".to_owned()),
            ..State::holding(&[(SWEPT, "a"), (SWEPT, "b"), (SWEPT, "c")])
        });
        let error = sweep(&mock.buckets(), SWEPT).unwrap_err();
        assert!(format!("{error:#}").contains("deleting b"), "{error:#}");
        assert_eq!(mock.remaining().len(), 2, "a is gone, b and c are not");
        mock.state().undeletable = None;
        assert_eq!(sweep(&mock.buckets(), SWEPT).unwrap(), 2);
        assert!(mock.remaining().is_empty());
    }

    /// A key a writer puts straight back ends the sweep naming the key
    /// instead of looping forever.
    #[test]
    fn a_delete_that_succeeds_without_deleting_ends_the_sweep() {
        use crate::r2_mock::{Mock, State};
        let mock = Mock::start(State {
            sticky: Some("uploads/aa.zip".to_owned()),
            ..State::holding(&[(SWEPT, "uploads/aa.zip")])
        });
        let error = sweep(&mock.buckets(), SWEPT).unwrap_err();
        assert!(
            error.to_string().contains("uploads/aa.zip is still listed"),
            "{error:#}"
        );
    }

    /// A key whose delete URL would resolve to another path of the API -
    /// `../..` from a key is another bucket's own URL - is refused
    /// before any delete goes out.
    #[test]
    fn a_dot_segment_key_is_refused_before_its_delete_is_sent() {
        use crate::r2_mock::{Mock, State};
        for key in ["../../registry-archives", "uploads/./a", "uploads/.."] {
            let mock = Mock::start(State::holding(&[(SWEPT, key)]));
            let error = sweep(&mock.buckets(), SWEPT).unwrap_err();
            assert!(error.to_string().contains("dot segment"), "{error:#}");
            assert!(
                !mock
                    .state()
                    .log
                    .iter()
                    .any(|line| line.starts_with("DELETE")),
                "{key}"
            );
        }
    }

    #[test]
    fn the_stamp_is_the_glob_concatenated() {
        let temp = assert_fs::TempDir::new().expect("a scratch directory");
        let root = temp.path();
        let migrations = root.join("migrations");
        std::fs::create_dir_all(&migrations).expect("the migrations directory");
        std::fs::write(migrations.join("0001_a.sql"), b"one").expect("a migration");
        std::fs::write(migrations.join("0002_b.sql"), b"two").expect("a migration");
        // Outside the glob, exactly as the deploy gate reads it.
        std::fs::write(migrations.join(".draft.sql"), b"draft").expect("a dotfile");
        std::fs::write(migrations.join("notes.txt"), b"notes").expect("a stray");

        stamp(root).expect("the stamp");
        let stamped = || std::fs::read_to_string(root.join("migrations-applied")).expect("a stamp");
        // `printf onetwo | shasum -a 256`.
        assert_eq!(
            stamped(),
            "25b6746d5172ed6352966a013d93ac846e1110d5a25e8f183b5931f4688842a1\n"
        );

        // An empty selection has no stamp, and the pre-wipe one is gone.
        std::fs::remove_dir_all(&migrations).expect("an empty selection");
        std::fs::create_dir_all(&migrations).expect("the migrations directory");
        stamp(root).expect_err("nothing to stamp");
        assert_eq!(stamped(), "");
    }
}
