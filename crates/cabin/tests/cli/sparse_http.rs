use super::*;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Tiny static HTTP server backed by `tiny_http`.  Serves files
/// from a directory; missing files yield 404.
pub(crate) struct TestServer {
    server: Arc<tiny_http::Server>,
    thread: Option<JoinHandle<()>>,
    url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl TestServer {
    pub(crate) fn serve(root: PathBuf) -> Self {
        let server =
            Arc::new(tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback"));
        let addr = server.server_addr().to_ip().expect("loopback addr");
        let url = format!("http://{addr}");
        let server_for_thread = Arc::clone(&server);
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let thread = std::thread::spawn(move || {
            loop {
                let Ok(req) = server_for_thread.recv() else {
                    break;
                };
                let raw_url = req.url().to_string();
                seen.lock().unwrap().push(raw_url.clone());
                let path = raw_url
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .trim_start_matches('/')
                    .to_owned();
                if path.contains("..") {
                    let _ = req.respond(tiny_http::Response::empty(400));
                    continue;
                }
                let file_path = root.join(&path);
                if file_path.is_file() {
                    match fs::read(&file_path) {
                        Ok(bytes) => {
                            let _ = req.respond(tiny_http::Response::from_data(bytes));
                        }
                        Err(_) => {
                            let _ = req.respond(tiny_http::Response::empty(500));
                        }
                    }
                } else {
                    let _ = req.respond(tiny_http::Response::empty(404));
                }
            }
        });
        Self {
            server,
            thread: Some(thread),
            url,
            requests,
        }
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    /// The URL of every request so far, in order.
    pub(crate) fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Publish the scoped package `fmtlib/fmt` into a fresh file
/// registry through the real `cabin publish --registry-dir` flow, so
/// the fixture served over HTTP has exactly the scoped layout the
/// hosted registry speaks: `packages/fmtlib/fmt.json` and
/// `archives/fmtlib/fmt/fmtlib-fmt-10.2.1-<revision>.zip`, linked by
/// the canonical `../../archives/...` source path.
fn publish_scoped_fmt_to_registry(dir: &Path) -> PathBuf {
    let pkg_root = dir.join("pkg");
    assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
cxx-standard = "c++17"

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join("include/fmt.h"))
        .write_str("#pragma once\nvoid say_hello();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join("src/fmt.cc"))
        .write_str(
            r#"#include <iostream>
#include "fmt.h"
void say_hello() { std::cout << "hello from fmt\n"; }
"#,
        )
        .unwrap();
    let registry = dir.join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    registry
}

/// Hand-assemble a *bare*-name registry (`packages/fmt.json`,
/// `archives/fmt/fmt-10.2.1.zip`) from `cabin package` staging
/// output: `cabin publish` requires scoped names, `cabin package`
/// does not.
fn assemble_bare_fmt_registry(dir: &Path) -> PathBuf {
    let pkg_root = dir.join("pkg");
    assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "fmt"
version = "10.2.1"
cxx-standard = "c++17"

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join("include/fmt.h"))
        .write_str("#pragma once\nvoid say_hello();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join("src/fmt.cc"))
        .write_str(
            r#"#include <iostream>
#include "fmt.h"
void say_hello() { std::cout << "hello from fmt\n"; }
"#,
        )
        .unwrap();
    let dist = dir.join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();
    let staged: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dist.join("fmt-10.2.1.json")).unwrap()).unwrap();
    let revision = staged["checksum"]
        .as_str()
        .unwrap()
        .strip_prefix("sha256:")
        .unwrap()[..16]
        .to_owned();
    let mut revisions = serde_json::Map::new();
    revisions.insert(
        revision.clone(),
        serde_json::json!({
            "checksum": staged["checksum"],
            "published-at": "2026-01-01T00:00:00Z",
            "source": {
                "type": "archive",
                "path": "../archives/fmt/fmt-10.2.1.zip",
                "format": "zip"
            }
        }),
    );
    let mut version_entry = serde_json::json!({
        "license": "MIT",
        "dependencies": {},
        "yanked": false,
        "revision": revision,
        "revisions": revisions
    });
    if let Some(standards) = staged.get("standards") {
        version_entry["standards"] = standards.clone();
    }
    if let Some(links) = staged.get("links") {
        version_entry["links"] = links.clone();
    }
    let index = serde_json::json!({
        "schema": 1,
        "name": "fmt",
        "versions": { "10.2.1": version_entry }
    });
    let registry = dir.join("registry");
    assert_fs::fixture::ChildPath::new(registry.join("config.json"))
        .write_str(
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(registry.join("packages/fmt.json"))
        .write_str(&index.to_string())
        .unwrap();
    fs::create_dir_all(registry.join("archives/fmt")).unwrap();
    fs::copy(
        dist.join("fmt-10.2.1.zip"),
        registry.join("archives/fmt/fmt-10.2.1.zip"),
    )
    .unwrap();
    registry
}

#[test]
fn resolve_via_index_url_finds_published_package() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);

    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-url")
            .arg(server.url())
            .args(["--format", "json"]),
    );
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"fmtlib/fmt"),
        "fmtlib/fmt missing from resolve: {names:?}"
    );
}

/// A lockfile written by one resolve run is reused by the next:
/// `--locked` succeeds against the same registry and the lockfile
/// bytes do not change.
#[test]
fn resolve_reuses_the_lockfile_under_locked() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .assert()
        .success();
    let lock_path = dir.path().join("app/cabin.lock");
    let first = std::fs::read_to_string(&lock_path).unwrap();
    assert!(first.contains("fmtlib/fmt"), "{first}");

    cabin()
        .args(["resolve", "--locked", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .assert()
        .success();
    assert_eq!(
        first,
        std::fs::read_to_string(&lock_path).unwrap(),
        "--locked must not rewrite the lockfile"
    );
}

/// Bare names stay legal in locally-produced file registries, and
/// the sparse-HTTP client keeps reading their flat layout
/// (`packages/<name>.json`, `../archives/<name>/...`) when one is
/// served over HTTP.
#[test]
fn resolve_via_index_url_reads_bare_name_layouts() {
    let dir = TempDir::new().unwrap();
    let registry = assemble_bare_fmt_registry(dir.path());
    write_app_using_fmt(dir.path(), None);
    let server = TestServer::serve(registry);

    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-url")
            .arg(server.url())
            .args(["--format", "json"]),
    );
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"fmt"),
        "fmt missing from resolve: {names:?}"
    );
}

#[test]
fn fetch_via_index_url_extracts_archive_into_cache() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);

    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
    let sources = cache.join("sources/sha256");
    assert!(sources.is_dir());
    let mut found_cabin_toml = false;
    for entry in fs::read_dir(&sources).unwrap() {
        let entry = entry.unwrap();
        if entry.path().join("cabin.toml").is_file() {
            found_cabin_toml = true;
            break;
        }
    }
    assert!(
        found_cabin_toml,
        "expected an extracted cabin.toml in cache"
    );
}

/// A registry that declares `dl` hands out its archives from there:
/// the fetch succeeds with the archives on the `dl` server alone, and
/// the credential the index demands never reaches that other origin.
#[test]
fn fetch_downloads_archives_from_dl_without_the_index_credential() {
    const TOKEN: &str = "cabin_integrationTok1";
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);

    let downloads = dir.path().join("downloads");
    fs::create_dir(&downloads).unwrap();
    fs::rename(registry.join("archives"), downloads.join("archives")).unwrap();
    let dl = tiny_http::Server::http("127.0.0.1:0").expect("bind tiny_http on loopback");
    let dl_url = format!(
        "http://{}",
        dl.server_addr().to_ip().expect("loopback addr")
    );
    fs::write(
        registry.join("config.json"),
        format!(
            r#"{{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives","auth-required":true,"dl":"{dl_url}"}}"#
        ),
    )
    .unwrap();
    let index = super::remote_registry::AuthRegistryServer::serve(registry, TOKEN);

    let run = |args: &[&str]| {
        cabin()
            .args(args)
            .arg("--manifest-path")
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-url")
            .arg(index.url())
            .env("CABIN_CACHE_DIR", dir.path().join("cache"))
            .env("CABIN_REGISTRY_TOKEN", TOKEN)
            .assert()
    };
    run(&["resolve"]).success();
    let lock = dir.path().join("app/cabin.lock");
    let pinned = fs::read(&lock).unwrap();
    let fetch = |refusal: Option<(u16, &str)>| {
        std::thread::scope(|scope| {
            let served = scope.spawn(|| {
                let request = dl
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .unwrap()
                    .expect("an archive request reaches the dl server");
                assert!(
                    !request
                        .headers()
                        .iter()
                        .any(|h| h.field.equiv("Authorization")),
                    "the index credential reached the dl origin"
                );
                let archive = fs::read(downloads.join(request.url().trim_start_matches('/')))
                    .expect("the request names the moved archive");
                let response = match refusal {
                    Some((code, body)) => {
                        tiny_http::Response::from_string(body).with_status_code(code)
                    }
                    None => tiny_http::Response::from_data(archive),
                };
                request.respond(response).unwrap();
            });
            let result = run(&["fetch", "--locked"]);
            served.join().unwrap();
            assert_eq!(fs::read(&lock).unwrap(), pinned);
            result
        })
    };
    let plain = fetch(Some((403, "Forbidden"))).failure();
    let message = stderr_with_wrapping_joined(&plain);
    assert!(message.contains("cabin::index_http::error"), "{message}");
    assert!(message.contains("serverreturned403"), "{message}");
    assert!(message.contains("archiverevision"), "{message}");
    assert!(message.contains("pinnedchecksum"), "{message}");
    assert!(!message.contains("cabinlogin"), "{message}");

    let unavailable = fetch(Some((503, "Unavailable"))).failure();
    let message = stderr_with_wrapping_joined(&unavailable);
    assert!(message.contains("serverreturned503"), "{message}");
    assert!(!message.contains("archiverevision"), "{message}");

    let coded = fetch(Some((
        403,
        r#"{"errors":[{"code":"registry_private_alpha"}]}"#,
    )))
    .failure();
    let message = stderr_with_wrapping_joined(&coded);
    assert!(message.contains(&dl_url), "{message}");
    assert!(message.contains("privatealpha"), "{message}");
    assert!(!message.contains("archiverevision"), "{message}");
    fetch(None).success();
}

#[test]
fn build_via_index_url_builds_executable() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    let app_main = "#include \"fmt.h\"\nint main() { say_hello(); return 0; }\n";
    write_app_using_scoped_fmt(dir.path(), Some(app_main));
    let server = TestServer::serve(registry);

    let cache = dir.path().join("cache");
    let build_dir = dir.path().join("build");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();
    let exe = build_dir.join("dev/packages/app").join(host_exe("app"));
    assert!(exe.is_file());
    let output = std::process::Command::new(&exe).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains("hello from fmt"));
}

fn saved_package(cache: &Path, name: &str) -> PathBuf {
    fs::read_dir(cache.join("index"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("packages")
        .join(name)
        .with_extension("json")
}

#[test]
fn ordinary_builds_reuse_only_the_prepared_selection() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    crate::vendor_offline::write_registry_test_app(
        dir.path(),
        r#""acme/bbb" = { version = "^1", features = ["withc"] }"#,
        "",
    );
    let server = TestServer::serve(dir.path().join("registry"));
    let app = dir.path().join("app");
    let cache = dir.path().join("cache");
    let run = |args: &[&str]| {
        let mut cmd = cabin();
        cmd.current_dir(&app)
            .args(args)
            .args(["--index-url", server.url()])
            .env(cabin_env::CABIN_CACHE_DIR, &cache);
        cmd
    };
    run(&["build"]).assert().success();
    let cold = server.requests();
    assert!(cold.iter().any(|url| url.ends_with("/acme/ccc.json")));
    assert_eq!(
        cold.iter()
            .filter(|url| url.starts_with("/archives/"))
            .count(),
        3
    );
    let lock = app.join("cabin.lock");
    let pinned = fs::read(&lock).unwrap();
    run(&["check"]).assert().success();
    run(&["run"]).assert().success();

    dir.child("app/src/main.c")
        .write_str(
            r#"#include <stdio.h>
#include "aaa.h"
int main(void) { printf("edited %d\n", aaa_value()); return 0; }
"#,
        )
        .unwrap();
    run(&["build"]).assert().success();
    Command::new(app.join("build/dev/packages/app").join(host_exe("app")))
        .assert()
        .success()
        .stdout(predicate::str::contains("edited 7"));
    assert_eq!(server.requests(), cold);
    assert_eq!(fs::read(&lock).unwrap(), pinned);

    // The lock can retain ccc even if the saved aaa record no longer
    // requests the feature that activates it.
    let saved = saved_package(&cache, "acme/aaa");
    let document = fs::read(&saved).unwrap();
    let original: serde_json::Value = serde_json::from_slice(&document).unwrap();
    let mut incomplete = original.clone();
    let edge = &mut incomplete["versions"]["1.0.0"]["dependencies"]["acme/bbb"];
    assert_eq!(edge["features"], serde_json::json!(["withc"]));
    *edge = "^1".into();
    // The loader cannot even bind a mandatory edge if bbb is absent.
    let mut missing = original.clone();
    missing["versions"]["1.0.0"]["dependencies"]["acme/bbb"] =
        serde_json::json!({"version": "^1", "optional": true});
    let mut extra = original;
    extra["versions"]["1.0.0"]["features"] = serde_json::json!({"features": {"inactive": []}});
    for stale in [&incomplete, &missing, &extra] {
        let start = server.requests().len();
        fs::write(&saved, stale.to_string()).unwrap();
        run(&["build"]).assert().success();
        assert_eq!(&server.requests()[start..], &cold[..4]);
        assert_eq!(fs::read(&saved).unwrap(), document);
        assert_eq!(fs::read(&lock).unwrap(), pinned);
    }
    let cold = server.requests();
    run(&["run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("edited 7"));
    assert_eq!(server.requests(), cold);

    run(&["test"]).assert().success();
    let with_dev = server.requests();
    assert!(
        with_dev[cold.len()..]
            .iter()
            .any(|url| url.ends_with("/acme/devonly.json"))
    );
    assert_ne!(fs::read(&lock).unwrap(), pinned);
    run(&["test"])
        .assert()
        .success()
        .stdout(predicate::str::contains("test app:check ... ok"));
    run(&["build"]).assert().success();
    assert_eq!(server.requests(), with_dev);

    for args in [
        &["build", "--locked"][..],
        &["fetch"],
        &["resolve"],
        &["update"],
    ] {
        let start = server.requests().len();
        run(args).assert().success();
        let requests = server.requests();
        assert_eq!(requests[start], "/config.json", "{args:?}");
        assert!(
            requests[start..]
                .iter()
                .any(|url| url.ends_with("/acme/ccc.json"))
        );
    }

    // An inconsistent live selection must still fail the feature check.
    let start = server.requests().len();
    let pinned = fs::read(&lock).unwrap();
    for path in [saved, dir.path().join("registry/packages/acme/aaa.json")] {
        fs::write(path, incomplete.to_string()).unwrap();
    }
    run(&["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("enables dependency `acme/ccc`"));
    assert_eq!(&server.requests()[start..], &cold[..3]);
    assert_eq!(fs::read(&lock).unwrap(), pinned);
}

#[test]
fn warm_build_revalidates_the_saved_index_and_cached_sources() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    let server = TestServer::serve(registry.clone());
    write_app_using_scoped_fmt(dir.path(), Some("int main() {}\n"));
    let cache = cabin_artifact::ArtifactCache::new(dir.path().join("cache"));
    let run = |args: &[&str]| {
        let mut cmd = cabin();
        cmd.current_dir(dir.path().join("app"))
            .args(args)
            .args(["--index-url", server.url()])
            .env(cabin_env::CABIN_CACHE_DIR, cache.root());
        cmd
    };
    run(&["fetch"]).assert().success();
    let cold = server.requests();
    let lock = dir.path().join("app/cabin.lock");
    let pinned = fs::read(&lock).unwrap();
    let parsed = cabin_lockfile::read_lockfile(&lock).unwrap();
    let hex = parsed.packages[0].checksum.as_ref().unwrap().hex();
    let archive = cache.archive_path(hex);
    let bytes = fs::read(&archive).unwrap();
    let manifest = cache.source_dir(hex).join("cabin.toml");
    let saved = saved_package(cache.root(), "fmtlib/fmt");
    let document = fs::read(&saved).unwrap();
    let rebuild = |expected: &[String]| {
        let start = server.requests().len();
        run(&["build"])
            .assert()
            .success()
            .stderr(predicate::str::contains("without the network").not());
        assert_eq!(&server.requests()[start..], expected);
        assert_eq!(fs::read(&lock).unwrap(), pinned);
    };
    // Another version's dependencies have no bearing on this pin.
    let mut other: serde_json::Value = serde_json::from_slice(&document).unwrap();
    other["versions"]["9.0.0"] = serde_json::json!({
        "license": "MIT", "dependencies": {"absent": "^1"}
    });
    fs::write(&saved, other.to_string()).unwrap();
    rebuild(&[]);

    fs::remove_file(&saved).unwrap();
    rebuild(&cold[..2]);
    fs::write(&saved, "{").unwrap();
    rebuild(&cold[..2]);
    let mut empty: serde_json::Value = serde_json::from_slice(&document).unwrap();
    empty["versions"] = serde_json::json!({});
    fs::write(&saved, empty.to_string()).unwrap();
    run(&["build", "--offline"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("which may be older"));
    rebuild(&cold[..2]);
    other["versions"]["10.2.1"] = serde_json::json!({"license": "MIT"});
    fs::write(&saved, other.to_string()).unwrap();
    rebuild(&cold[..2]);
    assert_eq!(fs::read(&saved).unwrap(), document);

    fs::write(&manifest, "invalid").unwrap();
    rebuild(&cold[..2]);
    fs::remove_file(&archive).unwrap();
    rebuild(&cold);
    fs::write(&archive, "corrupt").unwrap();
    rebuild(&cold);
    assert_eq!(fs::read(&archive).unwrap(), bytes);

    #[cfg(unix)]
    {
        let real = dir.path().join("real.zip");
        fs::rename(&archive, &real).unwrap();
        std::os::unix::fs::symlink(&real, &archive).unwrap();
        let requests = server.requests();
        run(&["build"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("symlink"));
        assert_eq!(server.requests(), requests);
        fs::remove_file(&archive).unwrap();
        fs::rename(real, &archive).unwrap();
    }

    // Only the pinned revision may declare a script. A stale declaration
    // needs a live read. A live disagreement remains an error.
    let live = registry.join("packages/fmtlib/fmt.json");
    let mut declared: serde_json::Value = serde_json::from_slice(&document).unwrap();
    declared["versions"]["10.2.1"]["build-script"] = "build.cpp".into();
    fs::write(&saved, declared.to_string()).unwrap();
    rebuild(&cold[..2]);
    assert_eq!(fs::read(&saved).unwrap(), document);
    rebuild(&[]);

    // Discovery errors are independent of freshness. Without a script
    // declaration, neither file is a build input.
    let c = manifest.with_file_name("build.c");
    let cpp = manifest.with_file_name("build.cpp");
    for path in [&c, &cpp] {
        fs::write(path, "#error undeclared script\n").unwrap();
    }
    rebuild(&[]);
    fs::write(&saved, declared.to_string()).unwrap();
    let requests = server.requests();
    run(&["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("holds both"));
    assert_eq!(server.requests(), requests);
    fs::remove_file(c).unwrap();
    fs::remove_file(cpp).unwrap();

    fs::write(&live, declared.to_string()).unwrap();
    for (args, expected) in [
        (&["build", "--frozen"][..], &cold[..0]),
        (&["build"][..], &cold[..2]),
    ] {
        let start = server.requests().len();
        run(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("which its archive does not hold"));
        assert_eq!(fs::read(&lock).unwrap(), pinned);
        assert_eq!(&server.requests()[start..], expected);
    }
    fs::write(&live, &document).unwrap();
    rebuild(&cold[..2]);

    // A live check still observes a missing pin. A subsequent ordinary
    // build must refresh the saved absence before accepting this archive.
    fs::remove_file(&live).unwrap();
    rebuild(&[]);
    run(&["build", "--locked"]).assert().failure();
    run(&["build"]).assert().failure();
    assert_eq!(fs::read(&lock).unwrap(), pinned);
    fs::write(live, document).unwrap();
    rebuild(&cold[..2]);

    fs::write(&archive, "corrupt").unwrap();
    fs::write(
        registry.join(cold[2].trim_start_matches('/')),
        "also corrupt",
    )
    .unwrap();
    run(&["build"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("checksum mismatch"));
    assert_eq!(fs::read(lock).unwrap(), pinned);
}

#[test]
fn warm_build_uses_the_effective_index_and_current_override_policy() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    let original = TestServer::serve(registry.clone());
    let mirror = TestServer::serve(registry);
    write_app_using_scoped_fmt(dir.path(), Some("int main() {}\n"));
    let app = dir.path().join("app");
    let home = dir.path().join("home");
    let run = |args: &[&str]| {
        cabin_with_config()
            .current_dir(&app)
            .args(args)
            .env(cabin_env::CABIN_CONFIG_HOME, &home)
            .env(cabin_env::CABIN_CACHE_DIR, dir.path().join("cache"))
            .assert()
            .success();
    };
    let direct = format!("[registry]\nindex-url = '{}'\n", original.url());
    let config = dir.child("home/config.toml");
    config.write_str(&direct).unwrap();
    run(&["build"]);
    let online = original.requests();
    let lock = app.join("cabin.lock");
    let plain = fs::read(&lock).unwrap();
    config
        .write_str(&format!("[registry]\nindex-url = '{}'\n", mirror.url()))
        .unwrap();
    run(&["build"]);
    assert_eq!(mirror.requests(), online[..2]);
    assert_eq!(fs::read(&lock).unwrap(), plain);

    // Both indexes are now warm. This mapping still changes the lock.
    config
        .write_str(&format!(
            r"{direct}[source-replacement]
'{}' = {{ index-url = '{}' }}
",
            original.url(),
            mirror.url()
        ))
        .unwrap();
    run(&["build"]);
    let redirected = mirror.requests();
    assert_eq!(&redirected[2..], &online[..2]);
    assert_ne!(fs::read(&lock).unwrap(), plain);
    run(&["build"]);
    assert_eq!(mirror.requests(), redirected);
    assert_eq!(original.requests(), online);
    run(&["build", "--no-patches"]);
    assert_eq!(&original.requests()[online.len()..], &online[..2]);
    assert_eq!(fs::read(&lock).unwrap(), plain);
}

#[test]
fn empty_fetch_and_vendor_reject_conflicting_indexes_before_writing() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
"#,
        )
        .unwrap();
    let server = TestServer::serve(dir.path().join("unused"));
    let run = |command| {
        let mut cmd = cabin();
        cmd.current_dir(dir.path()).args([
            command,
            "--index-url",
            server.url(),
            "--cache-dir",
            "cache",
        ]);
        cmd
    };
    for command in ["fetch", "vendor"] {
        run(command)
            .args(["--index-path", "local"])
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains(
                "use either --index-path or --index-url, not both",
            ));
    }
    dir.child("vendor").assert(predicate::path::missing());
    run("fetch").assert().success();
    run("vendor").assert().success();
    dir.child("vendor/config.json")
        .assert(predicate::path::is_file());
    dir.child("cabin.lock").assert(predicate::path::missing());
    dir.child("cache").assert(predicate::path::missing());
    assert!(server.requests().is_empty());
}

#[test]
fn index_path_and_index_url_together_fail() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry.clone());
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--index-url")
        .arg(server.url())
        .assert()
        .failure()
        .stderr(predicate::str::contains("--index-path"))
        .stderr(predicate::str::contains("--index-url"));
}

#[test]
fn http_package_not_found_surfaces_clear_error() {
    let dir = TempDir::new().unwrap();
    let empty_registry = dir.path().join("registry");
    assert_fs::fixture::ChildPath::new(empty_registry.join("packages"))
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(empty_registry.join("archives"))
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(empty_registry.join("config.json"))
        .write_str(
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
        )
        .unwrap();
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(empty_registry);
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "package \"fmtlib/fmt\" was not found in index",
        ));
}

#[test]
fn http_invalid_metadata_surfaces_clear_error() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    assert_fs::fixture::ChildPath::new(registry.join("packages"))
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(registry.join("archives"))
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(registry.join("config.json"))
        .write_str(
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(registry.join("packages/fmtlib/fmt.json"))
        .write_binary(b"{ not really json")
        .unwrap();
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid package metadata"));
}

/// A remote registry picks the JSON keys of the metadata it serves, and
/// the parse error quotes the rejected key back.
#[test]
fn http_metadata_cannot_smuggle_terminal_escapes_into_diagnostics() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    assert_fs::fixture::ChildPath::new(registry.join("packages"))
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(registry.join("archives"))
        .create_dir_all()
        .unwrap();
    assert_fs::fixture::ChildPath::new(registry.join("config.json"))
        .write_str(
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
        )
        .unwrap();
    // Valid JSON whose sole key is unknown, so `deny_unknown_fields`
    // quotes the key back; `\u001b` decodes to ESC, and `ESC [ 2 K`
    // erases the line the terminal is on.
    assert_fs::fixture::ChildPath::new(registry.join("packages/fmtlib/fmt.json"))
        .write_str(r#"{"\u001b[2Khidden":1}"#)
        .unwrap();
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);
    let assertion = cabin()
        .args(["resolve", "--color", "never", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .assert()
        .failure()
        .stderr(predicate::str::contains("\u{1b}").not());
    assert!(
        stderr_with_wrapping_joined(&assertion).contains(r"\u{1b}[2Khidden"),
        "expected the escaped key in stderr: {}",
        String::from_utf8_lossy(&assertion.get_output().stderr)
    );
}

#[test]
fn cross_origin_http_artifact_url_is_rejected() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    let pkg_index = registry.join("packages/fmtlib/fmt.json");
    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&pkg_index).unwrap()).unwrap();
    let revision = value["versions"]["10.2.1"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    value["versions"]["10.2.1"]["revisions"][&revision]["source"]["path"] =
        serde_json::Value::String("http://127.0.0.1/archives/fmt.zip".into());
    assert_fs::fixture::ChildPath::new(&pkg_index)
        .write_str(&(serde_json::to_string_pretty(&value).unwrap() + "\n"))
        .unwrap();
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .assert()
        .failure()
        .stderr(predicate::str::contains("same origin"));
}

/// The transport's own account of a failed archive request reaches the
/// user through the fetch error that wraps it.
#[test]
fn http_artifact_not_found_names_the_cause() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    fs::remove_dir_all(registry.join("archives")).unwrap();
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("artifact not found (404)"));
}

#[test]
fn http_artifact_checksum_mismatch_fails() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    let pkg_index = registry.join("packages/fmtlib/fmt.json");
    let mut value: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&pkg_index).unwrap()).unwrap();
    let revision = value["versions"]["10.2.1"]["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    // Tamper only the digest's tail: the revision id stays the
    // checksum's prefix (the loader validates that pairing), so the
    // mismatch surfaces at fetch time, not at load time.
    value["versions"]["10.2.1"]["revisions"][&revision]["checksum"] =
        serde_json::Value::String(format!("sha256:{revision}{}", "0".repeat(48)));
    assert_fs::fixture::ChildPath::new(&pkg_index)
        .write_str(&(serde_json::to_string_pretty(&value).unwrap() + "\n"))
        .unwrap();
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(server.url())
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .failure()
        .stderr(predicate::str::contains("checksum mismatch"));
}

#[test]
fn relative_artifact_path_resolves_correctly() {
    // The scoped `../../archives/<scope>/<name>/...zip` source path
    // must resolve against the package metadata URL.  The index sits
    // below `/registry/`, so the artifact exists only at
    // `/registry/archives/...`; any other base (the origin root, or
    // the metadata file treated as a directory) 404s and fails the
    // fetch.
    let dir = TempDir::new().unwrap();
    publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(dir.path().to_path_buf());
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-url")
        .arg(format!("{}/registry", server.url()))
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
    assert!(
        fs::read_dir(cache.join("sources/sha256"))
            .unwrap()
            .any(|entry| entry.unwrap().path().join("cabin.toml").is_file()),
        "expected the fetched archive extracted in the cache"
    );
}

#[test]
fn resolved_tree_only_reads_existing_pins_index_and_artifacts() {
    let dir = TempDir::new().unwrap();
    let server = TestServer::serve(publish_scoped_fmt_to_registry(dir.path()));
    write_app_using_scoped_fmt(dir.path(), None);
    let app = dir.path().join("app");
    let lock = app.join("cabin.lock");
    let cache = dir.path().join("cache");
    let run = |args: &[&str]| {
        let mut cmd = cabin();
        cmd.current_dir(&app)
            .args(args)
            .args(["--index-url", server.url()])
            .env("CABIN_CACHE_DIR", &cache)
            .env("CC", "no-such-compiler")
            .env("CXX", "no-such-compiler");
        cmd
    };
    let tree = ["tree", "--resolved", "--format", "json"];
    let missing = || {
        run(&tree)
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains("cabin fetch"));
    };
    missing();
    assert!(!lock.exists() && !cache.exists());
    assert!(server.requests().is_empty());

    run(&["resolve"]).assert().success();
    let pinned = fs::read_to_string(&lock).unwrap();
    let resolved = server.requests();
    let saved = dir.path().join("saved");
    fs::rename(&cache, &saved).unwrap();
    missing();
    assert!(!cache.exists());
    fs::rename(&saved, &cache).unwrap();
    missing();
    assert_eq!(server.requests(), resolved);
    assert_eq!(fs::read_to_string(&lock).unwrap(), pinned);

    run(&["fetch", "--locked"]).assert().success();
    let fetched = server.requests();
    let graph = run_json(&mut run(&tree));
    let fmt = &graph[0]["children"][0];
    assert_eq!(fmt["name"], "fmtlib/fmt");
    assert_eq!(fmt["version"], "10.2.1");
    let checksum = fmt["source"]["checksum"].as_str().unwrap();
    assert!(pinned.contains(checksum));
    run(&["tree", "--resolved"])
        .assert()
        .success()
        .stdout(predicate::str::contains(format!(
            "fmtlib/fmt v10.2.1 [normal] (registry, {checksum})"
        )));
    let mut missing_pin = cabin_lockfile::read_lockfile(&lock).unwrap();
    missing_pin.packages.clear();
    cabin_lockfile::write_lockfile(&lock, &missing_pin).unwrap();
    missing();
    assert_eq!(cabin_lockfile::read_lockfile(&lock).unwrap(), missing_pin);
    fs::write(&lock, &pinned).unwrap();
    cabin()
        .current_dir(&app)
        .args(["tree", "--format", "json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("fmtlib/fmt").not());

    let archive = cabin_artifact::ArtifactCache::new(&cache)
        .archive_path(checksum.strip_prefix("sha256:").unwrap());
    fs::remove_file(&archive).unwrap();
    missing();
    assert!(!archive.exists());
    assert!(!app.join("build").exists());
    assert_eq!(fs::read_to_string(lock).unwrap(), pinned);
    assert_eq!(server.requests(), fetched);
}

/// After one run with the network, `--offline` and `--frozen` need the
/// registry no more: they read the documents and archives that run left
/// in the cache.  `cabin resolve` leaves no archives.
#[test]
fn a_fetched_url_index_is_used_without_the_network() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry);
    let cache = dir.path().join("cache");
    let run = |args: &[&str]| {
        cabin()
            .args(args)
            .arg("--manifest-path")
            .arg(dir.path().join("app/cabin.toml"))
            .args(["--index-url", server.url()])
            .env("CABIN_CACHE_DIR", &cache)
            .assert()
    };
    let not_saved = predicate::str::contains("`config.json` of the index")
        .and(predicate::str::contains("was not saved"));

    let not_cached = predicate::str::contains("it is not in the cache");

    run(&["resolve", "--offline"]).failure().stderr(not_saved);
    run(&["resolve"]).success();
    run(&["resolve", "--offline"]).success();
    run(&["fetch", "--offline"])
        .failure()
        .stderr(not_cached.clone());
    run(&["fetch"]).success();
    let online = server.requests();

    for args in [
        ["fetch", "--frozen"],
        ["fetch", "--offline"],
        ["resolve", "--frozen"],
        ["update", "--offline"],
    ] {
        run(&args).success();
    }
    fs::remove_dir_all(cache.join("archives")).unwrap();
    run(&["fetch", "--offline"]).failure().stderr(not_cached);
    assert_eq!(server.requests(), online);
}

/// A checkout may carry a link where the user's cache directory points.
/// A lookup then still works, and saves nothing behind the link.
#[cfg(unix)]
#[test]
fn a_lookup_saves_no_documents_through_a_link_in_the_checkout() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    // `add` asks no index about a package the manifest names already.
    dir.child("app/cabin.toml")
        .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
        .unwrap();
    let server = TestServer::serve(registry);
    let app = dir.path().join("app");
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, app.join(".cache")).unwrap();
    for command in ["info", "add"] {
        let asked = server.requests().len();
        cabin()
            .args([command, "fmtlib/fmt", "--index-url", server.url()])
            .current_dir(&app)
            .env("CABIN_CACHE_DIR", app.join(".cache/cabin"))
            .assert()
            .success()
            .stderr(predicate::str::contains("cannot save the index"));
        assert_eq!(server.requests().len(), asked + 2, "{command}");
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{command}");
    }
}

/// What an offline run locked is held against the registry later: when
/// the registry no longer lists those bytes, a locked run fails.
#[test]
fn a_lockfile_written_offline_still_pins_the_archive() {
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry.clone());
    let run = |args: &[&str]| {
        cabin()
            .arg("fetch")
            .args(args)
            .arg("--manifest-path")
            .arg(dir.path().join("app/cabin.toml"))
            .args(["--index-url", server.url()])
            .env("CABIN_CACHE_DIR", dir.path().join("cache"))
            .assert()
    };
    run(&[]).success();
    let lockfile = dir.path().join("app/cabin.lock");
    let locked = fs::read(&lockfile).unwrap();
    fs::remove_file(&lockfile).unwrap();
    run(&["--offline"]).success();
    assert_eq!(fs::read(&lockfile).unwrap(), locked);

    let document = registry.join("packages/fmtlib/fmt.json");
    let mut entry: serde_json::Value =
        serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
    let version = &mut entry["versions"]["10.2.1"];
    let mut revision = version["revisions"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    let other = "0".repeat(64);
    revision["checksum"] = format!("sha256:{other}").into();
    version["revision"] = other[..16].into();
    version["revisions"] = serde_json::json!({ &other[..16]: revision });
    fs::write(&document, entry.to_string()).unwrap();
    run(&["--locked"])
        .failure()
        .stderr(predicate::str::contains(
            "checksum mismatch for locked package",
        ));
    assert_eq!(fs::read(&lockfile).unwrap(), locked);
}

/// An offline conflict says how old the index it is about may be, and a
/// name the registry did not have stays one that only matters when it
/// is needed.
#[test]
fn an_offline_run_knows_the_index_as_it_was_last_read() {
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    dir.child("index/config.json")
        .write_str(
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
        )
        .unwrap();
    let checksum = make_archive(
        &index.join("archives/lib.zip"),
        &[(
            "cabin.toml",
            "[package]\nname = \"lib\"\nversion = \"1.0.0\"\nlicense = \"MIT\"\n",
        )],
    );
    write_index_entry(
        &index.join("packages"),
        "lib",
        "1.0.0",
        "{}",
        &checksum,
        "../archives/lib.zip",
    );
    // Another version needs a package that nobody published.
    let document = index.join("packages/lib.json");
    let mut entry: serde_json::Value =
        serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
    let mut other = entry["versions"]["1.0.0"].clone();
    other["dependencies"] = serde_json::json!({ "ghost": "^1" });
    entry["versions"]["0.9.0"] = other;
    fs::write(&document, entry.to_string()).unwrap();

    let server = TestServer::serve(index);
    let fetch = |requirement: &str, flags: &[&str]| {
        dir.child("app/cabin.toml")
            .write_str(&format!(
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nlib = \"{requirement}\"\n"
            ))
            .unwrap();
        cabin()
            .arg("fetch")
            .args(flags)
            .arg("--manifest-path")
            .arg(dir.path().join("app/cabin.toml"))
            .args(["--index-url", server.url()])
            .env("CABIN_CACHE_DIR", dir.path().join("cache"))
            .assert()
    };
    fetch("=1.0.0", &[]).success();
    fetch("=1.0.0", &["--offline"]).success();
    let failed = fetch("=0.9.0", &["--offline"]).failure();
    let stderr = stderr_with_wrapping_joined(&failed);
    assert!(stderr.contains("ghost"), "{stderr}");
    assert!(
        stderr.contains("runoncewiththenetworkbeforeyouupdatethelockfile"),
        "{stderr}"
    );
}

/// A version published later can need a package that no run saved.  That
/// matters to a run that selects it, not to one that keeps its pin.
#[test]
fn an_offline_run_needs_no_document_of_a_version_it_does_not_select() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = publish_scoped_fmt_to_registry(dir.path());
    write_app_using_scoped_fmt(dir.path(), None);
    let server = TestServer::serve(registry.clone());
    let run = |args: &[&str]| {
        cabin()
            .args(args)
            .args(["--index-url", server.url()])
            .current_dir(dir.path().join("app"))
            .env(cabin_env::CABIN_CACHE_DIR, dir.path().join("cache"))
            .assert()
    };
    run(&["fetch"]).success();
    let lockfile = dir.path().join("app/cabin.lock");
    let locked = fs::read(&lockfile).unwrap();

    let document = registry.join("packages/fmtlib/fmt.json");
    let mut entry: serde_json::Value =
        serde_json::from_slice(&fs::read(&document).unwrap()).unwrap();
    let mut newer = entry["versions"]["10.2.1"].clone();
    newer["dependencies"] = serde_json::json!({ "fmtlib/extra": "^1" });
    entry["versions"]["10.2.2"] = newer;
    fs::write(&document, entry.to_string()).unwrap();
    run(&["info", "fmtlib/fmt"]).success();

    for args in [
        &["resolve", "--locked", "--offline"][..],
        &["fetch", "--offline"],
        &["fetch", "--frozen"],
        &["vendor", "--offline", "--frozen"],
    ] {
        run(args).success();
        assert_eq!(fs::read(&lockfile).unwrap(), locked, "{args:?}");
    }
    run(&["update", "--offline"])
        .failure()
        .stderr(predicate::str::contains("extra.json"));
    assert_eq!(fs::read(&lockfile).unwrap(), locked);

    // A publish verifies against the index under the packages it is
    // about to publish.
    dir.child("user/cabin.toml")
        .write_str(
            r#"[package]
name = "acme/user"
version = "0.1.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
"fmtlib/fmt" = "=10.2.1"

[target.user]
type = "library"
sources = ["user.cc"]
"#,
        )
        .unwrap();
    dir.child("user/user.cc")
        .write_str("int user() { return 0; }\n")
        .unwrap();
    dir.child("config/config.toml")
        .write_str(&format!("[registry]\nindex-url = \"{}\"\n", server.url()))
        .unwrap();
    cabin_with_config()
        .args(["publish", "--dry-run"])
        .current_dir(dir.path().join("user"))
        .env(cabin_env::CABIN_CONFIG_HOME, dir.path().join("config"))
        .env(cabin_env::CABIN_CACHE_DIR, dir.path().join("cache"))
        .env(cabin_env::CABIN_NET_OFFLINE, "1")
        .assert()
        .success()
        .stderr(predicate::str::contains("Verifying acme/user 0.1.0"));
}

/// A fork dependency of a transitively-activated patch can name a
/// package no upstream metadata references, so the initial metadata
/// walk never reads it.  Resolution reads it on demand instead of
/// failing with an unknown package.
#[test]
fn index_url_extends_crawl_for_transitively_activated_patch_deps() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    assert_fs::fixture::ChildPath::new(registry.join("config.json"))
        .write_str(
            r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#,
        )
        .unwrap();
    for (name, deps) in [
        ("aaa", r#"{ "bbb": ">=1" }"#),
        ("bbb", r#"{}"#),
        // Unreachable from any upstream metadata: only the bbb
        // fork's own [dependencies] names it.
        ("ccc", r#"{}"#),
    ] {
        assert_fs::fixture::ChildPath::new(registry.join(format!("packages/{name}.json")))
            .write_str(&format!(
                r#"{{
  "schema": 1,
  "name": "{name}",
  "versions": {{
    "1.0.0": {{
      "license": "MIT",
      "dependencies": {deps},
      "yanked": false
    }}
  }}
}}"#
            ))
            .unwrap();
    }
    assert_fs::fixture::ChildPath::new(dir.path().join("bbb-fork/cabin.toml"))
        .write_str(
            r#"[package]
name = "bbb"
version = "1.0.0"

[dependencies]
ccc = ">=1"

[target.bbb]
type = "library"
sources = ["src/bbb.c"]
c-standard = "c11"
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("bbb-fork/src/bbb.c"))
        .write_str("void b(void) {}\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
aaa = ">=1"

[patch]
bbb = { path = "../bbb-fork" }

[target.app]
type = "executable"
sources = ["src/main.c"]
c-standard = "c11"
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("app/src/main.c"))
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    let server = TestServer::serve(registry);

    let value = run_json(
        cabin()
            .args(["resolve", "--manifest-path"])
            .arg(dir.path().join("app/cabin.toml"))
            .arg("--index-url")
            .arg(server.url())
            .args(["--format", "json"]),
    );
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"ccc"),
        "the fork's crawl-invisible dependency must resolve: {names:?}"
    );
}
