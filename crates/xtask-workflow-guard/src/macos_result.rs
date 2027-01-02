//! Check the one unconditional test in the latest scheduled macOS run.
//! A runner shortage can leave a cancelled job in a failed workflow,
//! so neither the workflow conclusion nor a dependent job suffices.

use std::num::NonZeroU64;
use std::process::{Command, Stdio};
use std::time::SystemTime;

use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use vstd::prelude::*;

#[derive(Deserialize)]
struct Runs {
    workflow_runs: Vec<Schedule>,
}

#[derive(Deserialize)]
struct Schedule {
    id: NonZeroU64,
    run_attempt: NonZeroU64,
    created_at: String,
}

#[derive(Deserialize)]
struct Jobs {
    jobs: [Job; 1],
}

#[derive(Deserialize)]
struct Job {
    name: String,
    status: String,
    conclusion: Option<String>,
    runner_id: Option<u64>,
    created_at: String,
    started_at: Option<String>,
    html_url: String,
}

verus! {

// Rerunning an old schedule must not make it fresh. Use the original
// run's creation time, not the latest attempt's start or completion.
fn recent(age: u64) -> (ok: bool)
    ensures ok <==> age < 86400,
{
    age < 24 * 60 * 60
}

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Reported,
    Pending,
    NoRunner,
    Incomplete,
}

// Use queue time while waiting, and actual execution time once started.
// A real test failure is already reported by the macOS workflow.
fn classify(
    name: &str,
    status: &str,
    conclusion: Option<&str>,
    runner: Option<u64>,
    created_ago: u64,
    started_ago: Option<u64>,
) -> (out: Outcome)
    ensures
        out is Reported <==> name@ == "test"@ && status@ == "completed"@
            && runner.unwrap_or(0) > 0 && (conclusion.unwrap_or("")@ == "success"@
                || conclusion.unwrap_or("")@ == "failure"@),
        out is Pending <==> name@ == "test"@ && conclusion is None
            && ((status@ == "queued"@ && created_ago < 1800)
                || (status@ == "in_progress"@ && started_ago is Some && started_ago->0 < 1800)),
        out is NoRunner ==> runner.unwrap_or(0) == 0,
        out is Incomplete ==> runner.unwrap_or(0) > 0,
{
    let assigned = runner.unwrap_or(0) > 0;
    let result = conclusion.unwrap_or("");
    if name == "test" && status == "completed" && assigned
        && (result == "success" || result == "failure")
    {
        Outcome::Reported
    } else if name == "test" && conclusion.is_none()
        && ((status == "queued" && created_ago < 30 * 60)
            || (status == "in_progress" && started_ago.unwrap_or(u64::MAX) < 30 * 60))
    {
        Outcome::Pending
    } else if assigned {
        Outcome::Incomplete
    } else {
        Outcome::NoRunner
    }
}

} // verus!

fn age(timestamp: &str) -> Result<u64> {
    let time = humantime::parse_rfc3339(timestamp)?;
    Ok(SystemTime::now().duration_since(time)?.as_secs())
}

// Only the CLI should print workflow commands. With --show-output, GitHub
// also acts on commands printed by passing tests.
fn check(api: impl Fn(&str) -> Result<Vec<u8>>) -> Result<String> {
    let runs: Runs = serde_json::from_slice(&api(
        "workflows/macos.yml/runs?event=schedule&branch=main&per_page=1",
    )?)?;
    let run = runs
        .workflow_runs
        .first()
        .context("no scheduled macOS run")?;
    ensure!(
        recent(age(&run.created_at)?),
        "no scheduled macOS run in the last 24 hours"
    );

    let jobs: Jobs = serde_json::from_slice(&api(&format!(
        "runs/{}/attempts/{}/jobs",
        run.id, run.run_attempt
    ))?)
    .context("expected one macOS test job")?;
    let [job] = jobs.jobs;
    let conclusion = job.conclusion.as_deref().unwrap_or_default();
    let result = format!("{} {} {conclusion}", job.html_url, job.status);
    match classify(
        &job.name,
        &job.status,
        job.conclusion.as_deref(),
        job.runner_id,
        age(&job.created_at)?,
        job.started_at.as_deref().map(age).transpose()?,
    ) {
        Outcome::Reported => Ok(result),
        Outcome::Pending => Ok(format!(
            "::warning::Daily macOS test still pending. {result}"
        )),
        Outcome::NoRunner => {
            bail!(
                "No runner recorded for the macOS test. Check runner access, availability and quota. {result}"
            )
        }
        Outcome::Incomplete => {
            bail!("No macOS test result. Check for cancellation or timeout. {result}")
        }
    }
}

/// Report a missing result without queuing another macOS job.
///
/// # Errors
///
/// Returns an error if the API cannot establish a recent result or a
/// freshly pending attempt in the current repository.
pub fn run() -> Result<()> {
    let repo = std::env::var("GITHUB_REPOSITORY")?;
    let message = check(|path| {
        let output = Command::new("gh")
            .args(["api", &format!("repos/{repo}/actions/{path}")])
            .stderr(Stdio::inherit())
            .output()?;
        ensure!(output.status.success(), "gh api {path} failed");
        Ok(output.stdout)
    })?;
    println!("{message}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn assigned_test_failure_is_already_visible() {
        let completed =
            |result, runner| classify("test", "completed", result, runner, 3600, Some(60));
        for result in ["success", "failure"] {
            assert_eq!(completed(Some(result), Some(7)), Outcome::Reported);
            assert_eq!(completed(Some(result), None), Outcome::NoRunner);
        }
        for result in [Some("cancelled"), Some("skipped"), Some("timed_out"), None] {
            assert_eq!(completed(result, Some(7)), Outcome::Incomplete);
        }
        assert_eq!(
            classify("other", "completed", Some("success"), Some(7), 60, Some(60)),
            Outcome::Incomplete
        );
    }

    #[test]
    fn a_late_job_gets_one_timeout() {
        let queued = |age| classify("test", "queued", None, None, age, None);
        let running = |age| classify("test", "in_progress", None, Some(7), 3600, age);
        assert_eq!(queued(1799), Outcome::Pending);
        assert_eq!(queued(1800), Outcome::NoRunner);
        assert_eq!(running(Some(1799)), Outcome::Pending);
        assert_eq!(running(Some(1800)), Outcome::Incomplete);
        assert_eq!(running(None), Outcome::Incomplete);
    }

    #[test]
    fn a_rerun_uses_the_original_schedule_and_latest_attempt() {
        let now = humantime::format_rfc3339_seconds(SystemTime::now()).to_string();
        let replay = |created: &str, job: serde_json::Value| {
            check(|path| {
                if let Some((_, query)) = path.split_once('?') {
                    let filters = query.split('&').collect::<Vec<_>>();
                    assert!(
                        filters.contains(&"event=schedule") && filters.contains(&"branch=main")
                    );
                    assert!(!filters.iter().any(|f| f.starts_with("status=")));
                    return Ok(serde_json::to_vec(&json!({"workflow_runs": [{
                        "id": 42, "run_attempt": 2, "created_at": created, "run_started_at": now
                    }]}))?);
                }
                assert_eq!(path, "runs/42/attempts/2/jobs");
                Ok(serde_json::to_vec(&json!({"jobs": [job]}))?)
            })
        };
        let job = |conclusion, runner| {
            json!({
                "name": "test", "status": "completed", "conclusion": conclusion,
                "runner_id": runner, "created_at": now, "html_url": "job"
            })
        };
        assert_eq!(
            replay(&now, job("success", 7)).unwrap(),
            "job completed success"
        );
        assert!(replay("2000-01-01T00:00:00Z", job("success", 7)).is_err());
        assert!(replay(&now, job("cancelled", 0)).is_err());
        assert!(replay(&now, json!({"conclusion": "success"})).is_err());
        let waiting_since = humantime::format_rfc3339_seconds(
            SystemTime::now() - std::time::Duration::from_secs(3600),
        )
        .to_string();
        let pending = |status, start: Option<&str>| {
            replay(
                &waiting_since,
                json!({
                    "name": "test", "status": status, "created_at": waiting_since,
                    "started_at": start, "runner_id": start.map(|_| 7), "html_url": "job"
                }),
            )
        };
        let warning = pending("in_progress", Some(&now)).unwrap();
        assert!(warning.starts_with("::warning::"));
        assert!(pending("in_progress", Some(&waiting_since)).is_err());
        assert!(pending("queued", None).is_err());
        assert!(pending("queued", Some(&now)).is_err());
        assert!(recent(86_399));
        assert!(!recent(86_400));
    }

    #[test]
    fn absent_or_incomplete_responses_are_not_results() {
        assert!(check(|_| bail!("no response")).is_err());
        for input in [
            "",
            "{}",
            r#"{"workflow_runs":[]}"#,
            r#"{"workflow_runs":[{"id":1}]}"#,
        ] {
            assert!(check(|_| Ok(input.as_bytes().to_vec())).is_err());
        }
    }
}
