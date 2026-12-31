//! The launch guard (`api/README.md`, "Data policy"):
//! destructive maintenance runs this before touching anything.  It
//! reads `meta.launched` and succeeds only when the value is exactly
//! `false`.  `true` means the registry is launched and its data is
//! permanent, so the guard refuses - and so does every other state
//! (missing row, unreadable database, unexpected value), fail-safe.
//! Flipping the flag to `true` is a one-time launch-checklist item.
//!
//! The read goes through the `DB` binding, the database the wipe then
//! empties.  The wipe's buckets are the account's, named in
//! [`crate::BUCKETS`], not bound by the config, so remote the guard
//! first proves the binding is the account's database named
//! `registry`: a config bound to any other database, such as a
//! scratch rehearsal's, refuses before anything is swept (within
//! [`crate::declared_database_id`]'s ceilings).  Local mode
//! has no account - the `DB` binding is the local state - so it skips
//! that check.
//!
//! Nothing reaches stdout: a passing guard is silent, and every
//! refusal is one `launch guard:` line on stderr.
//!
//! [`crate::wipe`] calls it in-process, so nothing stands between its
//! refusal and the delete it guards but a function call.  What the
//! environment does reach -
//! `wrangler` through `node` on `PATH` - the guard does not defend
//! against: it exists to stop a launched registry and a stale config,
//! not its own operator.
//!
//! Ceilings, all fail-closed:
//!
//! - the mode must be the only argument;
//! - `meta.launched` must be exactly `false`, so `false\n` and `false\0`
//!   refuse;
//! - an answer that is not the documented shape ends the run;
//! - a `meta.launched` holding a JSON object is refused naming its
//!   JSON text (see [`crate::display`]);
//! - the refusal line is prefixed `error:` by the command shim.
//!   `cargo registry-smoke` matches a refused wipe's error against one
//!   of these messages.

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

use crate::{declared_database_id, display, output, registry_root, results, wrangler};

/// The account's database the remote check proves the config binds.
const DATABASE: &str = "registry";

const LAUNCHED: &str = "SELECT value FROM meta WHERE key = 'launched'";

/// The deployed registry (`--remote`) or the emulated `.wrangler/`
/// state (`--local`).
#[derive(Clone, Copy)]
pub enum Mode {
    Remote,
    Local,
}

impl Mode {
    /// The wrangler flag.
    #[must_use]
    pub fn flag(self) -> &'static str {
        match self {
            Self::Remote => "--remote",
            Self::Local => "--local",
        }
    }
}

/// One entry of `wrangler d1 list --json`.
#[derive(Deserialize)]
struct Database {
    name: Option<String>,
    uuid: Option<String>,
    #[serde(rename = "database_id")]
    id: Option<String>,
}

impl Database {
    /// The database's id: `uuid`, or `database_id` when `uuid` is
    /// missing or empty.
    fn bound(&self) -> Option<&str> {
        fn held(value: Option<&String>) -> Option<&str> {
            value.map(String::as_str).filter(|value| !value.is_empty())
        }
        held(self.uuid.as_ref()).or_else(|| held(self.id.as_ref()))
    }
}

/// Runs the guard.  Returns `Ok(())` only when the registry is
/// definitively not launched.
///
/// # Errors
///
/// On every other state.
pub fn run(mode: Mode) -> Result<()> {
    if matches!(mode, Mode::Remote) {
        same_database()?;
    }

    let answer = output(
        wrangler(&[
            "d1",
            "execute",
            "DB",
            mode.flag(),
            "--json",
            "--command",
            LAUNCHED,
        ])
        .current_dir(registry_root()),
    )
    .with_context(|| refusal("could not read meta.launched"))?;
    let rows = results(&answer).with_context(|| refusal("unexpected wrangler output"))?;

    match launched(&rows).as_str() {
        "false" => Ok(()),
        "true" => Err(anyhow::anyhow!(
            "launch guard: the registry is launched (meta.launched = 'true'); its data is \
             permanent and destructive maintenance is forbidden (api/README.md, \
             \"Data policy\")"
        )),
        "__MISSING__" => Err(refusal(
            "meta.launched is missing (migrations not applied?)",
        )),
        other => Err(refusal(&format!(
            "meta.launched is '{other}' (expected 'false')"
        ))),
    }
}

/// The flag's value as [`display`] renders it, or a sentinel for no
/// rows.
fn launched(rows: &[serde_json::Map<String, serde_json::Value>]) -> String {
    let Some(row) = rows.first() else {
        return "__MISSING__".to_owned();
    };
    // Every value that `display` renders as `false` - the string, the
    // JSON boolean, arrays nesting either - is a spelling of "not
    // launched" and passes. `true`, `["true"]`, `null`, `0`, `""` and
    // `{}` render as something else and refuse, as does a missing key.
    match row.get("value") {
        Some(value) => display(value),
        None => "undefined".to_owned(),
    }
}

/// Proves the account's `registry` is the database the config
/// binds, so the database the guard read and the wipe empties is the
/// one paired with the buckets it sweeps.
fn same_database() -> Result<()> {
    let answer = output(wrangler(&["d1", "list", "--json"]).current_dir(registry_root()))
        .with_context(|| refusal("could not list the account's databases"))?;
    let databases: Vec<Database> =
        serde_json::from_str(&answer).with_context(|| refusal("unexpected wrangler output"))?;
    // If two databases shared the name, this would check the config
    // against the one that wrangler lists first.
    let account = databases
        .iter()
        .find(|database| database.name.as_deref() == Some(DATABASE))
        .and_then(Database::bound)
        .ok_or_else(missing_database)?;

    let path = registry_root().join("wrangler.jsonc");
    let config = std::fs::read_to_string(&path)
        .with_context(|| refusal(&format!("could not read {}", path.display())))?;
    let text =
        declared_database_id(&config).ok_or_else(|| refusal("no database_id in wrangler.jsonc"))?;

    if account != text {
        bail!(
            "launch guard: the account's {DATABASE} is {account} but wrangler.jsonc binds \
             {text}; refusing (fail-safe)"
        );
    }
    Ok(())
}

fn missing_database() -> anyhow::Error {
    refusal(&format!("no database named {DATABASE} on the account"))
}

/// One `launch guard:` line, with the trailing `(fail-safe)` every
/// branch but the launched one carries.  As the context of an error,
/// it prints that error after a colon.
fn refusal(message: &str) -> anyhow::Error {
    anyhow::anyhow!("launch guard: {message}; refusing (fail-safe)")
}
