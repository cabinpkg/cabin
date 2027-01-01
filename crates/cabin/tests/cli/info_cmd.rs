//! Integration tests for `cabin info`.

use super::sparse_http::TestServer;
use super::*;

/// A file registry holding `example/mathlib` in `versions`, each a
/// version, whether it is yanked, and more members of its entry.
pub(crate) fn registry(versions: &[(&str, bool, &str)]) -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    dir.child("config.json")
        .write_str(
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
        )
        .unwrap();
    let versions: Vec<String> = versions
        .iter()
        .map(|(version, yanked, more)| {
            format!(
                r#""{version}": {{ "dependencies": {{}}, "yanked": {yanked}, "license": "MIT"{more} }}"#
            )
        })
        .collect();
    dir.child("packages/example/mathlib.json")
        .write_str(&format!(
            r#"{{ "schema": 2, "name": "example/mathlib", "versions": {{ {} }} }}"#,
            versions.join(", ")
        ))
        .unwrap();
    dir
}

/// What `cabin info <spec>` prints for `registry`, from an empty
/// directory.
fn info(registry: &TempDir, spec: &str) -> assert_cmd::assert::Assert {
    let cwd = TempDir::new().expect("tempdir");
    cabin()
        .current_dir(cwd.path())
        .args(["info", spec, "--offline", "--index-path"])
        .arg(registry.path())
        .assert()
}

/// The `version:` line of `cabin info <spec>`, up to the index path.
fn version_line(registry: &TempDir, spec: &str) -> String {
    let output = info(registry, spec).success().get_output().stdout.clone();
    let output = String::from_utf8(output).unwrap();
    let line = output.lines().nth(1).unwrap();
    line.split("from ").next().unwrap().to_owned()
}

#[test]
fn info_shows_what_the_index_entry_records() {
    let registry = registry(&[(
        "1.2.3",
        false,
        r#",
        "features": { "default": ["simd"], "features": { "simd": [], "wide": ["simd"] } },
        "standards": { "targets": {
            "core": { "interface": { "c": { "min": "c11" }, "c++": { "min": "c++17" } } },
            "extra": {}
        } },
        "upstream": { "url": "https://example.com/mathlib-é.tar.gz", "format": "tar.gz",
                      "checksum": "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" }"#,
    )]);
    info(&registry, "example/mathlib").success().stdout(format!(
        r#"example/mathlib
version: 1.2.3 (from {})
license: MIT
upstream: https://example.com/mathlib-%C3%A9.tar.gz
libraries:
  core (interface-c-standard: c11 or newer, interface-cxx-standard: c++17 or newer)
  extra
features:
  default = [simd]
  simd = []
  wide = [simd]
"#,
        registry.path().display()
    ));
}

#[test]
fn info_shows_a_range_of_standards_and_a_forbidden_language() {
    use cabin_core::{CStandard, CxxStandard, Requirement};
    let registry = registry(&[(
        "1.0.0",
        false,
        r#", "standards": { "targets": {
            "core": { "interface": { "c": { "min": "c11", "max": "c17" }, "c++": "none" } }
        } }"#,
    )]);
    let project = TempDir::new().unwrap();
    write_minimal_project(project.path());
    let shown = cabin()
        .args(["info", "example/mathlib", "--manifest-path"])
        .arg(project.path().join("cabin.toml"))
        .args(["--offline", "--index-path"])
        .arg(registry.path())
        .assert()
        .success();
    let shown = String::from_utf8_lossy(&shown.get_output().stdout).into_owned();
    let (_, library) = shown
        .split_once("core")
        .unwrap_or_else(|| panic!("{shown}"));
    let value = |field| {
        let (_, after) = library.split_once(field)?;
        let value = after.trim_start_matches([':', '=', ' ']);
        value.split([',', ';', ')', '\n']).next().map(str::trim)
    };
    let c = Requirement::bounded(CStandard::C11, CStandard::C17).unwrap();
    let cxx = Requirement::<CxxStandard>::Forbidden;
    for (field, expected) in [
        ("interface-c-standard", c.to_string()),
        ("interface-cxx-standard", cxx.to_string()),
    ] {
        assert_eq!(value(field), Some(expected.as_str()), "{field}: {shown}");
    }
}

/// `cabin info` prints nothing for the optional members that an index
/// entry lacks.
#[test]
fn info_leaves_out_what_the_index_entry_lacks() {
    let registry = registry(&[("1.0.0", false, "")]);
    info(&registry, "example/mathlib").success().stdout(format!(
        "example/mathlib\nversion: 1.0.0 (from {})\nlicense: MIT\n",
        registry.path().display()
    ));
}

#[test]
fn info_shows_the_newest_release_or_the_named_version() {
    let registry = registry(&[
        ("1.2.3", false, ""),
        ("1.10.0", false, ""),
        ("1.11.0", true, ""),
        ("2.0.0-rc.1", false, ""),
    ]);
    for (spec, version) in [
        ("example/mathlib", "version: 1.10.0 ("),
        ("example/mathlib@1", "version: 1.10.0 ("),
        ("example/mathlib@1.2", "version: 1.2.3 (latest 1.10.0, "),
        ("example/mathlib@1.2.3", "version: 1.2.3 (latest 1.10.0, "),
        (
            "example/mathlib@1.11.0",
            "version: 1.11.0 (yanked, latest 1.10.0, ",
        ),
        (
            "example/mathlib@2.0.0-rc.1",
            "version: 2.0.0-rc.1 (latest 1.10.0, ",
        ),
    ] {
        assert_eq!(version_line(&registry, spec), version, "{spec}");
    }
    info(&registry, "example/mathlib@9")
        .failure()
        .stderr(predicate::str::contains(
            "`example/mathlib` has no version 9",
        ));
    for invalid in ["^1", "1.2, <3"] {
        info(&registry, &format!("example/mathlib@{invalid}"))
            .failure()
            .stderr(predicate::str::contains(format!(
                "invalid version `{invalid}`"
            )));
    }
    info(&registry, "example/nope")
        .failure()
        .stderr(predicate::str::contains("`example/nope` is not in"));
    info(&registry, "nope")
        .failure()
        .stderr(predicate::str::contains("`<scope>/<name>`"));
}

#[test]
fn info_falls_back_to_a_pre_release_but_not_to_a_yanked_one() {
    let prereleases = registry(&[("1.0.0-alpha.2", false, ""), ("1.0.0-alpha.10", false, "")]);
    assert_eq!(
        version_line(&prereleases, "example/mathlib"),
        "version: 1.0.0-alpha.10 ("
    );
    let yanked = registry(&[("1.0.0", true, "")]);
    info(&yanked, "example/mathlib")
        .failure()
        .stderr(predicate::str::contains(
            "has no version of `example/mathlib` that is not yanked",
        ));
}

/// Inside a workspace a local package comes first and needs no index,
/// then the locked version.
#[test]
fn info_prefers_what_the_workspace_uses() {
    let releases = registry(&[("1.2.3", false, ""), ("1.10.0", false, "")]);
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0-dev"
license = "Apache-2.0"

[package.upstream]
url = "https://example.com/app.tar.gz"
checksum = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
format = "tar.gz"

[dependencies]
"example/mathlib" = "=1.2.3"
"example/near" = { path = "near" }

[dev-dependencies]
"example/helper" = { path = "helper" }
"#,
        )
        .unwrap();
    for name in ["near", "helper"] {
        dir.child(name)
            .child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "example/{name}"
version = "0.2.0"
"#
            ))
            .unwrap();
    }
    let run = |args: &[&str], index: Option<&TempDir>| {
        let mut command = cabin();
        command.current_dir(dir.path()).args(args).arg("--offline");
        if let Some(index) = index {
            command.arg("--index-path").arg(index.path());
        }
        command.assert()
    };
    run(&["resolve"], Some(&releases)).success();

    run(&["info", "example/mathlib"], Some(&releases))
        .success()
        .stdout(predicate::str::contains(
            "version: 1.2.3 (locked, latest 1.10.0, from",
        ));
    // The index moved on without the locked version.
    let without = registry(&[("1.10.0", false, "")]);
    run(&["info", "example/mathlib"], Some(&without))
        .failure()
        .stderr(predicate::str::contains("that cabin.lock selects"));

    for name in ["example/near", "example/helper"] {
        run(&["info", name], None)
            .success()
            .stdout(predicate::str::contains("version: 0.2.0 (from "));
    }
    run(&["info", "example/near"], Some(&releases))
        .failure()
        .stderr(predicate::str::contains("`example/near` is not in"));
    // No index can hold a bare name.
    for index in [None, Some(&releases)] {
        run(&["info", "app"], index)
            .success()
            .stdout(predicate::str::starts_with(
                "app\nversion: 0.1.0-dev (from ",
            ))
            .stdout(predicate::str::ends_with(
                "license: Apache-2.0\nupstream: https://example.com/app.tar.gz\n",
            ));
        run(&["info", "app@0.1"], index)
            .failure()
            .stderr(predicate::str::contains(
                "the local package `app` is version 0.1.0-dev, not 0.1",
            ));
    }
}

/// The lockfile pins one packaging revision, which may offer other
/// features than the current one.
#[test]
fn info_shows_the_locked_revision() {
    let revision = |digit: &str, resolution: &str| {
        format!(
            r#""{}": {{ "checksum": "sha256:{}", "published-at": "2026-01-01T00:00:00Z",
                        "source": {{ "type": "archive", "path": "{digit}.zip", "format": "zip" }}{resolution} }}"#,
            digit.repeat(16),
            digit.repeat(64)
        )
    };
    let index = |current: &str, feature: &str, revisions: &str| {
        let more = format!(
            r#", "features": {{ "default": [], "features": {{ "{feature}": [] }} }},
                "revision": "{}", "revisions": {{ {revisions} }}"#,
            current.repeat(16)
        );
        registry(&[("1.2.3", false, &more)])
    };
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"example/mathlib" = "^1"
"#,
        )
        .unwrap();
    let run = |command: &[&str], index: &TempDir| {
        cabin()
            .current_dir(dir.path())
            .args(command)
            .args(["--offline", "--index-path"])
            .arg(index.path())
            .assert()
    };
    run(&["resolve"], &index("a", "old", &revision("a", ""))).success();

    let old = r#", "resolution": { "dependencies": {},
                   "features": { "default": [], "features": { "old": [] } } }"#;
    let respun = index(
        "b",
        "new",
        &[revision("a", old), revision("b", "")].join(", "),
    );
    run(&["info", "example/mathlib"], &respun)
        .success()
        .stdout(predicate::str::contains("1.2.3 (locked, "))
        .stdout(predicate::str::contains("  old = []"))
        .stdout(predicate::str::contains("new").not());
    run(&["info", "example/mathlib@1.2.3"], &respun)
        .success()
        .stdout(predicate::str::contains("  new = []"));
    // Another index has other bytes under the same version.
    run(
        &["info", "example/mathlib"],
        &index("b", "new", &revision("b", "")),
    )
    .failure()
    .stderr(predicate::str::contains("that cabin.lock selects"));
}

/// Dev dependencies that do not load hide only their own names, as
/// other commands run without them.
#[test]
fn info_needs_no_dev_dependency_of_another_name() {
    let releases = registry(&[("1.2.3", false, "")]);
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dev-dependencies]
"example/helper" = { path = "missing" }
"#,
        )
        .unwrap();
    let info = |name: &str| {
        cabin()
            .current_dir(dir.path())
            .args(["info", name, "--offline", "--index-path"])
            .arg(releases.path())
            .assert()
    };
    info("app").success();
    info("example/mathlib")
        .success()
        .stdout(predicate::str::contains("version: 1.2.3 (from "));
    info("example/helper")
        .failure()
        .stderr(predicate::str::contains("missing"));
}

/// Below a package its configuration decides which registry may learn a
/// name, so none does before the project is trusted, or while the
/// package does not load.
#[test]
fn info_below_a_package_follows_its_configuration() {
    let configured = registry(&[("1.2.3", false, "")]);
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml")
        .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
        .unwrap();
    dir.child(".cabin/config.toml")
        .write_str(&format!(
            "[registry]\nindex-path = {}\n",
            serde_json::to_string(configured.path()).unwrap()
        ))
        .unwrap();
    dir.child("src").create_dir_all().unwrap();
    let info = |index: &[&std::ffi::OsStr]| {
        cabin()
            .current_dir(dir.path().join("src"))
            .env_remove("CABIN_NO_CONFIG")
            .args(["info", "example/mathlib", "--offline"])
            .args(index)
            .assert()
    };
    let named = ["--index-path".as_ref(), configured.path().as_os_str()];
    info(&[])
        .failure()
        .stderr(predicate::str::contains("only for a project you trust"));
    info(&named).success();

    dir.child("cabin.toml").write_str("[package]\n").unwrap();
    info(&named)
        .failure()
        .stderr(predicate::str::contains("cabin.toml"));
}

/// One package costs the registry's `config.json` and that package's
/// document, and no archive.
#[test]
fn info_requests_only_the_package_document() {
    let registry = registry(&[("1.0.0", false, "")]);
    let server = TestServer::serve(registry.path().to_path_buf());
    let cwd = TempDir::new().expect("tempdir");
    let info = |spec: &str| {
        cabin()
            .current_dir(cwd.path())
            .args(["info", spec, "--index-url", server.url()])
            .assert()
    };
    info("example/mathlib")
        .success()
        .stdout(predicate::str::contains(format!(
            "version: 1.0.0 (from {})",
            server.url()
        )));
    assert_eq!(
        server.requests(),
        ["/config.json", "/packages/example/mathlib.json"]
    );
    info("example/nope").failure();
    assert_eq!(
        server.requests()[2..],
        ["/config.json", "/packages/example/nope.json"]
    );
}
