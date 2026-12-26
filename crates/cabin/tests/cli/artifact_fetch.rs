use super::standard_compat::flat_contains;
use super::*;

fn manifest_for(name: &str, version: &str, deps: &[(&str, &str)]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    writeln!(
        out,
        r#"[package]
name = "{name}"
version = "{version}""#
    )
    .unwrap();
    if !deps.is_empty() {
        out.push_str("\n[dependencies]\n");
        for (name, req) in deps {
            writeln!(out, "{name} = \"{req}\"").unwrap();
        }
    }
    out
}

fn fmt_archive_entries() -> Vec<(&'static str, &'static str)> {
    vec![
        ("cabin.toml", FMT_PKG_MANIFEST),
        ("include/fmt.h", FMT_HEADER),
        ("src/fmt.cc", FMT_SRC),
    ]
}

const FMT_PKG_MANIFEST: &str = r#"[package]
name = "fmt"
version = "10.2.1"
cxx-standard = "c++17"

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
include-dirs = ["include"]
"#;

const FMT_HEADER: &str = "#pragma once\nvoid say_hello();\n";

const FMT_SRC: &str = r#"#include <iostream>
#include "fmt.h"
void say_hello() { std::cout << "hello from fmt\n"; }
"#;

const APP_MAIN: &str = "#include \"fmt.h\"\nint main() { say_hello(); return 0; }\n";

#[test]
fn fetch_extracts_registry_package_into_cache() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &fmt_archive_entries());
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );

    let cache = dir.path().join("cache");
    cabin()
        .args(["-v", "fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success()
        .stderr(predicate::str::contains(format!(
            "cabin: checksum matched for fmt 10.2.1 (sha256:{hex})"
        )));

    let lock_path = dir.path().join("app/cabin.lock");
    assert!(lock_path.is_file(), "cabin.lock should exist");
    let lock_body = fs::read_to_string(&lock_path).unwrap();
    assert!(lock_body.contains(r#"name = "fmt""#));
    assert!(lock_body.contains(&format!("checksum = \"sha256:{hex}\"")));

    let archive_in_cache = cache.join("archives/sha256").join(format!("{hex}.zip"));
    assert!(archive_in_cache.is_file(), "archive should be cached");
    let source_in_cache = cache.join("sources/sha256").join(&hex);
    assert!(source_in_cache.join("cabin.toml").is_file());
}

#[test]
fn fetch_emits_json_when_requested() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &fmt_archive_entries());
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );
    let cache = dir.path().join("cache");
    let value = run_json(
        cabin()
            .args(["fetch", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(dir.path().join("index"))
            .arg("--cache-dir")
            .arg(&cache)
            .args(["--format", "json"]),
    );
    let pkgs = value["packages"].as_array().unwrap();
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0]["name"], "fmt");
    assert_eq!(pkgs[0]["version"], "10.2.1");
    assert_eq!(pkgs[0]["checksum"], format!("sha256:{hex}"));
}

#[test]
fn build_links_against_registry_package() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &fmt_archive_entries());
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );

    let build_dir = dir.path().join("build");
    let cache = dir.path().join("cache");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();

    assert!(build_dir.join("dev").join("build.ninja").is_file());
    assert!(
        build_dir
            .join("dev")
            .join("compile_commands.json")
            .is_file()
    );
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(exe.is_file(), "executable should exist at {exe:?}");
    let output = std::process::Command::new(&exe).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello from fmt"));

    // The registry package's headers are third-party code: the
    // consumer's compile marks fmt's extracted include dir as a
    // *system* search path, while fmt's own translation units keep
    // seeing it as a plain `-I` include.
    let ccdb: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(build_dir.join("dev/compile_commands.json")).unwrap(),
    )
    .unwrap();
    // Paths are normalized to `/` so one expectation covers Windows.
    let command_tokens_for = |suffix: &str| -> Vec<String> {
        ccdb.as_array()
            .unwrap()
            .iter()
            .find(|e| {
                e["file"]
                    .as_str()
                    .is_some_and(|f| f.replace('\\', "/").ends_with(suffix))
            })
            .unwrap_or_else(|| panic!("compile entry for {suffix} present"))["arguments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_str().unwrap().replace('\\', "/"))
            .collect()
    };
    let value_of = |tokens: &[String], flag: &str| -> Option<String> {
        tokens
            .iter()
            .position(|t| t == flag)
            .map(|i| tokens[i + 1].clone())
    };
    // The Windows runner builds through the MSVC dialect, which
    // spells the two buckets `/I` and `/external:I` instead of the
    // GNU `-I` / `-isystem`.
    let (user_flag, system_flag) = if cfg!(windows) {
        ("/I", "/external:I")
    } else {
        ("-I", "-isystem")
    };

    let app_tokens = command_tokens_for("src/main.cc");
    let system_dir = value_of(&app_tokens, system_flag)
        .expect("app compile must mark fmt's include dir as a system include");
    assert!(
        system_dir.contains("sources/sha256") && system_dir.ends_with("/include"),
        "system include must point into the extracted cache: {system_dir}",
    );
    assert!(
        value_of(&app_tokens, user_flag).is_none(),
        "app compile must not also spell fmt's include dir as a user include: {app_tokens:?}",
    );

    let fmt_tokens = command_tokens_for("src/fmt.cc");
    assert_eq!(
        value_of(&fmt_tokens, user_flag).as_deref(),
        Some(system_dir.as_str()),
        "fmt's own compile keeps its include dir as a user include",
    );
    assert!(
        !fmt_tokens.iter().any(|t| t == system_flag),
        "fmt's own compile must not mark its own headers as system: {fmt_tokens:?}",
    );
}

#[test]
fn build_handles_transitive_registry_dependency() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();

    // Root depends only on spdlog; spdlog depends on fmt.
    let app_manifest = r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
spdlog = ">=1.0.0 <2.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["spdlog"]
"#;
    let app_main = "#include \"spdlog.h\"\nint main() { log_hello(); return 0; }\n";
    dir.child("app/cabin.toml").write_str(app_manifest).unwrap();
    dir.child("app/src/main.cc").write_str(app_main).unwrap();

    let fmt_archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let fmt_hex = make_archive(&fmt_archive, &fmt_archive_entries());

    let spdlog_manifest = r#"[package]
name = "spdlog"
version = "1.13.0"
cxx-standard = "c++17"

[dependencies]
fmt = ">=10.0.0 <11.0.0"

[target.spdlog]
type = "library"
sources = ["src/spdlog.cc"]
include-dirs = ["include"]
deps = ["fmt"]
"#;
    let spdlog_header = "#pragma once\nvoid log_hello();\n";
    let spdlog_src = r#"#include "spdlog.h"
#include "fmt.h"
void log_hello() { say_hello(); }
"#;
    let spdlog_archive = dir.path().join("index/archives/spdlog-1.13.0.zip");
    let spdlog_hex = make_archive(
        &spdlog_archive,
        &[
            ("cabin.toml", spdlog_manifest),
            ("include/spdlog.h", spdlog_header),
            ("src/spdlog.cc", spdlog_src),
        ],
    );

    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &fmt_hex,
        "archives/fmt-10.2.1.zip",
    );
    write_index_entry(
        &dir.path().join("index"),
        "spdlog",
        "1.13.0",
        r#"{ "fmt": ">=10.0.0 <11.0.0" }"#,
        &spdlog_hex,
        "archives/spdlog-1.13.0.zip",
    );

    let build_dir = dir.path().join("build");
    let cache = dir.path().join("cache");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();

    assert!(
        cache
            .join("sources/sha256")
            .join(&fmt_hex)
            .join("cabin.toml")
            .is_file()
    );
    assert!(
        cache
            .join("sources/sha256")
            .join(&spdlog_hex)
            .join("cabin.toml")
            .is_file()
    );
    assert!(
        build_dir
            .join("dev/packages/fmt")
            .join(host_static_lib("fmt"))
            .is_file()
    );
    assert!(
        build_dir
            .join("dev/packages/spdlog")
            .join(host_static_lib("spdlog"))
            .is_file()
    );
    assert!(
        build_dir
            .join("dev/packages/app")
            .join(host_exe("app"))
            .is_file()
    );
}

#[test]
fn fetch_fails_on_checksum_mismatch() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    make_archive(&archive, &fmt_archive_entries());
    let bogus_hex = "0".repeat(64);
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &bogus_hex,
        "archives/fmt-10.2.1.zip",
    );

    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("checksum mismatch"));
}

/// A checkout's committed `.cabin/config.toml` can point Cabin at a
/// hostile local index.  Its `source.path` must not reach a file outside
/// the index root, by absolute path or `..`, and the refusal must not
/// report the outside file's digest (the old checksum-mismatch message
/// did) or whether it exists.
#[test]
fn fetch_refuses_a_source_path_outside_the_index_root() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), None);
    let index = dir.path().join("index");
    let secret = dir.child("secret.txt");
    secret.write_str("private").unwrap();
    let secret_hex =
        cabin_core::hash::hash_reader(std::fs::File::open(secret.path()).unwrap()).unwrap();
    let absolute = secret.path().to_str().unwrap().to_owned();
    for source_path in [absolute.as_str(), "../secret.txt", "../missing.txt"] {
        write_index_entry(&index, "fmt", "10.2.1", "{}", &"0".repeat(64), source_path);
        cabin()
            .args(["fetch", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(&index)
            .arg("--cache-dir")
            .arg(dir.path().join("cache"))
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "is not a file inside the registry root",
            ))
            .stderr(predicate::str::contains(&secret_hex).not());
    }
}

#[test]
fn fetch_rejects_unsafe_archive() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &[("../escape.txt", "evil")]);
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("unsafe archive entry"));
    // The extractor writes into `sources/sha256/<hex>.partial.<pid>`,
    // so the `..` entry would land one level up.
    assert!(!cache.join("sources/sha256/escape.txt").exists());
}

#[test]
fn fetch_fails_when_index_has_no_source() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    // A resolver-only entry (no `revisions` map at all) resolves but
    // cannot be materialized.
    assert_fs::fixture::ChildPath::new(dir.path().join("index/fmt.json"))
        .write_str(
            r#"{
  "schema": 1,
  "name": "fmt",
  "versions": { "10.2.1": { "license": "MIT", "dependencies": {}, "yanked": false } }
}"#,
        )
        .unwrap();

    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("no source artifact"));
}

#[test]
fn frozen_uses_cache_after_initial_fetch() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &fmt_archive_entries());
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );

    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
    // With the source archive gone, only a cache hit lets --frozen succeed.
    fs::remove_file(&archive).unwrap();
    cabin()
        .args(["fetch", "--frozen", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
}

#[test]
fn frozen_fails_on_cache_miss() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &fmt_archive_entries());
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );
    // Pre-populate a lockfile so --frozen can run resolution.
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .assert()
        .success();

    let empty_cache = dir.path().join("empty-cache");
    cabin()
        .args(["fetch", "--frozen", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&empty_cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--frozen"))
        .stderr(predicate::str::contains("not cached"));
}

#[test]
fn frozen_does_not_write_lockfile_or_cache() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &fmt_archive_entries());
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );

    // No lockfile, no cache pre-populated. --frozen must refuse.
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--frozen", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--frozen"))
        .stderr(predicate::str::contains("does not exist"));
    assert!(!dir.path().join("app/cabin.lock").exists());
    let archive_in_cache = cache.join("archives/sha256").join(format!("{hex}.zip"));
    assert!(!archive_in_cache.exists());
}

#[test]
fn fetch_fails_when_archive_manifest_disagrees() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    // Archive declares fmt 10.1.0 but the index promises 10.2.1.
    let mut entries = fmt_archive_entries();
    entries[0].1 = r#"[package]
name = "fmt"
version = "10.1.0"
"#;
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &entries);
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("contains package"));
}

/// Cabin 0.18 accepted `workspace = false` beside a version, so a
/// registry can hold a package that says it.
#[test]
fn fetch_refuses_an_archive_whose_dependency_says_workspace_false() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let index = dir.path().join("index");
    let zlib = make_archive(
        &index.join("archives/zlib-1.3.0.zip"),
        &[("cabin.toml", &manifest_for("zlib", "1.3.0", &[]))],
    );
    write_index_entry(
        &index,
        "zlib",
        "1.3.0",
        "{}",
        &zlib,
        "archives/zlib-1.3.0.zip",
    );
    let fetch = |fmt_dependency: &str| {
        let manifest = format!("{FMT_PKG_MANIFEST}\n[dependencies]\nzlib = {fmt_dependency}\n");
        let mut entries = fmt_archive_entries();
        entries[0].1 = &manifest;
        let fmt = make_archive(&index.join("archives/fmt-10.2.1.zip"), &entries);
        write_index_entry(
            &index,
            "fmt",
            "10.2.1",
            r#"{"zlib": "^1.3"}"#,
            &fmt,
            "archives/fmt-10.2.1.zip",
        );
        let _ = fs::remove_file(dir.path().join("app/cabin.lock"));
        cabin()
            .args(["fetch", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(&index)
            .arg("--cache-dir")
            .arg(dir.path().join("cache"))
            .assert()
    };
    fetch(r#"{ version = "^1.3" }"#).success();
    fetch(r#"{ version = "^1.3", workspace = false }"#)
        .failure()
        .stderr(predicate::str::contains(
            r#"dependency "zlib" sets `workspace = false`"#,
        ));
}

/// The manifest of a package or recipe that does not load is in a
/// directory that is gone once the command ends, so the error names the
/// package instead.
#[test]
fn fetch_names_the_package_whose_manifest_does_not_load() {
    const NOT_TOML: &str = "version = ";
    const REFUSED: &str = r#"version = "10.2.1"
[dependencies]
zlib = { version = "1", workspace = false }"#;
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let index = dir.path().join("index");
    let quoted = "string values must be quoted";
    let refused = "sets `workspace = false`";
    for (kind, file, body, expected) in [
        ("archive", "cabin.toml", NOT_TOML, quoted),
        ("archive", "cabin.toml", REFUSED, refused),
        ("recipe", "cabin.toml", NOT_TOML, quoted),
        ("recipe", "cabin.toml", REFUSED, refused),
        ("recipe", "README.md", "", "failed to read manifest"),
        (
            "recipe",
            "cabin.toml",
            r#"version = "10.2.1""#,
            "declares no",
        ),
    ] {
        let manifest = format!("[package]\nname = \"fmt\"\n{body}\n");
        let hex = make_archive(&index.join("archives/fmt.zip"), &[(file, &manifest)]);
        write_index_entry_of(
            &index,
            "fmt",
            "10.2.1",
            "{}",
            &hex,
            kind,
            "archives/fmt.zip",
        );
        let _ = fs::remove_file(dir.path().join("app/cabin.lock"));
        let assertion = cabin()
            .args(["fetch", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-path")
            .arg(&index)
            .arg("--cache-dir")
            .arg(dir.path().join("cache"))
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
        for expected in [expected, "fmt 10.2.1"] {
            assert!(flat_contains(&stderr, expected), "{kind}: {stderr}");
        }
        assert!(!flat_contains(&stderr, ".partial."), "{kind}: {stderr}");
    }
}

#[test]
fn fetch_with_no_versioned_deps_succeeds() {
    let dir = TempDir::new().unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("cabin.toml"))
        .write_str(&manifest_for("solo", "0.1.0", &[]))
        .unwrap();
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success()
        .stdout(predicate::str::contains("(no registry dependencies"));
}

#[test]
fn build_uses_separate_cache_dir_when_specified() {
    let dir = TempDir::new().unwrap();
    write_app_using_fmt(dir.path(), Some(APP_MAIN));
    let archive = dir.path().join("index/archives/fmt-10.2.1.zip");
    let hex = make_archive(&archive, &fmt_archive_entries());
    write_index_entry(
        &dir.path().join("index"),
        "fmt",
        "10.2.1",
        "{}",
        &hex,
        "archives/fmt-10.2.1.zip",
    );

    let cache = dir.path().join("alt-cache");
    let cache_home = dir.path().join("cache-home");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(dir.path().join("index"))
        .arg("--cache-dir")
        .arg(&cache)
        .env("CABIN_CACHE_HOME", &cache_home)
        .assert()
        .success();
    assert!(
        cache
            .join("archives/sha256")
            .join(format!("{hex}.zip"))
            .is_file()
    );
    // The default cache must not have been populated.
    assert!(!cache_home.exists());
}

/// A local index that lists the C library `cabin-ports/answer 1.0.0`
/// as a recipe and carries the upstream archive it pins, and a C++
/// program in `app` that depends on it: `answer()` is 42 only with the
/// recipe's patch applied.
struct AnswerRecipe {
    index: PathBuf,
    app: assert_fs::fixture::ChildPath,
    /// The upstream archive in the index.
    carried: PathBuf,
    /// SHA-256 of the recipe archive and of the upstream archive.
    hex: String,
    pin: String,
}

fn answer_recipe(dir: &TempDir) -> AnswerRecipe {
    let index = dir.path().join("index");
    let files = [
        (
            "include/answer.h",
            r#"#ifdef __cplusplus
extern "C" {
#endif
int answer(void);
#ifdef __cplusplus
}
#endif
"#,
        ),
        ("src/answer.c", "int answer(void) { return 1; }\n"),
        ("docs/guide.txt", "not part of the package\n"),
    ]
    .map(|(path, body)| (path.to_owned(), body.to_owned()));
    let pin = write_upstream_archive(&dir.path().join("answer-1.0.tar.gz"), "answer-1.0", &files);
    let carried = index.join(format!("upstream/sha256/{pin}.tar.gz"));
    fs::create_dir_all(carried.parent().unwrap()).unwrap();
    fs::rename(dir.path().join("answer-1.0.tar.gz"), &carried).unwrap();

    let recipe_manifest = format!(
        r#"[package]
name = "cabin-ports/answer"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
include = ["include", "src", "patches"]

[package.upstream]
url = "https://ports.invalid/answer-1.0.tar.gz"
checksum = "sha256:{pin}"
format = "tar.gz"
strip-prefix = "answer-1.0"
patches = ["patches/answer.patch"]

[target.answer]
type = "library"
sources = ["src/answer.c"]
include-dirs = ["include"]
"#
    );
    let patch = "--- a/src/answer.c
+++ b/src/answer.c
@@ -1 +1 @@
-int answer(void) { return 1; }
+int answer(void) { return 42; }
";
    let hex = make_archive(
        &index.join("archives/answer.zip"),
        &[
            ("cabin.toml", &recipe_manifest),
            ("patches/answer.patch", patch),
        ],
    );
    write_index_entry_of(
        &index,
        "cabin-ports/answer",
        "1.0.0",
        "{}",
        &hex,
        "recipe",
        "../archives/answer.zip",
    );
    let app = assert_fs::fixture::ChildPath::new(dir.path().join("app"));
    app.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"cabin-ports/answer" = "=1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["cabin-ports/answer"]
"#,
        )
        .unwrap();
    app.child("src/main.cc")
        .write_str("#include \"answer.h\"\nint main() { return answer() == 42 ? 0 : 1; }\n")
        .unwrap();
    AnswerRecipe {
        index,
        app,
        carried,
        hex,
        pin,
    }
}

/// A registry package that is a recipe - here a C library a C++
/// program links - is rebuilt from the upstream archive its manifest
/// pins, which a file registry carries under `upstream/`, with the
/// recipe's patch applied.  The lockfile pins the recipe's digest.
/// An offline run with neither a cached nor a carried upstream archive
/// stops instead of downloading it, and an index that calls the locked
/// recipe an `archive` does not get it extracted as a source tree.
#[test]
fn build_rebuilds_a_recipe_from_the_upstream_archive_it_pins() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let AnswerRecipe {
        index,
        app,
        carried,
        hex,
        pin,
    } = answer_recipe(&dir);

    let build_dir = dir.path().join("build");
    let cache = dir.path().join("cache");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(std::process::Command::new(&exe).status().unwrap().success());

    let lock = fs::read_to_string(app.path().join("cabin.lock")).unwrap();
    assert!(
        lock.contains(&format!("checksum = \"sha256:{hex}\"")),
        "{lock}"
    );
    let tree = cache.join("recipes/sha256").join(&hex);
    assert!(tree.join("patches/answer.patch").is_file());
    assert!(!tree.join("docs").exists());
    assert!(
        cache
            .join(format!("upstream/sha256/{pin}.tar.gz"))
            .is_file()
    );

    fs::remove_file(&carried).unwrap();
    cabin()
        .args(["fetch", "--offline", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(dir.path().join("empty-cache"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "this run may not download https://ports.invalid/answer-1.0.tar.gz",
        ));

    write_index_entry_of(
        &index,
        "cabin-ports/answer",
        "1.0.0",
        "{}",
        &hex,
        "archive",
        "../archives/answer.zip",
    );
    cabin()
        .args(["fetch", "--locked", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("which only a recipe does"));
}

/// A recipe's copy step fills a configuration header from its template,
/// and the C library and the C++ program that links it both compile
/// the values of its `fill` table.
#[test]
fn a_recipe_builds_with_the_header_its_copy_step_fills() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    let files = [
        (
            "include/answer_config.h.in",
            "#cmakedefine01 ANSWER_ON\n#cmakedefine ANSWER_OFF\n\
             #define ANSWER_VALUE @ANSWER_VALUE@\n#define ANSWER_VERSION \"${ANSWER_VERSION}\"\n",
        ),
        (
            "include/answer.h",
            "#include \"answer_config.h\"\n#ifdef __cplusplus\nextern \"C\" {\n#endif\n\
             int answer(void);\n#ifdef __cplusplus\n}\n#endif\n",
        ),
        (
            "src/answer.c",
            "#include \"answer.h\"\n#if ANSWER_ON && !defined(ANSWER_OFF)\n\
             int answer(void) { return ANSWER_VALUE; }\n#endif\n",
        ),
    ]
    .map(|(path, body)| (path.to_owned(), body.to_owned()));
    let pin = write_upstream_archive(&dir.path().join("answer-1.0.tar.gz"), "answer-1.0", &files);
    let carried = index.join(format!("upstream/sha256/{pin}.tar.gz"));
    fs::create_dir_all(carried.parent().unwrap()).unwrap();
    fs::rename(dir.path().join("answer-1.0.tar.gz"), &carried).unwrap();
    let recipe_manifest = format!(
        r#"[package]
name = "cabin-ports/answer"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
include = ["include", "src"]

[package.upstream]
url = "https://ports.invalid/answer-1.0.tar.gz"
checksum = "sha256:{pin}"
format = "tar.gz"
strip-prefix = "answer-1.0"

[[package.upstream.copy]]
from = "include/answer_config.h.in"
to = "include/answer_config.h"
fill = {{ ANSWER_ON = true, ANSWER_OFF = false, ANSWER_VALUE = "42", ANSWER_VERSION = "1.0" }}

[target.answer]
type = "library"
sources = ["src/answer.c"]
include-dirs = ["include"]
"#
    );
    let hex = make_archive(
        &index.join("archives/answer.zip"),
        &[("cabin.toml", &recipe_manifest)],
    );
    write_index_entry_of(
        &index,
        "cabin-ports/answer",
        "1.0.0",
        "{}",
        &hex,
        "recipe",
        "../archives/answer.zip",
    );
    let app = assert_fs::fixture::ChildPath::new(dir.path().join("app"));
    app.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"cabin-ports/answer" = "=1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["cabin-ports/answer"]
"#,
        )
        .unwrap();
    app.child("src/main.cc")
        .write_str(
            "#include <cstring>\n#include \"answer.h\"\nint main() {\n  \
             return answer() == 42 && std::strcmp(ANSWER_VERSION, \"1.0\") == 0 ? 0 : 1;\n}\n",
        )
        .unwrap();

    let build_dir = dir.path().join("build");
    let cache = dir.path().join("cache");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(std::process::Command::new(&exe).status().unwrap().success());
    assert_eq!(
        fs::read_to_string(
            cache
                .join("recipes/sha256")
                .join(&hex)
                .join("include/answer_config.h")
        )
        .unwrap(),
        "#define ANSWER_ON 1\n/* #undef ANSWER_OFF */\n#define ANSWER_VALUE 42\n\
         #define ANSWER_VERSION \"1.0\"\n"
    );
}

/// A recipe's `empty-files` entry stands in for the generated header
/// its upstream source includes unconditionally: the C library builds
/// with the header empty and its value from `defines`, and the C++
/// program that links it sees that value.
#[test]
fn a_recipe_builds_a_source_that_includes_a_declared_empty_file() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    let files = [
        (
            "include/answer.h",
            r#"#ifdef __cplusplus
extern "C" {
#endif
int answer(void);
#ifdef __cplusplus
}
#endif
"#,
        ),
        (
            "src/answer.c",
            "#include <answer_config.h>\nint answer(void) { return ANSWER; }\n",
        ),
    ]
    .map(|(path, body)| (path.to_owned(), body.to_owned()));
    let pin = write_upstream_archive(
        &index.join("upstream/sha256/archive.tar.gz"),
        "answer-1.0",
        &files,
    );
    fs::rename(
        index.join("upstream/sha256/archive.tar.gz"),
        index.join(format!("upstream/sha256/{pin}.tar.gz")),
    )
    .unwrap();
    let recipe_manifest = format!(
        r#"[package]
name = "cabin-ports/answer"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[package.upstream]
url = "https://ports.invalid/answer-1.0.tar.gz"
checksum = "sha256:{pin}"
format = "tar.gz"
strip-prefix = "answer-1.0"
empty-files = ["cabin/answer_config.h"]

[target.answer]
type = "library"
sources = ["src/answer.c"]
include-dirs = ["include", "cabin"]
defines = ["ANSWER=42"]
"#
    );
    let hex = make_archive(
        &index.join("archives/answer.zip"),
        &[("cabin.toml", &recipe_manifest)],
    );
    write_index_entry_of(
        &index,
        "cabin-ports/answer",
        "1.0.0",
        "{}",
        &hex,
        "recipe",
        "../archives/answer.zip",
    );
    let app = dir.child("app");
    app.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"cabin-ports/answer" = "=1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["cabin-ports/answer"]
"#,
        )
        .unwrap();
    app.child("src/main.cc")
        .write_str("#include \"answer.h\"\nint main() { return answer() == 42 ? 0 : 1; }\n")
        .unwrap();

    let build_dir = dir.path().join("build");
    let cache = dir.path().join("cache");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(std::process::Command::new(&exe).status().unwrap().success());
    let tree = cache.join("recipes/sha256").join(&hex);
    assert_eq!(fs::read(tree.join("cabin/answer_config.h")).unwrap(), b"");
}

/// An upstream archive that does not hash to the recipe's pin fails the
/// fetch under its own code, which tooling can tell from a broken port
/// without reading the message, and nothing is cached under the pin.
#[test]
fn an_upstream_archive_that_misses_its_pin_fails_under_its_own_code() {
    let dir = TempDir::new().unwrap();
    let AnswerRecipe {
        index,
        app,
        carried,
        pin,
        ..
    } = answer_recipe(&dir);
    fs::write(&carried, b"not the pinned archive").unwrap();

    let cache = dir.path().join("cache");
    let output = cabin()
        .args(["fetch", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(&cache)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(
        stderr
            .lines()
            .any(|line| line == "cabin::artifact::upstream_checksum_mismatch"),
        "{stderr}"
    );
    assert!(!cache.join(format!("upstream/sha256/{pin}.tar.gz")).exists());
}

/// `cabin vendor` copies a recipe together with the upstream archive
/// it pins, so a build that reads the vendor directory as its index
/// rebuilds the package with an empty cache and no network.
#[test]
fn a_vendored_recipe_builds_offline() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let AnswerRecipe {
        index, app, pin, ..
    } = answer_recipe(&dir);
    let vendor = dir.path().join("vendor");
    cabin()
        .args(["vendor", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg(&vendor)
        .assert()
        .success();
    assert!(
        vendor
            .join(format!("upstream/sha256/{pin}.tar.gz"))
            .is_file()
    );

    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--offline", "--manifest-path"])
        .arg(app.path().join("cabin.toml"))
        .arg("--index-path")
        .arg(&vendor)
        .arg("--cache-dir")
        .arg(dir.path().join("empty-cache"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(std::process::Command::new(&exe).status().unwrap().success());
}

/// Rewrite the `cabin-ports/answer` index entry so 1.0.0 has two
/// revisions: the recipe `answer_recipe` wrote (`hex`) and a respin whose
/// recipe pins another upstream that the index does not carry.  The
/// respin is current, and the version-level `license` / `upstream`
/// describe it.  Returns the respin's upstream pin.
fn respin_answer_recipe(dir: &TempDir, index: &Path, hex: &str) -> String {
    let files = [
        ("include/answer.h", "int answer(void);\n"),
        ("src/answer.c", "int answer(void) { return 7; }\n"),
    ]
    .map(|(path, body)| (path.to_owned(), body.to_owned()));
    let pin2 = write_upstream_archive(&dir.path().join("answer-2.0.tar.gz"), "answer-2.0", &files);
    let upstream = format!(
        r#"[package.upstream]
url = "https://ports2.invalid/answer-2.0.tar.gz"
checksum = "sha256:{pin2}"
format = "tar.gz"
strip-prefix = "answer-2.0"
"#
    );
    let manifest = format!(
        r#"[package]
name = "cabin-ports/answer"
version = "1.0.0"
license = "Apache-2.0"
c-standard = "c11"

{upstream}
[target.answer]
type = "library"
sources = ["src/answer.c"]
include-dirs = ["include"]
"#
    );
    let hex2 = make_archive(
        &index.join("archives/answer-r2.zip"),
        &[("cabin.toml", &manifest)],
    );
    let (r1, r2) = (&hex[..16], &hex2[..16]);
    let body = format!(
        r#"{{
  "schema": 1,
  "name": "cabin-ports/answer",
  "versions": {{
    "1.0.0": {{
      "license": "Apache-2.0",
      "upstream": {{
        "url": "https://ports2.invalid/answer-2.0.tar.gz",
        "checksum": "sha256:{pin2}",
        "format": "tar.gz",
        "strip-prefix": "answer-2.0"
      }},
      "dependencies": {{}},
      "yanked": false,
      "revision": "{r2}",
      "revisions": {{
        "{r1}": {{
          "checksum": "sha256:{hex}",
          "published-at": "2026-01-01T00:00:00Z",
          "source": {{ "type": "recipe", "path": "../archives/answer.zip", "format": "zip" }}
        }},
        "{r2}": {{
          "checksum": "sha256:{hex2}",
          "published-at": "2026-02-01T00:00:00Z",
          "source": {{ "type": "recipe", "path": "../archives/answer-r2.zip", "format": "zip" }}
        }}
      }}
    }}
  }}
}}"#
    );
    fs::write(index.join("cabin-ports/answer.json"), body).unwrap();
    pin2
}

/// A lockfile pins a recipe revision, so a respin of the version that
/// swaps the upstream archive and the license changes neither what the
/// locked build compiles nor what `cabin vendor` records: the vendored
/// entry names the pinned revision's own license and upstream archive,
/// not the current revision's.
#[test]
fn a_locked_past_recipe_revision_keeps_its_own_recipe_and_license() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let AnswerRecipe {
        index,
        app,
        hex,
        pin,
        ..
    } = answer_recipe(&dir);
    let manifest = app.path().join("cabin.toml");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .success();

    let pin2 = respin_answer_recipe(&dir, &index, &hex);

    // Fresh caches from here on, so every step reads the archive the
    // pinned revision names instead of a tree the first fetch cached.
    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(dir.path().join("build-cache"))
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(std::process::Command::new(&exe).status().unwrap().success());
    let lock = fs::read_to_string(app.path().join("cabin.lock")).unwrap();
    assert!(
        lock.contains(&format!("checksum = \"sha256:{hex}\"")),
        "{lock}"
    );

    let vendor = dir.path().join("vendor");
    cabin()
        .args(["vendor", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(dir.path().join("vendor-cache"))
        .arg(&vendor)
        .assert()
        .success();
    let entry: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(vendor.join("packages/cabin-ports/answer.json")).unwrap(),
    )
    .unwrap();
    let version = &entry["versions"]["1.0.0"];
    assert_eq!(version["license"], "MIT");
    assert!(version.get("upstream").is_none(), "{version}");
    assert!(
        vendor
            .join(format!("upstream/sha256/{pin}.tar.gz"))
            .is_file()
    );
    assert!(
        !vendor
            .join(format!("upstream/sha256/{pin2}.tar.gz"))
            .exists()
    );
}

/// A vendored index that mixes a recipe with an ordinary archive builds
/// from the lockfile with an empty cache and no network, and missing
/// vendored input - the upstream archive or the recipe itself - fails
/// without a download attempt.
#[test]
fn a_vendored_mix_of_archive_and_recipe_packages_builds_offline_from_the_lock() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let AnswerRecipe {
        index,
        app,
        hex,
        pin,
        ..
    } = answer_recipe(&dir);
    let two = make_archive(
        &index.join("archives/two.zip"),
        &[
            (
                "cabin.toml",
                r#"[package]
name = "acme/two"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.two]
type = "library"
sources = ["src/two.c"]
include-dirs = ["include"]
"#,
            ),
            (
                "include/two.h",
                r#"#ifdef __cplusplus
extern "C"
#endif
int two(void);
"#,
            ),
            ("src/two.c", "int two(void) { return 2; }\n"),
        ],
    );
    write_index_entry(
        &index,
        "acme/two",
        "1.0.0",
        "{}",
        &two,
        "../archives/two.zip",
    );
    app.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"cabin-ports/answer" = "=1.0.0"
"acme/two" = "=1.0.0"

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["cabin-ports/answer", "acme/two"]
"#,
        )
        .unwrap();
    app.child("src/main.cc")
        .write_str(
            r#"#include "answer.h"
#include "two.h"
int main() { return answer() == 42 && two() == 2 ? 0 : 1; }
"#,
        )
        .unwrap();
    let manifest = app.path().join("cabin.toml");

    let cache = dir.path().join("cache");
    let vendor = dir.path().join("vendor");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
    cabin()
        .args(["vendor", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&index)
        .arg("--cache-dir")
        .arg(&cache)
        .arg(&vendor)
        .assert()
        .success();

    // An offline, locked build from the vendor directory alone, with
    // nothing cached anywhere.
    let offline = |name: &str| {
        let root = dir.path().join(name);
        let mut cmd = cabin();
        cmd.args(["build", "--offline", "--locked", "--manifest-path"])
            .arg(&manifest)
            .arg("--index-path")
            .arg(&vendor)
            .arg("--cache-dir")
            .arg(root.join("cache"))
            .arg("--build-dir")
            .arg(root.join("build"))
            .env("CABIN_CACHE_HOME", root.join("home"));
        cmd
    };
    offline("ok").assert().success();
    let exe = dir
        .path()
        .join("ok/build/dev/packages/app")
        .join(host_exe("app"));
    assert!(std::process::Command::new(&exe).status().unwrap().success());

    let upstream = vendor.join(format!("upstream/sha256/{pin}.tar.gz"));
    let upstream_bytes = fs::read(&upstream).unwrap();
    fs::remove_file(&upstream).unwrap();
    offline("no-upstream")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "this run may not download https://ports.invalid/answer-1.0.tar.gz",
        ));
    fs::write(&upstream, upstream_bytes).unwrap();

    let recipe = vendor.join(format!(
        "archives/cabin-ports/answer/cabin-ports-answer-1.0.0-{}.zip",
        &hex[..16]
    ));
    fs::remove_file(&recipe).unwrap();
    offline("no-recipe")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "is not a file inside the registry root",
        ));
}

/// An app whose own checkout holds the `fmt` index it fetches from.
fn write_app_with_index(dir: &Path) {
    write_app_using_fmt(dir, Some(APP_MAIN));
    let index = dir.join("app/index");
    let hex = make_archive(&index.join("archives/fmt.zip"), &fmt_archive_entries());
    write_index_entry(&index, "fmt", "10.2.1", "{}", &hex, "archives/fmt.zip");
}

#[test]
fn a_project_config_names_an_outside_cache_only_when_trusted() {
    let dir = TempDir::new().unwrap();
    write_app_with_index(dir.path());
    let config = dir.path().join("app/.cabin/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    let fetch = |cache_dir: &str| {
        fs::write(
            &config,
            format!(
                "[registry]\nindex-path = \"../index\"\n[paths]\ncache-dir = \"{cache_dir}\"\n"
            ),
        )
        .unwrap();
        let mut cmd = cabin_with_config();
        cmd.args(["fetch", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"));
        cmd.assert()
    };

    fetch("../../outside")
        .failure()
        .stderr(predicate::str::contains("[trust] projects"));
    assert!(!dir.path().join("outside").exists());

    fetch("cache").success();
    assert!(dir.path().join("app/.cabin/cache/sources").is_dir());
}

#[cfg(unix)]
#[test]
fn a_linked_cache_dir_is_refused() {
    let dir = TempDir::new().unwrap();
    // The workspace is a subdirectory of the checkout the command runs in.
    let repo = fs::canonicalize(dir.path()).unwrap().join("repo");
    write_app_with_index(&repo);
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, repo.join(".cache")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, repo.join("app/.cache")).unwrap();

    let fetch = || {
        let mut cmd = cabin();
        cmd.args(["fetch", "--manifest-path", "app/cabin.toml"])
            .args(["--index-path", "app/index"])
            .current_dir(&repo);
        cmd
    };
    let mut at_the_root = fetch();
    at_the_root.env("CABIN_CACHE_DIR", ".cache");
    let mut in_the_workspace = fetch();
    in_the_workspace
        .arg("--cache-dir")
        .arg(repo.join("app/.cache"));
    let mut in_the_cache_home = fetch();
    in_the_cache_home.env("CABIN_CACHE_HOME", ".cache");
    for mut cmd in [at_the_root, in_the_workspace, in_the_cache_home] {
        cmd.assert().failure().stderr(predicate::str::contains(
            "refusing to use the cache through symlink",
        ));
    }
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn the_cache_dir_that_is_checked_is_the_one_used() {
    let dir = TempDir::new().unwrap();
    write_app_with_index(dir.path());
    let app = dir.path().join("app");
    let elsewhere = dir.path().join("elsewhere/far");
    fs::create_dir_all(elsewhere.join("below")).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("below"), app.join("link")).unwrap();

    for (given, used) in [
        ("link/../cache", app.join("cache")),
        ("link/../../cache", dir.path().join("cache")),
    ] {
        cabin()
            .args(["fetch", "--index-path", "index", "--cache-dir", given])
            .current_dir(&app)
            .assert()
            .success();
        assert!(used.join("sources").is_dir(), "{given}");
    }

    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
    assert_eq!(
        fs::read_dir(dir.path().join("elsewhere")).unwrap().count(),
        1
    );
}

/// Outside the checkout a user may link the cache directory, though
/// nothing below it.
#[cfg(unix)]
#[test]
fn a_users_cache_may_be_a_symlink_but_hold_none() {
    let dir = TempDir::new().unwrap();
    write_app_with_index(dir.path());
    let real = dir.path().join("real");
    let cache = fs::canonicalize(dir.path()).unwrap().join("cache");
    fs::create_dir_all(&real).unwrap();
    std::os::unix::fs::symlink(&real, &cache).unwrap();
    // Run from the directory that holds the link: an absolute value is
    // not measured against the current directory.
    let fetch = || {
        let mut cmd = cabin();
        cmd.args(["fetch", "--manifest-path", "app/cabin.toml"])
            .args(["--index-path", "app/index", "--cache-dir"])
            .arg(&cache)
            .current_dir(fs::canonicalize(dir.path()).unwrap());
        cmd.assert()
    };

    fetch().success();
    assert!(real.join("sources").is_dir());

    let moved = dir.path().join("moved");
    fs::rename(real.join("sources"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, real.join("sources")).unwrap();
    fetch()
        .failure()
        .stderr(predicate::str::contains("CABIN_CACHE_HOME"));
}

/// The workspace root is recognized under any spelling of it.
#[cfg(unix)]
#[test]
fn a_cache_dir_spelled_through_a_linked_parent_is_checked() {
    let dir = TempDir::new().unwrap();
    let real = fs::canonicalize(dir.path()).unwrap().join("real");
    write_app_with_index(&real);
    let alias = real.with_file_name("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, real.join("app/.cache")).unwrap();

    let fetch = |cache: &str| {
        let mut cmd = cabin();
        cmd.args(["fetch", "--manifest-path"])
            .arg(real.join("app/cabin.toml"))
            .args(["--index-path"])
            .arg(real.join("app/index"))
            .arg("--cache-dir")
            .arg(alias.join("app").join(cache));
        cmd.assert()
    };

    fetch(".cache").failure().stderr(predicate::str::contains(
        "refusing to use the cache through symlink",
    ));
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0);
    fetch("plain").success();
}
