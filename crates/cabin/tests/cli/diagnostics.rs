use super::standard_compat::flat_contains;
use super::*;

/// Replace the tempdir path in `text` with `<TMPDIR>`, in both its
/// canonical and given spellings: macOS canonicalizes `/tmp/...` to
/// `/private/tmp/...`.
fn normalize(text: &str, tmpdir: &std::path::Path) -> String {
    let canonical = tmpdir
        .canonicalize()
        .unwrap_or_else(|_| tmpdir.to_path_buf());
    let canonical_str = canonical.to_string_lossy();
    let original_str = tmpdir.to_string_lossy();
    let mut out = text.replace(canonical_str.as_ref(), "<TMPDIR>");
    out = out.replace(original_str.as_ref(), "<TMPDIR>");
    out
}

#[test]
fn missing_manifest_emits_typed_diagnostic_with_help() {
    let dir = TempDir::new().unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    let normalized = normalize(&stderr, dir.path());
    // `ManifestNotFound` carries no `io::Error` source, so the raw
    // `os error 2` text must not appear.
    assert!(
        normalized.contains("cabin::workspace::manifest_not_found"),
        "missing code: {normalized:?}"
    );
    assert!(
        normalized.contains(&host_path(
            "× could not find a Cabin workspace at <TMPDIR>/cabin.toml"
        )),
        "missing primary message: {normalized:?}"
    );
    assert!(
        normalized.contains("help: run `cabin init`"),
        "missing help: {normalized:?}"
    );
    assert!(
        !normalized.contains("os error 2"),
        "raw OS error must not appear: {normalized:?}"
    );
}

#[test]
fn invalid_toml_manifest_renders_source_snippet() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str("[package\nname = broken\n")
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    // The span the toml parser reports varies between releases, so
    // only position-independent parts of the report are asserted.
    assert!(
        stderr.contains("cabin::manifest::parse_error"),
        "missing parse_error code: {stderr}"
    );
    assert!(
        stderr.contains("× could not parse Cabin manifest"),
        "missing primary message: {stderr}"
    );
    assert!(stderr.contains("╭─["), "missing snippet header: {stderr}");
    assert!(stderr.contains("[package"), "missing source line: {stderr}");
    assert!(
        stderr.contains("help: check that the manifest is valid TOML"),
        "missing help: {stderr}"
    );
}

#[test]
fn manifest_error_at_end_of_file_shows_the_parser_reason() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str("[package").unwrap();
    let failed = cabin()
        .current_dir(dir.path())
        .args(["metadata", "--format", "json"])
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&failed);
    for part in [
        "cabin::manifest::parse_error",
        "cabin.toml:1:9",
        "unclosedtable",
        "▲",
    ] {
        assert_eq!(stderr.matches(part).count(), 1, "{stderr}");
    }
}

#[test]
fn spanless_target_error_does_not_point_at_the_first_line() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"# unrelated
[package]
name = "fmt"
version = "1.0.0"

[target.fmt]
type = "header-only"
required = true
"#,
        )
        .unwrap();
    let failed = cabin()
        .current_dir(dir.path())
        .args(["metadata", "--format", "json"])
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&failed);
    for part in [
        "cabin::manifest::parse_error",
        "unknownfield`required`",
        "help:checkthatthemanifestisvalidTOML",
    ] {
        assert_eq!(stderr.matches(part).count(), 1, "{stderr}");
    }
    assert!(stderr.contains("cabin.toml"), "{stderr}");
    assert!(!stderr.contains("cabin.toml:1:1"), "{stderr}");
    assert!(!stderr.contains("#unrelated"), "{stderr}");
    assert!(!stderr.contains("caretabove"), "{stderr}");
}

#[test]
fn cabin_help_works_outside_workspace() {
    // clap handles `--help` before dispatch, so no `cabin.toml` is
    // needed.
    let dir = TempDir::new().unwrap();
    cabin()
        .current_dir(dir.path())
        .arg("--help")
        .assert()
        .success();
}

#[test]
fn cabin_subcommand_help_works_outside_workspace() {
    // Fails if a subcommand loads the workspace before clap handles
    // `--help`.  `all_subcommand_names` is read from clap and includes
    // hidden subcommands.
    let dir = TempDir::new().unwrap();
    for sub in all_subcommand_names() {
        cabin()
            .current_dir(dir.path())
            .args([sub.as_str(), "--help"])
            .assert()
            .success();
    }
}

#[test]
fn manifest_path_pointing_at_directory_emits_unreadable_diagnostic() {
    // `--manifest-path <dir>` is not a missing manifest:
    // the path canonicalizes fine but the subsequent
    // `read_to_string` in the manifest crate returns
    // `IsADirectory`.
    let dir = TempDir::new().unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("cabin::manifest::unreadable"),
        "expected manifest unreadable diagnostic code, got: {stderr}"
    );
    // The renderer is configured `.without_cause_chain()`, so the OS
    // error appears in the message only, not again as a `╰─▶` cause
    // line.  The OS message is platform-specific (Windows reports
    // `Access is denied.` for opening a directory).
    let os_error = manifest_dir_read_error();
    let occurrences = stderr.matches(os_error).count();
    assert_eq!(
        occurrences, 1,
        "expected one `{os_error}` occurrence (no chain dup), got {occurrences}: {stderr}"
    );
    let name = dir.path().file_name().unwrap().to_str().unwrap();
    assert!(flat_contains(&stderr, name), "{stderr}");
}

/// No more than one byte over the limit is read, so the end of what was read
/// can lie inside a character.
#[test]
fn a_manifest_that_is_no_text_is_unreadable_and_a_large_one_is_too_large() {
    let dir = TempDir::new().unwrap();
    let manifest = dir.child("cabin.toml");
    let large = "é".repeat(1 << 20);
    for (text, code) in [
        (&b"[package]\nname = \"app\xe9\"\n"[..], "unreadable"),
        (large.as_bytes(), "too_large"),
    ] {
        manifest.write_binary(text).unwrap();
        cabin()
            .args(["metadata", "--manifest-path"])
            .arg(manifest.path())
            .assert()
            .failure()
            .stderr(predicate::str::contains(format!("cabin::manifest::{code}")));
    }
}

#[test]
#[cfg(unix)]
fn permission_denied_manifest_emits_unreadable_diagnostic() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().unwrap();
    let manifest = dir.path().join("cabin.toml");
    assert_fs::fixture::ChildPath::new(&manifest)
        .write_str(
            r#"[package]
name = "x"
version = "0.1.0"
"#,
        )
        .unwrap();
    // Mode 000 leaves `canonicalize` succeeding (it needs no
    // permission on the file itself) and makes the manifest crate's
    // `read_to_string` fail with PermissionDenied.
    let mut perms = std::fs::metadata(&manifest).unwrap().permissions();
    perms.set_mode(0o000);
    std::fs::set_permissions(&manifest, perms).unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    let mut restore = std::fs::metadata(&manifest).unwrap().permissions();
    restore.set_mode(0o644);
    let _ = std::fs::set_permissions(&manifest, restore);
    assert!(
        stderr.contains("cabin::manifest::unreadable"),
        "expected manifest unreadable code, got: {stderr}"
    );
}

/// A local package index is third-party data down to its JSON keys, and
/// the parse error quotes the rejected key back.
#[test]
fn index_parse_errors_cannot_smuggle_terminal_escapes() {
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    // Valid JSON whose sole key is unknown, so `deny_unknown_fields`
    // quotes the key back; `\u001b` decodes to ESC, and `ESC [ 2 K`
    // erases the line the terminal is on.
    assert_fs::fixture::ChildPath::new(index.join("dep.json"))
        .write_str(r#"{"\u001b[2Khidden":1}"#)
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
dep = ">=1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
cxx-standard = "c++17"
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/main.cc"))
        .write_str("int main() { return 0; }\n")
        .unwrap();

    let assertion = cabin()
        .args(["resolve", "--color", "never", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .assert()
        .failure()
        .stderr(predicate::str::contains("\u{1b}").not());
    assert!(
        stderr_with_wrapping_joined(&assertion).contains(r"\u{1b}[2Khidden"),
        "expected the escaped key in stderr: {}",
        String::from_utf8_lossy(&assertion.get_output().stderr)
    );
}

/// Ninja echoes each command under `-v` with its arguments as they are,
/// so the control characters of a define are printed escaped, a color
/// sequence too unless `CLICOLOR_FORCE` asks for color.  Unix only:
/// `cl` may refuse a control character in a definition.
#[cfg(unix)]
#[test]
fn an_echoed_command_has_its_control_characters_escaped() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
cxx-standard = "c++17"

[profile]
cxxflags = ["-DMARK=\u001b[2K\u001b[8m\u0007"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("src/main.cc"))
        .write_str("int main() { return 0; }\n")
        .unwrap();

    let build = |force: Option<&str>| {
        cabin()
            .args(["build", "-v", "--color", "never"])
            .args(["--manifest-path", "cabin.toml", "--build-dir"])
            .arg(force.unwrap_or("unset"))
            .current_dir(dir.path())
            .envs(force.map(|value| ("CLICOLOR_FORCE", value)))
            .assert()
            .success()
    };
    for force in [None, Some("0")] {
        build(force)
            .stderr(predicate::str::contains(r"\u{1b}[2K\u{1b}[8m\u{7}"))
            .stderr(predicate::str::contains("\u{1b}").not());
    }
    build(Some("1")).stderr(predicate::str::contains("\u{1b}[8m\\u{7}"));
}

/// A dependency entry that still sets `system` asked pkg-config for a
/// library.  Reading past the key would look its name up as a package
/// of the registry.
#[test]
fn the_removed_system_key_stops_a_root_and_a_member_manifest() {
    const PACKAGE: &str = r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
zlib = { version = ">=1.2", system = true }
"#;
    let dir = TempDir::new().unwrap();
    dir.child("root/cabin.toml").write_str(PACKAGE).unwrap();
    dir.child("workspace/cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app"]
"#,
        )
        .unwrap();
    dir.child("workspace/app/cabin.toml")
        .write_str(PACKAGE)
        .unwrap();

    for (project, manifest) in [
        ("root", "root/cabin.toml"),
        ("workspace", "workspace/app/cabin.toml"),
    ] {
        let assertion = cabin()
            .args(["metadata", "--color", "never", "--manifest-path"])
            .arg(dir.path().join(project).join("cabin.toml"))
            .assert()
            .failure();
        // The helper drops the spaces along with the line wrapping.
        let stderr = stderr_with_wrapping_joined(&assertion).replace('\\', "/");
        for expected in [
            "cabin::manifest::system_dependency_removed",
            "dependency\"zlib\"in[dependencies]sets`system`,whichisnolongersupported",
            "help:replacetheentry",
            manifest,
        ] {
            assert_eq!(stderr.matches(expected).count(), 1, "{project}: {stderr}");
        }
    }
}

/// A file that still carries `[system-provided]` asks for a library
/// from the system.  Reading past the table would build that library
/// from its sources instead, with no word of the change.
#[test]
fn the_removed_system_provided_table_stops_every_file_that_carries_it() {
    const PACKAGE: &str = r#"[package]
name = "app"
version = "0.1.0"

[target.app]
type = "executable"
sources = ["src/main.c"]
c-standard = "c11"
"#;
    const TABLE: &str = r#"
[system-provided."acme/zlib"]
pkg-config = "zlib"
"#;
    let dir = TempDir::new().unwrap();
    let write = |path: &str, text: &str| {
        assert_fs::fixture::ChildPath::new(dir.path().join(path))
            .write_str(text)
            .unwrap();
    };
    write("root/cabin.toml", &format!("{PACKAGE}{TABLE}"));
    write(
        "workspace/cabin.toml",
        r#"[workspace]
members = ["app"]
"#,
    );
    write("workspace/app/cabin.toml", &format!("{PACKAGE}{TABLE}"));
    write("configured/cabin.toml", PACKAGE);
    write("configured/src/main.c", "int main(void) { return 0; }\n");
    write("configured/config.toml", TABLE);

    for project in ["root", "workspace"] {
        let assertion = cabin()
            .args(["metadata", "--color", "never", "--manifest-path"])
            .arg(dir.path().join(project).join("cabin.toml"))
            .assert()
            .failure();
        // The helper drops the spaces along with the line wrapping.
        let stderr = stderr_with_wrapping_joined(&assertion);
        for expected in [
            "cabin::manifest::system_provided_removed",
            "`[system-provided]`isnolongersupported",
            "help:removethetable",
        ] {
            assert!(stderr.contains(expected), "{project}: {stderr}");
        }
    }

    let configured = || {
        let mut cmd = cabin();
        cmd.args(["metadata", "--color", "never", "--manifest-path"])
            .arg(dir.path().join("configured/cabin.toml"));
        cmd
    };
    configured().assert().success();
    let assertion = configured()
        .env_remove("CABIN_NO_CONFIG")
        .env("CABIN_CONFIG", dir.path().join("configured/config.toml"))
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("configtable`system-provided`isnolongersupported;removeit"),
        "{stderr}"
    );
}

/// A lockfile error names the file once and shows each cause once: a
/// file that cannot be read, one that is not TOML, and a version that is
/// not SemVer.
#[test]
fn lockfile_errors_show_each_cause_once() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo"
version = "0.1.0"
"#,
        )
        .unwrap();
    let invalid_version = br#"version = 1

[[package]]
name = "fmt"
version = "x.y"
source = "index"
"#;
    for (lockfile, cause) in [
        (&b"\xff\xfe"[..], "valid UTF-8"),
        (b"version = \n", "TOML parse error"),
        (invalid_version, "major version number"),
    ] {
        dir.child("cabin.lock").write_binary(lockfile).unwrap();
        let assertion = cabin()
            .args(["metadata", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .assert()
            .failure()
            .stdout("");
        let stderr = stderr_with_wrapping_joined(&assertion);
        assert!(stderr.contains("cabin::lockfile::error"), "{stderr}");
        for once in ["failed to read", &host_path("/cabin.lock"), cause] {
            assert_eq!(
                stderr.matches(&once.replace(' ', "")).count(),
                1,
                "{once}: {stderr}"
            );
        }
    }
}
