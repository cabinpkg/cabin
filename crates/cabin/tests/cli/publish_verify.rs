use super::*;

/// `acme/dep 1.0.0`: a C library whose interface is the one header
/// `include/<header>`.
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
    for stale in ["old.h", "new.h"] {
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

/// Every mode of `cabin publish` builds the archive it staged, and
/// none builds or runs a test target; a package without a registry
/// dependency needs no network for it; a JSON report keeps stdout to
/// itself while the build reports on stderr.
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
            .stdout(predicate::str::contains("Verifying acme/demo 0.1.0"))
            .stdout(predicate::str::contains("Compiling acme/demo"));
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
        .stderr(predicate::str::contains("Verifying acme/demo 0.1.0"))
        .stderr(predicate::str::contains("Compiling acme/demo"));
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
    write_dep(&dep, "old.h");
    write_consumer(&app, "app", "new.h");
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
    write_dep(&dep, "new.h");
    publish_to_registry(&[&dep, &app], true).success();
    assert!(registry.join("packages/acme/app.json").is_file());

    // A consumer published alone reads the revision the registry now
    // serves.
    let other = dir.path().join("other");
    write_consumer(&other, "other", "new.h");
    publish_to_registry(&[&other], false).success();

    // The candidate is the only `acme/dep` the batch sees: the
    // registry's revision, which has the header, does not stand in.
    write_dep(&dep, "old.h");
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
    write_dep(&dep, "new.h");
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
    write_dep(&dep, "new.h");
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
    write_dep(&patched, "old.h");
    let config = dir.path().join("config");
    assert_fs::fixture::ChildPath::new(config.join("config.toml"))
        .write_str(&format!(
            "[registry]\nindex-path = {}\n\n[patch]\n\"acme/dep\" = {{ path = {} }}\n",
            serde_json::to_string(index.to_str().unwrap()).unwrap(),
            serde_json::to_string(patched.to_str().unwrap()).unwrap()
        ))
        .unwrap();
    let app = dir.path().join("app");
    write_consumer(&app, "app", "new.h");

    cabin_with_config()
        .env("CABIN_CONFIG_HOME", &config)
        .env("CABIN_CACHE_DIR", dir.path().join("cache"))
        .args(["publish", "--dry-run", "--output-dir"])
        .arg(dir.path().join("staging"))
        .arg("--manifest-path")
        .arg(app.join("cabin.toml"))
        .assert()
        .success()
        .stdout(predicate::str::contains("Verifying acme/app 0.1.0"));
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
        .stdout(predicate::str::contains(
            "the staged package is the one built",
        ));
}
