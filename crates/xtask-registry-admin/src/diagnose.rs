//! Safe diagnostics bundle (`api/README.md`, "Incidents"): the
//! aggregate state an incident report or a bug thread needs, and
//! nothing that must not leave the operator's terminal - no tokens or
//! token hashes, no object keys or content checksums, no package names,
//! no user data.  Counts, modes, timestamps and version identifiers
//! only; every section names its source so a reader can go deeper.
//!
//! Read-only.  Requires wrangler auth; with `CABIN_REGISTRY_TOKEN` set
//! it also includes the governor's usage snapshot (aggregates only).

use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use serde::Deserialize;
// The stamp lives with the deploy gate it feeds (`xtask-workflow-guard`);
// asking the gate's own question is what keeps this bundle's PENDING
// verdict aligned with the gate's.
use xtask_workflow_guard::migrations_pending;

use crate::{display, key_value, output, registry_dir, repo_root, results, step, wrangler};

// The stored total is what the breaker reads: the sum of what every
// publisher is charged. Each analytics_* row is the breaker's last read
// of one analytics metric and the passes since that could not read it.
const SERVICE_STATE: &str = "
  SELECT key, value FROM meta WHERE key IN
    ('service_mode', 'service_mode_reason', 'launched', 'verifier_seen_at',
     'verifier_dispatch', 'alerts_checked_at', 'notifications_sent_at', 'downloads_cutoff',
     'analytics_workers_requests', 'analytics_r2_class_a',
     'analytics_r2_class_b', 'analytics_d1_rows_read')
  UNION ALL
  SELECT 'total_stored_bytes', COALESCE(SUM(stored_bytes), 0) FROM users
  ORDER BY key";

const COUNTS: &str = "
  SELECT
    (SELECT COUNT(*) FROM users) AS users,
    (SELECT COUNT(*) FROM scopes) AS scopes,
    (SELECT COUNT(*) FROM packages) AS packages,
    (SELECT COUNT(*) FROM versions) AS versions,
    (SELECT COUNT(*) FROM revisions) AS revisions,
    (SELECT COUNT(*) FROM revisions WHERE verification = 'pending') AS pending,
    (SELECT COUNT(*) FROM revisions WHERE verification = 'verified') AS verified,
    (SELECT COUNT(*) FROM revisions WHERE verification = 'rejected') AS rejected,
    (SELECT COUNT(*) FROM versions WHERE yanked = 1) AS yanked,
    (SELECT COUNT(*) FROM tokens) AS tokens,
    (SELECT MIN(stored_at) FROM revisions
      WHERE verification = 'pending') AS oldest_pending,
    (SELECT MIN(verified_at) FROM revisions
      WHERE verification = 'verified' AND archived_at IS NULL) AS oldest_unplaced,
    (SELECT COUNT(*) FROM publication_jobs WHERE completed_at IS NULL) AS open_jobs,
    (SELECT MIN(created_at) FROM publication_jobs
      WHERE completed_at IS NULL) AS oldest_open_job,
    (SELECT MAX(completed_at) FROM publication_jobs) AS last_completed_job";

// One row per alert kind the cron has seen firing; level 0 is healthy
// again, and attempts counts the passes whose mail failed.
const ALERTS: &str = "
  SELECT kind, level, since, notified_level, notified_at, attempts, summary
  FROM alerts ORDER BY kind";

// The mails owed to accounts, counted by kind and state
// (api/README.md, "Notifications"); no row is printed, so no
// account is named.
const NOTIFICATIONS: &str = "
  SELECT kind, state, COUNT(*) AS mails, MIN(created_at) AS oldest FROM (
    SELECT n.kind, n.created_at,
      CASE WHEN n.sent_at IS NOT NULL THEN 'sent'
           WHEN n.failed_at IS NOT NULL
             THEN 'given up: ' || COALESCE(n.failure, 'outcome not recorded')
           WHEN u.notification_email IS NULL THEN 'no address'
           WHEN EXISTS (SELECT 1 FROM publication_jobs j
                        WHERE j.generation = n.detail ->> '$.generation'
                        AND j.completed_at IS NULL) THEN 'awaiting publication'
           WHEN n.attempts = 0 THEN 'queued'
           ELSE 'retrying: ' || COALESCE(n.failure, 'outcome not recorded') END AS state
    FROM notifications n JOIN users u ON u.id = n.recipient)
  GROUP BY kind, state ORDER BY kind, state";

/// # Errors
///
/// If a D1 read fails or answers in an unexpected shape.  A failing
/// deploy-configuration check, a pending migrations stamp and an
/// unavailable deployments listing are reported, not errors: the point
/// of the bundle is to describe a service that may be unwell.
pub fn run() -> Result<()> {
    step("deploy configuration (cargo check-deploy)");
    let checked = Command::new("cargo")
        .arg("check-deploy")
        // A registry credential the deploy-configuration guard has no
        // use for.
        .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
        .current_dir(repo_root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if checked {
        println!("    config OK");
    } else {
        println!(
            "    CONFIG CHECK FAILED - run cargo check-deploy from the repository root for detail"
        );
    }
    migrations_stamp();

    step("service state (meta; api/README.md \"Service mode\")");
    let state = output(&mut wrangler(&[
        "d1",
        "execute",
        "DB",
        "--remote",
        "--json",
        "--command",
        SERVICE_STATE,
    ]))?;
    for row in results(&state)? {
        let (key, value) = key_value(&row)?;
        println!("    {key}: {value}");
    }

    step("corpus counts (D1)");
    let counts = output(&mut wrangler(&[
        "d1",
        "execute",
        "DB",
        "--remote",
        "--json",
        "--command",
        COUNTS,
    ]))?;
    let counts = results(&counts)?;
    // One row, always: the SELECT is a list of scalar sub-selects. No
    // row means the answer was not the one this asks for.
    let row = counts.first().context("the counts query answered no row")?;
    for (key, value) in row {
        println!("    {key}: {}", display(value));
    }

    step("alerts (D1; api/README.md \"Alerts\")");
    let alerts = output(&mut wrangler(&[
        "d1",
        "execute",
        "DB",
        "--remote",
        "--json",
        "--command",
        ALERTS,
    ]))?;
    for row in results(&alerts)? {
        let cells: Vec<String> = row
            .iter()
            .map(|(key, value)| format!("{key}={}", display(value)))
            .collect();
        println!("    {}", cells.join(" "));
    }

    step("notifications (D1; api/README.md \"Notifications\")");
    let notifications = output(&mut wrangler(&[
        "d1",
        "execute",
        "DB",
        "--remote",
        "--json",
        "--command",
        NOTIFICATIONS,
    ]))?;
    for row in results(&notifications)? {
        let cells: Vec<String> = row
            .iter()
            .map(|(key, value)| format!("{key}={}", display(value)))
            .collect();
        println!("    {}", cells.join(" "));
    }

    governor_usage()?;

    step("worker deployments (wrangler deployments list --json)");
    match output(wrangler(&["deployments", "list", "--json"]).stderr(Stdio::null()))
        .and_then(|listing| deployment_lines(&listing))
    {
        Ok(lines) => {
            for line in lines {
                println!("    {line}");
            }
        }
        // A diagnostics bundle that drops a section without saying so
        // is worse than one that says the token could not read it.
        Err(_) => println!("    (deployments list unavailable)"),
    }

    println!("diagnose OK");
    Ok(())
}

/// One line per deployment in wrangler's JSON listing: when, and which
/// versions take what share of traffic.  Only these fields are read:
/// the listing also carries each author's email address and free-text
/// messages.
///
/// # Errors
///
/// When `json` is not a deployment listing.
pub fn deployment_lines(json: &str) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct Deployment {
        created_on: String,
        versions: Vec<Version>,
    }
    #[derive(Deserialize)]
    struct Version {
        version_id: String,
        percentage: f64,
    }
    let deployments: Vec<Deployment> =
        serde_json::from_str(json).context("wrangler's answer is not a deployment listing")?;
    Ok(deployments
        .iter()
        .map(|deployment| {
            let versions: Vec<String> = deployment
                .versions
                .iter()
                .map(|version| format!("{}% {}", version.percentage, version.version_id))
                .collect();
            format!("{}  {}", deployment.created_on, versions.join(", "))
        })
        .collect())
}

/// Whether the applied-migrations stamp still matches the migrations,
/// which is what gates deploys (`registry.yml`, "Block the deploy until
/// changed D1 migrations are applied by hand").
fn migrations_stamp() {
    // A read failure is PENDING, not an abort: the gate blocks on it too.
    let current = migrations_pending::current(&registry_dir()).unwrap_or_else(|error| {
        eprintln!("{error:#}");
        false
    });
    if current {
        println!("    migrations stamp: current (deploys unblocked)");
    } else {
        println!("    migrations stamp: PENDING - deploy jobs fail, deploying nothing, until");
        println!("    cargo registry-migrate --remote (or a wipe) lands and is committed");
    }
}

/// The governor's usage snapshot, which needs a token the operator may
/// not have to hand.  Its own `==>` heading is dropped and the rest
/// indented, so the snapshot reads as a section of this bundle.
///
/// A token that is present but does not work is an error: a bundle
/// that says `diagnose OK` after a section failed is worse than no
/// bundle.
fn governor_usage() -> Result<()> {
    // The token is read from the environment by the governor itself;
    // this only decides whether the section runs at all.
    if std::env::var_os(cabin_env::CABIN_REGISTRY_TOKEN).is_none_or(|token| token.is_empty()) {
        step("governor usage: skipped (CABIN_REGISTRY_TOKEN unset)");
        return Ok(());
    }
    step("governor usage (cargo registry-governor usage)");
    for line in crate::governor::usage_lines().context("read the governor usage snapshot")? {
        println!("    {line}");
    }
    Ok(())
}
