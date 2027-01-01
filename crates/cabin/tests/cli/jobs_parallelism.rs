use super::*;
use std::path::PathBuf;

fn fake_ninja_path() -> PathBuf {
    workspace_test_bin("cabin-ninja-fake-ninja")
}

/// `cabin()` with the fake ninja, which appends each invocation's
/// argv to `record`.
fn cabin_with_fake_ninja(record: &Path) -> Command {
    let mut cmd = cabin();
    cmd.env("NINJA", fake_ninja_path())
        .env("CABIN_FAKE_NINJA_RECORD", record);
    cmd
}

fn read_ninja_argvs(record: &Path) -> Vec<Vec<String>> {
    let body = fs::read_to_string(record).unwrap_or_default();
    body.lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.split('\u{001f}')
                .map(std::borrow::ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Ninja ran once. `expected` is its only `-j` argument, which comes
/// first, or `None` if it must get none. `case` names the run in a
/// failure.
fn assert_ninja_jobs(record: &Path, expected: Option<&str>, case: &str) {
    let invocations = read_ninja_argvs(record);
    assert_eq!(invocations.len(), 1, "{case}: {invocations:?}");
    let argv = &invocations[0];
    let jobs: Vec<_> = argv
        .iter()
        .map(String::as_str)
        .enumerate()
        .filter(|(_, arg)| arg.starts_with("-j"))
        .collect();
    let expected: Vec<_> = expected.map(|arg| (0, arg)).into_iter().collect();
    assert_eq!(jobs, expected, "{case}: {argv:?}");
}

#[test]
fn jobs_zero_is_rejected_at_cli() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let assertion = cabin()
        .current_dir(dir.path())
        .args(["build", "--jobs", "0"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("positive integer"),
        "diagnostic should mention 'positive integer':\n{stderr}"
    );
    assert!(
        stderr.contains("'0'"),
        "diagnostic should echo the offending value:\n{stderr}"
    );
}

#[test]
fn jobs_non_numeric_is_rejected_at_cli() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let assertion = cabin()
        .current_dir(dir.path())
        .args(["build", "--jobs", "many"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("many"),
        "diagnostic should echo the offending value:\n{stderr}"
    );
}

#[test]
fn build_jobs_come_from_the_flag_then_the_environment_then_the_config() {
    for (args, env, config, expected) in [
        (&["build", "--jobs", "1"][..], None, None, Some("-j1")),
        (&["build", "-j", "2"], None, None, Some("-j2")),
        (&["build"], None, None, None),
        (&["build"], Some("3"), None, Some("-j3")),
        (&["build", "--jobs", "2"], Some("8"), None, Some("-j2")),
        (&["build"], None, Some("5"), Some("-j5")),
        (&["build", "--jobs", "2"], None, Some("5"), Some("-j2")),
        (&["build"], Some("9"), Some("5"), Some("-j9")),
    ] {
        let dir = TempDir::new().unwrap();
        let record = dir.path().join("ninja.log");
        write_hello_project(dir.path());
        let mut cmd = cabin_with_fake_ninja(&record);
        if let Some(jobs) = env {
            cmd.env("CABIN_BUILD_JOBS", jobs);
        }
        if let Some(jobs) = config {
            let body = format!("[build]\njobs = {jobs}\n");
            cmd.env_remove("CABIN_NO_CONFIG")
                .env("CABIN_CONFIG", write_workspace_config(dir.path(), &body));
        }
        let case = format!("{args:?}, environment {env:?}, config {config:?}");
        cmd.current_dir(dir.path())
            .args(args)
            .assert()
            .append_context("case", case.clone())
            .success();
        assert_ninja_jobs(&record, expected, &case);
    }
}

#[test]
fn test_jobs_flag_reaches_ninja_and_not_the_tests() {
    // `cabin test -j 3` limits the build like `cabin build -j 3`;
    // the same flag after `--` belongs to the test executables.
    // The fake ninja builds nothing, so the run itself fails; only
    // what reached ninja matters here.
    for (args, expected) in [
        (&["test", "-j", "3"][..], Some("-j3")),
        (&["test", "--", "-j", "3"][..], None),
    ] {
        let dir = TempDir::new().unwrap();
        let record = dir.path().join("ninja.log");
        dir.child("cabin.toml")
            .write_str(
                r#"[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello_test]
type = "test"
sources = ["tests/hello_test.cc"]
"#,
            )
            .unwrap();
        dir.child("tests/hello_test.cc")
            .write_str("int main() { return 0; }\n")
            .unwrap();
        let _ = cabin_with_fake_ninja(&record)
            .current_dir(dir.path())
            .args(args)
            .assert()
            .failure();
        assert_ninja_jobs(&record, expected, &format!("{args:?}"));
    }
}

#[test]
fn invalid_env_value_produces_actionable_error() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let assertion = cabin()
        .current_dir(dir.path())
        .env("NINJA", fake_ninja_path())
        .env("CABIN_BUILD_JOBS", "many")
        .arg("build")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("CABIN_BUILD_JOBS"),
        "diagnostic should name the env var:\n{stderr}"
    );
    assert!(
        stderr.contains("\"many\""),
        "diagnostic should echo the offending value:\n{stderr}"
    );
}

#[test]
fn env_zero_is_rejected() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let assertion = cabin()
        .current_dir(dir.path())
        .env("NINJA", fake_ninja_path())
        .env("CABIN_BUILD_JOBS", "0")
        .arg("build")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("CABIN_BUILD_JOBS"),
        "diagnostic should name the env var:\n{stderr}"
    );
    assert!(
        stderr.contains("positive integer"),
        "diagnostic should mention 'positive integer':\n{stderr}"
    );
}

#[test]
fn config_zero_is_rejected_with_actionable_error() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let config = write_workspace_config(dir.path(), "[build]\njobs = 0\n");
    let assertion = cabin()
        .current_dir(dir.path())
        .env("NINJA", fake_ninja_path())
        .env_remove("CABIN_NO_CONFIG")
        .env("CABIN_CONFIG", config)
        .arg("build")
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("cabin::config::invalid_build_jobs"),
        "config-layer failures should render with a stable diagnostic code:\n{stderr}"
    );
    assert!(
        stderr.contains("build.jobs"),
        "diagnostic should name the config key:\n{stderr}"
    );
    assert!(
        stderr.contains("positiveinteger"),
        "diagnostic should mention 'positive integer':\n{stderr}"
    );
}

#[test]
fn run_passes_ninja_only_the_jobs_before_the_separator() {
    // `--jobs 4` after `--` belongs to the program, not Cabin. The
    // fake ninja produces no executable, so `run` fails after the
    // ninja step; only the ninja argv is checked.
    for (args, expected) in [
        (&["run", "--jobs", "4", "--", "--help"][..], Some("-j4")),
        (&["run", "--", "--jobs", "4"], None),
    ] {
        let dir = TempDir::new().unwrap();
        let record = dir.path().join("ninja.log");
        write_hello_project(dir.path());
        let _ = cabin_with_fake_ninja(&record)
            .current_dir(dir.path())
            .args(args)
            .assert()
            .failure();
        assert_ninja_jobs(&record, expected, &format!("{args:?}"));
    }
}

#[test]
fn jobs_env_reaches_metadata_only_as_config_build_jobs() {
    // The job count never changes what is built, so it must not
    // reach build configurations or fingerprints: apart from the
    // `config.build.jobs` report, the JSON stays the same.
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let metadata = |jobs: Option<&str>| {
        let mut cmd = cabin();
        if let Some(jobs) = jobs {
            cmd.env("CABIN_BUILD_JOBS", jobs);
        }
        let output = cmd
            .current_dir(dir.path())
            .arg("metadata")
            .assert()
            .success();
        let mut value: serde_json::Value =
            serde_json::from_slice(&output.get_output().stdout).unwrap();
        let reported = value["config"]["build"]
            .as_object_mut()
            .unwrap()
            .remove("jobs")
            .unwrap();
        (value, reported)
    };
    let (baseline, unset) = metadata(None);
    let (with_jobs, set) = metadata(Some("4"));
    assert_eq!(unset, serde_json::Value::Null);
    assert_eq!(
        set,
        serde_json::json!({ "value": 4, "value_source": "env" })
    );
    assert_eq!(baseline, with_jobs);
}
