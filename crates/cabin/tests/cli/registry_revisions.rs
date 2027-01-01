//! Packaging-revision behavior across the client flows: revisions are
//! selected at fetch time, lockfile checksums pin them exactly, and
//! superseded revisions stay reproducible - locally, over sparse HTTP,
//! and through vendoring.  The publish-side rules (no-op on identical
//! bytes, the `--new-revision` opt-in) are covered beside the other
//! file-registry publish tests; this module covers what consumers see
//! after a respin.

use super::*;

/// One consumer package depending on `fmtlib/fmt = "=10.2.1"`.
fn write_consumer(root: &Path) -> std::path::PathBuf {
    let manifest = root.join("cabin.toml");
    assert_fs::fixture::ChildPath::new(&manifest)
        .write_str(
            r#"[package]
name = "consumer"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"fmtlib/fmt" = "=10.2.1"
"#,
        )
        .unwrap();
    manifest
}

/// Publish `fmtlib/fmt 10.2.1` into `registry`, with `marker` baked
/// into the sources so each publish has distinct bytes; respins pass
/// `--new-revision`.
fn publish_fmt(pkg_root: &Path, registry: &Path, marker: &str, new_revision: bool) {
    publish_fmt_with(pkg_root, registry, marker, new_revision, "");
}

/// [`publish_fmt`] with `dependencies` as the manifest's
/// `[dependencies]` table body.
fn publish_fmt_with(
    pkg_root: &Path,
    registry: &Path,
    marker: &str,
    new_revision: bool,
    dependencies: &str,
) {
    assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "fmtlib/fmt"
version = "10.2.1"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
{dependencies}

[target.fmt]
type = "library"
sources = ["src/fmt.cc"]
include-dirs = ["include"]
"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join("include/fmt.h"))
        .write_str("#pragma once\nint fmt_value();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join("src/fmt.cc"))
        .write_str(&format!(
            "#include \"fmt.h\"\nint fmt_value() {{ return {marker}; }}\n"
        ))
        .unwrap();
    let mut cmd = cabin();
    cmd.args(["publish", "--no-verify", "--manifest-path"]);
    cmd.arg(pkg_root.join("cabin.toml"));
    cmd.arg("--registry-dir").arg(registry);
    if new_revision {
        cmd.arg("--new-revision");
    }
    cmd.assert().success();
}

/// The registry's recorded revisions for `fmtlib/fmt 10.2.1`:
/// `(current, all-ids)`.
fn fmt_revisions(registry: &Path) -> (String, Vec<String>) {
    let body = fs::read_to_string(registry.join("packages/fmtlib/fmt.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    let entry = &value["versions"]["10.2.1"];
    let current = entry["revision"].as_str().unwrap().to_owned();
    let all = entry["revisions"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    (current, all)
}

/// The lockfile's recorded checksum for `fmtlib/fmt`.
fn locked_checksum(lockfile_path: &Path) -> String {
    let lockfile = fs::read_to_string(lockfile_path).unwrap();
    lockfile
        .lines()
        .skip_while(|line| *line != "name = \"fmtlib/fmt\"")
        .find_map(|line| line.strip_prefix("checksum = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("lockfile records the fmt checksum")
        .to_owned()
}

/// A respin never churns an existing lockfile (the pinned revision is
/// kept while it stays published), a fresh consumer locks the new
/// current revision, and `cabin update` moves the old consumer
/// forward.
#[test]
fn respins_keep_existing_pins_and_new_consumers_get_the_latest_revision() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    publish_fmt(&dir.path().join("pkg"), &registry, "1", false);
    let (first_rev, _) = fmt_revisions(&registry);

    // Consumer A resolves against the first revision.
    let manifest_a = write_consumer(&dir.path().join("consumer-a"));
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest_a)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .success();
    let lockfile_a = manifest_a.parent().unwrap().join("cabin.lock");
    let pinned = locked_checksum(&lockfile_a);
    assert_eq!(&pinned["sha256:".len()..][..16], first_rev);

    // A packaging correction lands as a new revision.
    publish_fmt(&dir.path().join("pkg"), &registry, "2", true);
    let (second_rev, all) = fmt_revisions(&registry);
    assert_ne!(first_rev, second_rev);
    assert_eq!(all.len(), 2);

    // Re-resolving consumer A keeps the pin - someone else's respin
    // must never churn this lockfile.
    let before = fs::read_to_string(&lockfile_a).unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest_a)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .success();
    assert_eq!(fs::read_to_string(&lockfile_a).unwrap(), before);

    // A fresh consumer locks the latest verified revision.
    let manifest_b = write_consumer(&dir.path().join("consumer-b"));
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest_b)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .success();
    let lockfile_b = manifest_b.parent().unwrap().join("cabin.lock");
    assert_eq!(
        &locked_checksum(&lockfile_b)["sha256:".len()..][..16],
        second_rev
    );

    // `cabin update` is the deliberate move to the current revision.
    cabin()
        .args(["update", "--manifest-path"])
        .arg(&manifest_a)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .success();
    assert_eq!(
        &locked_checksum(&lockfile_a)["sha256:".len()..][..16],
        second_rev
    );
}

/// A lockfile that pins a superseded revision keeps fetching exactly
/// those bytes - locally and over sparse HTTP - and `--frozen`
/// reuses them from the cache.
#[test]
fn pinned_superseded_revisions_stay_fetchable() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    publish_fmt(&dir.path().join("pkg"), &registry, "1", false);
    let (first_rev, _) = fmt_revisions(&registry);

    let manifest = write_consumer(&dir.path().join("consumer"));
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
    let pinned = locked_checksum(&manifest.parent().unwrap().join("cabin.lock"));
    let pinned_hex = pinned.strip_prefix("sha256:").unwrap().to_owned();

    // The respin supersedes the pinned revision.
    publish_fmt(&dir.path().join("pkg"), &registry, "2", true);

    // A locked fetch into a fresh cache must materialize the pinned
    // (now superseded) revision's bytes, not the current one's.
    let fresh_cache = dir.path().join("cache-fresh");
    cabin()
        .args(["fetch", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&fresh_cache)
        .assert()
        .success();
    assert!(
        fresh_cache
            .join(format!("archives/sha256/{pinned_hex}.zip"))
            .is_file(),
        "the pinned revision's archive must land in the cache"
    );
    assert_eq!(&pinned_hex[..16], first_rev);

    // The same pin reproduces over sparse HTTP.
    let server = crate::sparse_http::TestServer::serve(registry.clone());
    let http_cache = dir.path().join("cache-http");
    cabin()
        .args(["fetch", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-url")
        .arg(server.url())
        .arg("--cache-dir")
        .arg(&http_cache)
        .assert()
        .success();
    assert!(
        http_cache
            .join(format!("archives/sha256/{pinned_hex}.zip"))
            .is_file(),
        "the pinned revision must download over HTTP too"
    );

    // `--frozen` reuses the warm cache without a network or index
    // artifact source.
    cabin()
        .args(["fetch", "--frozen", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&fresh_cache)
        .assert()
        .success();
}

/// `cabin vendor` under a lockfile pinning a superseded revision
/// reproduces exactly that revision: the vendored index keeps only
/// the pinned revision (as its current one) and an offline re-fetch
/// from the vendor directory yields the pinned bytes.
#[test]
fn vendor_reproduces_the_pinned_revision_after_a_respin() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    publish_fmt(&dir.path().join("pkg"), &registry, "1", false);
    let (first_rev, _) = fmt_revisions(&registry);

    let manifest = write_consumer(&dir.path().join("consumer"));
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();

    publish_fmt(&dir.path().join("pkg"), &registry, "2", true);

    let vendor_dir = dir.path().join("vendor");
    cabin()
        .args(["vendor", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .arg(&vendor_dir)
        .assert()
        .success();

    // The vendored entry carries exactly the pinned revision.
    let (vendored_current, vendored_all) = fmt_revisions(&vendor_dir);
    assert_eq!(vendored_current, first_rev);
    assert_eq!(vendored_all, std::slice::from_ref(&first_rev));
    assert!(
        vendor_dir
            .join(format!(
                "archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{first_rev}.zip"
            ))
            .is_file()
    );

    // Offline reconstruction from the vendor directory alone lands
    // the pinned bytes in a fresh cache.
    let pinned_hex = locked_checksum(&manifest.parent().unwrap().join("cabin.lock"))
        .strip_prefix("sha256:")
        .unwrap()
        .to_owned();
    let offline_cache = dir.path().join("cache-offline");
    cabin()
        .args(["fetch", "--offline", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&vendor_dir)
        .arg("--cache-dir")
        .arg(&offline_cache)
        .assert()
        .success();
    assert!(
        offline_cache
            .join(format!("archives/sha256/{pinned_hex}.zip"))
            .is_file()
    );

    // A project that locks the respin cannot share the directory: it
    // holds one revision per version.
    let newer = write_consumer(&dir.path().join("newer"));
    let summary = fs::read(vendor_dir.join("cabin-vendor.json")).unwrap();
    cabin()
        .args(["vendor", "--manifest-path"])
        .arg(&manifest)
        .arg("--sync")
        .arg(&newer)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .arg(&vendor_dir)
        .assert()
        .failure()
        .stderr(predicate::str::contains("two packaging revisions"));
    assert_eq!(
        fs::read(vendor_dir.join("cabin-vendor.json")).unwrap(),
        summary
    );
}

/// Publish `acme/b 1.0.0`, a header-only C library.
fn publish_b(pkg_root: &Path, registry: &Path) {
    publish_b_with(pkg_root, registry, "");
}

fn publish_b_with(pkg_root: &Path, registry: &Path, extra: &str) {
    assert_fs::fixture::ChildPath::new(pkg_root.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "acme/b"
version = "1.0.0"
license = "MIT"
interface-c-standard = "c11"

{extra}[target.b]
type = "header-only"
include-dirs = ["include"]
"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg_root.join("include/b.h"))
        .write_str("#pragma once\nstatic inline int b_value(void) { return 7; }\n")
        .unwrap();
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(registry)
        .assert()
        .success();
}

/// Whether the lockfile records `name`.
fn locks(lockfile_path: &Path, name: &str) -> bool {
    fs::read_to_string(lockfile_path)
        .unwrap()
        .lines()
        .any(|line| line == format!("name = \"{name}\""))
}

#[test]
fn a_disabled_feature_can_need_a_new_revision_of_the_same_version() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let registry = root.join("registry");
    let fmt = root.join("fmt");
    publish_fmt(&fmt, &registry, "1", false);
    publish_b_with(
        &root.join("b"),
        &registry,
        r#"[dependencies]
"fmtlib/fmt" = { version = "=10.2.1", optional = true }

[features]
forward = ["fmtlib/fmt/fast"]

"#,
    );
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"acme/b" = "1"
"fmtlib/fmt" = { version = "=10.2.1", optional = true }

[features]
format = ["dep:fmtlib/fmt"]
forward = ["acme/b/forward"]
fast = ["fmtlib/fmt/fast"]
"#,
        )
        .unwrap();
    let run = |args: &[&str]| {
        cabin()
            .current_dir(root)
            .args(args)
            .arg("--index-path")
            .arg(&registry)
            .assert()
    };
    run(&["resolve", "--features", "format"]).success();
    let lock = root.join("cabin.lock");
    let prior = fs::read(&lock).unwrap();

    // An update cannot fill in a revision for a package it omits.
    let mut incomplete = cabin_lockfile::read_lockfile(&lock).unwrap();
    incomplete
        .packages
        .iter_mut()
        .find(|p| p.name.as_str() == "fmtlib/fmt")
        .unwrap()
        .checksum = None;
    cabin_lockfile::write_lockfile(&lock, &incomplete).unwrap();
    run(&["update"]).success();
    let omitted = fs::read(&lock).unwrap();
    run(&["resolve", "--features", "format", "--locked"])
        .failure()
        .stderr(predicate::str::contains("no checksum"))
        .stderr(predicate::str::contains("same selection"))
        .stderr(predicate::str::contains("cabin resolve"));
    assert_eq!(fs::read(&lock).unwrap(), omitted);
    run(&["resolve", "--features", "format"]).success();
    assert_eq!(fs::read(&lock).unwrap(), prior);

    publish_fmt_with(&fmt, &registry, "2", true, "[features]\nfast = []");

    run(&["update"]).success();
    for feature in ["fast", "forward"] {
        run(&["resolve", "--features", feature, "--locked"])
            .failure()
            .stderr(predicate::str::contains("fast"))
            .stderr(predicate::str::contains("revision"))
            .stderr(predicate::str::contains("regenerate"));
        assert_eq!(fs::read(&lock).unwrap(), prior);
        // For `forward`, the error can also be a conflict that the solver
        // reports, so only the failure is checked.
        run(&["resolve", "--features", feature]).failure();
        assert_eq!(fs::read(&lock).unwrap(), prior);
    }
    fs::rename(&lock, root.join("saved.lock")).unwrap();
    run(&["resolve", "--features", "forward"]).success();
    let (current, _) = fmt_revisions(&registry);
    assert_eq!(&locked_checksum(&lock)["sha256:".len()..][..16], current);
    for feature in ["fast", "forward"] {
        run(&["resolve", "--features", feature, "--locked"]).success();
    }
}

/// A respin may add a dependency: a lockfile pinning the revision
/// before it keeps that revision's graph and bytes - from a file
/// registry, over sparse HTTP, and through a vendor directory - while
/// `cabin update` takes the new revision's graph and bytes.
#[test]
fn a_respin_that_adds_a_dependency_leaves_old_pins_on_their_graph() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    publish_b(&dir.path().join("b"), &registry);
    publish_fmt(&dir.path().join("pkg"), &registry, "1", false);

    let manifest = write_consumer(&dir.path().join("consumer"));
    let lockfile = manifest.parent().unwrap().join("cabin.lock");
    let cache = dir.path().join("cache");
    cabin()
        .args(["fetch", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .assert()
        .success();
    let pinned = locked_checksum(&lockfile);
    let pinned_hex = pinned.strip_prefix("sha256:").unwrap().to_owned();
    assert!(!locks(&lockfile, "acme/b"));

    publish_fmt_with(
        &dir.path().join("pkg"),
        &registry,
        "2",
        true,
        r#""acme/b" = "1""#,
    );
    let index: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(registry.join("packages/fmtlib/fmt.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(index["schema"], 2);

    // Re-resolving and a locked fetch keep revision 1's graph and
    // bytes: no `acme/b`, the same pin.
    let before = fs::read_to_string(&lockfile).unwrap();
    let graph = run_json(
        cabin()
            .args(["tree", "--resolved", "--format", "json", "--manifest-path"])
            .arg(&manifest)
            .arg("--index-path")
            .arg(&registry)
            .arg("--cache-dir")
            .arg(&cache),
    );
    let fmt = &graph[0]["children"][0];
    assert_eq!(fmt["source"]["checksum"], pinned);
    assert!(fmt["children"].as_array().unwrap().is_empty());
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .success();
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);
    let file_cache = dir.path().join("cache-file");
    cabin()
        .args(["fetch", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&file_cache)
        .assert()
        .success();
    assert!(
        file_cache
            .join(format!("archives/sha256/{pinned_hex}.zip"))
            .is_file()
    );

    let server = crate::sparse_http::TestServer::serve(registry.clone());
    let http_cache = dir.path().join("cache-http");
    cabin()
        .args(["fetch", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-url")
        .arg(server.url())
        .arg("--cache-dir")
        .arg(&http_cache)
        .assert()
        .success();
    assert!(
        http_cache
            .join(format!("archives/sha256/{pinned_hex}.zip"))
            .is_file()
    );
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);

    let vendor_dir = dir.path().join("vendor");
    cabin()
        .args(["vendor", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(&cache)
        .arg(&vendor_dir)
        .assert()
        .success();
    let vendored: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(vendor_dir.join("packages/fmtlib/fmt.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        vendored["versions"]["10.2.1"]["dependencies"],
        serde_json::json!({})
    );
    assert!(!vendor_dir.join("packages/acme/b.json").exists());
    cabin()
        .args(["fetch", "--offline", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&vendor_dir)
        .arg("--cache-dir")
        .arg(dir.path().join("cache-offline"))
        .assert()
        .success();

    // `cabin update` moves to revision 2, its dependency included.
    cabin()
        .args(["update", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .success();
    assert!(locks(&lockfile, "acme/b"));
    let (current, _) = fmt_revisions(&registry);
    assert_eq!(
        &locked_checksum(&lockfile)["sha256:".len()..][..16],
        current
    );
}

/// Edit the registry's document of `fmtlib/fmt` as a later Cabin might
/// have written it.
fn edit_fmt(registry: &Path, edit: impl FnOnce(&mut serde_json::Value)) {
    let path = registry.join("packages/fmtlib/fmt.json");
    let mut document = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    edit(&mut document);
    fs::write(path, document.to_string()).unwrap();
}

/// A pin outlives what a later Cabin publishes of the same package: a
/// respin of the pinned version and a new version, both with metadata
/// this Cabin does not know.  Locally, over HTTP and vendored the old
/// lock selects the same graph and bytes.  Moving to the respin is
/// refused with the reason, before anything is written.
#[test]
fn a_pin_outlives_index_metadata_of_a_later_cabin() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    publish_b(&dir.path().join("b"), &registry);
    publish_fmt(&dir.path().join("pkg"), &registry, "1", false);
    let manifest = write_consumer(&dir.path().join("consumer"));
    let lockfile = manifest.parent().unwrap().join("cabin.lock");
    let run = |command: &[&str], index: &str, location: &std::ffi::OsStr, cache: &str| {
        let mut cabin = cabin();
        cabin.args(command).arg("--manifest-path").arg(&manifest);
        cabin.arg(index).arg(location);
        cabin.arg("--cache-dir").arg(dir.path().join(cache));
        cabin
    };
    let tree = ["tree", "--resolved", "--format", "json"];
    run(&["fetch"], "--index-path", registry.as_ref(), "before")
        .assert()
        .success();
    let locked = fs::read_to_string(&lockfile).unwrap();
    let graph = run_json(&mut run(&tree, "--index-path", registry.as_ref(), "before"));
    let archive = format!(
        "archives/sha256/{}.zip",
        &locked_checksum(&lockfile)["sha256:".len()..]
    );

    publish_fmt_with(
        &dir.path().join("pkg"),
        &registry,
        "2",
        true,
        r#""acme/b" = "1""#,
    );
    edit_fmt(&registry, |document| {
        document["versions"]["10.2.1"]["later"] = true.into();
        document["versions"]["10.3.0"] = document["versions"]["10.2.1"].clone();
    });

    let server = crate::sparse_http::TestServer::serve(registry.clone());
    let vendor_dir = dir.path().join("vendor");
    run(&["vendor"], "--index-path", registry.as_ref(), "vendoring")
        .arg(&vendor_dir)
        .assert()
        .success();
    let url = server.url();
    for (index, location, cache) in [
        ("--index-path", registry.as_os_str(), "file"),
        ("--index-url", url.as_ref(), "http"),
        ("--index-path", vendor_dir.as_os_str(), "vendored"),
    ] {
        run(&["fetch", "--locked"], index, location, cache)
            .assert()
            .success()
            .stderr(predicate::str::contains("warning").not());
        assert_eq!(
            fs::read(dir.path().join(cache).join(&archive)).unwrap(),
            fs::read(dir.path().join("before").join(&archive)).unwrap(),
        );
        assert_eq!(run_json(&mut run(&tree, index, location, cache)), graph);
    }

    let assertion = cabin()
        .args(["update", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(
        stderr.contains("cannotreadtheindexentryof\"fmtlib/fmt\"10.2.1:unknownfield`later`"),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), locked);

    // The entry's license is the respin's, so `info` shows none.  With
    // the pinned revision unreadable itself, the reason is that.
    let info = || {
        let mut info = cabin();
        info.current_dir(manifest.parent().unwrap())
            .args(["info", "fmtlib/fmt", "--index-path"])
            .arg(&registry);
        info.assert()
    };
    info()
        .success()
        .stdout(predicate::str::contains("license").not());
    let pinned = &locked_checksum(&lockfile)["sha256:".len()..][..16];
    edit_fmt(&registry, |document| {
        let version = &mut document["versions"]["10.2.1"];
        version.as_object_mut().unwrap().remove("later");
        version["revisions"][pinned]["later"] = true.into();
    });
    info().failure().stderr(predicate::str::contains(
        "this Cabin cannot read the index entry of `fmtlib/fmt` 10.2.1 (unknown field `later`",
    ));
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .failure()
        .stderr(predicate::str::contains("unknown field `later`"));
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), locked);
}

/// A selection that an unreadable version had no part in names it on
/// stderr and keeps stdout, the lockfile and the exit status as they
/// are without it.  A lockfile that keeps its version has nothing to
/// report.
#[test]
fn a_version_left_out_as_unreadable_is_reported() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    publish_fmt(&dir.path().join("pkg"), &registry, "1", false);
    let manifest = write_consumer(&dir.path().join("consumer"));
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("=10.2.1", "10.2")).unwrap();
    let lockfile = manifest.parent().unwrap().join("cabin.lock");
    let run = |command: &[&str]| {
        let assertion = cabin()
            .current_dir(manifest.parent().unwrap())
            .args(command)
            .arg("--index-path")
            .arg(&registry)
            .assert()
            .success();
        let output = assertion.get_output();
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
        (text(&output.stdout), text(&output.stderr))
    };
    let resolve = ["resolve", "--format", "json"];
    let without = (run(&resolve), fs::read_to_string(&lockfile).unwrap());
    assert!(!without.0.1.contains("warning"), "{}", without.0.1);
    fs::remove_file(&lockfile).unwrap();

    edit_fmt(&registry, |document| {
        document["versions"]["10.3.0"] = document["versions"]["10.2.1"].clone();
        document["versions"]["10.3.0"]["later"] = true.into();
    });
    let reported =
        "this Cabin cannot read the index entry of `fmtlib/fmt` 10.3.0 (unknown field `later`";
    let (stdout, stderr) = run(&resolve);
    assert_eq!(stdout, without.0.0);
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), without.1);
    assert_eq!(stderr.matches(reported).count(), 1, "{stderr}");
    for (command, reports) in [
        (&resolve[..], false),
        (&["resolve", "--locked"], false),
        (&["update"], true),
        (&["info", "fmtlib/fmt@10"], true),
    ] {
        let (_, stderr) = run(command);
        assert_eq!(stderr.contains(reported), reports, "{command:?}: {stderr}");
    }
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), without.1);
    let text = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, text.replace("\"fmtlib/fmt\" = \"10.2\"", "")).unwrap();
    let (_, stderr) = run(&["add", "fmtlib/fmt"]);
    assert!(stderr.contains(reported), "{stderr}");
    let text = fs::read_to_string(&manifest).unwrap();
    assert!(text.contains("\"fmtlib/fmt\" = \"10.2.1\""), "{text}");

    // It would be preferred to a newer yanked one that can be read.
    edit_fmt(&registry, |document| {
        document["versions"]["10.4.0"] = document["versions"]["10.2.1"].clone();
        document["versions"]["10.4.0"]["yanked"] = true.into();
        document["versions"]
            .as_object_mut()
            .unwrap()
            .remove("10.2.1");
    });
    let (stdout, stderr) = run(&["info", "fmtlib/fmt@10"]);
    assert!(
        stdout.contains("10.4.0") && stderr.contains(reported),
        "{stdout}{stderr}"
    );

    // Asked for by itself, yanked or not, it is an error with the reason.
    for yanked in [true, false] {
        edit_fmt(&registry, |document| {
            document["versions"]["10.3.0"]["yanked"] = yanked.into();
        });
        cabin()
            .current_dir(dir.path())
            .args(["info", "fmtlib/fmt@10.3.0", "--index-path"])
            .arg(&registry)
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains(reported));
    }

    // So it is when no version is left that could be taken instead, and
    // nothing is written.
    edit_fmt(&registry, |document| {
        document["versions"]
            .as_object_mut()
            .unwrap()
            .remove("10.4.0");
    });
    let consumer = manifest.parent().unwrap();
    fs::remove_file(&lockfile).unwrap();
    fs::write(&manifest, text.replace("\"fmtlib/fmt\" = \"10.2.1\"", "")).unwrap();
    let before = tree(consumer);
    for command in ["info", "add"] {
        cabin()
            .current_dir(consumer)
            .args([command, "fmtlib/fmt", "--index-path"])
            .arg(&registry)
            .assert()
            .failure()
            .stdout("")
            .stderr(predicate::str::contains(reported));
        assert_eq!(tree(consumer), before, "{command}");
    }
}

/// Every file below `root` with its bytes, keyed by relative path.
fn tree(root: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                let relative = path.strip_prefix(root).unwrap().to_path_buf();
                files.insert(relative, fs::read(path).unwrap());
            }
        }
    }
    files
}

/// Vendoring over sparse HTTP writes what vendoring the same registry
/// from disk writes: the pinned revision's bytes, graph, and license,
/// though the served document's current revision changed all three.
/// Each document is read once, so nothing in the vendor directory can
/// come from a later state of the registry than the resolution.
#[test]
fn vendor_over_http_matches_a_local_vendor_of_the_pinned_revision() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    let pkg = dir.path().join("pkg");
    publish_b(&dir.path().join("b"), &registry);
    publish_fmt(&pkg, &registry, "1", false);
    let (first_rev, _) = fmt_revisions(&registry);
    let manifest = write_consumer(&dir.path().join("consumer"));
    let lockfile = manifest.parent().unwrap().join("cabin.lock");
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .success();
    let locked = fs::read(&lockfile).unwrap();

    publish_fmt_with(&pkg, &registry, "2", true, r#""acme/b" = "1""#);
    let document = registry.join("packages/fmtlib/fmt.json");
    let mut respun: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&document).unwrap()).unwrap();
    respun["versions"]["10.2.1"]["license"] = "Apache-2.0".into();
    fs::write(&document, respun.to_string()).unwrap();

    let server = crate::sparse_http::TestServer::serve(registry.clone());
    let vendor = |flag: &str, index: &std::ffi::OsStr, name: &str, cache: &str| {
        cabin()
            .args(["vendor", "--locked", "--manifest-path"])
            .arg(&manifest)
            .arg(flag)
            .arg(index)
            .arg("--cache-dir")
            .arg(dir.path().join(cache))
            .arg(dir.path().join(name))
            .assert()
    };
    vendor("--index-path", registry.as_os_str(), "local", "cache-1").success();
    vendor("--index-url", server.url().as_ref(), "http", "cache-2").success();
    let local = tree(&dir.path().join("local"));
    let http = tree(&dir.path().join("http"));
    assert_eq!(
        server.requests(),
        [
            "/config.json".to_owned(),
            "/packages/fmtlib/fmt.json".to_owned(),
            // The current revision's dependency, read before the pin
            // selects the revision without it.
            "/packages/acme/b.json".to_owned(),
            format!("/archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{first_rev}.zip"),
        ]
    );
    assert_eq!(http, local);
    assert_eq!(fs::read(&lockfile).unwrap(), locked);

    let (current, all) = fmt_revisions(&dir.path().join("http"));
    assert_eq!((current, all), (first_rev.clone(), vec![first_rev]));
    let vendored: serde_json::Value =
        serde_json::from_slice(&http[Path::new("packages/fmtlib/fmt.json")]).unwrap();
    let entry = &vendored["versions"]["10.2.1"];
    assert_eq!(entry["license"], "MIT");
    assert_eq!(entry["dependencies"], serde_json::json!({}));

    // A download that fails verification leaves no vendor directory.
    let archive = format!(
        "archives/fmtlib/fmt/fmtlib-fmt-10.2.1-{}.zip",
        fmt_revisions(&dir.path().join("http")).0
    );
    fs::write(registry.join(archive), "damaged").unwrap();
    vendor("--index-url", server.url().as_ref(), "failed", "cache-3")
        .failure()
        .stderr(predicate::str::contains("checksum mismatch"));
    assert!(!dir.path().join("failed").exists());
}

/// A pin moves only through `cabin update`.  An index that serves the
/// locked version with other bytes - another registry the run was
/// pointed at, or a tampered one - fails the ordinary run and leaves
/// the lockfile alone, instead of re-pinning to whatever the index now
/// offers.
#[test]
fn an_index_without_the_pinned_revision_fails_instead_of_re_pinning() {
    let dir = TempDir::new().unwrap();
    let trusted = dir.path().join("trusted");
    let other = dir.path().join("other");
    publish_fmt(&dir.path().join("pkg"), &trusted, "1", false);
    publish_fmt(&dir.path().join("pkg"), &other, "666", false);
    let manifest = write_consumer(&dir.path().join("consumer"));
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&trusted)
        .assert()
        .success();
    let lockfile = manifest.parent().unwrap().join("cabin.lock");
    let before = fs::read_to_string(&lockfile).unwrap();

    for command in ["resolve", "fetch"] {
        cabin()
            .args([command, "--manifest-path"])
            .arg(&manifest)
            .arg("--index-path")
            .arg(&other)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "checksum mismatch for locked package",
            ))
            .stderr(predicate::str::contains("cabin update"));
        assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);
    }

    // Moving to the other index's bytes is the deliberate update.
    cabin()
        .args(["update", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&other)
        .assert()
        .success();
    assert_eq!(
        &locked_checksum(&lockfile)["sha256:".len()..][..16],
        fmt_revisions(&other).0
    );
}

/// A locked version the index no longer lists at all fails the
/// ordinary run too, rather than moving to another version the
/// requirement admits: published versions are never removed, only
/// yanked.
#[test]
fn an_index_without_the_pinned_version_fails_instead_of_moving_it() {
    let dir = TempDir::new().unwrap();
    let trusted = dir.path().join("trusted");
    let other = dir.path().join("other");
    publish_fmt(&dir.path().join("pkg"), &trusted, "1", false);
    publish_fmt(&dir.path().join("pkg"), &other, "777", false);
    // `other` lists the package only as 10.2.2.
    let document = other.join("packages/fmtlib/fmt.json");
    let body = fs::read_to_string(&document).unwrap();
    assert_eq!(body.matches("\"10.2.1\": {").count(), 1);
    fs::write(&document, body.replace("\"10.2.1\": {", "\"10.2.2\": {")).unwrap();
    let consumer = dir.child("consumer/cabin.toml");
    consumer
        .write_str(
            r#"[package]
name = "consumer"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"fmtlib/fmt" = "^10.2"
"#,
        )
        .unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(consumer.path())
        .arg("--index-path")
        .arg(&trusted)
        .assert()
        .success();
    let lockfile = dir.path().join("consumer/cabin.lock");
    let before = fs::read_to_string(&lockfile).unwrap();

    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(consumer.path())
        .arg("--index-path")
        .arg(&other)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "locked package \"fmtlib/fmt\" 10.2.1 is not present in the index",
        ));
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);
}

/// The pinned revision is checked even when the run would select
/// another version: an index that drops it could otherwise move the pin
/// to bytes of its choosing.
#[test]
fn an_index_without_the_pinned_revision_fails_even_when_resolution_moves_on() {
    let dir = TempDir::new().unwrap();
    let trusted = dir.path().join("trusted");
    let other = dir.path().join("other");
    publish_fmt(&dir.path().join("pkg"), &trusted, "1", false);
    publish_fmt(&dir.path().join("pkg"), &other, "888", false);
    // `other` offers the bytes of its own 10.2.1 as 10.2.2 too.
    let document = other.join("packages/fmtlib/fmt.json");
    let mut body: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&document).unwrap()).unwrap();
    let versions = body["versions"].as_object_mut().unwrap();
    let newer = versions["10.2.1"].clone();
    versions.insert("10.2.2".to_owned(), newer);
    fs::write(&document, body.to_string()).unwrap();
    let consumer = dir.child("consumer/cabin.toml");
    consumer
        .write_str(
            r#"[package]
name = "consumer"
version = "0.1.0"
cxx-standard = "c++17"

[dependencies]
"fmtlib/fmt" = "^10.2"
"#,
        )
        .unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(consumer.path())
        .arg("--index-path")
        .arg(&trusted)
        .assert()
        .success();
    let lockfile = dir.path().join("consumer/cabin.lock");
    let before = fs::read_to_string(&lockfile).unwrap();
    let raised = fs::read_to_string(consumer.path())
        .unwrap()
        .replace("^10.2", "^10.2.2");
    consumer.write_str(&raised).unwrap();

    // An index cannot avoid the check by making the entry of the pinned
    // version unreadable for this Cabin.
    for (later, refusal) in [
        (
            false,
            "checksum mismatch for locked package \"fmtlib/fmt\" 10.2.1",
        ),
        (
            true,
            "this Cabin cannot read the index entry of \"fmtlib/fmt\" 10.2.1",
        ),
    ] {
        if later {
            body["versions"]["10.2.1"]["later"] = true.into();
            fs::write(&document, body.to_string()).unwrap();
        }
        for command in ["resolve", "fetch"] {
            cabin()
                .args([command, "--manifest-path"])
                .arg(consumer.path())
                .arg("--index-path")
                .arg(&other)
                .assert()
                .failure()
                .stderr(predicate::str::contains(refusal));
            assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);
        }
    }
}

/// A yank stops new selections of a version.  A lockfile that already
/// pins it keeps fetching the version and its dependencies, with and
/// without `--locked`, from a cold cache; `cabin update` chooses again.
#[test]
fn a_yanked_version_stays_locked_until_an_update() {
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    publish_b(&dir.path().join("b"), &registry);
    publish_fmt_with(
        &dir.path().join("pkg"),
        &registry,
        "1",
        false,
        r#""acme/b" = "1""#,
    );
    let manifest = write_consumer(&dir.path().join("consumer"));
    let lockfile = manifest.parent().unwrap().join("cabin.lock");
    let run = |command: &str, flags: &[&str], cache: &str| {
        let mut cmd = cabin();
        cmd.arg(command).args(flags).arg("--manifest-path");
        cmd.arg(&manifest).arg("--index-path").arg(&registry);
        cmd.arg("--cache-dir").arg(dir.path().join(cache));
        cmd.assert()
    };
    run("fetch", &[], "cache").success();
    let before = fs::read_to_string(&lockfile).unwrap();

    for document in ["packages/fmtlib/fmt.json", "packages/acme/b.json"] {
        let document = registry.join(document);
        let mut body: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&document).unwrap()).unwrap();
        for entry in body["versions"].as_object_mut().unwrap().values_mut() {
            entry["yanked"] = serde_json::Value::Bool(true);
        }
        fs::write(&document, body.to_string()).unwrap();
    }

    run("fetch", &["--locked"], "cache-locked").success();
    run("fetch", &[], "cache-plain").success();
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);

    cabin()
        .args(["update", "--manifest-path"])
        .arg(&manifest)
        .arg("--index-path")
        .arg(&registry)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "all matching versions of \"fmtlib/fmt\" are yanked",
        ));
    assert_eq!(fs::read_to_string(&lockfile).unwrap(), before);
}
