//! End-to-end tests for the `cabin-fmt` library that exercise
//! a real subprocess via the bundled fake formatter binary
//! (`cabin-fmt-fake-formatter`), verifying the library's report
//! contract.
//!
//! Gated on the `test-fake-formatter` feature so the binary
//! the tests need is guaranteed to be built; a standalone
//! `cargo test -p cabinpkg-fmt` (without the feature) compiles
//! this file to nothing and the lib unit tests run on their
//! own.

#![cfg(feature = "test-fake-formatter")]

use std::assert_matches;
use std::ffi::OsString;
use std::path::PathBuf;

use assert_fs::TempDir;
use assert_fs::fixture::ChildPath;
use assert_fs::prelude::*;
use cabin_fmt::{
    ExitStatusKind, FormatError, FormatMode, FormatReport, FormatRequest, run_formatter,
};
use predicates::prelude::*;

fn fake_formatter_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_cabin-fmt-fake-formatter"))
}

#[test]
fn write_mode_appends_sentinel_in_place() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("main.cc");
    file.write_str("int main() { return 0; }\n").unwrap();

    let req = FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: vec![file.to_path_buf()],
        mode: FormatMode::Write,
    };
    let report = run_formatter(&req).unwrap();
    assert_eq!(report, FormatReport::Wrote { files_processed: 1 });

    let body = std::fs::read_to_string(file.path()).unwrap();
    assert!(body.contains("/* FORMATTED */"), "got: {body:?}");
}

#[test]
fn check_mode_reports_clean_when_already_formatted() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("main.cc");
    file.write_str("int main() {}\n/* FORMATTED */\n").unwrap();

    let req = FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: vec![file.to_path_buf()],
        mode: FormatMode::Check,
    };
    let report = run_formatter(&req).unwrap();
    assert_eq!(report, FormatReport::Clean { files_inspected: 1 });
}

#[test]
fn check_mode_reports_needs_formatting_when_dirty() {
    let dir = TempDir::new().unwrap();
    let file = dir.child("main.cc");
    file.write_str("int main() { return 0; }\n").unwrap();

    let req = FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: vec![file.to_path_buf()],
        mode: FormatMode::Check,
    };
    let report = run_formatter(&req).unwrap();
    let FormatReport::NeedsFormatting {
        files_inspected,
        stderr,
    } = report
    else {
        panic!("expected NeedsFormatting, got {report:?}");
    };
    assert_eq!(files_inspected, 1);
    assert!(
        stderr.contains("[-Wclang-format-violations]"),
        "fake formatter should forward its per-file diagnostic, got: {stderr:?}"
    );

    let body = std::fs::read_to_string(file.path()).unwrap();
    assert_eq!(body, "int main() { return 0; }\n");
}

#[test]
fn check_mode_aggregates_mixed_files() {
    let dir = TempDir::new().unwrap();
    let clean = dir.child("clean.cc");
    let dirty = dir.child("dirty.cc");
    clean.write_str("int x = 0;\n/* FORMATTED */\n").unwrap();
    dirty.write_str("int y = 1;\n").unwrap();

    let req = FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: vec![clean.to_path_buf(), dirty.to_path_buf()],
        mode: FormatMode::Check,
    };
    let report = run_formatter(&req).unwrap();
    assert_matches!(
        report,
        FormatReport::NeedsFormatting {
            files_inspected: 2,
            ..
        },
        "expected NeedsFormatting over 2 files, got {report:?}"
    );
}

#[test]
fn check_mode_reports_unreadable_file_as_error_not_needs_formatting() {
    // clang-format exits 1 for an unreadable file, as it does for a
    // formatting violation.
    let dir = TempDir::new().unwrap();
    let missing = dir.child("missing.cc");

    let req = FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: vec![missing.to_path_buf()],
        mode: FormatMode::Check,
    };
    let err = run_formatter(&req).unwrap_err();
    let FormatError::InvocationFailed { status, stderr, .. } = err else {
        panic!("expected InvocationFailed, got {err:?}");
    };
    assert_eq!(status, ExitStatusKind::Code(1));
    assert!(stderr.contains("missing.cc"), "got: {stderr:?}");
}

#[test]
fn check_mode_reports_silent_failure_as_error_not_needs_formatting() {
    // A `CABIN_FMT` wrapper that exits 1 without forwarding
    // clang-format's stderr gives no evidence of a violation.
    let dir = TempDir::new().unwrap();
    let file = dir.child("main.cc");
    file.write_str("int x = 0;\n/* FAIL SILENTLY */\n").unwrap();

    let req = FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: vec![file.to_path_buf()],
        mode: FormatMode::Check,
    };
    let err = run_formatter(&req).unwrap_err();
    let FormatError::InvocationFailed { status, stderr, .. } = err else {
        panic!("expected InvocationFailed, got {err:?}");
    };
    assert_eq!(status, ExitStatusKind::Code(1));
    assert_eq!(stderr, "");
}

/// Whether the formatter complained of each of `files` once.
fn complains_of(stderr: &str, files: &[&ChildPath]) -> bool {
    files.iter().all(|file| {
        let path = file.path().display().to_string();
        stderr.matches(&path).count() == 1
    })
}

#[test]
fn a_violation_and_an_unreadable_file_are_both_shown() {
    let dir = TempDir::new().unwrap();
    let [dirty, missing, other] = ["dirty.cc", "missing.cc", "other.cc"].map(|f| dir.child(f));
    dirty.write_str("int y = 1;\n").unwrap();
    other.write_str("int y = 1;\n").unwrap();
    let req = FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: [&dirty, &missing, &other].map(|f| f.to_path_buf()).into(),
        mode: FormatMode::Check,
    };
    let report = run_formatter(&req).unwrap();
    assert_matches!(
        report,
        FormatReport::NeedsFormatting { files_inspected: 3, stderr }
            if complains_of(&stderr, &[&dirty, &missing, &other])
    );
}

/// Only a check that exits with 1 can mean that a file needs formatting,
/// whatever the formatter prints.
#[test]
fn another_failure_that_mentions_a_violation_is_an_error() {
    let dir = TempDir::new().unwrap();
    let dirty = dir.child("dirty.cc");
    dirty.write_str("int y = 1; /* EXIT 2 */\n").unwrap();
    let missing = dir.child("[-Wclang-format-violations].cc");
    for (mode, file, code) in [
        (FormatMode::Check, dirty, 2),
        (FormatMode::Write, missing, 1),
    ] {
        let req = FormatRequest {
            executable: OsString::from(fake_formatter_path()),
            files: vec![file.to_path_buf()],
            mode,
        };
        let err = run_formatter(&req).unwrap_err();
        assert_matches!(
            err,
            FormatError::InvocationFailed { status, stderr, .. }
                if status == ExitStatusKind::Code(code)
                    && stderr.contains("[-Wclang-format-violations]")
        );
    }
}

#[test]
fn a_file_that_is_named_twice_is_processed_once() {
    let dir = TempDir::new().unwrap();
    let a = dir.child("a.cc");
    let b = dir.child("b.cc");
    a.write_str("x").unwrap();
    b.write_str("y").unwrap();
    let req = |mode| FormatRequest {
        executable: OsString::from(fake_formatter_path()),
        files: vec![b.to_path_buf(), a.to_path_buf(), b.to_path_buf()],
        mode,
    };
    assert_matches!(
        run_formatter(&req(FormatMode::Check)).unwrap(),
        FormatReport::NeedsFormatting { files_inspected: 2, stderr }
            if complains_of(&stderr, &[&a, &b])
    );
    let report = run_formatter(&req(FormatMode::Write)).unwrap();
    assert_eq!(report, FormatReport::Wrote { files_processed: 2 });
    for file in [&a, &b] {
        file.assert(predicate::str::contains("/* FORMATTED */").count(1));
    }
}
