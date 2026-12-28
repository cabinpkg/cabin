use super::*;

#[test]
fn compgen_bash_writes_completion_script_to_stdout() {
    let output = cabin()
        .args(["compgen", "bash"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.is_empty(), "bash completion should be non-empty");
    assert!(stdout.contains("cabin"), "bash completion mentions cabin");
    // Generated completions list every visible subcommand; pick a
    // few stable ones so the assertion is not brittle.
    assert!(stdout.contains("build"));
    assert!(stdout.contains("package"));
}

#[test]
fn compgen_zsh_writes_completion_script_to_stdout() {
    let output = cabin()
        .args(["compgen", "zsh"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.is_empty(), "zsh completion should be non-empty");
    assert!(
        stdout.contains("cabin") || stdout.contains("_cabin"),
        "expected zsh script to reference cabin or _cabin"
    );
}

#[test]
fn compgen_all_writes_files_for_every_supported_shell() {
    let dir = TempDir::new().unwrap();
    let out = dir.path().join("completions");
    cabin()
        .args(["compgen", "--all", "--output-dir"])
        .arg(&out)
        .assert()
        .success();
    for filename in &[
        "cabin.bash",
        "_cabin",
        "cabin.fish",
        "cabin.ps1",
        "cabin.elv",
    ] {
        let path = out.join(filename);
        assert!(path.is_file(), "expected {filename} to exist at {path:?}");
        let body = fs::read(&path).unwrap();
        assert!(!body.is_empty(), "{filename} must be non-empty");
    }
}

#[test]
fn compgen_all_without_output_dir_fails_clearly() {
    cabin()
        .args(["compgen", "--all"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--output-dir"))
        .stderr(predicate::str::contains("--all"));
}

#[test]
fn compgen_invalid_shell_fails() {
    cabin()
        .args(["compgen", "klingon"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("klingon"));
}

#[test]
fn compgen_writes_single_shell_to_output_dir() {
    let dir = TempDir::new().unwrap();
    let out = dir.path().join("completions");
    cabin()
        .args(["compgen", "fish", "--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let path = out.join("cabin.fish");
    assert!(path.is_file());
    let body = fs::read(&path).unwrap();
    assert!(!body.is_empty());
    assert!(!out.join("cabin.bash").exists());
}

/// `/dev/full` fails every write, as a full disk does.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_write_to_stdout_is_an_error() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
        .unwrap();
    for args in [
        vec!["--help"],
        vec!["help", "build"],
        vec!["compgen", "bash"],
        vec!["tree"],
        vec!["metadata", "--format", "json"],
        vec!["version"],
    ] {
        let full = fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let output = super::build_gc::std_command(&cabin())
            .args(&args)
            .current_dir(dir.path())
            .stdout(full)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains("failed to write"), "{args:?}: {stderr}");
    }
}

fn closed_pipe() -> std::io::PipeWriter {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer
}

#[test]
fn a_failed_help_write_reports_the_cause_on_stderr() {
    let output = super::build_gc::std_command(&cabin())
        .args(["--help", "--color", "always"])
        .stdout(closed_pipe())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("\x1b["), "{stderr:?}");
    assert!(
        stderr.trim_end().contains("failed to write to stdout: "),
        "{stderr}"
    );
}

#[test]
fn a_failed_usage_diagnostic_keeps_the_usage_exit_code() {
    let output = super::build_gc::std_command(&cabin())
        .arg("--unknown-option")
        .stderr(closed_pipe())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

#[test]
fn mangen_writes_root_man_page_to_stdout() {
    let output = cabin()
        .args(["mangen"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!stdout.is_empty(), "man page should be non-empty");
    assert!(
        stdout.contains(".TH"),
        "stdout should look like a ROFF man page"
    );
    assert!(stdout.contains("cabin"));
}

#[test]
fn mangen_writes_root_and_subcommand_pages_to_output_dir() {
    let dir = TempDir::new().unwrap();
    let out = dir.path().join("man");
    cabin()
        .args(["mangen", "--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let root = out.join("cabin.1");
    assert!(root.is_file(), "expected cabin.1 at {root:?}");
    let root_body = fs::read_to_string(&root).unwrap();
    assert!(!root_body.is_empty());
    let version_option = r"\fB\-V\fR, \fB\-\-version\fR";
    assert!(root_body.contains(version_option));

    // Subcommands hidden from `cabin --help` also get a page;
    // `all_subcommand_names` is read from clap and includes them.
    for sub in all_subcommand_names() {
        let path = out.join(format!("cabin-{sub}.1"));
        assert!(path.is_file(), "expected cabin-{sub}.1");
        let body = fs::read_to_string(&path).unwrap();
        assert!(
            body.contains(&format!(".TH cabin-{sub} 1"))
                && body.contains(&format!(".SH SYNOPSIS\n\\fBcabin\\-{sub}\\fR ")),
            "cabin-{sub}.1 must be titled and synopsized as cabin-{sub}"
        );
        assert!(!body.contains(version_option), "cabin-{sub}.1");
        // The global options apply to every subcommand, so each page
        // lists them - once.
        for option in [
            r"\fB\-v\fR, \fB\-\-verbose\fR",
            r"\fB\-q\fR, \fB\-\-quiet\fR",
            r"\fB\-\-color\fR",
            r"\fB\-Z\fR",
        ] {
            let entries = body.lines().filter(|l| l.starts_with(option)).count();
            assert_eq!(entries, 1, "cabin-{sub}.1 must list {option} once");
        }
    }
}

/// A page refers to a subcommand as `cabin\-explain\-package(1)`.
#[test]
fn mangen_writes_every_page_a_page_refers_to() {
    let dir = TempDir::new().unwrap();
    let out = dir.path().join("man");
    cabin()
        .args(["mangen", "--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let mut referred = std::collections::BTreeSet::new();
    for page in fs::read_dir(&out).unwrap() {
        let body = fs::read_to_string(page.unwrap().path()).unwrap();
        referred.extend(
            (body.lines().filter_map(|line| line.strip_suffix("(1)")))
                .filter(|name| name.starts_with("cabin"))
                .map(|name| name.replace('\\', "")),
        );
    }
    assert!(referred.contains("cabin-explain-package"), "{referred:?}");
    // `cabin help` prints the help of other commands and has none itself.
    assert!(!referred.contains("cabin-help"), "{referred:?}");
    for name in referred {
        assert!(out.join(format!("{name}.1")).is_file(), "{name}");
    }
}

#[test]
fn mangen_root_page_mentions_known_subcommands() {
    let dir = TempDir::new().unwrap();
    let out = dir.path().join("man");
    cabin()
        .args(["mangen", "--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let body = fs::read_to_string(out.join("cabin.1")).unwrap();
    assert!(body.contains("build"));
    assert!(body.contains("package"));
}
