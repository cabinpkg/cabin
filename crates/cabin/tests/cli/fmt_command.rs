use super::*;
use std::path::PathBuf;

/// Sentinel marker appended by the bundled fake clang-format.
/// A file whose trimmed contents end with this marker is
/// treated as "already formatted"; a file that lacks it is
/// treated as "would be reformatted".
const MARKER: &str = "/* FORMATTED */";

fn cabin_with_fake_formatter() -> Command {
    let mut cmd = cabin();
    let path = fake_formatter_path();
    cmd.env("CABIN_FMT", path);
    // Poison the environment with registry credentials: the fake
    // formatter exits 4 when it sees either variable, so every test
    // in this module enforces the child-env scrub.
    cmd.env("CABIN_REGISTRY_TOKEN", "cabin_secretToken1234");
    cmd.env("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "runner-oidc-secret");
    cmd
}

fn fake_formatter_path() -> PathBuf {
    workspace_test_bin("cabin-fmt-fake-formatter")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn write_mode_formats_in_place() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .arg("fmt")
        .assert()
        .success()
        .stderr(predicate::str::contains("Formatted 1 file"));

    let body = read(&dir.path().join("src/main.cc"));
    assert!(body.contains(MARKER), "expected marker, got: {body:?}");
}

#[test]
fn check_mode_passes_when_already_formatted() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() { return 0; }\n/* FORMATTED */\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--check"])
        .assert()
        .success()
        .stderr(predicate::str::contains("already up to date"));

    let body = read(&dir.path().join("src/main.cc"));
    assert!(body.contains(MARKER));
}

#[test]
fn check_mode_fails_when_files_would_be_reformatted() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());
    dir.child("src/clean.cc")
        .write_str(&format!("int clean();\n{MARKER}\n"))
        .unwrap();
    let bodies = || ["src/main.cc", "src/clean.cc"].map(|file| read(&dir.path().join(file)));
    let before = bodies();

    // At default verbosity a failing `--check` reports both the
    // formatter's per-file diagnostic and a Cabin-owned banner.
    let assertion = cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--check"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("[-Wclang-format-violations]"),
        "expected formatter diagnostic on stderr, got: {stderr}"
    );
    assert!(
        stderr.contains("Failed") && stderr.contains("cabin fmt --check"),
        "expected Cabin-owned failure banner on stderr, got: {stderr}"
    );
    // One of the two checked files is clean: the count is of files
    // checked, not of files to reformat.
    assert!(stderr.contains("at least one of 2 files"), "{stderr}");

    assert_eq!(bodies(), before, "check mode mutated a file");
}

#[test]
fn exclude_path_skips_named_file() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    dir.child("src/generated.cc")
        .write_str("int gen() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        // Spell the exclude with the host separator so it matches the
        // walker's discovered paths on Windows (`src\generated.cc`).
        .arg("fmt")
        .arg("--exclude")
        .arg(host_path("src/generated.cc"))
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("src/generated.cc")).contains(MARKER));
}

#[test]
fn exclude_path_skips_directory_descendants() {
    // docs/fmt.md: "a directory entry skips every descendant".
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    dir.child("vendored/dep.cc")
        .write_str("int dep() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .arg("fmt")
        .arg("--exclude")
        .arg("vendored")
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("vendored/dep.cc")).contains(MARKER));
}

/// `cabin build --exclude` takes a package name.  When no path has that
/// name, `cabin fmt` must not rewrite the package.
#[test]
fn an_excluded_path_that_does_not_exist_is_refused() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--exclude", "cabin.toml", "--exclude", "hello"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("excluded path not found"))
        .stderr(predicate::str::contains("not a package name"));

    assert!(!read(&dir.path().join("src/main.cc")).contains(MARKER));
}

#[test]
fn repeated_exclude_accumulates() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    dir.child("src/a.cc").write_str("int a() {}\n").unwrap();
    dir.child("src/b.cc").write_str("int b() {}\n").unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        // Host-separator excludes so they match the walker's
        // discovered paths on Windows.
        .arg("fmt")
        .arg("--exclude")
        .arg(host_path("src/a.cc"))
        .arg("--exclude")
        .arg(host_path("src/b.cc"))
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("src/a.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("src/b.cc")).contains(MARKER));
}

#[test]
fn vcs_ignored_files_are_skipped_by_default() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    dir.child("src/generated.cc")
        .write_str("int gen() {}\n")
        .unwrap();
    dir.child(".gitignore")
        .write_str("src/generated.cc\n")
        .unwrap();
    // Touch a `.git/HEAD` so the ignore crate's git-aware
    // walker activates without us needing to shell out to
    // `git init`.
    dir.child(".git/HEAD")
        .write_str("ref: refs/heads/main\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .arg("fmt")
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("src/generated.cc")).contains(MARKER));
}

#[test]
fn no_ignore_vcs_includes_gitignored_files() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    dir.child("src/generated.cc")
        .write_str("int gen() {}\n")
        .unwrap();
    dir.child(".gitignore")
        .write_str("src/generated.cc\n")
        .unwrap();
    dir.child(".git/HEAD")
        .write_str("ref: refs/heads/main\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--no-ignore-vcs"])
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    assert!(read(&dir.path().join("src/generated.cc")).contains(MARKER));
}

#[test]
fn build_directory_is_not_formatted() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    // Drop a fake artifact under the default build dir.
    dir.child("build/dev/scratch.cc")
        .write_str("int scratch() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .arg("fmt")
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("build/dev/scratch.cc")).contains(MARKER));
}

#[test]
fn custom_build_directory_is_not_formatted() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    // `artifacts` is no built-in excluded name, so only the
    // build-directory exclusion skips it.
    dir.child("artifacts/dev/scratch.cc")
        .write_str("int s() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--build-dir", "artifacts"])
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("artifacts/dev/scratch.cc")).contains(MARKER));
}

#[test]
fn relative_build_directory_resolves_against_the_current_directory() {
    // `cabin build --manifest-path pkg/cabin.toml --build-dir pkg/gen`
    // writes `pkg/gen`, so `cabin fmt` given the same arguments must
    // skip it rather than a `gen` below the package.
    let dir = TempDir::new().unwrap();
    dir.child("pkg/cabin.toml")
        .write_str(VALID_MANIFEST)
        .unwrap();
    dir.child("pkg/src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    dir.child("pkg/gen/dev/scratch.cc")
        .write_str("int scratch() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--manifest-path", "pkg/cabin.toml"])
        .args(["--build-dir", "pkg/gen"])
        .assert()
        .success();

    assert!(read(&dir.path().join("pkg/src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("pkg/gen/dev/scratch.cc")).contains(MARKER));
}

#[test]
fn vendor_and_cache_directories_are_not_formatted() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml").write_str(VALID_MANIFEST).unwrap();
    dir.child("src/main.cc")
        .write_str("int main() {}\n")
        .unwrap();
    // `target`, `dist`, and `node_modules` are in source
    // discovery's built-in excluded-name set.
    dir.child("target/leftover.cc")
        .write_str("int t() {}\n")
        .unwrap();
    dir.child("dist/staging.cc")
        .write_str("int d() {}\n")
        .unwrap();
    dir.child("node_modules/dep/main.cc")
        .write_str("int dep() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .arg("fmt")
        .assert()
        .success();

    assert!(read(&dir.path().join("src/main.cc")).contains(MARKER));
    for skipped in [
        "target/leftover.cc",
        "dist/staging.cc",
        "node_modules/dep/main.cc",
    ] {
        assert!(
            !read(&dir.path().join(skipped)).contains(MARKER),
            "{skipped} was unexpectedly formatted"
        );
    }
}

/// A directory the walk cannot read fails the command, and the error
/// says once that source discovery failed.
#[cfg(unix)]
#[test]
fn unreadable_directory_reports_source_discovery_once() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());
    let mut cmd = cabin_with_fake_formatter();
    cmd.current_dir(dir.path()).args(["fmt", "--check"]);
    let unreadable = dir.path().join("locked");
    fs::create_dir(&unreadable).unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads through 0o000, and then the walk does not fail.
    let walk_error = fs::read_dir(&unreadable).err();
    let output = cmd.output();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o755)).unwrap();
    let assertion = assert_cmd::assert::Assert::new(output.unwrap());
    if let Some(error) = walk_error {
        let code = cabin_diagnostics::code::SOURCE_DISCOVERY_ERROR;
        let assertion = assertion
            .failure()
            .stdout("")
            .stderr(predicate::str::starts_with(code));
        let stderr = stderr_with_wrapping_joined(&assertion);
        assert!(stderr.contains("locked"), "{stderr}");
        for once in ["source discovery failed", &error.to_string(), code] {
            assert_eq!(
                stderr.matches(&once.replace(' ', "")).count(),
                1,
                "{once}: {stderr}"
            );
        }
    } else {
        eprintln!("skipping walk error assertions: this user can read a mode-000 directory");
    }
}

#[test]
fn missing_formatter_produces_actionable_error() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());

    let assertion = cabin()
        .current_dir(dir.path())
        .env("CABIN_FMT", "/no-such/clang-format-binary")
        .arg("fmt")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("/no-such/clang-format-binary"),
        "diagnostic should name the missing executable: {stderr}"
    );
    assert!(
        stderr.contains("install `clang-format`"),
        "diagnostic should include the install hint: {stderr}"
    );
    assert!(
        stderr.contains("CABIN_FMT"),
        "diagnostic should reference the override env var: {stderr}"
    );
}

#[test]
fn quiet_mode_suppresses_normal_status_lines() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());

    let assertion = cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--quiet"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout).to_string();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stdout.is_empty() && stderr.is_empty(),
        "quiet fmt run must produce no output, got stdout={stdout:?} stderr={stderr:?}"
    );
}

#[test]
fn verbose_mode_lists_selected_package_and_file_count() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());

    let assertion = cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--verbose"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("formatting 1 file"),
        "verbose fmt must report file count: {stderr}"
    );
    assert!(
        stderr.contains("hello"),
        "verbose fmt must name the selected package: {stderr}"
    );
}

/// The workspace orders its members by path; messages list packages by
/// name.
#[test]
fn fmt_names_selected_packages_in_name_order() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"a\", \"z\"]\ndefault-members = [\"a\"]\n")
        .unwrap();
    for (path, name) in [("a", "zed"), ("z", "app")] {
        dir.child(format!("{path}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"
            ))
            .unwrap();
    }

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "--workspace"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "no C/C++ sources found in packages `app`, `zed`",
        ));
}

#[test]
fn very_verbose_lists_command_lines() {
    let dir = TempDir::new().unwrap();
    write_minimal_project(dir.path());

    let assertion = cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "-vv"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("--style=file"),
        "very-verbose fmt must echo the formatter command: {stderr}"
    );
    assert!(
        stderr.contains("-i"),
        "very-verbose fmt must echo the write-mode flag: {stderr}"
    );
}

#[test]
fn a_package_without_sources_needs_no_formatter() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str("[package]\nname = \"hollow\"\nversion = \"0.1.0\"\n")
        .unwrap();
    let run = |arg: Option<&str>| {
        cabin()
            .env("CABIN_FMT", dir.path().join("no-formatter"))
            .current_dir(dir.path())
            .args(["fmt", "--manifest-path", "cabin.toml"])
            .args(arg)
            .assert()
            .success()
    };
    run(None);
    run(Some("--check"));
    run(Some("-v")).stderr(predicate::str::contains("hollow"));
}

/// The package of the directory, the workspace's default members, or all.
/// No file is named more often than another, and one outside the
/// workspace is named by its whole path.
#[cfg(unix)]
#[test]
fn a_run_names_the_packages_and_files_it_takes() {
    let dir = TempDir::new().unwrap();
    dir.child("ws/cabin.toml")
        .write_str(
            r#"[workspace]
members = ["last", "outer/nested", "outer", "linked"]
default-members = ["last"]
"#,
        )
        .unwrap();
    for (path, name) in [
        ("ws/last", "last"),
        ("ws/outer", "outer"),
        ("ws/outer/nested", "nested"),
        ("elsewhere", "external"),
    ] {
        dir.child(format!("{path}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"
            ))
            .unwrap();
        for source in ["a.c", "b.cc"] {
            dir.child(format!("{path}/{source}"))
                .write_str(&format!("{MARKER}\n"))
                .unwrap();
        }
    }
    let workspace = dir.path().join("ws");
    // From a directory below it, discovery takes no root that everyone can
    // write to.
    for (path, mode) in [("ws", 0o755), ("ws/cabin.toml", 0o644)] {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        fs::set_permissions(dir.path().join(path), mode).unwrap();
    }
    let elsewhere = dir.path().join("elsewhere");
    std::os::unix::fs::symlink(&elsewhere, workspace.join("linked")).unwrap();
    let elsewhere = elsewhere.canonicalize().unwrap();
    let external = ["a.c", "b.cc"].map(|file| elsewhere.join(file).display().to_string());

    let outer = ["outer/a.c", "outer/b.cc"];
    let nested = ["outer/nested/a.c", "outer/nested/b.cc"];
    let last = ["last/a.c", "last/b.cc"];
    let all: Vec<&str> = (external.iter().map(String::as_str))
        .chain(last)
        .chain(outer)
        .chain(nested)
        .collect();
    for (from, args, packages, files) in [
        ("outer", &[][..], &["outer"][..], &outer[..]),
        ("outer", &["--default-members"], &["last"], &last),
        (
            "outer",
            &["--workspace"],
            &["external", "last", "nested", "outer"],
            &all,
        ),
        (
            "",
            &["-p", "outer", "-p", "nested"],
            &["nested", "outer"],
            &[outer, nested].concat(),
        ),
    ] {
        let said = |verbosity| {
            let checked = cabin_with_fake_formatter()
                .current_dir(workspace.join(from))
                .args(["fmt", "--manifest-path", "cabin.toml"])
                .args(["--check", "--no-ignore-vcs", verbosity])
                .args(args)
                .assert()
                .success();
            String::from_utf8(checked.get_output().stderr.clone()).unwrap()
        };
        let names = said("-v");
        let words: Vec<&str> = names.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        for name in ["external", "last", "nested", "outer"] {
            assert_eq!(words.contains(&name), packages.contains(&name), "{names}");
        }
        let listed = said("-vv");
        let mentions = listed.matches(files[0]).count();
        assert!(mentions > 0, "{listed}");
        for file in &all {
            let expected = if files.contains(file) { mentions } else { 0 };
            assert_eq!(listed.matches(file).count(), expected, "{file}: {listed}");
        }
    }
}

#[test]
fn nested_workspace_member_is_not_walked_from_outer_root() {
    // A member nested inside another package's directory is walked
    // only when it is itself selected.
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["outer", "outer/nested"]
"#,
        )
        .unwrap();
    dir.child("outer/cabin.toml")
        .write_str(
            r#"[package]
name = "outer"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("outer/src/main.cc")
        .write_str("int outer() {}\n")
        .unwrap();
    dir.child("outer/nested/cabin.toml")
        .write_str(
            r#"[package]
name = "nested"
version = "0.1.0"
"#,
        )
        .unwrap();
    dir.child("outer/nested/src/main.cc")
        .write_str("int nested() {}\n")
        .unwrap();

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "-p", "outer"])
        .assert()
        .success();

    assert!(read(&dir.path().join("outer/src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("outer/nested/src/main.cc")).contains(MARKER));

    // The directory of `outer` holds the selected root and must not
    // be excluded with it.
    dir.child("outer/src/main.cc")
        .write_str("int outer() {}\n")
        .unwrap();
    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "-p", "nested"])
        .assert()
        .success();
    assert!(read(&dir.path().join("outer/nested/src/main.cc")).contains(MARKER));
    assert!(!read(&dir.path().join("outer/src/main.cc")).contains(MARKER));

    // With both selected, the walks of both find the nested file, which
    // is listed once, and the files of both are in one order.
    dir.child("outer/a.c")
        .write_str("int a(void) { return 0; }\n")
        .unwrap();
    let files = host_path("  outer/a.c\n  outer/nested/src/main.cc\n  outer/src/main.cc\n");
    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "-vv", "-p", "outer", "-p", "nested"])
        .assert()
        .success()
        .stderr(
            predicate::str::contains("formatting 3 files").and(predicate::str::contains(files)),
        );
}

#[test]
fn unselected_package_between_two_selected_ones_is_not_walked() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["outer", "outer/middle", "outer/middle/nested"]
"#,
        )
        .unwrap();
    for (path, name) in [
        ("outer", "outer"),
        ("outer/middle", "middle"),
        ("outer/middle/nested", "nested"),
    ] {
        dir.child(format!("{path}/cabin.toml"))
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
"#
            ))
            .unwrap();
        dir.child(format!("{path}/src/main.c"))
            .write_str("int f(void) {}\n")
            .unwrap();
    }

    cabin_with_fake_formatter()
        .current_dir(dir.path())
        .args(["fmt", "-p", "outer", "-p", "nested"])
        .assert()
        .success();

    assert!(read(&dir.path().join("outer/src/main.c")).contains(MARKER));
    assert!(!read(&dir.path().join("outer/middle/src/main.c")).contains(MARKER));
    assert!(read(&dir.path().join("outer/middle/nested/src/main.c")).contains(MARKER));
}
