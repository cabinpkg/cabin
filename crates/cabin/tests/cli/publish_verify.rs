use super::*;

/// `acme/dep 1.0.0`: a C library whose interface is the one header
/// `include/<header>`, under a name no toolchain ships (MSVC has a
/// `new.h` of its own).
fn write_dep(root: &Path, header: &str) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/dep"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.dep]
type = "library"
sources = ["src/dep.c"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    for stale in ["dep_old.h", "dep_new.h"] {
        let _ = fs::remove_file(root.join("include").join(stale));
    }
    assert_fs::fixture::ChildPath::new(root.join("include").join(header))
        .write_str("int dep_value(void);\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/dep.c"))
        .write_str(&format!(
            "#include \"{header}\"\nint dep_value(void) {{ return 7; }}\n"
        ))
        .unwrap();
}

/// `acme/<name> 0.1.0`: an executable that includes `<header>` of
/// `acme/dep`.
fn write_consumer(root: &Path, name: &str, header: &str) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "acme/{name}"
version = "0.1.0"
license = "MIT"
c-standard = "c11"

[dependencies]
"acme/dep" = "1.0.0"

[target.{name}]
type = "executable"
sources = ["src/main.c"]
deps = ["acme/dep"]
"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/main.c"))
        .write_str(&format!(
            "#include \"{header}\"\nint main(void) {{ return dep_value() == 7 ? 0 : 1; }}\n"
        ))
        .unwrap();
}

/// `cabin publish` with the artifact cache in `cache`.
fn publish(cache: &Path) -> Command {
    let mut cmd = cabin();
    cmd.env("CABIN_CACHE_DIR", cache).arg("publish");
    cmd
}

/// By default, `cabin publish` builds the archive that it staged, in a
/// dry run too, and builds or runs no test target of the package; a
/// package with neither a registry dependency nor an upstream archive
/// needs no network for it; a JSON report keeps stdout to itself while
/// the build reports on stderr.
#[test]
fn publish_builds_the_packaged_archive_and_no_test_target() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let pkg = dir.path().join("pkg");
    assert_fs::fixture::ChildPath::new(pkg.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/demo"
version = "0.1.0"
license = "MIT"
c-standard = "c11"

[target.demo]
type = "library"
sources = ["src/demo.c"]

[target.demo_test]
type = "test"
sources = ["tests/demo_test.c"]
deps = ["demo"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg.join("src/demo.c"))
        .write_str("int demo(void) { return 0; }\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg.join("tests/demo_test.c"))
        .write_str("#error a publish builds no test target\n")
        .unwrap();
    let registry = dir.path().join("registry");
    let staging = dir.path().join("staging");

    for mode in [
        &["--dry-run", "--output-dir"][..],
        &["--dry-run", "--registry-dir"],
        &["--registry-dir"],
    ] {
        let target = if mode.contains(&"--output-dir") {
            &staging
        } else {
            &registry
        };
        publish(&dir.path().join("cache"))
            .env("CABIN_NET_OFFLINE", "1")
            .args(mode)
            .arg(target)
            .arg("--manifest-path")
            .arg(pkg.join("cabin.toml"))
            .assert()
            .success()
            .stderr(predicate::str::contains("Verifying acme/demo 0.1.0"));
    }
    assert!(staging.join("acme-demo-0.1.0.zip").is_file());
    assert!(registry.join("packages/acme/demo.json").is_file());

    let assertion = publish(&dir.path().join("cache"))
        .args(["--format", "json", "--registry-dir"])
        .arg(dir.path().join("second-registry"))
        .arg("--manifest-path")
        .arg(pkg.join("cabin.toml"))
        .assert()
        .success()
        .stderr(predicate::str::contains("Verifying acme/demo 0.1.0"));
    let report: serde_json::Value =
        serde_json::from_slice(&assertion.get_output().stdout).expect("stdout is the JSON report");
    assert_eq!(report["name"], "acme/demo");
}

/// The build runs on the archive, not the checkout: a file the
/// archive lacks fails the publish before anything is written, though
/// the checkout builds.  `--no-verify` skips that build and no other
/// requirement.
#[test]
fn publish_refuses_an_archive_that_does_not_build_unless_told_not_to_verify() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let pkg = dir.path().join("pkg");
    let manifest = r#"[package]
name = "acme/demo"
version = "0.1.0"
license = "MIT"
c-standard = "c11"
include = ["src"]

[target.demo]
type = "library"
sources = ["src/demo.c"]
"#;
    assert_fs::fixture::ChildPath::new(pkg.join("cabin.toml"))
        .write_str(manifest)
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg.join("detail/value.h"))
        .write_str("#define DEMO_VALUE 3\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(pkg.join("src/demo.c"))
        .write_str("#include \"../detail/value.h\"\nint demo(void) { return DEMO_VALUE; }\n")
        .unwrap();
    cabin()
        .args(["build", "--manifest-path"])
        .arg(pkg.join("cabin.toml"))
        .arg("--build-dir")
        .arg(dir.path().join("build"))
        .assert()
        .success();

    let registry = dir.path().join("registry");
    let staging = dir.path().join("staging");
    for (flag, target) in [("--output-dir", &staging), ("--registry-dir", &registry)] {
        let mut cmd = publish(&dir.path().join("cache"));
        if flag == "--output-dir" {
            cmd.arg("--dry-run");
        }
        let assertion = cmd
            .arg(flag)
            .arg(target)
            .arg("--manifest-path")
            .arg(pkg.join("cabin.toml"))
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
        assert!(
            crate::standard_compat::flat_contains(
                &stderr,
                "failed to verify `acme/demo 0.1.0` by building its packaged archive"
            ),
            "{stderr}"
        );
        assert!(!target.exists(), "a refused publish wrote {target:?}");
    }

    publish(&dir.path().join("cache"))
        .args(["--no-verify", "--registry-dir"])
        .arg(&registry)
        .arg("--manifest-path")
        .arg(pkg.join("cabin.toml"))
        .assert()
        .success();
    assert!(registry.join("packages/acme/demo.json").is_file());

    assert_fs::fixture::ChildPath::new(pkg.join("cabin.toml"))
        .write_str(&manifest.replace("license = \"MIT\"\n", ""))
        .unwrap();
    let assertion = publish(&dir.path().join("cache"))
        .args(["--no-verify", "--dry-run", "--output-dir"])
        .arg(&staging)
        .arg("--manifest-path")
        .arg(pkg.join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        crate::standard_compat::flat_contains(&stderr, "license"),
        "{stderr}"
    );
}

/// A package's registry dependencies come from the registry the
/// publish targets, except the packages of the same invocation, which
/// come from what the invocation staged and from nowhere else: not
/// even a version the registry serves under the same name and version
/// stands in for one.
#[test]
fn publish_reads_dependencies_from_the_target_registry_and_its_own_batch() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let cache = dir.path().join("cache");
    let registry = dir.path().join("registry");
    let dep = dir.path().join("dep");
    let app = dir.path().join("app");
    let publish_to_registry = |packages: &[&Path], new_revision: bool| {
        let mut cmd = publish(&cache);
        for package in packages {
            cmd.arg("--manifest-path").arg(package.join("cabin.toml"));
        }
        if new_revision {
            cmd.arg("--new-revision");
        }
        cmd.arg("--registry-dir").arg(&registry).assert()
    };
    let stderr_of = |assertion: assert_cmd::assert::Assert| {
        String::from_utf8_lossy(&assertion.get_output().stderr).to_string()
    };

    // The dependency is not in the registry: nothing is published.
    write_dep(&dep, "dep_old.h");
    write_consumer(&app, "app", "dep_new.h");
    let stderr = stderr_of(publish_to_registry(&[&app], false).failure());
    assert!(
        crate::standard_compat::flat_contains(&stderr, "\"acme/dep\" was not found in index"),
        "{stderr}"
    );
    assert!(!registry.exists());

    // Published first, it is read from the registry - where it lacks
    // the header this consumer includes.
    publish_to_registry(&[&dep], false).success();
    let stderr = stderr_of(publish_to_registry(&[&app], false).failure());
    assert!(
        crate::standard_compat::flat_contains(&stderr, "failed to verify `acme/app 0.1.0`"),
        "{stderr}"
    );
    assert!(!registry.join("packages/acme/app.json").exists());

    // In one invocation with the dependency's new revision, the
    // consumer builds against that candidate.
    write_dep(&dep, "dep_new.h");
    publish_to_registry(&[&dep, &app], true).success();
    assert!(registry.join("packages/acme/app.json").is_file());

    // A consumer published alone reads the revision the registry now
    // serves.
    let other = dir.path().join("other");
    write_consumer(&other, "other", "dep_new.h");
    publish_to_registry(&[&other], false).success();

    // The candidate is the only `acme/dep` the batch sees: the
    // registry's revision, which has the header, does not stand in.
    write_dep(&dep, "dep_old.h");
    let before = fs::read(registry.join("packages/acme/dep.json")).unwrap();
    let stderr = stderr_of(publish_to_registry(&[&dep, &app], true).failure());
    assert!(
        crate::standard_compat::flat_contains(&stderr, "failed to verify `acme/app 0.1.0`"),
        "{stderr}"
    );
    assert_eq!(
        fs::read(registry.join("packages/acme/dep.json")).unwrap(),
        before,
        "a refused batch published one of its members"
    );

    // A registry the batch creates has nothing to read: the batch is
    // its own only source.
    write_dep(&dep, "dep_new.h");
    let fresh = dir.path().join("fresh");
    publish(&cache)
        .arg("--manifest-path")
        .arg(dep.join("cabin.toml"))
        .arg("--manifest-path")
        .arg(app.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&fresh)
        .assert()
        .success();
    assert!(fresh.join("packages/acme/app.json").is_file());
}

/// A dry-run that names no registry reads dependencies from the index
/// source a build of the package reads - here the flat index the
/// user's configuration names, as its registry or as the replacement
/// of the default one - and from nothing a `[patch]` there puts in its
/// place.
#[test]
fn a_staging_dry_run_reads_dependencies_from_the_configured_index() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    let dep = dir.path().join("dep");
    write_dep(&dep, "dep_new.h");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(dep.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();
    // A flat index: the package document beside its archive, and no
    // `config.json`.
    let index = dir.path().join("index");
    let document = fs::read_to_string(registry.join("packages/acme/dep.json")).unwrap();
    assert_fs::fixture::ChildPath::new(index.join("acme/dep.json"))
        .write_str(&document.replace("../../archives/acme/dep/", ""))
        .unwrap();
    for archive in fs::read_dir(registry.join("archives/acme/dep")).unwrap() {
        let archive = archive.unwrap();
        fs::copy(archive.path(), index.join("acme").join(archive.file_name())).unwrap();
    }
    // The patched copy lacks the header the consumer includes.
    let patched = dir.path().join("patched");
    write_dep(&patched, "dep_old.h");
    let config = dir.path().join("config");
    assert_fs::fixture::ChildPath::new(config.join("config.toml"))
        .write_str(&format!(
            "[registry]\nindex-path = {}\n\n[patch]\n\"acme/dep\" = {{ path = {} }}\n",
            serde_json::to_string(index.to_str().unwrap()).unwrap(),
            serde_json::to_string(patched.to_str().unwrap()).unwrap()
        ))
        .unwrap();
    let app = dir.path().join("app");
    write_consumer(&app, "app", "dep_new.h");

    cabin_with_config()
        .env("CABIN_CONFIG_HOME", &config)
        .env("CABIN_CACHE_DIR", dir.path().join("cache"))
        .args(["publish", "--dry-run", "--output-dir"])
        .arg(dir.path().join("staging"))
        .arg("--manifest-path")
        .arg(app.join("cabin.toml"))
        .assert()
        .success()
        .stderr(predicate::str::contains("Verifying acme/app 0.1.0"));
    assert!(dir.path().join("staging/acme-app-0.1.0.zip").is_file());

    let replaced = dir.path().join("replaced");
    assert_fs::fixture::ChildPath::new(replaced.join("config.toml"))
        .write_str(&format!(
            "[source-replacement]\n\"https://registry.cabinpkg.com\" = {{ index-path = {} }}\n",
            serde_json::to_string(index.to_str().unwrap()).unwrap()
        ))
        .unwrap();
    cabin_with_config()
        .env("CABIN_CONFIG_HOME", &replaced)
        .env("CABIN_CACHE_DIR", dir.path().join("cache"))
        // The default registry itself is out of reach.
        .env("CABIN_NET_OFFLINE", "1")
        .args(["publish", "--dry-run", "--output-dir"])
        .arg(dir.path().join("staging-replaced"))
        .arg("--manifest-path")
        .arg(app.join("cabin.toml"))
        .assert()
        .success();

    // A workspace member reads the root's configuration, not a file of
    // its own.
    for (file, contents) in [
        ("cabin.toml", "[workspace]\nmembers = [\"app\"]\n"),
        (
            ".cabin/config.toml",
            "[registry]\nindex-path = \"../index\"\n",
        ),
        (
            "app/.cabin/config.toml",
            "[registry]\nindex-path = \"missing\"\n",
        ),
    ] {
        dir.child(file).write_str(contents).unwrap();
    }
    cabin_with_config()
        .current_dir(dir.path())
        .env("CABIN_CACHE_DIR", dir.path().join("cache"))
        .args(["publish", "--dry-run", "--package", "acme/app"])
        .assert()
        .success();
}

/// The package built is the one staged, whatever the archive's own
/// workspace would select by default.
#[test]
fn publish_builds_the_staged_package_of_a_workspace_root() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("root");
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/root"
version = "0.1.0"
license = "MIT"
c-standard = "c11"

[workspace]
members = ["child"]
default-members = ["child"]

[target.root]
type = "library"
sources = ["src/root.c"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/root.c"))
        .write_str("#error the staged package is the one built\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("child/cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/child"
version = "0.1.0"
license = "MIT"
c-standard = "c11"

[target.child]
type = "library"
sources = ["src/child.c"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("child/src/child.c"))
        .write_str("int child(void) { return 0; }\n")
        .unwrap();

    publish(&dir.path().join("cache"))
        .args(["--package", "acme/root", "--dry-run", "--output-dir"])
        .arg(dir.path().join("staging"))
        .arg("--manifest-path")
        .arg(root.join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "the staged package is the one built",
        ));
}

/// The upstream archive that [`write_answer_port`] pins.
pub(crate) const ANSWER_UPSTREAM: [(&str, &str); 4] = [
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
    ("src/tool.c", "int main(void) { return 0; }\n"),
    ("src/broken.c", "#error the program does not compile\n"),
];

/// Writes the C library `cabin-ports/answer 1.0.0`, a port, to
/// `<dir>/port` in place of what is there.  Its upstream archive, seeded
/// into the artifact cache `<dir>/cache`, has `answer()` return 1, and
/// the port's patch makes it 42, which its consumer tests check from C
/// and from C++ - from C++20, the least its interface admits.  The
/// archive also carries the program `src/tool.c` and `src/broken.c`,
/// which does not compile.  Returns the port's manifest.
pub(crate) fn write_answer_port(dir: &Path) -> String {
    let port = dir.join("port");
    let _ = fs::remove_dir_all(&port);
    let files = ANSWER_UPSTREAM.map(|(path, body)| (path.to_owned(), body.to_owned()));
    let upstream = dir.join("answer-1.0.tar.gz");
    let pin = write_upstream_archive(&upstream, "answer-1.0", &files);
    let cached = dir.join(format!("cache/upstream/sha256/{pin}.tar.gz"));
    fs::create_dir_all(cached.parent().unwrap()).unwrap();
    fs::rename(&upstream, &cached).unwrap();

    let manifest = format!(
        r#"[package]
name = "cabin-ports/answer"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
interface-c-standard = "c11"
interface-cxx-standard = "c++20"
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
    for (path, body) in [
        ("cabin.toml", manifest.as_str()),
        (
            "patches/answer.patch",
            r#"--- a/src/answer.c
+++ b/src/answer.c
@@ -1 +1 @@
-int answer(void) { return 1; }
+int answer(void) { return 42; }
"#,
        ),
        (
            "tests/main.c",
            "#include \"answer.h\"\nint main(void) { return answer() == 42 ? 0 : 1; }\n",
        ),
        (
            "tests/main.cc",
            "#include \"answer.h\"\nint main() { return answer() == 42 ? 0 : 1; }\n",
        ),
    ] {
        assert_fs::fixture::ChildPath::new(port.join(path))
            .write_str(body)
            .unwrap();
    }
    manifest
}

/// A consumer package `tests/<name>` of `cabin-ports/answer`, with
/// `dependencies` as its dependency table and one `test` target that
/// exits 0 when `answer()` is 42, or without linking the port when
/// `link` is false.
pub(crate) fn write_consumer_package(port: &Path, name: &str, dependencies: &str, link: bool) {
    let package = port.join("tests").join(name);
    let deps = if link {
        r#"["cabin-ports/answer"]"#
    } else {
        "[]"
    };
    assert_fs::fixture::ChildPath::new(package.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
c-standard = "c11"

{dependencies}
"cabin-ports/answer" = "=1.0.0"

[target.{name}]
type = "test"
sources = ["{name}.c"]
deps = {deps}
"#
        ))
        .unwrap();
    let source = if link {
        "#include \"answer.h\"\nint main(void) { return answer() == 42 ? 0 : 1; }\n"
    } else {
        "int main(void) { return 0; }\n"
    };
    assert_fs::fixture::ChildPath::new(package.join(format!("{name}.c")))
        .write_str(source)
        .unwrap();
}

/// A port is verified by its consumer tests, built against the recipe
/// it stages and run: the generated consumer's C and C++ programs,
/// which see the patched upstream tree, and each consumer package in
/// `tests/`.  `--no-verify` cannot skip them, and what they test is the
/// candidate, never a version the registry already serves, so an
/// invocation may not stage one version twice.
#[test]
fn publish_runs_the_consumer_tests_of_a_port() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let port = dir.path().join("port");
    write_answer_port(dir.path());
    write_consumer_package(&port, "probe", "[dependencies]", true);
    let cache = dir.path().join("cache");
    let registry = dir.path().join("registry");

    for mode in [&["--dry-run", "--registry-dir"][..], &["--registry-dir"]] {
        let assertion = publish(&cache)
            .env("CABIN_NET_OFFLINE", "1")
            .args(mode)
            .arg(&registry)
            .arg("--manifest-path")
            .arg(port.join("cabin.toml"))
            .assert()
            .success();
        assert_eq!(registry.exists(), mode.len() == 1);
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        for expected in [
            "Verifying cabin-ports/answer 1.0.0",
            "test cabin-publish-consumer:c ... ok",
            "test cabin-publish-consumer:cxx ... ok",
            "test probe:probe ... ok",
        ] {
            assert!(
                stderr.contains(expected),
                "expected `{expected}` in: {stderr}"
            );
        }
    }
    // A consumer package's lockfile pins the revision published so
    // far; the candidate of a respin is what its tests build.
    cabin()
        .env("CABIN_CACHE_DIR", &cache)
        .env("CABIN_NET_OFFLINE", "1")
        .args(["test", "--manifest-path"])
        .arg(port.join("tests/probe/cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--build-dir")
        .arg(dir.path().join("probe-build"))
        .assert()
        .success();
    assert!(port.join("tests/probe/cabin.lock").is_file());
    let manifest = port.join("cabin.toml");
    let respun = format!("{}# respun\n", fs::read_to_string(&manifest).unwrap());
    fs::write(&manifest, respun).unwrap();
    publish(&cache)
        .env("CABIN_NET_OFFLINE", "1")
        .args(["--new-revision", "--registry-dir"])
        .arg(&registry)
        .arg("--manifest-path")
        .arg(&manifest)
        .assert()
        .success();
    let published = registry.join("packages/cabin-ports/answer.json");
    let before = fs::read(&published).unwrap();

    let stderr_of = |assertion: assert_cmd::assert::Assert| {
        String::from_utf8_lossy(&assertion.get_output().stderr).to_string()
    };
    let stderr = stderr_of(
        publish(&cache)
            .env("CABIN_NET_OFFLINE", "1")
            .args(["--no-verify", "--dry-run", "--registry-dir"])
            .arg(dir.path().join("unverified"))
            .arg("--manifest-path")
            .arg(port.join("cabin.toml"))
            .assert()
            .failure(),
    );
    assert!(
        crate::standard_compat::flat_contains(
            &stderr,
            "`cabin-ports/answer 1.0.0` is a port: its consumer tests verify it"
        ),
        "{stderr}"
    );
    assert!(!dir.path().join("unverified").exists());

    // Nor do they run beside the credential of an upload.
    let remote = crate::loopback::Untouched::bind();
    let stderr = stderr_of(
        cabin()
            .env("CABIN_CACHE_DIR", &cache)
            .env("CABIN_REGISTRY_TOKEN", "forbidden")
            .args(["-Z", "remote-registry", "publish", "--index-url"])
            .arg(&remote.url)
            .arg("--manifest-path")
            .arg(port.join("cabin.toml"))
            .assert()
            .failure(),
    );
    assert!(
        crate::standard_compat::flat_contains(
            &stderr,
            "could read the credential that uploads it: verify it with `--dry-run --record <PATH>`"
        ),
        "{stderr}"
    );
    remote.assert_untouched("a refused publish must not open a connection to the registry");

    // The registry's revision passes; the candidate's patch does not.
    assert_fs::fixture::ChildPath::new(port.join("patches/answer.patch"))
        .write_str(
            r#"--- a/src/answer.c
+++ b/src/answer.c
@@ -1 +1 @@
-int answer(void) { return 1; }
+int answer(void) { return 7; }
"#,
        )
        .unwrap();
    let stderr = stderr_of(
        publish(&cache)
            .env("CABIN_NET_OFFLINE", "1")
            .args(["--new-revision", "--registry-dir"])
            .arg(&registry)
            .arg("--manifest-path")
            .arg(port.join("cabin.toml"))
            .assert()
            .failure(),
    );
    assert!(
        crate::standard_compat::flat_contains(
            &stderr,
            "failed to verify `cabin-ports/answer 1.0.0` by running its consumer tests"
        ),
        "{stderr}"
    );
    assert_eq!(fs::read(&published).unwrap(), before);

    let second = dir.path().join("second");
    write_answer_port(&second);
    let stderr = stderr_of(
        publish(&cache)
            .env("CABIN_NET_OFFLINE", "1")
            .args(["--new-revision", "--dry-run", "--registry-dir"])
            .arg(&registry)
            .arg("--manifest-path")
            .arg(port.join("cabin.toml"))
            .arg("--manifest-path")
            .arg(second.join("port/cabin.toml"))
            .assert()
            .failure(),
    );
    assert!(
        crate::standard_compat::flat_contains(
            &stderr,
            "`cabin-ports/answer 1.0.0` is in this publish twice"
        ),
        "{stderr}"
    );

    // A consumer package of one staged version that resolves another
    // tests the wrong one.
    let third = dir.path().join("third");
    write_answer_port(&third);
    let next = third.join("port/cabin.toml");
    let text = fs::read_to_string(&next).unwrap();
    fs::write(
        &next,
        text.replace("version = \"1.0.0\"", "version = \"1.1.0\""),
    )
    .unwrap();
    write_consumer_package(&second.join("port"), "probe", "[dependencies]", true);
    let probe = second.join("port/tests/probe/cabin.toml");
    let text = fs::read_to_string(&probe).unwrap();
    fs::write(&probe, text.replace("\"=1.0.0\"", "\"^1\"")).unwrap();
    let stderr = stderr_of(
        publish(&cache)
            .env("CABIN_NET_OFFLINE", "1")
            .args(["--dry-run", "--registry-dir"])
            .arg(dir.path().join("fresh"))
            .arg("--manifest-path")
            .arg(second.join("port/cabin.toml"))
            .arg("--manifest-path")
            .arg(&next)
            .assert()
            .failure(),
    );
    assert!(
        crate::standard_compat::flat_contains(
            &stderr,
            "builds `cabin-ports/answer 1.1.0`, not the 1.0.0 it tests"
        ),
        "{stderr}"
    );

    // A local copy of another package of the batch that no active
    // dependency reaches is not built.
    let other = dir.path().join("other");
    write_answer_port(&other);
    let renamed = other.join("port/cabin.toml");
    let text = fs::read_to_string(&renamed).unwrap();
    let text_renamed = text.replace(
        "name = \"cabin-ports/answer\"",
        "name = \"cabin-ports/other\"",
    );
    assert_ne!(text_renamed, text);
    fs::write(&renamed, text_renamed).unwrap();
    write_consumer_package(
        &second.join("port"),
        "probe",
        "[dependencies]\n\"cabin-ports/other\" = { path = \"copy\", optional = true }",
        true,
    );
    assert_fs::fixture::ChildPath::new(second.join("port/tests/probe/copy/cabin.toml"))
        .write_str("[package]\nname = \"cabin-ports/other\"\nversion = \"1.0.0\"\n")
        .unwrap();
    publish(&cache)
        .env("CABIN_NET_OFFLINE", "1")
        .args(["--dry-run", "--registry-dir"])
        .arg(dir.path().join("fresh"))
        .arg("--manifest-path")
        .arg(second.join("port/cabin.toml"))
        .arg("--manifest-path")
        .arg(&renamed)
        .assert()
        .success();
}

/// A port's consumer tests, those with a manifest of their own apart,
/// compile at C11 / C++17, moved into the range that its interfaces
/// admit, and again at the least level of that range when that is lower;
/// `cl.exe`, which has no flag for C99 or C++11, takes C11 / C++14 for
/// the least.
#[test]
fn publish_tests_a_port_at_its_declared_minimum_standard() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let port = dir.path().join("port");
    let manifest = write_answer_port(dir.path()).replace(
        "interface-c-standard = \"c11\"\ninterface-cxx-standard = \"c++20\"\n",
        "interface-c-standard = \"c99\"\ninterface-cxx-standard = \"c++11\"\n",
    );
    fs::write(port.join("cabin.toml"), manifest).unwrap();
    fs::write(
        port.join("tests/main.c"),
        r#"#include <stdio.h>
#include "answer.h"
int main(void) {
    printf("C %ld\n", (long)__STDC_VERSION__);
    return answer() == 42 ? 0 : 1;
}
"#,
    )
    .unwrap();
    fs::write(
        port.join("tests/main.cc"),
        r#"#include <cstdio>
#include "answer.h"
int main() {
#ifdef _MSVC_LANG
    std::printf("C++ %ld\n", (long)_MSVC_LANG);
#else
    std::printf("C++ %ld\n", (long)__cplusplus);
#endif
    return answer() == 42 ? 0 : 1;
}
"#,
    )
    .unwrap();

    let assertion = publish(&dir.path().join("cache"))
        .env("CABIN_NET_OFFLINE", "1")
        .args(["--dry-run", "--registry-dir"])
        .arg(dir.path().join("registry"))
        .arg("--manifest-path")
        .arg(port.join("cabin.toml"))
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    let (tested, untested): (&[&str], &[&str]) = if cfg!(windows) {
        (
            &[
                "consumer:c ... ok",
                "consumer:cxx ... ok",
                "consumer:cxx-min ... ok",
                "C 201112",
                "C++ 201402",
                "C++ 201703",
            ],
            &["consumer:c-min", "C 199901", "C++ 201103"],
        )
    } else {
        (
            &[
                "consumer:c ... ok",
                "consumer:c-min ... ok",
                "consumer:cxx ... ok",
                "consumer:cxx-min ... ok",
                "C 199901",
                "C 201112",
                "C++ 201103",
                "C++ 201703",
            ],
            &[],
        )
    };
    for expected in tested {
        assert!(
            stderr.contains(expected),
            "expected `{expected}` in: {stderr}"
        );
    }
    for unexpected in untested {
        assert!(
            !stderr.contains(unexpected),
            "unexpected `{unexpected}` in: {stderr}"
        );
    }
}

/// Whatever keeps a port's consumer tests from passing refuses its
/// publish before anything is written: a missing or an unused consumer
/// test, one that fails or outlives `--test-timeout`, an `include` that
/// drops the header the consumers include, a program of the port that
/// does not compile though every test passes, and a consumer package
/// that does not depend on the port, or does not build the candidate:
/// its dependency on the port optional and left off, or a path to a
/// copy.
#[test]
fn publish_refuses_a_port_whose_consumer_tests_do_not_pass() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let port = dir.path().join("port");
    let cache = dir.path().join("cache");
    let other_os = if std::env::consts::OS == "linux" {
        "macos"
    } else {
        "linux"
    };
    for case in [
        "missing",
        "unused",
        "c-only",
        "failing",
        "hanging",
        "include",
        "program",
        "stranger",
        "optional",
        "copy",
        "workspace",
    ] {
        let manifest = write_answer_port(dir.path());
        let mut args = Vec::new();
        let expected = match case {
            "missing" => {
                fs::remove_file(port.join("tests/main.c")).unwrap();
                "has no consumer test"
            }
            "unused" => {
                let without = manifest.replace("interface-c-standard = \"c11\"\n", "");
                assert_ne!(without, manifest);
                fs::write(port.join("cabin.toml"), without).unwrap();
                "is unused: no library `cabin-ports/answer` builds by default has a C interface"
            }
            "c-only" => {
                let without = manifest.replace(
                    "interface-c-standard = \"c11\"\ninterface-cxx-standard = \"c++20\"\n",
                    "interface-cxx-standard = \"none\"\n",
                );
                assert_ne!(without, manifest);
                fs::write(port.join("cabin.toml"), without).unwrap();
                "is unused: no library `cabin-ports/answer` builds by default has a C++ interface"
            }
            "failing" => {
                fs::write(port.join("tests/main.cc"), "int main() { return 1; }\n").unwrap();
                "1 of 2 consumer tests failed"
            }
            "hanging" => {
                fs::write(
                    port.join("tests/main.c"),
                    "int main(void) { for (;;) {} }\n",
                )
                .unwrap();
                args.extend(["--test-timeout", "1"]);
                "1 of 2 consumer tests failed"
            }
            "include" => {
                let without = manifest.replace(
                    r#"include = ["include", "src", "patches"]"#,
                    r#"include = ["src", "patches"]"#,
                );
                assert_ne!(without, manifest);
                fs::write(port.join("cabin.toml"), without).unwrap();
                "by running its consumer tests"
            }
            "program" => {
                fs::write(
                    port.join("cabin.toml"),
                    format!(
                        "{manifest}\n[target.broken]\ntype = \"executable\"\nsources = [\"src/broken.c\"]\n"
                    ),
                )
                .unwrap();
                "the program does not compile"
            }
            "stranger" => {
                write_consumer_package(&port, "stranger", "[dev-dependencies]", false);
                let stranger = port.join("tests/stranger/cabin.toml");
                let text = fs::read_to_string(&stranger).unwrap();
                fs::write(
                    &stranger,
                    text.replace("\"cabin-ports/answer\"", "\"acme/other\""),
                )
                .unwrap();
                "is no consumer package of `cabin-ports/answer`"
            }
            "workspace" => {
                // Its root, which depends on the port, has no test; the
                // member it selects has one, and depends on the port only
                // on another platform.
                let consumer = port.join("tests").join(case);
                assert_fs::fixture::ChildPath::new(consumer.join("cabin.toml"))
                    .write_str(
                        r#"[package]
name = "workspace"
version = "0.1.0"

[dependencies]
"cabin-ports/answer" = "=1.0.0"

[workspace]
members = ["tests/child"]
default-members = ["tests/child"]
"#,
                    )
                    .unwrap();
                write_consumer_package(
                    &consumer,
                    "child",
                    &format!("[target.'cfg(os = \"{other_os}\")'.dependencies]"),
                    false,
                );
                "has no `test` target to run"
            }
            "optional" | "copy" => {
                write_consumer_package(&port, case, "[dependencies]", false);
                let consumer = port.join("tests").join(case);
                let manifest = consumer.join("cabin.toml");
                let text = fs::read_to_string(&manifest).unwrap();
                let dependency = if case == "optional" {
                    // Another platform's dependency on the port brings it
                    // into the graph, not into this build.
                    fs::write(
                        consumer.join("cabin.toml"),
                        format!(
                            "{text}\n[target.'cfg(os = \"{other_os}\")'.dev-dependencies]\n\
                             \"cabin-ports/answer\" = \"=1.0.0\"\n"
                        ),
                    )
                    .unwrap();
                    r#"{ version = "=1.0.0", optional = true }"#
                } else {
                    assert_fs::fixture::ChildPath::new(consumer.join("copy/cabin.toml"))
                        .write_str(
                            "[package]\nname = \"cabin-ports/answer\"\nversion = \"1.0.0\"\n\
                             interface-c-standard = \"c11\"\n\n\
                             [target.answer]\ntype = \"header-only\"\n",
                        )
                        .unwrap();
                    r#"{ path = "copy" }"#
                };
                let text = fs::read_to_string(&manifest).unwrap();
                fs::write(&manifest, text.replacen(r#""=1.0.0""#, dependency, 1)).unwrap();
                if case == "optional" {
                    "does not build `cabin-ports/answer`: its dependency on it is optional"
                } else {
                    "builds a local copy of `cabin-ports/answer`"
                }
            }
            _ => unreachable!(),
        };
        let target = dir.path().join("registry");
        for dry_run in [true, false] {
            let mut cmd = publish(&cache);
            if dry_run {
                cmd.arg("--dry-run");
            }
            let assertion = cmd
                .env("CABIN_NET_OFFLINE", "1")
                .args(&args)
                .arg("--registry-dir")
                .arg(&target)
                .arg("--manifest-path")
                .arg(port.join("cabin.toml"))
                .assert()
                .failure();
            let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
            for expected in [
                "failed to verify `cabin-ports/answer 1.0.0` by running its consumer tests",
                expected,
            ] {
                assert!(
                    crate::standard_compat::flat_contains(&stderr, expected),
                    "{case}: expected `{expected}` in: {stderr}"
                );
            }
            if case == "hanging" {
                assert!(stderr.contains("timed out after 1s"), "{stderr}");
            }
            assert!(
                !target.exists(),
                "{case}: a refused publish wrote {target:?}"
            );
        }
    }
}

/// The package `acme/answer`, which holds its sources, in `dir/source`,
/// and its consumer tests in `dir/checks`.
pub(crate) fn write_answer_sources(dir: &Path) {
    for (path, body) in [
        (
            "source/cabin.toml",
            r#"[package]
name = "acme/answer"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
interface-c-standard = "c11"
interface-cxx-standard = "none"

[target.answer]
type = "library"
sources = ["src/answer.c"]
include-dirs = ["include"]
"#,
        ),
        ("source/include/answer.h", "int answer(void);\n"),
        ("source/src/answer.c", "int answer(void) { return 42; }\n"),
        (
            "checks/main.c",
            "#include \"answer.h\"\nint main(void) { return answer() == 42 ? 0 : 1; }\n",
        ),
    ] {
        assert_fs::fixture::ChildPath::new(dir.join(path))
            .write_str(body)
            .unwrap();
    }
}

/// `--consumer-tests` verifies a package that holds its sources as a
/// port is verified, from a directory the archive does not carry; one
/// that fails, or is missing, refuses the publish.
#[test]
fn publish_runs_the_chosen_consumer_tests_of_any_package() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_answer_sources(dir.path());
    let registry = dir.path().join("registry");
    let publish = |tests: &str| {
        let mut cmd = publish(&dir.path().join("cache"));
        cmd.args(["--consumer-tests", tests, "--manifest-path"])
            .arg(dir.path().join("source/cabin.toml"))
            .arg("--registry-dir")
            .arg(&registry);
        cmd
    };
    let main = dir.path().join("checks/main.c");
    let passing = fs::read_to_string(&main).unwrap();
    fs::write(&main, "int main(void) { return 1; }\n").unwrap();
    for (tests, expected) in [
        ("../checks", "1 of 1 consumer tests failed"),
        ("../absent", "`acme/answer` has no consumer test main.c"),
    ] {
        let assertion = publish(tests).assert().failure();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
        assert!(
            crate::standard_compat::flat_contains(&stderr, expected),
            "{stderr}"
        );
        assert!(!registry.exists());
    }
    fs::write(&main, passing).unwrap();
    let assertion = publish("../checks").assert().success();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        stderr.contains("test cabin-publish-consumer:c ... ok"),
        "{stderr}"
    );
    assert!(registry.join("packages/acme/answer.json").is_file());
}

/// A manifest path through a symlink stages the directory the symlink
/// points into, and the consumer tests there are the ones that run.
#[cfg(unix)]
#[test]
fn publish_runs_the_consumer_tests_beside_the_staged_manifest() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_answer_port(dir.path());
    let port = dir.path().join("port");
    let alias = dir.path().join("alias");
    fs::create_dir_all(alias.join("tests")).unwrap();
    std::os::unix::fs::symlink(port.join("cabin.toml"), alias.join("cabin.toml")).unwrap();
    for test in ["main.c", "main.cc"] {
        fs::copy(
            port.join("tests").join(test),
            alias.join("tests").join(test),
        )
        .unwrap();
    }
    fs::write(port.join("tests/main.c"), "int main(void) { return 1; }\n").unwrap();
    let assertion = publish(&dir.path().join("cache"))
        .env("CABIN_NET_OFFLINE", "1")
        .args(["--dry-run", "--registry-dir"])
        .arg(dir.path().join("registry"))
        .arg("--manifest-path")
        .arg(alias.join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        crate::standard_compat::flat_contains(&stderr, "1 of 2 consumer tests failed"),
        "{stderr}"
    );
}

/// A port without a library has no generated consumer test: a consumer
/// package tests it, and one whose dependency on the port does not
/// apply on this platform is skipped, which leaves nothing to run.
#[test]
fn a_port_without_a_library_is_tested_by_a_consumer_package_that_runs_here() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let port = dir.path().join("port");
    let cache = dir.path().join("cache");
    let manifest = write_answer_port(dir.path());
    let library = "[target.answer]\ntype = \"library\"\nsources = [\"src/answer.c\"]\ninclude-dirs = [\"include\"]\n";
    assert!(manifest.contains(library));
    fs::write(
        port.join("cabin.toml"),
        manifest
            .replace("interface-c-standard = \"c11\"\n", "")
            .replace(
                library,
                "[target.tool]\ntype = \"executable\"\nsources = [\"src/tool.c\"]\n",
            ),
    )
    .unwrap();
    fs::remove_dir_all(port.join("tests")).unwrap();
    let other_os = if std::env::consts::OS == "linux" {
        "macos"
    } else {
        "linux"
    };
    let dry_run = || {
        let mut cmd = publish(&cache);
        cmd.env("CABIN_NET_OFFLINE", "1")
            .args(["--dry-run", "--registry-dir"])
            .arg(dir.path().join("registry"))
            .arg("--manifest-path")
            .arg(port.join("cabin.toml"));
        cmd
    };
    let nothing_runs = "no consumer test of `cabin-ports/answer` runs on this platform";

    let assertion = dry_run().assert().failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        crate::standard_compat::flat_contains(&stderr, nothing_runs),
        "{stderr}"
    );

    // Skipped before its build is prepared, which would fail here.
    write_consumer_package(
        &port,
        "elsewhere",
        &format!("[target.'cfg(os = \"{other_os}\")'.dependencies]"),
        false,
    );
    let elsewhere = port.join("tests/elsewhere/cabin.toml");
    let text = fs::read_to_string(&elsewhere).unwrap();
    fs::write(
        &elsewhere,
        format!("{text}\n[dependencies]\n\"acme/missing\" = \"=1.0.0\"\n"),
    )
    .unwrap();
    let assertion = dry_run().assert().failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr).to_string();
    assert!(
        crate::standard_compat::flat_contains(&stderr, nothing_runs),
        "{stderr}"
    );
    assert!(stderr.contains("Skipping"), "{stderr}");

    // A dev-dependency on the port is one, too.
    write_consumer_package(&port, "here", "[dev-dependencies]", false);
    dry_run()
        .assert()
        .success()
        .stderr(predicate::str::contains("test here:here ... ok"));
}

/// `acme/<name> 1.0.0`: a C library compiled from `source`, which
/// depends on each of `dependencies` at `*`, and on `acme/dep` as a
/// dev-dependency.
fn write_library(root: &Path, name: &str, dependencies: &[&str], source: &str) {
    let dependencies = dependencies
        .iter()
        .map(|dependency| format!("\"acme/{dependency}\" = \"*\"\n"))
        .collect::<Vec<_>>()
        .concat();
    let dev = if name == "dep" {
        ""
    } else {
        "[dev-dependencies]\n\"acme/dep\" = \"*\"\n"
    };
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "acme/{name}"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[dependencies]
{dependencies}
{dev}
[target.{name}]
type = "library"
sources = ["src/{name}.c"]
"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join(format!("src/{name}.c")))
        .write_str(source)
        .unwrap();
}

/// `--keep-going` verifies what does not depend on a failure, skips
/// what does, directly or not, though the batch names it first, and
/// lists every failure, with its code when it has one, and every skip;
/// it fails, and writes no record.  Without it, the batch starts nothing
/// after the first failure, and fails with the first in its order.  Once
/// everything verifies, it writes the record as a run without it does.
#[test]
fn keep_going_verifies_what_a_failure_does_not_reach() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let broken = "#error broken\n";
    let fine = "int value(void) { return 0; }\n";
    // `top` needs `user`, which needs `dep`, which does not build;
    // `other` builds, as a dev-dependency on `dep` does not hold it
    // back, `worse` does not, and `lost` depends on a package that is
    // nowhere.
    let packages = [
        ("top", &["user"][..], fine),
        ("user", &["dep"], fine),
        ("dep", &[], broken),
        ("other", &[], fine),
        ("worse", &[], broken),
        ("lost", &["nowhere"], fine),
    ];
    for (name, dependencies, source) in packages {
        write_library(&dir.path().join(name), name, dependencies, source);
    }
    let record = dir.path().join("record.json");
    let dry_run = |names: &[&str]| {
        let mut cmd = publish(&dir.path().join("cache"));
        cmd.args(["--dry-run", "--registry-dir"])
            .arg(dir.path().join("registry"))
            .arg("--record")
            .arg(&record);
        for name in names {
            cmd.arg("--manifest-path")
                .arg(dir.path().join(name).join("cabin.toml"));
        }
        cmd
    };
    let names = packages.map(|(name, _, _)| name);
    // `script` has `dep` as a build dependency alone.
    let script = dir.path().join("script");
    write_library(&script, "script", &[], fine);
    let manifest = fs::read_to_string(script.join("cabin.toml")).unwrap();
    assert!(manifest.contains("[dev-dependencies]"));
    fs::write(
        script.join("cabin.toml"),
        manifest.replace("[dev-dependencies]", "[build-dependencies]"),
    )
    .unwrap();
    let all = [&names[..], &["script"]].concat();

    // An upload is never part of it, whatever the record says.
    publish(&dir.path().join("cache"))
        .args(["--keep-going", "--verified"])
        .arg(&record)
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));

    let output = dry_run(&all).arg("--keep-going").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("Verifying acme/other 1.0.0"), "{stderr}");
    assert!(!stderr.contains("Verifying acme/top"), "{stderr}");
    assert!(!stderr.contains("Verifying acme/user"), "{stderr}");
    assert!(!stderr.contains("Verifying acme/script"), "{stderr}");
    let summary = stderr
        .split_once("error: 6 of the 7 packages were not verified:\n")
        .unwrap_or_else(|| panic!("no summary in {stderr}"))
        .1;
    let (script, others): (Vec<_>, Vec<_>) = summary
        .lines()
        .partition(|line| line.contains("`acme/script 1.0.0`"));
    let [script] = script[..] else {
        panic!("{stderr}");
    };
    for said in ["skipped", "acme/dep"] {
        assert!(script.contains(said), "{stderr}");
    }
    assert_eq!(
        others,
        [
            "  `acme/dep 1.0.0` failed: no code",
            "  `acme/user 1.0.0` skipped: it depends on `acme/dep`, which was not verified",
            "  `acme/top 1.0.0` skipped: it depends on `acme/user`, which was not verified",
            "  `acme/worse 1.0.0` failed: no code",
            "  `acme/lost 1.0.0` failed: cabin::resolver::error",
        ],
        "{stderr}"
    );
    assert!(!record.exists());

    // One at a time, nothing after `dep` starts.
    let output = dry_run(&all).env("CABIN_BUILD_JOBS", "1").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("Verifying acme/top 1.0.0"), "{stderr}");
    assert!(!stderr.contains("Verifying acme/other"), "{stderr}");
    assert!(!record.exists());
    // Side by side, the failures under way are reported too, the first
    // in the batch's order last.
    let output = dry_run(&all).env("CABIN_BUILD_JOBS", "7").output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    let last = stderr
        .rsplit("failed to verify ")
        .next()
        .unwrap_or_default();
    assert!(last.starts_with("`acme/dep 1.0.0`"), "{stderr}");
    assert!(!record.exists());

    write_library(&dir.path().join("dep"), "dep", &[], fine);
    dry_run(&["top", "user", "dep"])
        .arg("--keep-going")
        .assert()
        .success();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(&record).unwrap()).expect("a JSON record");
    let built_with = |name: &str| -> Vec<String> {
        let (_, package) = record["packages"]
            .as_object()
            .expect("the packages")
            .iter()
            .find(|(key, _)| key.contains(&format!("acme/{name} ")))
            .unwrap_or_else(|| panic!("no {name} in {record}"));
        package["built"]["dependencies"]
            .as_object()
            .expect("what it was built with")
            .keys()
            .cloned()
            .collect()
    };
    assert_eq!(built_with("top"), ["acme/dep 1.0.0", "acme/user 1.0.0"]);
    assert!(built_with("dep").is_empty());
}

/// `--fetch-first` has the upstream archive of every port in the cache
/// before the first package is verified.  Archives the cache lacks and
/// the run cannot download, though the batch names their ports last,
/// fail the run before any build: each is reported once, every port
/// that pins one is listed in the batch's order under its error's code,
/// and no record is written.  Without the flag the port before them is
/// built.  Once the cache holds every archive, the ports verify from
/// it, and a port whose consumer test then fails is reported, and what
/// depends on it skipped, as without the flag.
#[test]
fn fetch_first_builds_nothing_until_every_upstream_archive_is_cached() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_answer_port(dir.path());
    // The answer port under another name, its archive at another host
    // and pinned by `pin`; returns its manifest and the archive's pin.
    let copy = |name: &str, host: &str, pin: &str| {
        let manifest = write_answer_port(&dir.path().join(name));
        let real = manifest
            .split_once("sha256:")
            .and_then(|(_, rest)| rest.get(..64))
            .expect("the pin of the answer port")
            .to_owned();
        let copied = manifest
            .replace("cabin-ports/answer", &format!("cabin-ports/{name}"))
            .replace("ports.invalid", host)
            .replace(&real, pin);
        fs::write(dir.path().join(name).join("port/cabin.toml"), &copied).unwrap();
        (copied, real)
    };
    let record = dir.path().join("record.json");
    let dry_run = |flags: &[&str]| {
        let mut cmd = publish(&dir.path().join("cache"));
        cmd.env("CABIN_NET_OFFLINE", "1")
            .args(["--dry-run", "--registry-dir"])
            .arg(dir.path().join("registry"))
            .arg("--record")
            .arg(&record)
            .args(flags)
            .arg("--manifest-path")
            .arg(dir.path().join("port/cabin.toml"));
        for port in ["user", "late", "lost", "twin"] {
            let manifest = dir.path().join(port).join("port/cabin.toml");
            if manifest.is_file() {
                cmd.arg("--manifest-path").arg(manifest);
            }
        }
        cmd.output().unwrap()
    };

    // `late` and `twin` pin one archive the cache lacks, `lost` another.
    let (zeros, ones) = ("0".repeat(64), "1".repeat(64));
    let (late, pin) = copy("late", "elsewhere.invalid", &zeros);
    copy("lost", "lost.invalid", &ones);
    copy("twin", "elsewhere.invalid", &zeros);
    let output = dry_run(&["--fetch-first"]);
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(!output.status.success(), "{stderr}");
    assert!(!stderr.contains("Verifying"), "{stderr}");
    for (archive, reports) in [("elsewhere", 1), ("lost", 1), ("ports", 0)] {
        let unavailable =
            format!("this run may not download https://{archive}.invalid/answer-1.0.tar.gz");
        assert_eq!(stderr.matches(&unavailable).count(), reports, "{stderr}");
    }
    let summary = stderr
        .split_once(
            "error: the upstream archives of 3 of the 4 packages were not fetched, so the \
             packages were not verified:\n",
        )
        .unwrap_or_else(|| panic!("no summary in {stderr}"))
        .1;
    assert_eq!(
        summary.lines().collect::<Vec<_>>(),
        [
            "  `cabin-ports/late 1.0.0` failed: cabin::artifact::error",
            "  `cabin-ports/lost 1.0.0` failed: cabin::artifact::error",
            "  `cabin-ports/twin 1.0.0` failed: cabin::artifact::error",
        ],
        "{stderr}"
    );
    assert!(!record.exists());

    let output = dry_run(&["--keep-going"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("Verifying cabin-ports/answer 1.0.0"),
        "{stderr}"
    );
    assert!(!record.exists());

    // `late` now pins the answer port's archive, at its other URL.
    for gone in ["lost", "twin"] {
        fs::remove_dir_all(dir.path().join(gone)).unwrap();
    }
    let late_manifest = dir.path().join("late/port/cabin.toml");
    fs::write(&late_manifest, late.replace(&zeros, &pin)).unwrap();
    let output = dry_run(&["--fetch-first"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    for expected in [
        "Fetched upstream archives: 0 downloaded (0 B), 2 already cached",
        "Verifying cabin-ports/answer 1.0.0",
        "Verifying cabin-ports/late 1.0.0",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(record.is_file());
    fs::remove_file(&record).unwrap();

    // `user`, named before `late`, depends on it.
    let (user, _) = copy("user", "third.invalid", &pin);
    let dependent = user.replace(
        "[target.answer]",
        "[dependencies]\n\"cabin-ports/late\" = \"=1.0.0\"\n\n[target.answer]",
    );
    assert!(dependent.contains("[dependencies]"), "{dependent}");
    fs::write(dir.path().join("user/port/cabin.toml"), dependent).unwrap();
    for test in ["tests/main.c", "tests/main.cc"] {
        fs::write(
            dir.path().join("late/port").join(test),
            "int main() { return 1; }\n",
        )
        .unwrap();
    }
    let output = dry_run(&["--fetch-first", "--keep-going"]);
    let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
    assert!(!output.status.success(), "{stderr}");
    for expected in [
        "Fetched upstream archives: 0 downloaded (0 B), 3 already cached",
        "Verifying cabin-ports/answer 1.0.0",
        "Verifying cabin-ports/late 1.0.0",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(!stderr.contains("Verifying cabin-ports/user"), "{stderr}");
    let summary = stderr
        .split_once("error: 2 of the 3 packages were not verified:\n")
        .unwrap_or_else(|| panic!("no summary in {stderr}"))
        .1;
    assert_eq!(
        summary.lines().collect::<Vec<_>>(),
        [
            "  `cabin-ports/late 1.0.0` failed: no code",
            "  `cabin-ports/user 1.0.0` skipped: it depends on `cabin-ports/late`, which was not \
             verified",
        ],
        "{stderr}"
    );
    assert!(!record.exists());
}

/// The source of `name`, whose compiler, GCC, Clang, or MSVC, writes
/// `compiling-<name>` as it compiles it.
fn compiles_as(name: &str) -> String {
    format!("#pragma message(\"compiling-{name}\")\nint {name}(void) {{ return 0; }}\n")
}

/// Packages verify side by side, each sharing what their dependencies
/// need from the cache, and what each writes comes in one piece.
#[test]
fn packages_verify_side_by_side_and_report_in_one_piece() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let names = ["one", "two", "three", "four", "five", "six"];
    write_library(&dir.path().join("dep"), "dep", &[], &compiles_as("dep"));
    for name in names {
        write_library(&dir.path().join(name), name, &["dep"], &compiles_as(name));
    }
    let mut cmd = publish(&dir.path().join("cache"));
    cmd.env("CABIN_BUILD_JOBS", "4")
        .args(["--dry-run", "--keep-going", "--registry-dir"])
        .arg(dir.path().join("registry"));
    for name in std::iter::once("dep").chain(names) {
        cmd.arg("--manifest-path")
            .arg(dir.path().join(name).join("cabin.toml"));
    }
    let output = cmd.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    // Each package's lines follow its own `Verifying` line, written once.
    for name in std::iter::once("dep").chain(names) {
        let verifying = format!("Verifying acme/{name} 1.0.0");
        assert_eq!(stderr.matches(&verifying).count(), 1, "{stderr}");
    }
    let mut verifying = None;
    let mut compiled = Vec::new();
    for line in stderr.lines() {
        if let Some(package) = line.trim_start().strip_prefix("Verifying acme/") {
            verifying = package.split(' ').next();
        } else if let Some((_, package)) = line.split_once("compiling-") {
            let package = package.split(|c: char| !c.is_ascii_alphanumeric()).next();
            assert!(
                package == verifying || package == Some("dep"),
                "{line} while verifying {verifying:?}:\n{stderr}"
            );
            compiled.extend(package.filter(|&package| package == verifying.unwrap_or_default()));
        }
    }
    compiled.sort_unstable();
    compiled.dedup();
    let mut expected = Vec::from_iter(std::iter::once("dep").chain(names));
    expected.sort_unstable();
    assert_eq!(compiled, expected, "{stderr}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    for progress in ["Verifying", "compiling-"] {
        assert!(!stdout.contains(progress), "{stdout}");
    }
}

/// Builds that verify side by side hold back jobs under load (Ninja's
/// `-l` at the CPU count, on Windows just under one more); one at a time,
/// they do not.
#[test]
fn side_by_side_builds_hold_back_jobs_under_load() {
    let cpus = std::thread::available_parallelism().unwrap();
    for (jobs, limited) in [(2, true), (1, false)] {
        let dir = TempDir::new().unwrap();
        let record = dir.path().join("ninja-argv");
        let mut cmd = publish(&dir.path().join("cache"));
        cmd.env("NINJA", workspace_test_bin("cabin-ninja-fake-ninja"))
            .env("CABIN_FAKE_NINJA_RECORD", &record)
            .env("CABIN_BUILD_JOBS", jobs.to_string())
            .args(["--dry-run", "--keep-going", "--registry-dir"])
            .arg(dir.path().join("registry"));
        for name in ["a", "b"] {
            let root = dir.path().join(name);
            write_library(&root, name, &[], "int f(void) { return 0; }\n");
            cmd.arg("--manifest-path").arg(root.join("cabin.toml"));
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let record = fs::read_to_string(&record).unwrap_or_default();
        let builds: Vec<Vec<&str>> = record
            .lines()
            .map(|line| line.split('\u{001f}').collect::<Vec<_>>())
            .filter(|argv| argv.contains(&format!("-j{jobs}").as_str()))
            .collect();
        assert_eq!(builds.len(), 2, "{record}{output:?}");
        let limit = if cfg!(windows) {
            format!("-l{cpus}.9")
        } else {
            format!("-l{cpus}")
        };
        for argv in builds {
            let limits: Vec<_> = argv.iter().filter(|arg| arg.starts_with("-l")).collect();
            let expected: &[&&str] = if limited { &[&limit.as_str()] } else { &[] };
            assert_eq!(limits, expected, "{argv:?}");
        }
    }
}

/// A consumer test that leaves `<RENDEZVOUS>/MINE` and, once
/// `<RENDEZVOUS>/THEIRS` appears within a minute, exits with `RESULT`.
const RENDEZVOUS: &str = r#"#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include "answer.h"
int main(void) {
    const char *dir = getenv("RENDEZVOUS");
    char mine[4096], theirs[4096];
    time_t start = time(NULL);
    FILE *file;
    if (dir == NULL) return 1;
    snprintf(mine, sizeof mine, "%s/MINE", dir);
    snprintf(theirs, sizeof theirs, "%s/THEIRS", dir);
    file = fopen(mine, "w");
    if (file == NULL) return 1;
    fclose(file);
    while (time(NULL) - start < 60) {
        file = fopen(theirs, "r");
        if (file != NULL) {
            int result = RESULT;
            fclose(file);
            fprintf(stderr, "exits %d\n", result);
            return result;
        }
    }
    return 1;
}
"#;

/// The port `cabin-ports/<mine>` in `<dir>/<mine>`, the answer port
/// whose consumer tests meet `theirs`'s through `$RENDEZVOUS` and then
/// pass or fail.  Returns its manifest path.
fn write_meeting_port(dir: &Path, mine: &str, theirs: &str, result: &str) -> PathBuf {
    let manifest =
        write_answer_port(dir).replace("cabin-ports/answer", &format!("cabin-ports/{mine}"));
    let port = dir.join(mine);
    fs::rename(dir.join("port"), &port).unwrap();
    fs::write(port.join("cabin.toml"), manifest).unwrap();
    let test = RENDEZVOUS
        .replace("MINE", mine)
        .replace("THEIRS", theirs)
        .replace("RESULT", result);
    for source in ["tests/main.c", "tests/main.cc"] {
        fs::write(port.join(source), &test).unwrap();
    }
    port.join("cabin.toml")
}

/// What a meeting port's consumer tests exit with to pass.
const PASSES: &str = "answer() == 42 ? 0 : 1";

/// `cabin publish --dry-run` of `ports`, two at a time, their consumer
/// tests meeting in `<dir>/meet`.
fn publish_two_at_a_time(dir: &Path, ports: &[PathBuf]) -> Command {
    let meet = dir.join("meet");
    fs::create_dir_all(&meet).unwrap();
    let mut cmd = publish(&dir.join("cache"));
    cmd.env("CABIN_NET_OFFLINE", "1")
        .env("CABIN_BUILD_JOBS", "2")
        .env("RENDEZVOUS", &meet)
        .args(["--dry-run", "--registry-dir"])
        .arg(dir.join("registry"));
    for port in ports {
        cmd.arg("--manifest-path").arg(port);
    }
    cmd
}

/// Two ports verify at once, with `--keep-going` too: the consumer tests
/// of each wait for the other's to start, so one at a time neither would
/// pass.  What each writes still comes in one piece.
#[test]
fn ports_verify_at_once() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let ports = [("one", "two"), ("two", "one")]
        .map(|(mine, theirs)| write_meeting_port(dir.path(), mine, theirs, PASSES));
    let output = publish_two_at_a_time(dir.path(), &ports)
        .arg("--keep-going")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    // Both started before either tested, yet the results of each follow
    // its own `Verifying` line.
    let ports: Vec<_> = stderr.split("Verifying cabin-ports/").skip(1).collect();
    assert_eq!(ports.len(), 2, "{stderr}");
    for port in ports {
        for test in ["c", "cxx"] {
            let result = format!("test cabin-publish-consumer:{test} ... ok");
            assert_eq!(port.matches(&result).count(), 1, "{stderr}");
        }
    }
}

/// Without `--keep-going`, ports that fail at once are each named just
/// after what they wrote and reported, the first in the batch's order
/// last, and nothing starts after them.
#[test]
fn ports_that_fail_at_once_are_each_reported() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let ports = [
        write_meeting_port(dir.path(), "one", "two", "17"),
        write_meeting_port(dir.path(), "two", "one", "42"),
        write_meeting_port(dir.path(), "three", "one", PASSES),
    ];
    let output = publish_two_at_a_time(dir.path(), &ports).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(!stderr.contains("Verifying cabin-ports/three"), "{stderr}");
    for (name, code) in [("one", 17), ("two", 42)] {
        let named = stderr.find(&format!("failed to verify `cabin-ports/{name} 1.0.0`"));
        let before = &stderr[..named.unwrap_or_default()];
        let exits = before.rfind("exits ").map(|at| &before[at..]);
        assert!(
            exits.is_some_and(|exits| exits.starts_with(&format!("exits {code}"))),
            "{stderr}"
        );
    }
    let flat: String = stderr.chars().filter(|c| !c.is_whitespace()).collect();
    for name in ["one", "two"] {
        let full = format!("failedtoverify`cabin-ports/{name}1.0.0`byrunningitsconsumertests");
        assert_eq!(flat.matches(&full).count(), 1, "{stderr}");
    }
    let last = flat.rsplit("failedtoverify").next().unwrap_or_default();
    assert!(last.starts_with("`cabin-ports/one1.0.0`"), "{stderr}");
}

/// Each failure names its package, though its diagnostic would not and
/// `--quiet` writes no `Verifying` line before it.
#[test]
fn each_failure_names_its_package() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let mut cmd = publish(&dir.path().join("cache"));
    cmd.env("CABIN_NET_OFFLINE", "1")
        .env("CABIN_BUILD_JOBS", "2")
        .args(["--quiet", "--dry-run", "--keep-going", "--registry-dir"])
        .arg(dir.path().join("registry"));
    for (name, missing) in [("a", "x"), ("b", "y")] {
        let root = dir.path().join(name);
        write_library(&root, name, &[missing], "int f(void) { return 0; }\n");
        cmd.arg("--manifest-path").arg(root.join("cabin.toml"));
    }
    let output = cmd.output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    let flat: String = stderr.chars().filter(|c| !c.is_whitespace()).collect();
    for (name, missing, other) in [("a", "x", "y"), ("b", "y", "x")] {
        let named = format!("failedtoverify`acme/{name}1.0.0`");
        assert_eq!(flat.matches(&named).count(), 1, "{stderr}");
        let after = &flat[flat.find(&named).unwrap() + named.len()..];
        let own = after.split("failedtoverify").next().unwrap_or_default();
        let own = own
            .split("packageswerenotverified")
            .next()
            .unwrap_or_default();
        assert!(
            own.contains(&format!("acme/{missing}")) && !own.contains(&format!("acme/{other}")),
            "{stderr}"
        );
    }
}
