use super::*;

fn run_capture(cwd: &Path, args: &[&str]) -> (String, String) {
    let output = cabin()
        .current_dir(cwd)
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    (
        String::from_utf8(output.stdout).expect("stdout utf-8"),
        String::from_utf8(output.stderr).expect("stderr utf-8"),
    )
}

fn read_fake_ninja_argvs(record: &Path) -> Vec<Vec<String>> {
    fs::read_to_string(record)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| line.split('\u{001f}').map(str::to_owned).collect())
        .collect()
}

#[test]
fn quiet_suppresses_status_without_suppressing_the_operation() {
    let dir = TempDir::new().unwrap();
    let output = run_capture(dir.path(), &["init", "--name", "hello", "--quiet"]);
    assert_eq!(output, (String::new(), String::new()));
    assert!(dir.path().join("cabin.toml").exists());
}

#[test]
fn quiet_does_not_suppress_errors() {
    let dir = TempDir::new().unwrap();
    let assertion = cabin()
        .current_dir(dir.path())
        .args(["clean", "--quiet"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("cabin::workspace::manifest_not_found"),
        "quiet suppressed the failure diagnostic: {stderr}"
    );
}

#[test]
fn quiet_and_verbose_are_rejected_together() {
    for args in [
        ["init", "--quiet", "--verbose"],
        ["-q", "init", "-v"],
        ["-vv", "init", "--quiet"],
    ] {
        let dir = TempDir::new().unwrap();
        cabin()
            .current_dir(dir.path())
            .args(args)
            .args(["--name", "hello"])
            .assert()
            .code(2)
            .stdout("")
            .stderr(predicate::str::contains("--quiet"))
            .stderr(predicate::str::contains("--verbose"));
        assert!(!dir.path().join("cabin.toml").exists());
    }
}

/// A caller may capture what the program prints, so nothing of the
/// build before it is on stdout.
#[test]
fn run_leaves_stdout_to_the_program() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let (stdout, stderr) = run_capture(dir.path(), &["run"]);
    assert_eq!(stdout.replace("\r\n", "\n"), "Hello from Cabin\n");
    for status in ["Compiling hello", "Finished", "Running"] {
        assert!(stderr.contains(status), "no `{status}` in: {stderr}");
    }
}

#[test]
fn a_quiet_run_reports_a_compiler_error_on_stderr() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    dir.child("src/main.cc")
        .write_str("int main() { return undeclared_symbol; }\n")
        .unwrap();
    cabin()
        .current_dir(dir.path())
        .args(["run", "-q"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::contains("undeclared_symbol"));
}

#[test]
fn a_build_names_the_package_it_compiles() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    // The first `packages` in the path is not Cabin's own.
    let (_, stderr) = run_capture(dir.path(), &["build", "--build-dir", "packages/other"]);
    assert!(stderr.contains("Compiling hello v"), "{stderr}");
}

#[test]
fn verbose_build_reports_resolved_context() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    let (stdout, stderr) = run_capture(
        dir.path(),
        &[
            "build",
            "--verbose",
            "--build-dir",
            build_dir.to_str().unwrap(),
        ],
    );
    assert_eq!(stdout, "");
    assert!(stderr.contains("cabin: profile = "));
    assert!(stderr.contains("cabin: build dir = "));
    assert!(stderr.contains("cabin: c++ compiler = "));
    assert!(!stderr.contains("cabin: archiver = "));
}

#[test]
fn very_verbose_build_reports_the_archiver() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    let (_, stderr) = run_capture(
        dir.path(),
        &["build", "-vv", "--build-dir", build_dir.to_str().unwrap()],
    );
    assert!(stderr.contains("cabin: archiver = "));
}

#[test]
fn verbose_build_is_forwarded_to_ninja() {
    for (jobs, flags) in [(&[][..], &["-v"][..]), (&["-j", "2"], &["-j2", "-v"])] {
        let dir = TempDir::new().unwrap();
        write_hello_project(dir.path());
        let record = dir.path().join("ninja.log");
        let assertion = cabin()
            .current_dir(dir.path())
            .env("NINJA", workspace_test_bin("cabin-ninja-fake-ninja"))
            .env("CABIN_FAKE_NINJA_RECORD", &record)
            .args(["b", "--verbose"])
            .args(jobs)
            .assert()
            .success();
        let invocations = read_fake_ninja_argvs(&record);
        assert_eq!(invocations.len(), 1);
        let (given, rest) = invocations[0].split_at(flags.len());
        assert_eq!(given, flags);
        // `-C`, the build directory, `-f` and the files.
        let (directory, files) = rest.split_at(2);
        assert_eq!((&*directory[0], &*files[0]), ("-C", "-f"));
        // The line that announces the run shows what Ninja receives.  Paths
        // are left out: a diagnostic masks parts that look like a token.
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        assert!(
            stderr.lines().any(|line| {
                line.starts_with("cabin: invoking ")
                    && line.contains(&format!(" {} -C ", flags.join(" ")))
                    && line.ends_with(&format!(" {}", files.join(" ")))
            }),
            "{stderr}"
        );
    }
}

#[test]
fn verbose_progress_does_not_corrupt_json_stdout() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let manifest = dir.path().join("cabin.toml");
    let (stdout, _) = run_capture(
        dir.path(),
        &[
            "resolve",
            "--manifest-path",
            manifest.to_str().unwrap(),
            "--format",
            "json",
            "--verbose",
        ],
    );
    serde_json::from_str::<serde_json::Value>(&stdout)
        .expect("resolve stdout should remain valid JSON");
}

#[test]
fn environment_can_enable_verbose_output() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let build_dir = dir.path().join("build");
    let output = cabin()
        .current_dir(dir.path())
        .env("CABIN_TERM_VERBOSE", "1")
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("cabin: profile = "));
}

#[test]
fn invalid_environment_verbosity_is_rejected() {
    let dir = TempDir::new().unwrap();
    let assertion = cabin()
        .current_dir(dir.path())
        .env("CABIN_TERM_VERBOSE", "loud")
        .args(["init", "--name", "hello"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(stderr.contains("invalid CABIN_TERM_VERBOSE value 'loud'"));
}

#[test]
fn invalid_color_is_reported_before_invalid_verbosity() {
    let dir = TempDir::new().unwrap();
    cabin()
        .current_dir(dir.path())
        .env("CABIN_TERM_COLOR", "sometimes")
        .env("CABIN_TERM_VERBOSE", "loud")
        .arg("version")
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid CABIN_TERM_COLOR"))
        .stderr(predicate::str::contains("CABIN_TERM_VERBOSE").not());
}

#[test]
fn the_user_config_sets_verbosity_and_a_broken_one_is_silent_until_read() {
    let dir = TempDir::new().unwrap();
    write_hello_project(dir.path());
    let config_home = TempDir::new().unwrap();
    let config = config_home.child("config.toml");
    let cabin_with_user_config = |args: &[&str]| {
        let mut cmd = cabin_with_config();
        cmd.current_dir(dir.path())
            .env("CABIN_CONFIG_HOME", config_home.path())
            .env("CPPFLAGS", "-DA")
            .args(args);
        cmd.assert()
    };

    config.write_str("[term]\nverbose = true\n").unwrap();
    cabin_with_user_config(&["metadata"])
        .success()
        .stderr(predicate::str::contains("cabin: applying CPPFLAGS (1 arg)"));

    config.write_str("[term\n").unwrap();
    cabin_with_user_config(&["version"])
        .success()
        .stderr(predicate::str::is_empty());
    let refused = cabin_with_user_config(&["metadata"]).failure();
    assert!(stderr_with_wrapping_joined(&refused).contains("config.toml"));
}
