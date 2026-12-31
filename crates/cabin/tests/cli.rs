#![allow(
    clippy::needless_raw_string_hashes,
    clippy::too_many_lines,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::doc_markdown,
    clippy::stable_sort_primitive
)]

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::Command;
use assert_fs::TempDir;
use assert_fs::prelude::*;
use cabin::Cli;
use clap::CommandFactory;
use predicates::prelude::*;

mod common;
use common::*;

/// The Cabin version string `cabin --version` / `cabin version`
/// print, sourced from the same `CARGO_PKG_VERSION` the binary
/// reads (the test crate inherits `version.workspace = true`), so a
/// workspace version bump never requires editing version assertions.
const CABIN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// All top-level subcommand names registered with clap,
/// derived from `Cli::command()` so tests never hard-code the
/// list.  The `help` pseudo-subcommand that clap auto-injects
/// is filtered because Cabin never advertises it as a public
/// command. (Internal plumbing like the `cabin stamp` witness
/// writer is dispatched before clap, outside the clap tree
/// entirely, so it never appears here.)
fn all_subcommand_names() -> Vec<String> {
    Cli::command()
        .get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .map(|sub| sub.get_name().to_owned())
        .collect()
}

/// Names of subcommands hidden from `cabin --help` but still
/// reachable through `cabin --list`, shell completions, and
/// per-subcommand man pages.
fn hidden_subcommand_names() -> Vec<String> {
    Cli::command()
        .get_subcommands()
        .filter(|sub| sub.is_hide_set())
        .map(|sub| sub.get_name().to_owned())
        .collect()
}

/// Extract the command-row names from a clap-rendered
/// `--help` payload.  Each row in the `Commands:` block has
/// the shape ` <name><spaces><description>`; this helper
/// returns the `<name>` tokens alone so callers do not have to
/// substring-match against description text.
fn parse_help_commands_block(help: &str) -> Vec<String> {
    let mut in_block = false;
    let mut names = Vec::new();
    for line in help.lines() {
        let trimmed = line.trim_end();
        if trimmed.starts_with("Commands:") {
            in_block = true;
            continue;
        }
        if !in_block {
            continue;
        }
        // The block ends at the first blank line - clap then
        // renders `Options:` (or another section heading).
        if trimmed.is_empty() {
            break;
        }
        // Rows are indented; section headings are not.  Bail
        // defensively if a non-indented line appears before
        // the blank line.
        let Some(content) = line.strip_prefix("  ") else {
            break;
        };
        if let Some(name) = content.split_whitespace().next() {
            names.push(name.to_owned());
        }
    }
    names
}

const VALID_MANIFEST: &str = r#"[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.hello]
type = "executable"
sources = ["src/main.cc"]
"#;

const HELLO_MAIN_CC: &str = r#"#include <iostream>

int main() {
    std::cout << "Hello from Cabin\n";
    return 0;
}
"#;

/// Write the canonical single-package hello fixture at `root`:
/// `VALID_MANIFEST` plus the greeting `src/main.cc`.  The shared
/// starting point for tests that need a loadable (and buildable)
/// package on disk.
fn write_hello_project(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(VALID_MANIFEST)
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/main.cc"))
        .write_str(HELLO_MAIN_CC)
        .unwrap();
}

/// Make `build_dir` the workspace at `workspace`'s, as its first build
/// does, so a fixture's hand-written outputs are cleanable.
fn claim_build_dir(build_dir: &Path, workspace: &Path) {
    fs::create_dir_all(build_dir).unwrap();
    cabin_build::owner::claim(build_dir, workspace).unwrap();
}

/// Like [`write_hello_project`] but with a trivial `src/main.cc`
/// body.  Used by the fmt / tidy tests, which assert on the exact
/// on-disk source bytes rather than the program's behavior.
fn write_minimal_project(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(VALID_MANIFEST)
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/main.cc"))
        .write_str("int main() { return 0; }\n")
        .unwrap();
}

/// A user config `[trust]` table trusting `dir`, for tests whose
/// project config names a package index outside the project.
fn trust_table(dir: &Path) -> String {
    // A JSON string is a TOML basic string, escaped for Windows paths.
    let dir = serde_json::to_string(dir.to_str().unwrap()).unwrap();
    format!("[trust]\nprojects = [{dir}]\n")
}

/// [`cabin()`] with config discovery re-enabled for a single test.
/// The user config home stays pinned to an empty directory; tests
/// that stage a user config point `CABIN_CONFIG_HOME` at their own
/// fixture home.
fn cabin_with_config() -> Command {
    let mut cmd = cabin();
    cmd.env_remove("CABIN_NO_CONFIG");
    cmd
}

fn require_external_tool(name: &str) {
    assert!(
        command_exists(name),
        "external tool `{name}` is required for this test; install it"
    );
}

fn workspace_test_bin(name: &str) -> PathBuf {
    // Cargo puts the binaries of one build side by side; where the test
    // executable itself lives is not a stable layout.
    let candidate = assert_cmd::cargo::cargo_bin("cabin")
        .with_file_name(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        candidate.is_file(),
        "expected test helper binary at {}; build the workspace tests with the matching fake-tool feature enabled",
        candidate.display()
    );
    candidate
}

/// Write a fake tool that, when invoked with any args,
/// prints `stdout` and `stderr` and exits with `status`.  The
/// shell wrapper is used because the CLI invokes
/// `tool --version` directly; staging real compilers would
/// be flaky on different CI hosts.
#[cfg(unix)]
fn fake_tool_with_output(
    dir: &Path,
    name: &str,
    stdout: &str,
    stderr: &str,
    status: i32,
) -> PathBuf {
    let path = dir.join(name);
    let escaped_stdout = stdout.replace('\'', "'\\''");
    let escaped_stderr = stderr.replace('\'', "'\\''");
    write_executable(
        &path,
        &format!(
            r"#!/bin/sh
printf '%s' '{escaped_stdout}'
printf '%s' '{escaped_stderr}' >&2
exit {status}
"
        ),
    );
    path
}

/// Write `body` to `path` as an executable script.  Only the `sh`
/// child opens `path` for writing: a child that another test's thread
/// forks while this process holds it open keeps the descriptor until
/// its own exec, and Linux refuses to exec a file open for writing
/// (ETXTBSY).
#[cfg(unix)]
fn write_executable(path: &Path, body: &str) {
    Command::new("sh")
        .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
        .env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN)
        .args(["-c", r#"printf %s "$2" >"$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(body)
        .assert()
        .success();
}

/// `cabin <args>` on the package or workspace at `dir`, building into
/// `dir/build`.
fn cabin_in(dir: &Path, args: &[&str]) -> Command {
    let mut cmd = cabin();
    cmd.args(args)
        .arg("--manifest-path")
        .arg(dir.join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.join("build"));
    cmd
}

/// Run `cmd`, assert it exits successfully, and parse its stdout as
/// JSON.  For the common case of a test that only needs the parsed
/// value; tests that also inspect the raw stdout (for example to embed
/// it in a failure message) keep the explicit capture-and-parse form.
fn run_json(cmd: &mut Command) -> serde_json::Value {
    let out = cmd.assert().success().get_output().clone();
    serde_json::from_slice(&out.stdout).expect("command stdout should be valid JSON")
}

/// The package names on each path of a `cabin explain package`
/// document.
fn path_names(explained: &serde_json::Value) -> serde_json::Value {
    explained["paths"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| {
            path.as_array()
                .unwrap()
                .iter()
                .map(|step| step["name"].clone())
                .collect()
        })
        .collect::<Vec<serde_json::Value>>()
        .into()
}

/// Build a zip archive at `path` from `entries` (each a
/// `(relative-path, file-body)` pair) and return its lower-case SHA-256
/// hex digest.  Shared by the registry / vendor / artifact-fetch tests
/// that need a real downloadable archive whose checksum they can assert.
fn make_archive(path: &std::path::Path, entries: &[(&str, &str)]) -> String {
    use std::io::Write as _;
    if let Some(parent) = path.parent() {
        assert_fs::fixture::ChildPath::new(parent)
            .create_dir_all()
            .unwrap();
    }
    let f = std::fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(f);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (rel, body) in entries {
        writer.start_file(*rel, options).unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap().flush().unwrap();
    cabin_core::hash::hash_reader(std::fs::File::open(path).unwrap()).unwrap()
}

/// Write a local index entry at `index_dir/{package}.json` for
/// `package`@`version`, with the given dependencies JSON, checksum (a
/// bare hex digest; the `sha256:` prefix is added here), and an archive
/// `source.path`.  The version carries one packaging revision - the
/// checksum's 16-hex prefix - as its current one.  Centralizes the
/// index schema so the registry / resolver / vendor tests share one
/// definition.
fn write_index_entry(
    index_dir: &std::path::Path,
    package: &str,
    version: &str,
    deps_json: &str,
    checksum: &str,
    source_path: &str,
) {
    write_index_entry_of(
        index_dir,
        package,
        version,
        deps_json,
        checksum,
        "archive",
        source_path,
    );
}

/// [`write_index_entry`] for a source of `source_type`: `archive`, or
/// `recipe` for an archive that holds a recipe.
fn write_index_entry_of(
    index_dir: &std::path::Path,
    package: &str,
    version: &str,
    deps_json: &str,
    checksum: &str,
    source_type: &str,
    source_path: &str,
) {
    let revision = &checksum[..16];
    // Escaped, since a Windows absolute path holds backslashes.
    let source_path = serde_json::to_string(source_path).unwrap();
    let body = format!(
        r#"{{
  "schema": 1,
  "name": "{package}",
  "versions": {{
    "{version}": {{
      "license": "MIT",
      "dependencies": {deps_json},
      "yanked": false,
      "revision": "{revision}",
      "revisions": {{
        "{revision}": {{
          "checksum": "sha256:{checksum}",
          "published-at": "2026-01-01T00:00:00Z",
          "source": {{ "type": "{source_type}", "path": {source_path}, "format": "zip" }}
        }}
      }}
    }}
  }}
}}"#
    );
    assert_fs::fixture::ChildPath::new(index_dir.join(format!("{package}.json")))
        .write_str(&body)
        .unwrap();
}

/// Write an `app/` package whose root manifest depends on
/// `fmt = ">=10.0.0 <11.0.0"`.  With `app_main` set, the manifest also
/// declares a `[target.app]` executable linking against `fmt` and
/// `app/src/main.cc` is written with the given body; with `None`
/// the package has no targets (resolver / registry-only tests).
/// Shared by the artifact-fetch, file-registry, and sparse-HTTP
/// test modules.
fn write_app_using_fmt(dir: &Path, app_main: Option<&str>) {
    let manifest = if app_main.is_some() {
        r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["fmt"]
"#
    } else {
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = ">=10.0.0 <11.0.0"
"#
    };
    assert_fs::fixture::ChildPath::new(dir.join("app/cabin.toml"))
        .write_str(manifest)
        .unwrap();
    if let Some(body) = app_main {
        assert_fs::fixture::ChildPath::new(dir.join("app/src/main.cc"))
            .write_str(body)
            .unwrap();
    }
}

/// Like [`write_app_using_fmt`], but the consumer depends on the
/// scoped package `fmtlib/fmt` (a quoted dependency key) and its
/// `deps` shorthand resolves to the dependency's sole library
/// target `fmt`. Publish requires scoped names, so the file-registry
/// and sparse-HTTP fixtures publish `fmtlib/fmt`; the bare-`fmt`
/// helper above is kept for modules that hand-write their index.
fn write_app_using_scoped_fmt(dir: &Path, app_main: Option<&str>) {
    let manifest = if app_main.is_some() {
        r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"fmtlib/fmt" = ">=10.0.0 <11.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["fmtlib/fmt"]
"#
    } else {
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"fmtlib/fmt" = ">=10.0.0 <11.0.0"
"#
    };
    assert_fs::fixture::ChildPath::new(dir.join("app/cabin.toml"))
        .write_str(manifest)
        .unwrap();
    if let Some(body) = app_main {
        assert_fs::fixture::ChildPath::new(dir.join("app/src/main.cc"))
            .write_str(body)
            .unwrap();
    }
}

/// Like [`write_index_entry`] but with a source path no test ever
/// fetches, for index entries that only need to resolve and lock (a
/// revision entry always names its archive, even when nothing reads
/// it).
fn write_index_entry_no_source(
    index_dir: &std::path::Path,
    package: &str,
    version: &str,
    checksum: &str,
) {
    let revision = &checksum[..16];
    let body = format!(
        r#"{{
  "schema": 1,
  "name": "{package}",
  "versions": {{
    "{version}": {{
      "license": "MIT",
      "dependencies": {{}},
      "yanked": false,
      "revision": "{revision}",
      "revisions": {{
        "{revision}": {{
          "checksum": "sha256:{checksum}",
          "published-at": "2026-01-01T00:00:00Z",
          "source": {{ "type": "archive", "path": "unfetched.zip", "format": "zip" }}
        }}
      }}
    }}
  }}
}}"#
    );
    assert_fs::fixture::ChildPath::new(index_dir.join(format!("{package}.json")))
        .write_str(&body)
        .unwrap();
}

#[path = "cli/external_tool_smoke.rs"]
mod external_tool_smoke;

/// Read `metadata` JSON for a manifest path; returns the parsed JSON.
fn run_metadata(manifest_path: &Path) -> serde_json::Value {
    let output = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(manifest_path)
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).expect("stdout should be utf-8");
    serde_json::from_str(&stdout)
        .unwrap_or_else(|err| panic!("expected valid JSON, got error {err} for: {stdout}"))
}

/// Find a package by name in a metadata JSON document.
fn package_in<'a>(meta: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    meta["packages"]
        .as_array()
        .expect("packages must be array")
        .iter()
        .find(|p| p["name"] == name)
        .unwrap_or_else(|| panic!("package {name:?} not found in metadata: {meta}"))
}

// ---------------------------------------------------------------------------
// init / metadata / invalid manifest
// ---------------------------------------------------------------------------

#[test]
fn init_creates_requested_library() {
    let dir = TempDir::new().expect("tempdir should be created");
    cabin()
        .current_dir(dir.path())
        .args(["init", "--name", "hello", "--lib"])
        .assert()
        .success();

    let manifest_path = dir.path().join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path).expect("cabin.toml should be readable");
    assert!(manifest.contains(r#"type = "library""#));
    assert!(dir.path().join(".gitignore").is_file());
}

#[test]
fn stamp_writes_witness_only_on_command_success() {
    // `cabin stamp` (used by the `cabin check` Ninja rule) runs the given
    // command and creates the witness file only when it exits zero - no
    // shell, so build paths with `&` / `|` / `()` never need escaping.
    // The `cabin` binary itself is a portable stand-in: `--version` exits
    // 0, a bogus flag exits non-zero.
    let dir = TempDir::new().expect("tempdir should be created");
    let inner = assert_cmd::cargo::cargo_bin("cabin");

    let stamp = |witness: &Path, flag: &str| {
        let mut helper = cabin();
        helper.arg("stamp").arg(witness).arg("--");
        helper.arg(&inner).arg(flag).assert()
    };

    let ok_stamp = dir.path().join("ok.stamp");
    stamp(&ok_stamp, "--version").success();
    assert!(
        ok_stamp.is_file(),
        "witness must be created when the command succeeds"
    );

    let fail_stamp = dir.path().join("fail.stamp");
    let unremovable = predicate::str::contains("cannot remove");
    stamp(&fail_stamp, "--definitely-not-a-real-flag")
        .failure()
        .stderr(unremovable.clone().not());
    assert!(
        !fail_stamp.exists(),
        "witness must not be created when the command fails"
    );
    // One that stays, here a directory, would pass for that of a success.
    stamp(dir.path(), "--definitely-not-a-real-flag")
        .failure()
        .stderr(unremovable);
}

#[test]
fn recreate_propagates_a_failed_archiver_without_the_old_archive() {
    // `cabin recreate` (used by the archive Ninja rule) removes the
    // previous archive, then runs the archiver; a failing archiver must
    // fail the edge.  The `cabin` binary stands in for the archiver.
    let dir = TempDir::new().expect("tempdir should be created");
    let output = dir.path().join("libfoo.a");
    fs::write(&output, "previous archive").unwrap();
    cabin()
        .arg("recreate")
        .arg(&output)
        .arg("--")
        .arg(assert_cmd::cargo::cargo_bin("cabin"))
        .arg("--definitely-not-a-real-flag")
        .assert()
        .failure();
    assert!(!output.exists(), "the previous archive must be removed");
}

#[test]
fn discard_removes_the_file_of_a_failed_command_only() {
    let dir = TempDir::new().unwrap();
    let output = dir.path().join("app");
    fs::write(&output, "").unwrap();
    let discard = |argument: &str| {
        let mut discard = cabin();
        discard.arg("discard").arg(&output).arg("--");
        let cabin = assert_cmd::cargo::cargo_bin("cabin");
        discard.arg(cabin).arg(argument).assert()
    };
    discard("--version").success();
    assert!(output.exists());
    discard("--definitely-not-a-real-flag").failure();
    assert!(!output.exists());
}

/// Taken for a missing one, it would leave the compile without a record
/// of the headers it read.
#[cfg(unix)]
#[test]
fn a_depfile_that_cannot_be_read_fails_the_compile() {
    let dir = TempDir::new().unwrap();
    for verb in ["depfile", "gcc-depfile"] {
        let depfile = dir.path().join(verb);
        let mut helper = cabin();
        helper.arg(verb).arg(&depfile).args(["--", "mkdir"]);
        let failed = helper.arg(&depfile).assert().failure();
        failed.stderr(predicate::str::contains("failed to read"));
    }
}

/// The command is killed, and what it started goes on, as a linker can
/// without its driver.
#[cfg(unix)]
#[test]
fn a_killed_command_leaves_no_output() {
    let dir = TempDir::new().unwrap();
    let output = dir.path().join("app");
    let written = dir.path().join("written");
    for verb in ["recreate", "discard"] {
        let mut helper = cabin();
        helper.arg(verb).arg(&output).args(["--", "sh", "-c"]);
        helper.arg(r#"(sleep 0.2; echo late > "$0"; echo done > "$1") & kill -9 $$"#);
        helper.args([&output, &written]).assert().failure();
        assert!(!output.exists(), "{verb}");
        fs::remove_file(&written).unwrap();
    }
}

#[test]
fn stamp_command_is_absent_from_the_clap_tree_and_completions() {
    // `cabin stamp` is dispatched before clap, so it must never leak into
    // the user-facing surface: not as a subcommand (and so not in
    // `--list`), and not in generated shell completions.
    for name in all_subcommand_names() {
        assert!(
            name != "stamp" && !name.starts_with("__"),
            "internal command `{name}` must not be a clap subcommand"
        );
    }

    let bash = cabin()
        .args(["compgen", "bash"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let bash = String::from_utf8_lossy(&bash);
    // The old leak was a literal `__check-stamp` subcommand registered on
    // the clap tree; assert the regression is gone. (The `cmd[stamp]=` /
    // `'stamp')` shapes a bash completion uses for a registered
    // subcommand cannot appear because `stamp` is not in the tree.)
    assert!(
        !bash.contains("__check-stamp"),
        "generated completions must not register the internal stamp command"
    );
}

#[test]
fn init_fails_when_manifest_already_exists() {
    let dir = TempDir::new().expect("tempdir should be created");
    let manifest_path = dir.path().join("cabin.toml");
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str("# preexisting cabin.toml\n")
        .unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["init", "--name", "hello"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("cabin.toml already exists"));

    let after = fs::read_to_string(&manifest_path).unwrap();
    assert_eq!(after, "# preexisting cabin.toml\n");
}

#[test]
fn metadata_prints_valid_json_for_single_package() {
    let dir = TempDir::new().expect("tempdir should be created");
    let manifest_path = dir.path().join("cabin.toml");
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(VALID_MANIFEST)
        .unwrap();

    let value = run_metadata(&manifest_path);
    assert_eq!(value.get("workspace"), Some(&serde_json::Value::Null));
    let pkg = package_in(&value, "hello");
    assert_eq!(pkg["version"], "0.1.0");
    assert!(
        pkg.get("language").is_none(),
        "metadata must not surface a package-level language field; got {pkg}"
    );
    assert_eq!(pkg["is_root"], true);
    assert_eq!(pkg["is_primary"], true);
    let targets = pkg["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["name"], "hello");
    assert_eq!(targets[0]["kind"], "executable");
}

#[test]
fn invalid_manifest_fails_with_useful_error() {
    let dir = TempDir::new().expect("tempdir should be created");
    let manifest_path = dir.path().join("cabin.toml");
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(
            r#"[package]
name = "x"
version = [
"#,
        )
        .unwrap();

    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(&manifest_path)
        .assert()
        .failure()
        .stderr(predicate::str::contains("cabin::manifest::parse_error"))
        .stderr(predicate::str::contains("could not parse Cabin manifest"));
}

#[test]
fn metadata_round_trips_default_init_template() {
    let dir = TempDir::new().expect("tempdir should be created");
    cabin()
        .current_dir(dir.path())
        .args(["init", "--name", "round-trip"])
        .assert()
        .success();

    let value = run_metadata(&dir.path().join("cabin.toml"));
    let pkg = package_in(&value, "round-trip");
    assert_eq!(pkg["targets"][0]["kind"], "executable");
}

#[test]
fn new_creates_directory_with_manifest_and_main_cc() {
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("hello");
    cabin()
        .current_dir(parent.path())
        .args(["new", "hello"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Created binary (application) `hello` package",
        ));

    assert!(target.is_dir(), "target directory should exist");
    let manifest = fs::read_to_string(target.join("cabin.toml")).unwrap();
    assert!(manifest.contains("[package]"));
    assert!(manifest.contains(r#"name = "hello""#));
    assert!(manifest.contains(r#"cxx-standard = "c++17""#));
    assert!(manifest.contains("[target.hello]"));

    let main_cc = target.join("src").join("main.cc");
    assert!(main_cc.is_file(), "src/main.cc should exist");
    let main_contents = fs::read_to_string(&main_cc).unwrap();
    assert!(main_contents.contains("int main"));
}

#[test]
fn new_uses_path_component_as_default_name() {
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("derived-name");
    cabin()
        .current_dir(parent.path())
        .args(["new", "derived-name"])
        .assert()
        .success();

    let manifest = fs::read_to_string(target.join("cabin.toml")).unwrap();
    assert!(manifest.contains(r#"name = "derived-name""#));
    assert!(manifest.contains("[target.derived-name]"));
}

#[test]
fn new_supports_explicit_name_override() {
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("dir-name");
    cabin()
        .current_dir(parent.path())
        .args(["new", "dir-name", "--name", "override"])
        .assert()
        .success();

    let manifest = fs::read_to_string(target.join("cabin.toml")).unwrap();
    assert!(manifest.contains(r#"name = "override""#));
    assert!(manifest.contains("[target.override]"));
}

#[test]
fn new_fails_when_destination_already_exists() {
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("preexisting");
    fs::create_dir(&target).unwrap();
    let preexisting_file = target.join("user-file.txt");
    assert_fs::fixture::ChildPath::new(&preexisting_file)
        .write_str("user content\n")
        .unwrap();

    cabin()
        .current_dir(parent.path())
        .args(["new", "preexisting"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"))
        .stderr(predicate::str::contains("cabin init"));

    assert!(target.is_dir(), "destination should be left intact");
    let after = fs::read_to_string(&preexisting_file).unwrap();
    assert_eq!(after, "user content\n");
    assert!(
        !target.join("cabin.toml").exists(),
        "no manifest should have been written"
    );
}

#[test]
fn new_rejects_name_with_whitespace() {
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("bad");
    cabin()
        .current_dir(parent.path())
        .args(["new", "bad", "--name", "foo bar"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("must not contain whitespace"));
    assert!(
        !target.exists(),
        "directory should be cleaned up on validation failure"
    );
}

/// A name inferred from the directory is lowercased; the directory
/// keeps its spelling.
#[test]
fn new_lowercases_a_mixed_case_directory_name() {
    let parent = TempDir::new().expect("tempdir should be created");
    cabin()
        .current_dir(parent.path())
        .args(["new", "Boa"])
        .assert()
        .success();
    let manifest = fs::read_to_string(parent.path().join("Boa").join("cabin.toml")).unwrap();
    assert!(manifest.contains(r#"name = "boa""#), "{manifest}");
    assert!(manifest.contains("[target.boa]"), "{manifest}");
}

/// An explicit `--name` is never lowercased: it is rejected with the
/// lowercase spelling as the suggestion.
#[test]
fn new_rejects_a_mixed_case_explicit_name() {
    let parent = TempDir::new().expect("tempdir should be created");
    cabin()
        .current_dir(parent.path())
        .args(["new", "dir", "--name", "Boa"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("`[a-z0-9][a-z0-9_-]*`"))
        .stderr(predicate::str::contains(r#"did you mean "boa"?"#));
    assert!(!parent.path().join("dir").exists());
}

#[test]
fn new_fails_when_parent_does_not_exist() {
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("missing").join("hello");
    cabin()
        .current_dir(parent.path())
        .args(["new"])
        .arg(&target)
        .assert()
        .failure()
        .stderr(predicate::str::contains("parent directory"))
        .stderr(predicate::str::contains("does not exist"));
    assert!(!target.exists());
}

#[test]
fn new_and_init_reject_conflicting_scaffold_kinds() {
    let parent = TempDir::new().expect("tempdir should be created");
    cabin()
        .current_dir(parent.path())
        .args(["init", "--bin", "--lib"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--bin").and(predicate::str::contains("--lib")));

    let target = parent.path().join("either");
    cabin()
        .current_dir(parent.path())
        .args(["new", "either", "--bin", "--lib"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--bin").and(predicate::str::contains("--lib")));
    assert!(
        !target.exists(),
        "no directory should be created on conflict"
    );
}

#[test]
fn new_lib_builds_successfully() {
    require_cxx_build_tools();
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("buildlib");
    cabin()
        .current_dir(parent.path())
        .args(["new", "buildlib", "--lib"])
        .assert()
        .success();

    let build_dir = target.join("build");
    cabin()
        .current_dir(&target)
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();

    let lib_path = build_dir
        .join("dev")
        .join("packages")
        .join("buildlib")
        .join(host_static_lib("buildlib"));
    assert!(
        lib_path.is_file(),
        "expected library archive at {lib_path:?}"
    );
}

#[test]
fn new_bin_runs_through_short_alias() {
    require_cxx_build_tools();
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("hello_world");
    cabin()
        .current_dir(parent.path())
        .args(["new", "hello_world"])
        .assert()
        .success();

    let build_dir = target.join("build");
    let output = cabin()
        .current_dir(&target)
        .args(["r", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        stdout.contains("Hello from Cabin"),
        "`cabin new` -> `cabin r` should print the scaffold greeting, got: {stdout}"
    );
}

#[test]
fn new_verbose_lists_created_files() {
    let parent = TempDir::new().expect("tempdir should be created");
    let target = parent.path().join("verb");
    let output = cabin()
        .current_dir(parent.path())
        .args(["new", "verb", "--lib", "--verbose"])
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("cabin: wrote cabin.toml"),
        "verbose stderr missing cabin.toml: {stderr}"
    );
    assert!(
        stderr.contains("cabin: wrote include/verb/verb.hpp"),
        "verbose stderr missing header path: {stderr}"
    );
    assert!(
        stderr.contains("cabin: wrote src/verb.cc"),
        "verbose stderr missing source path: {stderr}"
    );
    assert!(
        stderr.contains("cabin: wrote .gitignore"),
        "verbose stderr missing .gitignore: {stderr}"
    );
    assert!(target.join("cabin.toml").exists());
}

// ---------------------------------------------------------------------------
// global verbosity (-v / --verbose / -q / --quiet)
// ---------------------------------------------------------------------------

#[path = "cli/verbosity.rs"]
mod verbosity;

// ---------------------------------------------------------------------------
// cabin clean
// ---------------------------------------------------------------------------

#[path = "cli/clean_cmd.rs"]
mod clean_cmd;

// ---------------------------------------------------------------------------
// cabin add / cabin remove
// ---------------------------------------------------------------------------

#[path = "cli/add_cmd.rs"]
mod add_cmd;

#[path = "cli/remove_cmd.rs"]
mod remove_cmd;

// ---------------------------------------------------------------------------
// single-package builds
// ---------------------------------------------------------------------------

/// Set up a hello-world C++ package in `dir` and build it into
/// `dir/build` with `extra_args`.
fn build_simple_executable(dir: &Path, extra_args: &[&str]) {
    write_hello_project(dir);

    let build_dir = dir.join("build");
    let mut cmd = cabin();
    cmd.current_dir(dir).arg("build");
    cmd.args(extra_args);
    cmd.arg("--build-dir").arg(&build_dir);
    cmd.assert().success();
}

#[test]
fn build_writes_ninja_and_compile_commands_for_simple_executable() {
    require_cxx_build_tools();

    let dir = TempDir::new().unwrap();
    build_simple_executable(dir.path(), &[]);

    let build_dir = dir.path().join("build");
    let pkg_dir = build_dir.join("dev").join("packages").join("hello");
    assert!(build_dir.join("dev").join("build.ninja").is_file());
    assert!(
        build_dir
            .join("dev")
            .join("compile_commands.json")
            .is_file()
    );
    assert!(
        pkg_dir.join(host_exe("hello")).is_file(),
        "executable should exist"
    );

    let output = std::process::Command::new(pkg_dir.join("hello"))
        .output()
        .expect("running hello should succeed");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Hello from Cabin"), "got: {stdout}");
}

#[test]
fn compile_commands_json_contains_expected_fields() {
    require_cxx_build_tools();

    let dir = TempDir::new().unwrap();
    build_simple_executable(dir.path(), &[]);

    let cc_path = dir
        .path()
        .join("build")
        .join("dev")
        .join("compile_commands.json");
    let body = fs::read_to_string(&cc_path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).expect("must be valid JSON");
    let arr = value.as_array().expect("must be array");
    assert_eq!(arr.len(), 1);
    let entry = &arr[0];
    assert!(entry["file"].as_str().unwrap().ends_with("src/main.cc"));
    assert!(
        entry["output"]
            .as_str()
            .unwrap()
            .ends_with(&host_path(&format!("src/main.cc.{}", host_obj_ext())))
    );
    let arguments = entry["arguments"].as_array().unwrap();
    assert!(arguments.iter().any(|arg| arg == host_std_cxx_flag()));
    assert!(
        arguments
            .iter()
            .any(|arg| arg.as_str().unwrap().contains("src/main.cc"))
    );
}

#[test]
fn build_links_executable_against_same_package_library() {
    require_cxx_build_tools();

    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "hello"
version = "0.1.0"
cxx-standard = "c++17"

[target.greet]
type = "library"
sources = ["src/greet.cc"]
include-dirs = ["include"]

[target.hello]
type = "executable"
sources = ["src/main.cc"]
deps = ["greet"]
"#;
    let header = "#pragma once\nvoid greet();\n";
    let lib_src = r#"#include <iostream>
#include "greet.h"
void greet() { std::cout << "hello from greet\n"; }
"#;
    let main_src = "#include \"greet.h\"\nint main() { greet(); return 0; }\n";

    dir.child("cabin.toml").write_str(manifest).unwrap();
    dir.child("include/greet.h").write_str(header).unwrap();
    dir.child("src/greet.cc").write_str(lib_src).unwrap();
    dir.child("src/main.cc").write_str(main_src).unwrap();

    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .success();

    let pkg_dir = build_dir.join("dev").join("packages").join("hello");
    assert!(pkg_dir.join(host_static_lib("greet")).is_file());
    assert!(pkg_dir.join(host_exe("hello")).is_file());

    let output = std::process::Command::new(pkg_dir.join(host_exe("hello")))
        .output()
        .expect("running hello should succeed");
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello from greet"));
}

#[test]
fn release_flag_changes_compile_commands() {
    require_cxx_build_tools();

    let dir = TempDir::new().unwrap();
    build_simple_executable(dir.path(), &["--release"]);

    let release_dir = dir.path().join("build").join("release");
    let body = fs::read_to_string(release_dir.join("compile_commands.json"))
        .expect("compile_commands.json should be readable");
    let release_opt = host_release_opt_flag();
    let ndebug = host_define_ndebug_flag();
    let no_opt = host_no_opt_flag();
    assert!(
        body.contains(release_opt),
        "expected {release_opt} in: {body}"
    );
    assert!(body.contains(ndebug), "expected {ndebug} in: {body}");
    assert!(!body.contains(no_opt), "did not expect {no_opt} in: {body}");

    let ninja_body = fs::read_to_string(release_dir.join("build.ninja")).unwrap();
    assert!(ninja_body.contains(release_opt));
    assert!(ninja_body.contains(ndebug));
}

#[test]
fn cabin_build_target_takes_a_platform_triple_not_a_manifest_target() {
    cabin()
        .args(["build", "--target", "foo"])
        .assert()
        .failure()
        .code(2)
        .stderr(predicate::str::contains("malformed target triple \"foo\""));
}

#[test]
fn target_dependency_cycle_fails_with_clear_error() {
    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "cyc"
version = "0.1.0"
cxx-standard = "c++17"

[target.a]
type = "library"
sources = ["a.cc"]
deps = ["b"]

[target.b]
type = "library"
sources = ["b.cc"]
deps = ["a"]
"#;
    dir.child("cabin.toml").write_str(manifest).unwrap();
    dir.child("a.cc").write_str("// a\n").unwrap();
    dir.child("b.cc").write_str("// b\n").unwrap();

    let build_dir = dir.path().join("build");
    cabin()
        .current_dir(dir.path())
        .args(["build", "--build-dir"])
        .arg(&build_dir)
        .assert()
        .failure()
        .stderr(predicate::str::contains("dependency cycle"));
}

// ---------------------------------------------------------------------------
// local path dependencies, workspaces, qualified targets
// ---------------------------------------------------------------------------

const GREET_HEADER: &str = "#pragma once\nvoid greet();\n";
const GREET_SRC: &str = r#"#include <iostream>
#include "greet.h"
void greet() { std::cout << "hello from greet\n"; }
"#;
const APP_MAIN: &str = "#include \"greet.h\"\nint main() { greet(); return 0; }\n";

/// Build the canonical app-depends-on-greet layout in `root`.
fn write_path_dep_project(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("greet/cabin.toml"))
        .write_str(
            r#"[package]
name = "greet"
version = "0.1.0"
cxx-standard = "c++17"

[target.greet]
type = "library"
sources = ["src/greet.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("greet/include/greet.h"))
        .write_str(GREET_HEADER)
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("greet/src/greet.cc"))
        .write_str(GREET_SRC)
        .unwrap();

    assert_fs::fixture::ChildPath::new(root.join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
greet = { path = "../greet" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["greet"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("app/src/main.cc"))
        .write_str(APP_MAIN)
        .unwrap();
}

#[test]
fn build_with_local_path_dependency_builds_executable() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_path_dep_project(dir.path());

    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();

    let app_pkg_dir = build_dir.join("dev").join("packages").join("app");
    let greet_pkg_dir = build_dir.join("dev").join("packages").join("greet");
    assert!(build_dir.join("dev").join("build.ninja").is_file());
    assert!(
        build_dir
            .join("dev")
            .join("compile_commands.json")
            .is_file()
    );
    assert!(greet_pkg_dir.join(host_static_lib("greet")).is_file());
    assert!(
        app_pkg_dir.join(host_exe("app")).is_file(),
        "app executable missing"
    );

    let output = std::process::Command::new(app_pkg_dir.join(host_exe("app")))
        .output()
        .expect("running app should succeed");
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello from greet"));
}

#[test]
fn metadata_includes_local_path_dependency() {
    let dir = TempDir::new().unwrap();
    write_path_dep_project(dir.path());

    let value = run_metadata(&dir.path().join("app/cabin.toml"));
    assert_eq!(value.get("workspace"), Some(&serde_json::Value::Null));
    let app = package_in(&value, "app");
    let greet = package_in(&value, "greet");
    let app_deps = app["dependencies"].as_array().unwrap();
    assert_eq!(app_deps.len(), 1);
    assert_eq!(app_deps[0]["name"], "greet");
    assert_eq!(app_deps[0]["kind"], "path");
    assert!(app_deps[0]["path"].as_str().unwrap().ends_with("greet"));
    // The dep package is loaded too.
    assert!(
        greet["targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "greet")
    );
    // Only `app` is primary; greet is pulled in as a dep.
    assert_eq!(app["is_primary"], true);
    assert_eq!(greet["is_primary"], false);
}

#[test]
fn compile_commands_includes_dependency_sources() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_path_dep_project(dir.path());

    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();

    let cc: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(build_dir.join("dev").join("compile_commands.json")).unwrap(),
    )
    .unwrap();
    let arr = cc.as_array().unwrap();
    let files: Vec<String> = arr
        .iter()
        .map(|e| e["file"].as_str().unwrap().to_owned())
        .collect();
    // The compile-commands `file` field mixes separators on
    // Windows (backslash package-root boundary, forward-slash
    // manifest-relative source tail), so normalize to `/` before
    // matching the forward-slash expected suffix.
    let normalized: Vec<String> = files.iter().map(|f| f.replace('\\', "/")).collect();
    assert!(normalized.iter().any(|f| f.ends_with("greet/src/greet.cc")));
    assert!(normalized.iter().any(|f| f.ends_with("app/src/main.cc")));
}

#[test]
fn workspace_metadata_lists_members() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    dir.child("packages/a/cabin.toml")
        .write_str(
            r#"[package]
name = "a"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("packages/b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"
"#,
        )
        .unwrap();
    let value = run_metadata(&dir.path().join("cabin.toml"));
    let ws = &value["workspace"];
    assert!(!ws.is_null(), "workspace section missing in {value}");
    let members = ws["members"].as_array().unwrap();
    let names: Vec<&str> = members.iter().map(|m| m.as_str().unwrap()).collect();
    assert!(names.contains(&"a"));
    assert!(names.contains(&"b"));
}

#[test]
fn package_dependency_cycle_fails_with_clear_error() {
    let dir = TempDir::new().unwrap();
    dir.child("a/cabin.toml")
        .write_str(
            r#"[package]
name = "a"
version = "0.1.0"

[dependencies]
b = { path = "../b" }
"#,
        )
        .unwrap();
    dir.child("b/cabin.toml")
        .write_str(
            r#"[package]
name = "b"
version = "0.1.0"

[dependencies]
a = { path = "../a" }
"#,
        )
        .unwrap();

    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("a/cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("package dependency cycle"));
}

#[test]
fn duplicate_workspace_package_names_fail() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]
"#,
        )
        .unwrap();
    dir.child("packages/a/cabin.toml")
        .write_str(
            r#"[package]
name = "shared"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("packages/b/cabin.toml")
        .write_str(
            r#"[package]
name = "shared"
version = "0.2.0"
"#,
        )
        .unwrap();

    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("duplicate package name"));
}

#[test]
fn dependency_name_mismatch_fails_with_clear_error() {
    let dir = TempDir::new().unwrap();
    dir.child("greet/cabin.toml")
        .write_str(
            r#"[package]
name = "actually-hello"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
greet = { path = "../greet" }
"#,
        )
        .unwrap();

    cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "dependency aliases are not supported",
        ));
}

// ---------------------------------------------------------------------------
// versioned dependencies, local JSON index, and `cabin resolve`
// ---------------------------------------------------------------------------

const FMT_INDEX: &str = r#"{
  "schema": 1,
  "name": "fmt",
  "versions": {
    "10.2.1": { "license": "MIT", "dependencies": {}, "yanked": false, "revision": "0123456789abcdef", "revisions": { "0123456789abcdef": { "checksum": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "published-at": "2026-01-01T00:00:00Z", "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" } } } },
    "10.1.0": { "license": "MIT", "dependencies": {}, "yanked": false, "revision": "fedcba9876543210", "revisions": { "fedcba9876543210": { "checksum": "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210", "published-at": "2026-01-01T00:00:00Z", "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" } } } }
  }
}"#;

const SPDLOG_INDEX: &str = r#"{
  "schema": 1,
  "name": "spdlog",
  "versions": {
    "1.13.0": {
      "license": "MIT",
      "dependencies": { "fmt": ">=10.0.0 <11.0.0" },
      "yanked": false,
      "revision": "aaaaaaaaaaaaaaaa",
      "revisions": {
        "aaaaaaaaaaaaaaaa": {
          "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
          "published-at": "2026-01-01T00:00:00Z",
          "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" }
        }
      }
    }
  }
}"#;

#[test]
fn resolve_succeeds_for_direct_dependency() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json").write_str(FMT_INDEX).unwrap();

    let output = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Resolved dependencies for app 0.1.0"));
    assert!(stdout.contains("fmt 10.2.1"), "stdout: {stdout}");
}

#[test]
fn resolve_emits_valid_json() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json").write_str(FMT_INDEX).unwrap();

    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(dir.path().join("index"))
            .args(["--format", "json"]),
    );
    assert_eq!(value["root"]["name"], "app");
    assert_eq!(value["root"]["version"], "0.1.0");
    let packages = value["packages"].as_array().unwrap();
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0]["name"], "fmt");
    assert_eq!(packages[0]["version"], "10.2.1");
    assert_eq!(packages[0]["source"], "index");
}

#[test]
fn resolve_handles_transitive_dependency() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"spdlog = "^1.13.0""#);
    dir.child("index/fmt.json").write_str(FMT_INDEX).unwrap();
    dir.child("index/spdlog.json")
        .write_str(SPDLOG_INDEX)
        .unwrap();

    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(dir.path().join("index"))
            .args(["--format", "json"]),
    );
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"spdlog"));
    assert!(names.contains(&"fmt"));
}

#[test]
fn resolve_skips_yanked_versions() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    let yanked_index = r#"{
        "schema": 1,
        "name": "fmt",
        "versions": {
            "10.2.1": { "license": "MIT", "dependencies": {}, "yanked": true },
            "10.1.0": { "license": "MIT", "dependencies": {}, "yanked": false }
        }
    }"#;
    dir.child("index/fmt.json").write_str(yanked_index).unwrap();

    let output = cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("fmt 10.1.0"), "stdout: {stdout}");
    assert!(!stdout.contains("fmt 10.2.1"));
}

#[test]
fn resolve_reports_conflict_clearly() {
    let dir = TempDir::new().unwrap();
    let manifest = r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
fmt = "^10"
spdlog = "*"
"#;
    dir.child("app/cabin.toml").write_str(manifest).unwrap();
    // spdlog 1.0 wants fmt >=11; fmt only has 10.x available, so conflict.
    dir.child("index/fmt.json")
        .write_str(
            r#"{
            "schema": 1,
            "name": "fmt",
            "versions": { "10.2.1": { "license": "MIT", "dependencies": {} } }
        }"#,
        )
        .unwrap();
    dir.child("index/spdlog.json")
        .write_str(
            r#"{
            "schema": 1,
            "name": "spdlog",
            "versions": {
                "1.0.0": { "license": "MIT", "dependencies": { "fmt": ">=11, <12" } }
            }
        }"#,
        )
        .unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("dependency resolution failed"));
}

/// With versioned deps and no index source configured, resolution
/// targets the default hosted registry.  `--offline` makes that
/// observable without network traffic: the error names the default URL.
#[test]
fn resolve_without_index_source_defaults_to_the_hosted_registry() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = "^10""#);

    let assertion = cabin()
        .args(["resolve", "--offline", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("`https://registry.cabinpkg.com/`"),
        "expected the default registry in the offline error: {stderr}"
    );
}

/// `--frozen` with versioned deps and no index source may not ask the
/// default registry, of which nothing is saved.  (The lockfile is
/// created first from a local index - without one, the missing-lockfile
/// error fires before index selection.)
#[test]
fn resolve_frozen_without_index_source_does_not_ask_the_default_registry() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = "^10""#);
    dir.child("index/fmt.json")
        .write_str(
            r#"{ "schema": 1, "name": "fmt", "versions": { "10.2.1": { "license": "MIT", "dependencies": {} } } }"#,
        )
        .unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success();

    let assertion = cabin()
        .args(["resolve", "--frozen", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("not use the network") && stderr.contains("https://registry.cabinpkg.com"),
        "expected the frozen refusal to name the default registry: {stderr}"
    );
}

/// The default registry only materializes when versioned deps force
/// an index: a dep-less project keeps working offline (and frozen)
/// with nothing configured.
#[test]
fn offline_and_frozen_stay_usable_without_versioned_deps() {
    let dir = TempDir::new().unwrap();
    dir.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
"#,
        )
        .unwrap();
    for flag in ["--offline", "--frozen"] {
        cabin()
            .args(["resolve", flag, "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .assert()
            .success()
            .stdout(predicate::str::contains("no versioned dependencies"));
    }
}

#[test]
fn resolve_missing_package_fails_clearly() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"missing-pkg = "^1""#);
    dir.child("index/fmt.json")
        .write_str(r#"{ "schema": 1, "name": "fmt", "versions": {} }"#)
        .unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("missing-pkg"));
}

/// The build pipeline shares the default-registry fallback: with a
/// versioned dep and no index source, `cabin build --offline`
/// names the default registry, of which nothing is saved.
#[test]
fn build_with_versioned_dependency_defaults_to_the_hosted_registry() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = "^10""#);
    dir.child("app/src/main.cc")
        .write_str(HELLO_MAIN_CC)
        .unwrap();
    // Add a target so the build would otherwise have something to do.
    let manifest = r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
fmt = "^10"

[target.app]
type = "executable"
sources = ["src/main.cc"]
"#;
    dir.child("app/cabin.toml").write_str(manifest).unwrap();

    let build_dir = dir.path().join("build");
    let assertion = cabin()
        .args(["build", "--offline", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("`https://registry.cabinpkg.com/`"),
        "expected the default registry in the offline error: {stderr}"
    );
}

#[test]
fn metadata_records_versioned_dependency() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);

    let value = run_metadata(&dir.path().join("app/cabin.toml"));
    let app = package_in(&value, "app");
    let deps = app["dependencies"].as_array().unwrap();
    assert_eq!(deps.len(), 1);
    assert_eq!(deps[0]["name"], "fmt");
    assert_eq!(deps[0]["kind"], "version");
    assert!(
        deps[0]["requirement"]
            .as_str()
            .unwrap()
            .contains(">=10.0.0")
    );
}

#[test]
fn resolve_with_no_versioned_deps_succeeds() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "alone"
version = "0.1.0"
"#,
        )
        .unwrap();
    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .args(["--format", "json"]),
    );
    assert_eq!(value["root"]["name"], "alone");
    assert_eq!(value["packages"].as_array().unwrap().len(), 0);
}

// ---------------------------------------------------------------------------
// lockfile + `cabin update`
// ---------------------------------------------------------------------------

const FMT_INDEX_TWO_VERSIONS: &str = r#"{
  "schema": 1,
  "name": "fmt",
  "versions": {
    "10.2.0": { "license": "MIT", "dependencies": {}, "yanked": false, "revision": "bbbbbbbbbbbbbbbb", "revisions": { "bbbbbbbbbbbbbbbb": { "checksum": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "published-at": "2026-01-01T00:00:00Z", "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" } } } },
    "10.1.0": { "license": "MIT", "dependencies": {}, "yanked": false, "revision": "cccccccccccccccc", "revisions": { "cccccccccccccccc": { "checksum": "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc", "published-at": "2026-01-01T00:00:00Z", "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" } } } }
  }
}"#;

const FMT_INDEX_OLDER_ONLY: &str = r#"{
  "schema": 1,
  "name": "fmt",
  "versions": {
    "10.1.0": { "license": "MIT", "dependencies": {}, "yanked": false, "revision": "cccccccccccccccc", "revisions": { "cccccccccccccccc": { "checksum": "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc", "published-at": "2026-01-01T00:00:00Z", "source": { "type": "archive", "path": "unfetched.zip", "format": "zip" } } } }
  }
}"#;

fn write_app_with_dep(dir: &Path, dep: &str) {
    assert_fs::fixture::ChildPath::new(dir.join("app/cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
{dep}
"#
        ))
        .unwrap();
}

#[test]
fn resolve_writes_lockfile() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success();

    let lock_path = dir.path().join("app/cabin.lock");
    assert!(lock_path.is_file(), "cabin.lock should exist");
    let body = fs::read_to_string(&lock_path).unwrap();
    assert!(body.contains("version = 1"));
    assert!(body.contains(r#"name = "fmt""#));
    assert!(body.contains(r#"version = "10.2.0""#));
    assert!(body.contains(r#"source = "index""#));
}

#[test]
fn resolve_is_deterministic_across_runs() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    let manifest = dir.path().join("app/cabin.toml");
    let index = dir.path().join("index");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();
    let first = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();
    let second = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert_eq!(first, second);
}

#[test]
fn resolve_prefers_existing_lockfile() {
    // First, resolve against an index that only has 10.1.0; the
    // lockfile pins 10.1.0.  Then add 10.2.0 to the index and resolve
    // again; the lockfile should keep 10.1.0.
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    let index_dir = dir.path().join("index");
    assert_fs::fixture::ChildPath::new(index_dir.join("fmt.json"))
        .write_str(FMT_INDEX_OLDER_ONLY)
        .unwrap();

    let manifest = dir.path().join("app/cabin.toml");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index_dir)
        .assert()
        .success();

    // Add 10.2.0 to the index.
    assert_fs::fixture::ChildPath::new(index_dir.join("fmt.json"))
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index_dir)
        .assert()
        .success();

    let body = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert!(
        body.contains(r#"version = "10.1.0""#),
        "lockfile body: {body}"
    );
    assert!(!body.contains(r#"version = "10.2.0""#));
}

#[test]
fn cabin_update_refreshes_lockfile() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    let index_dir = dir.path().join("index");
    assert_fs::fixture::ChildPath::new(index_dir.join("fmt.json"))
        .write_str(FMT_INDEX_OLDER_ONLY)
        .unwrap();

    let manifest = dir.path().join("app/cabin.toml");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index_dir)
        .assert()
        .success();
    let before = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert!(before.contains(r#"version = "10.1.0""#));

    assert_fs::fixture::ChildPath::new(index_dir.join("fmt.json"))
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["update", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index_dir)
        .assert()
        .success();
    let after = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert!(after.contains(r#"version = "10.2.0""#), "after: {after}");
}

#[test]
fn locked_fails_when_lockfile_missing() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["resolve", "--locked", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--locked"))
        .stderr(predicate::str::contains("does not exist"));
}

/// Pins a known modification time so a later check can tell "not
/// rewritten" from "rewritten with the same bytes".
fn pin_mtime(path: &Path) -> std::time::SystemTime {
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    stamp
}

// Frozen manifests from examples/<name> at tag 0.18.0 (d9e70bf11872).
// The 0.18.0 release binary wrote each lock with `cabin resolve --offline
// --index-path <index>` against these synthetic entries, before the index
// required license and before the addition of zlib 1.3.2.
#[test]
fn replay_0_18_0_manifests_and_locks_offline() {
    let dir = TempDir::new().unwrap();
    let index = dir.child("index");
    write_index_entry(
        index.path(),
        "cabin-ports/libpng",
        "1.6.59",
        r#"{"cabin-ports/zlib":"^1.3"}"#,
        &"a".repeat(64),
        "unfetched.zip",
    );
    write_index_entry_no_source(index.path(), "cabin-ports/fmt", "12.2.0", &"c".repeat(64));
    let zlib = "cabin-ports/zlib";
    let entry = index.child("cabin-ports/zlib.json");
    let read = || serde_json::from_slice::<serde_json::Value>(&fs::read(&entry).unwrap()).unwrap();
    write_index_entry_no_source(index.path(), zlib, "1.3.1", &"b".repeat(64));
    let mut versions = read();
    write_index_entry_no_source(index.path(), zlib, "1.3.2", &"d".repeat(64));
    versions["versions"]["1.3.2"] = read()["versions"]["1.3.2"].take();
    entry.write_str(&versions.to_string()).unwrap();

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/0.18.0");
    let resolve = |project: &Path, flags: &[&str]| {
        run_json(
            cabin()
                .current_dir(project)
                .args(["resolve", "--offline", "--format", "json", "--index-path"])
                .arg(index.path())
                .args(flags),
        )
    };
    let replay = |name: &str, source: &str| {
        let fixture = fixtures.join(name);
        let project = dir.child(name);
        project.copy_from(&fixture, &["*"]).unwrap();
        let lock = project.child("cabin.lock");
        let stamp = pin_mtime(&lock);
        let manifest = project.child("cabin.toml");
        let meta = run_metadata(&manifest);
        assert_eq!(package_in(&meta, name)["targets"][0]["sources"][0], source);
        let result = resolve(&project, &["--locked"]);
        assert_eq!(result["root"]["name"], name);
        assert_eq!(
            fs::read(&lock).unwrap(),
            fs::read(fixture.join("cabin.lock")).unwrap()
        );
        assert_eq!(lock.metadata().unwrap().modified().unwrap(), stamp);
        (meta, result)
    };
    let (_, cpp) = replay("fmt-usage", "src/main.cc");
    assert_eq!(package_in(&cpp, "cabin-ports/fmt")["version"], "12.2.0");
    let (meta, c) = replay("png-info", "src/main.c");
    assert_eq!(
        package_in(&meta["lockfile"], "cabin-ports/libpng")["dependencies"],
        serde_json::json!([zlib])
    );
    assert_eq!(package_in(&c, "cabin-ports/libpng")["version"], "1.6.59");
    assert_eq!(package_in(&c, zlib)["version"], "1.3.1");

    let fresh = dir.child("fresh");
    fresh
        .copy_from(fixtures.join("png-info"), &["cabin.toml"])
        .unwrap();
    assert_eq!(package_in(&resolve(&fresh, &[]), zlib)["version"], "1.3.2");
}

#[test]
fn locked_succeeds_when_lockfile_is_current() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    let manifest = dir.path().join("app/cabin.toml");
    let index = dir.path().join("index");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();
    let snapshot = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();

    cabin()
        .args(["resolve", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();
    let after = fs::read_to_string(dir.path().join("app/cabin.lock")).unwrap();
    assert_eq!(snapshot, after);
}

#[test]
fn locked_fails_when_lockfile_is_stale() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_OLDER_ONLY)
        .unwrap();

    let manifest = dir.path().join("app/cabin.toml");
    let index = dir.path().join("index");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();

    // Tighten the constraint to require >=10.2.0; the locked 10.1.0
    // can no longer satisfy it.
    write_app_with_dep(dir.path(), r#"fmt = ">=10.2.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["resolve", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .failure()
        .stderr(predicate::str::contains("does not satisfy"));
}

#[test]
fn frozen_does_not_write_lockfile() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["resolve", "--frozen", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--frozen"))
        .stderr(predicate::str::contains("does not exist"));
    assert!(
        !dir.path().join("app/cabin.lock").exists(),
        "cabin.lock must not be created in --frozen mode"
    );
}

// ---------------------------------------------------------------------------
// Resolver diagnostic rendering
// ---------------------------------------------------------------------------

/// A conflict between two callers should surface Cabin's
/// stable resolver diagnostic code, both package names
/// involved, and the conflicting version requirement -
/// rendered through the no-color path so the assertion stays
/// byte-stable on any terminal.
#[test]
fn resolve_conflict_renders_diagnostic_with_code_and_packages() {
    let dir = TempDir::new().unwrap();
    // The root pulls `a ^1` and `b ^1`. `b 1.0.0` requires
    // `a ^2`, which is unsatisfiable against `a 1.0.0`.
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
a = "^1"
b = "^1"
"#,
        )
        .unwrap();
    dir.child("index/a.json")
        .write_str(
            r#"{
  "schema": 1,
  "name": "a",
  "versions": {
    "1.0.0": { "license": "MIT", "dependencies": {}, "yanked": false }
  }
}"#,
        )
        .unwrap();
    dir.child("index/b.json")
        .write_str(
            r#"{
  "schema": 1,
  "name": "b",
  "versions": {
    "1.0.0": { "license": "MIT", "dependencies": { "a": "^2" }, "yanked": false }
  }
}"#,
        )
        .unwrap();

    cabin()
        .args(["resolve", "--color", "never", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("cabin::resolver::error"))
        .stderr(predicate::str::contains("a"))
        .stderr(predicate::str::contains("b"));
}

#[test]
fn frozen_explains_how_to_add_a_missing_lockfile_entry() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();
    dir.child("app/cabin.lock")
        .write_str("version = 1")
        .unwrap();

    cabin()
        .args(["resolve", "--frozen", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("no entry for required package"))
        .stderr(predicate::str::contains("--frozen"))
        .stderr(predicate::str::contains("cabin test"));
}

/// `--locked` failures keep their targeted message ("does not
/// satisfy") and still carry the stable diagnostic code, so the
/// preserved error specificity flows through the renderer.
#[test]
fn locked_failure_diagnostic_keeps_targeted_message_and_code() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_OLDER_ONLY)
        .unwrap();

    let manifest = dir.path().join("app/cabin.toml");
    let index = dir.path().join("index");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();

    write_app_with_dep(dir.path(), r#"fmt = ">=10.2.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["resolve", "--locked", "--color", "never", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .assert()
        .failure()
        .stderr(predicate::str::contains("cabin::resolver::error"))
        .stderr(predicate::str::contains("does not satisfy"))
        .stderr(predicate::str::contains("cabin update"));
}

#[test]
fn metadata_includes_lockfile_when_present() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    let manifest = dir.path().join("app/cabin.toml");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success();

    let value = run_metadata(&manifest);
    let lockfile = &value["lockfile"];
    assert!(!lockfile.is_null(), "metadata should include lockfile");
    assert_eq!(lockfile["version"], 1);
    let pkgs = lockfile["packages"].as_array().unwrap();
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0]["name"], "fmt");
    assert_eq!(pkgs[0]["version"], "10.2.0");
    assert_eq!(pkgs[0]["source"], "index");
}

#[test]
fn metadata_lockfile_field_is_null_when_no_lockfile() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);

    let value = run_metadata(&dir.path().join("app/cabin.toml"));
    assert_eq!(value.get("lockfile"), Some(&serde_json::Value::Null));
}

#[test]
fn resolve_json_format_still_emits_valid_json_with_lockfile() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(dir.path().join("index"))
            .args(["--format", "json"]),
    );
    assert_eq!(value["root"]["name"], "app");
    let pkgs = value["packages"].as_array().unwrap();
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0]["name"], "fmt");
}

#[test]
fn cabin_update_with_unknown_package_errors() {
    let dir = TempDir::new().unwrap();
    write_app_with_dep(dir.path(), r#"fmt = ">=10.0.0 <11.0.0""#);
    dir.child("index/fmt.json")
        .write_str(FMT_INDEX_TWO_VERSIONS)
        .unwrap();

    cabin()
        .args(["update", "--package", "nope", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("nope"));
}

// ---------------------------------------------------------------------------
// cabin fetch + registry-aware cabin build
// ---------------------------------------------------------------------------

#[path = "cli/artifact_fetch.rs"]
mod artifact_fetch;

#[path = "cli/standard_header_shadowing.rs"]
mod standard_header_shadowing;

// ---------------------------------------------------------------------------
// cabin package + cabin publish --dry-run
// ---------------------------------------------------------------------------

#[path = "cli/package_archive.rs"]
mod package_archive;

// ---------------------------------------------------------------------------
// cabin compgen + cabin mangen
// ---------------------------------------------------------------------------

#[path = "cli/distribution_artifacts.rs"]
mod distribution_artifacts;

// ---------------------------------------------------------------------------
// cabin publish --registry-dir
// ---------------------------------------------------------------------------

#[path = "cli/file_registry.rs"]
mod file_registry;

// ---------------------------------------------------------------------------
// packaging revisions across consumer flows
// ---------------------------------------------------------------------------

#[path = "cli/registry_revisions.rs"]
mod registry_revisions;

// ---------------------------------------------------------------------------
// cabin publish builds the packaged archive first
// ---------------------------------------------------------------------------

#[path = "cli/publish_verify.rs"]
mod publish_verify;

// ---------------------------------------------------------------------------
// experimental remote-registry gating (`-Z remote-registry`)
// ---------------------------------------------------------------------------

#[path = "cli/remote_registry.rs"]
mod remote_registry;

// ---------------------------------------------------------------------------
// cabin publish standard-compatibility lints (PL1/PL2/PL3)
// ---------------------------------------------------------------------------

#[path = "cli/publish_standard_lints.rs"]
mod publish_standard_lints;

// ---------------------------------------------------------------------------
// standard-aware version preference (`[resolver] incompatible-standards`)
// ---------------------------------------------------------------------------

#[path = "cli/resolver_incompatible_standards.rs"]
mod resolver_incompatible_standards;

// ---------------------------------------------------------------------------
// cabin <cmd> --index-url against a static HTTP registry
// ---------------------------------------------------------------------------

#[path = "cli/search.rs"]
mod search;

#[path = "cli/sparse_http.rs"]
mod sparse_http;

#[path = "cli/lockfile_pins.rs"]
mod lockfile_pins;

#[path = "cli/prereleases.rs"]
mod prereleases;

#[path = "cli/registry_ports.rs"]
mod registry_ports;

// ---------------------------------------------------------------------------
// features foundation
// ---------------------------------------------------------------------------

#[path = "cli/features.rs"]
mod features;

// ---------------------------------------------------------------------------
// advanced workspace semantics - members/exclude/default-members,
// --workspace / -p / --exclude / --default-members selection flags,
// workspace dependency inheritance, root discovery from a member dir,
// nested workspace rejection.
// ---------------------------------------------------------------------------

#[path = "cli/workspace_semantics.rs"]
mod workspace_semantics;

// ---------------------------------------------------------------------------
// workspace-inherited language standards - `[workspace]` standard
// defaults + per-field `{ workspace = true }` member opt-ins.
// ---------------------------------------------------------------------------

#[path = "cli/workspace_language_standards.rs"]
mod workspace_language_standards;

// ---------------------------------------------------------------------------
// workspace-dependency archive normalization - `dep = { workspace = true }`
// markers rewritten to the root's literal requirement strings at
// `cabin package` / `cabin publish` time.
// ---------------------------------------------------------------------------

#[path = "cli/workspace_dependency_normalization.rs"]
mod workspace_dependency_normalization;

// ---------------------------------------------------------------------------
// advanced-workspace-semantics regressions
// ---------------------------------------------------------------------------

#[path = "cli/workspace_review.rs"]
mod workspace_review;

// ---------------------------------------------------------------------------
// Workspace-selection hardening - selected-closure index requirement, target
// scoping, Cargo scoping, feature scoping, package/publish workspace
// dep resolution, registry path safety + name mismatch validation,
// nested-workspace consistency, --exclude policy, update --package
// back-compat.
// ---------------------------------------------------------------------------

#[path = "cli/workspace_selection_hardening.rs"]
mod workspace_selection_hardening;

#[path = "cli/strict_nested_workspace_discovery.rs"]
mod strict_nested_workspace_discovery;

#[path = "cli/workspace_selection_followups.rs"]
mod workspace_selection_followups;

#[path = "cli/dependency_kinds.rs"]
mod dependency_kinds;

#[path = "cli/dev_dependencies.rs"]
mod dev_dependencies;

#[path = "cli/build_dependencies.rs"]
mod build_dependencies;

#[path = "cli/build_scripts.rs"]
mod build_scripts;
#[path = "cli/info_cmd.rs"]
mod info_cmd;
#[path = "cli/install.rs"]
mod install;
#[path = "cli/sdk_package.rs"]
mod sdk_package;

#[path = "cli/optional_dependencies_and_features.rs"]
mod optional_dependencies_and_features;

#[path = "cli/required_features.rs"]
mod required_features;

#[path = "cli/explicit_target_deps.rs"]
mod explicit_target_deps;

#[path = "cli/target_dependencies.rs"]
mod target_dependencies;

#[path = "cli/profiles.rs"]
mod profiles;

#[path = "cli/toolchain.rs"]
mod toolchain;

#[cfg(unix)]
#[path = "cli/cross_target.rs"]
mod cross_target;

#[path = "cli/output_namespaces.rs"]
mod output_namespaces;

#[path = "cli/build_dir_owner.rs"]
mod build_dir_owner;
#[path = "cli/nested_cabin.rs"]
mod nested_cabin;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "cli/sysroot.rs"]
mod sysroot;

#[path = "cli/compiler_detection.rs"]
mod compiler_detection;

#[path = "cli/compiler_conditions.rs"]
mod compiler_conditions;

#[path = "cli/compiler_cache.rs"]
mod compiler_cache;

#[path = "cli/config.rs"]
mod config;

#[path = "cli/patches.rs"]
mod patches;

#[path = "cli/test_targets.rs"]
mod test_targets;

#[path = "cli/c_language.rs"]
mod c_language;

#[path = "cli/clang_cl_modules.rs"]
mod clang_cl_modules;
#[path = "cli/cxx_modules.rs"]
mod cxx_modules;
#[path = "cli/msvc_import_std.rs"]
mod msvc_import_std;

#[path = "cli/language_standards.rs"]
mod language_standards;

#[path = "cli/standard_compat.rs"]
mod standard_compat;

#[path = "cli/flag_files.rs"]
mod flag_files;
#[cfg(unix)]
#[path = "cli/float_store.rs"]
mod float_store;
#[path = "cli/fp_contract.rs"]
mod fp_contract;

#[path = "cli/header_search.rs"]
mod header_search;
#[path = "cli/header_units.rs"]
mod header_units;

#[path = "cli/links.rs"]
mod links;
#[path = "cli/plugins.rs"]
mod plugins;
#[path = "cli/precompiled_headers.rs"]
mod precompiled_headers;
#[path = "cli/shared_libraries.rs"]
mod shared_libraries;

#[path = "cli/license.rs"]
mod license;

#[path = "cli/vendor_offline.rs"]
mod vendor_offline;

// ---------------------------------------------------------------------------
// cabin tree + cabin explain
// ---------------------------------------------------------------------------

#[path = "cli/metadata_tree_explain.rs"]
mod metadata_tree_explain;

// ---------------------------------------------------------------------------
// cabin run + CABIN_* env vars
// ---------------------------------------------------------------------------

#[path = "cli/cargo_interface.rs"]
mod cargo_interface;

#[path = "cli/named_targets.rs"]
mod named_targets;

// ---------------------------------------------------------------------------
// diagnostic / error rendering
// ---------------------------------------------------------------------------

#[path = "cli/diagnostics.rs"]
mod diagnostics;

/// `--color` / `CABIN_TERM_COLOR` integration tests.
///
/// The tests below exercise the user-visible color contract:
/// - `--color` parsing (clap rejects unknown values),
/// - `CABIN_TERM_COLOR` parsing (Cabin rejects unknown values
///   before dispatch),
/// - `--color` overrides `CABIN_TERM_COLOR`,
/// - `--color always` produces ANSI escape sequences in
///   diagnostic output even when stderr is captured,
/// - `--color never` produces no ANSI escape sequences,
/// - top-level help exposes `--color`.
#[path = "cli/color_control.rs"]
mod color_control;

// ---------------------------------------------------------------------------
// `cabin fmt`
// ---------------------------------------------------------------------------

#[path = "cli/fmt_command.rs"]
mod fmt_command;

// ---------------------------------------------------------------------------
// `-j` / `--jobs <N>` for build / run / tidy
// ---------------------------------------------------------------------------

#[path = "cli/jobs_parallelism.rs"]
mod jobs_parallelism;

#[path = "cli/saved_temps.rs"]
mod saved_temps;

// ---------------------------------------------------------------------------
// `cabin tidy`
// ---------------------------------------------------------------------------

#[path = "cli/tidy_command.rs"]
mod tidy_command;

#[path = "cli/pkg_config.rs"]
mod pkg_config;

/// Integration tests for the conventional C/C++ build-flag
/// environment variables: `CPPFLAGS`, `CFLAGS`, `CXXFLAGS`, and
/// `LDFLAGS`.  These cover the parsing, ordering, fingerprint,
/// pkg-config interaction, and `cabin fmt` isolation
/// requirements.
#[path = "cli/env_build_flags.rs"]
mod env_build_flags;

#[path = "cli/version_output.rs"]
mod version_output;

#[path = "cli/curated_help_and_list.rs"]
mod curated_help_and_list;

#[path = "cli/trace_capture.rs"]
mod trace_capture;

#[path = "cli/ninja_paths.rs"]
mod ninja_paths;

#[path = "cli/target_names.rs"]
mod target_names;

#[path = "cli/static_library_rebuild.rs"]
mod static_library_rebuild;

#[path = "cli/build_gc.rs"]
mod build_gc;
