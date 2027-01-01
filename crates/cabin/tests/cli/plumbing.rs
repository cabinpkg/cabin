//! The internal commands that a build file runs its steps through.

use super::*;

/// `verb` of `file` around a shell script, which finds the file as `$0`.
#[cfg(unix)]
fn around(dir: &Path, verb: &str, file: &str, script: &str) -> Command {
    let mut command = cabin();
    command.current_dir(dir);
    command.args([verb, file, "--", "sh", "-c", script, file]);
    command
}

/// What an archiver would add to, or a compiler's cache would leave in
/// place, is gone when the command starts.  A linker may read its last
/// output.
#[cfg(unix)]
#[test]
fn a_command_starts_without_the_file_it_must_not_see() {
    let dir = TempDir::new().unwrap();
    for (verb, seen) in [
        ("recreate", false),
        ("depfile", false),
        ("gcc-depfile", false),
        ("discard", true),
    ] {
        dir.child("old").write_str("old").unwrap();
        let script = if seen {
            r#"test "$(cat "$0")" = old"#
        } else {
            r#"test ! -e "$0" && echo "a.o: a.c" > "$0""#
        };
        around(dir.path(), verb, "old", script).assert().success();
    }
}

/// Ninja gets the status of the command.
#[cfg(unix)]
#[test]
fn the_status_of_a_failed_command_is_passed_on() {
    let dir = TempDir::new().unwrap();
    for verb in [
        "stamp",
        "recreate",
        "discard",
        "depfile",
        "gcc-depfile",
        "capture",
    ] {
        let mut failed = around(dir.path(), verb, "file", r#": > "$0"; exit 17"#);
        failed.assert().code(17);
        dir.child("file").assert(predicate::path::missing());
    }
}

/// A report is read by another program: what the command says of its run
/// is for the user.
#[cfg(unix)]
#[test]
fn a_captured_report_holds_the_standard_output_alone() {
    let dir = TempDir::new().unwrap();
    dir.child("report").write_str("a longer report\n").unwrap();
    around(dir.path(), "capture", "report", "echo new; echo note >&2")
        .assert()
        .success()
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains("note"));
    dir.child("report").assert("new\n");
}

/// A directory is no file to remove or to write.  A file that has to be
/// gone first is asked for before the command starts.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_prepared_is_an_error() {
    let dir = TempDir::new().unwrap();
    dir.child("taken").create_dir_all().unwrap();
    // `capture` comes last, since it can leave the marker.
    for verb in ["recreate", "depfile", "gcc-depfile", "capture"] {
        around(dir.path(), verb, "taken", ": > started")
            .assert()
            .failure()
            .stderr(predicate::str::contains("taken"));
        dir.child("taken").assert(predicate::path::is_dir());
        if verb != "capture" {
            dir.child("started").assert(predicate::path::missing());
        }
    }
}

/// Anywhere else the name is an argument like any other.
#[test]
fn stamp_is_the_first_argument_and_has_a_command() {
    let dir = TempDir::new().unwrap();
    let inner = assert_cmd::cargo::cargo_bin("cabin");
    let refused = |args: &[&str]| {
        let mut command = cabin();
        command.current_dir(dir.path()).args(args);
        command
    };
    for args in [["--quiet", "stamp"], ["build", "stamp"]] {
        let mut misplaced = refused(&args);
        misplaced.args(["witness", "--"]).arg(&inner).arg("version");
        misplaced.assert().code(2);
        dir.child("witness").assert(predicate::path::missing());
    }
    for args in [&["stamp", "witness"][..], &["stamp", "witness", "--"]] {
        refused(args)
            .assert()
            .code(2)
            .stderr(predicate::str::contains("stamp").and(predicate::str::contains("-- ")));
        dir.child("witness").assert(predicate::path::missing());
    }
}
