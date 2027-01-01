//! Integration tests for `cabin add`.
//!
//! Covers registry dependencies (`<scope>/<name>@<REQ>`) and local
//! path dependencies (`--path`); bare registry names are rejected
//! with the scoped-name explanation.
//! Status output mirrors `cargo add`'s visible lines.

use super::*;

const PACKAGE_MANIFEST: &str = r#"[package]
name = "demo"
version = "0.1.0"
cxx-standard = "c++17"

[target.demo]
type = "executable"
sources = ["src/main.cc"]
"#;

fn package_dir() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml").write_str(PACKAGE_MANIFEST).unwrap();
    dir
}

/// The one dependency that the manifest at `path` declares, an ordinary
/// one.
fn only_dependency(path: &Path) -> cabin_core::Dependency {
    let text = fs::read_to_string(path).unwrap();
    let manifest = cabin_manifest::parse_manifest_str(&text).unwrap();
    let mut dependencies = manifest.package.unwrap().dependencies;
    assert_eq!(dependencies.len(), 1, "{text}");
    let dependency = dependencies.remove(0);
    assert_eq!(dependency.kind, cabin_core::DependencyKind::Normal);
    dependency
}

#[test]
fn add_hints_to_link_the_dep_in_a_target() {
    // `[dependencies]` only declares a dep; cabin requires a target's
    // `deps` list to link it.
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@^10", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stderr(predicate::str::contains("to link it"))
        .stderr(predicate::str::contains("deps = [\"fmtlib/fmt\"]"));
}

/// One write at the end, so a name that fails leaves the others out too.
#[test]
fn add_takes_several_dependencies_or_adds_none() {
    let dir = package_dir();
    let add = |args: &[&str]| {
        cabin()
            .current_dir(dir.path())
            .arg("add")
            .args(args)
            .assert()
    };
    for (args, problem) in [
        (
            &["fmtlib/fmt@^10", "zlib@^1"][..],
            "registry packages are named",
        ),
        (
            &["fmtlib/fmt@^10", "madler/zlib@^1", "-F", "std"],
            "`--features` takes one dependency at a time",
        ),
        (
            &["fmtlib/fmt@^10", "fmtlib/fmt"],
            "`fmtlib/fmt` is named more than once",
        ),
    ] {
        add(args)
            .failure()
            .stderr(predicate::str::contains(problem));
        dir.child("cabin.toml").assert(PACKAGE_MANIFEST);
    }

    add(&["madler/zlib@^1", "fmtlib/fmt@^10", "--no-default-features"])
        .success()
        .stderr(predicate::str::contains(
            r#"deps = ["madler/zlib", "fmtlib/fmt"]"#,
        ));
    dir.child("cabin.toml").assert(format!(
        r#"{PACKAGE_MANIFEST}
[dependencies]
"fmtlib/fmt" = {{ version = "^10", default-features = false }}
"madler/zlib" = {{ version = "^1", default-features = false }}
"#
    ));
}

/// A dry run says and refuses what the command would, and leaves the
/// manifest alone.
#[test]
fn a_dry_run_of_add_or_remove_leaves_the_manifest_alone() {
    let dir = package_dir();
    let manifest = dir.child("cabin.toml");
    let dry_run = |args: &[&str]| {
        cabin()
            .current_dir(dir.path())
            .args(args)
            .arg("--dry-run")
            .assert()
    };
    dry_run(&["add", "madler/zlib@^1"]).success().stderr(
        predicate::str::starts_with("      Adding madler/zlib@^1 to dependencies\n").and(
            predicate::str::ends_with("\ncabin: warning: aborting add due to dry run\n"),
        ),
    );
    dry_run(&["add", "zlib@^1"]).failure();
    dry_run(&["remove", "madler/zlib"]).failure();
    manifest.assert(PACKAGE_MANIFEST);

    let declared = format!("{PACKAGE_MANIFEST}\n[dependencies]\n\"madler/zlib\" = \"^1\"\n");
    manifest.write_str(&declared).unwrap();
    dry_run(&["remove", "madler/zlib"]).success().stderr(
        r"    Removing madler/zlib from dependencies
cabin: warning: aborting remove due to dry run
",
    );
    manifest.assert(declared);
}

#[test]
fn add_sets_and_clears_optional() {
    let package = PACKAGE_MANIFEST
        .replace("cxx-standard = \"c++17\"", "c-standard = \"c11\"")
        .replace("main.cc", "main.c");
    let dir = TempDir::new().unwrap();
    let manifest = dir.child("cabin.toml");
    manifest.write_str(&package).unwrap();
    let add = |args: &[&str]| {
        cabin()
            .current_dir(dir.path())
            .arg("add")
            .args(args)
            .assert()
    };
    add(&["madler/zlib@^1", "--optional"])
        .success()
        .stderr(predicate::str::contains(r#"`extra = ["dep:madler/zlib"]`"#));
    let optional = format!(
        r#"{package}
[dependencies]
"madler/zlib" = {{ version = "^1", optional = true }}
"#
    );
    manifest.assert(optional.as_str());

    let features =
        |zlib: &str| format!("\n[features]\nzlib = [{zlib}]\nstd = [\"madler/zlib/std\"]\n");
    manifest
        .write_str(&format!("{optional}{}", features("\"dep:madler/zlib\"")))
        .unwrap();
    // Without the flags, the key stays.
    add(&["madler/zlib@^2"]).success();
    manifest.assert(predicate::str::contains("\"^2\", optional = true"));
    add(&["madler/zlib", "--no-optional"])
        .success()
        .stderr(predicate::str::contains(
            "Removing dep:madler/zlib from features.zlib",
        ));
    manifest.assert(format!(
        r#"{package}
[dependencies]
"madler/zlib" = {{ version = "^2" }}
{}"#,
        features("")
    ));
    // Without the flag, an entry that needs the key stays too.
    let required = |version: &str| {
        format!(
            r#"{package}
[dependencies]
"madler/zlib" = "{version}"
{}"#,
            features("\"dep:madler/zlib\"")
        )
    };
    manifest.write_str(&required("^1")).unwrap();
    add(&["madler/zlib@^2"]).success();
    manifest.assert(required("^2"));
    // Only a dependency of another kind than `--dev` can be optional.
    for flags in [
        ["--optional", "--no-optional"],
        ["--dev", "--optional"],
        ["--dev", "--no-optional"],
    ] {
        add(&[&["madler/zlib@^1"], &flags[..]].concat()).failure();
        manifest.assert(required("^2"));
    }
}

#[test]
fn add_and_remove_edit_the_table_of_a_platform() {
    let dir = package_dir();
    let manifest = dir.child("cabin.toml");
    let edit = |args: &[&str]| {
        cabin()
            .current_dir(dir.path())
            .args(args)
            .args(["--build", "--platform", r#"cfg(os = "linux")"#])
            .assert()
            .success()
    };
    let place = r#"target.'cfg(os = "linux")'.build-dependencies"#;
    edit(&["add", "example/embed@^1"]).stderr(predicate::str::contains(format!(
        "Adding example/embed@^1 to {place}"
    )));
    manifest.assert(format!(
        "{PACKAGE_MANIFEST}\n[{place}]\n\"example/embed\" = \"^1\"\n"
    ));
    edit(&["remove", "example/embed"]).stderr(predicate::str::contains(format!(
        "Removing example/embed from {place}"
    )));
    manifest.assert(PACKAGE_MANIFEST);

    // Only a table for some platforms limits the target that links it.
    let limit = predicate::str::contains("builds only for platforms with such an entry");
    let add = |args: &[&str]| {
        cabin()
            .current_dir(dir.path())
            .arg("add")
            .args(args)
            .assert()
    };
    add(&["example/a@^1"]).success().stderr(limit.clone().not());
    add(&["example/b@^1", "--platform", r#"cfg(os = "linux")"#])
        .success()
        .stderr(limit);

    // The order of the conditions decides which `-DLEVEL` applies, so both
    // commands refuse an edit that would change it.
    for (command, conditions) in [
        (
            ["remove", "example/a", "--platform", r#"cfg(os = "linux")"#],
            r#"
[target.'cfg(os = "linux")'.dependencies."example/a"]
version = "^1"

[target.'cfg(family = "unix")'.profile]
cflags = ["-DLEVEL=2"]

[target.'cfg(os = "linux")'.profile]
cflags = ["-DLEVEL=1"]
"#,
        ),
        (
            [
                "add",
                "example/a@^1",
                "--platform",
                r#"cfg(family = "unix")"#,
            ],
            r#"
[target.'cfg(arch = "x86_64")'.profile]
cflags = ["-DLEVEL=1"]

[target.'cfg(os = "linux")'.profile]
cflags = ["-DLEVEL=2"]

[target.'cfg(arch = "x86_64")']
dev-dependencies = {}

[target]
'cfg(family = "unix")'.profile.cflags = ["-DLEVEL=3"]
"#,
        ),
    ] {
        let ordered = format!("{PACKAGE_MANIFEST}{conditions}");
        manifest.write_str(&ordered).unwrap();
        cabin()
            .current_dir(dir.path())
            .args(command)
            .assert()
            .failure()
            .stderr(predicate::str::contains("where it first appears"));
        manifest.assert(ordered);
    }

    cabin()
        .current_dir(dir.path())
        .args(["add", "example/embed@^1", "--platform", "x86_64-linux"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("[target.x86_64-linux]"));
}

#[test]
fn add_dev_targets_dev_dependencies() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@^10", "--dev", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Adding fmtlib/fmt@^10 to dev-dependencies",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("[dev-dependencies]"),
        "expected a [dev-dependencies] table:\n{body}"
    );
}

/// `--build` edits only `[build-dependencies]`, keeps the `targets` an
/// entry builds, and does not suggest linking the dependency.
#[test]
fn add_build_targets_build_dependencies() {
    let dir = package_dir();
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
gen = {{ path = "gen" }}

[build-dependencies]
gen = {{ path = "old", targets = ["gen"] }} # writes the tables
"#
        ))
        .unwrap();
    dir.child("gen/cabin.toml")
        .write_str(
            r#"[package]
name = "gen"
version = "0.1.0"
"#,
        )
        .unwrap();
    let manifest = dir.path().join("cabin.toml");
    for _ in 0..2 {
        for (args, added) in [
            (["add", "--build", "--path", "gen"], "gen (local)"),
            (
                [
                    "add",
                    "--build",
                    "example/embed@^1",
                    "--no-default-features",
                ],
                "example/embed@^1",
            ),
        ] {
            cabin()
                .current_dir(dir.path())
                .args(args)
                .assert()
                .success()
                .stderr(format!("      Adding {added} to build-dependencies\n"));
        }
        assert_eq!(
            fs::read_to_string(&manifest).unwrap(),
            format!(
                r#"{PACKAGE_MANIFEST}
[dependencies]
gen = {{ path = "gen" }}

[build-dependencies]
"example/embed" = {{ version = "^1", default-features = false }}
gen = {{ path = "gen", targets = ["gen"] }} # writes the tables
"#
            )
        );
    }
}

#[test]
fn add_and_remove_take_one_dependency_kind() {
    for args in [&["add", "example/embed@^1"], &["remove", "example/embed"]] {
        cabin()
            .args(args)
            .args(["--dev", "--build"])
            .assert()
            .failure()
            .stderr(predicate::str::contains("cannot be used with '--build'"));
    }
}

#[test]
fn add_with_features_and_no_default_features() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args([
            "add",
            "fmtlib/fmt@^10",
            "--features",
            "single-threaded",
            "--no-default-features",
            "--manifest-path",
        ])
        .arg(&manifest)
        .assert()
        .success();

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("features = [\"single-threaded\"]"),
        "expected features list:\n{body}"
    );
    assert!(
        body.contains("default-features = false"),
        "expected default-features = false:\n{body}"
    );
}

#[test]
fn add_and_remove_take_the_short_flags() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    let before = fs::read_to_string(&manifest).unwrap();
    let run = |args: &[&str]| {
        cabin()
            .args(args)
            .arg("-m")
            .arg(&manifest)
            .assert()
            .success();
        fs::read_to_string(&manifest).unwrap()
    };

    let added = run(&["add", "example/mathlib@^1", "-F", "simd"]);
    assert!(added.contains(r#"features = ["simd"]"#), "{added}");
    assert_eq!(run(&["remove", "example/mathlib"]), before);
}

#[test]
fn add_features_splits_commas_and_repeats() {
    for (given, written) in [
        (&["a,b", "c"][..], &["a", "b", "c"][..]),
        // A space separates too, and nothing between two is no name.
        (&["d, b,", "", "c a"], &["d", "b", "c", "a"]),
    ] {
        let dir = package_dir();
        let manifest = dir.path().join("cabin.toml");
        cabin()
            .args(["add", "fmtlib/fmt@^10"])
            .args(given.iter().flat_map(|value| ["--features", value]))
            .arg("--manifest-path")
            .arg(&manifest)
            .assert()
            .success();
        let dependency = only_dependency(&manifest);
        assert_eq!(dependency.name.as_str(), "fmtlib/fmt");
        assert_eq!(
            dependency.source,
            cabin_core::DependencySource::Version("^10".parse().unwrap())
        );
        assert_eq!(dependency.features, written);
    }
}

#[test]
fn add_path_dependency_writes_path_entry_and_local_status() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    dir.child("mylib/cabin.toml")
        .write_str(
            r#"[package]
name = "mylib"
version = "0.2.0"
"#,
        )
        .unwrap();

    cabin()
        .current_dir(dir.path())
        .args(["add", "--path", "./mylib/"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Adding mylib (local) to dependencies",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("mylib = { path = \"mylib\" }"),
        "expected the path from the manifest:\n{body}"
    );
}

/// The directory may have another name than the package in it.
#[test]
fn add_path_takes_the_name_from_the_manifest() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    dir.child("third-party/cabin.toml")
        .write_str("[package]\nname = \"mylib\"\nversion = \"0.2.0\"\n")
        .unwrap();
    cabin()
        .current_dir(dir.path())
        .args(["add", "--path", "third-party", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success();
    let added = only_dependency(&manifest);
    assert_eq!(added.name.as_str(), "mylib");
    assert_eq!(
        added.source,
        cabin_core::DependencySource::Path("third-party".into())
    );
}

#[cfg(unix)]
#[test]
fn a_manifest_that_cannot_be_written_is_named_and_stays() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = package_dir();
    let manifest = dir.child("cabin.toml");
    let before = format!("{PACKAGE_MANIFEST}\n[dependencies]\n\"madler/zlib\" = \"^1\"\n");
    manifest.write_str(&before).unwrap();
    let allow = |mode| {
        let permissions = fs::Permissions::from_mode(mode);
        fs::set_permissions(dir.path(), permissions).unwrap();
    };
    allow(0o500);
    // A privileged user may write all the same.
    if fs::write(dir.path().join("probe"), "").is_ok() {
        return;
    }
    let runs = [&["add", "fmtlib/fmt@^10"], &["remove", "madler/zlib"]].map(|args| {
        let mut run = cabin();
        run.args(args).arg("--manifest-path").arg(manifest.path());
        (run.assert(), fs::read_to_string(&manifest).unwrap())
    });
    allow(0o700);
    for (run, after) in runs {
        let stderr = stderr_with_wrapping_joined(&run.failure());
        assert!(stderr.contains("cabin.toml"), "{stderr}");
        assert_eq!(after, before);
    }
}

/// `--path` is read from the current directory, and written relative to
/// the manifest `-p` selects.
#[test]
fn add_path_is_relative_to_the_current_directory() {
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/*\"]\n")
        .unwrap();
    for (path, name) in [("packages/app", "app"), ("packages/greet", "greet")] {
        dir.child(path)
            .child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
"#
            ))
            .unwrap();
    }
    dir.child("packages/app/src").create_dir_all().unwrap();
    let manifest = dir.path().join("packages/app/cabin.toml");
    let before = fs::read_to_string(&manifest).unwrap();

    let cases = [
        (".", "packages/greet", "../greet"),
        ("packages/app", "../greet", "../greet"),
        ("packages/app/src", "../../greet/.", "../greet"),
    ];
    // A link in the tree keeps its name wherever it leads.  One above the
    // tree is not part of what the entry says.
    #[cfg(unix)]
    let elsewhere = TempDir::new().expect("tempdir");
    #[cfg(unix)]
    let absolute = elsewhere.path().join("ws/packages/greet");
    #[cfg(unix)]
    let cases = {
        use std::os::unix::fs::symlink;
        symlink(dir.path(), elsewhere.path().join("ws")).unwrap();
        symlink(
            dir.path().join("packages/greet"),
            elsewhere.path().join("greet"),
        )
        .unwrap();
        symlink(elsewhere.path(), dir.path().join("vendor")).unwrap();
        let links = [
            (".", "vendor/greet", "../../vendor/greet"),
            (".", absolute.to_str().unwrap(), "../greet"),
        ];
        [&cases[..], &links].concat()
    };
    for (cwd, path, written) in cases {
        fs::write(&manifest, &before).unwrap();
        cabin()
            .current_dir(dir.path().join(cwd))
            .args(["add", "--path", path, "-p", "app"])
            .assert()
            .success();
        assert_eq!(
            fs::read_to_string(&manifest).unwrap(),
            format!(
                r#"{before}
[dependencies]
greet = {{ path = "{written}" }}
"#
            ),
            "--path {path} from {cwd}"
        );
    }
}

/// A package on another Windows volume is written with its absolute
/// path, so one on the network is refused.
#[cfg(windows)]
#[test]
fn add_path_refuses_a_network_location() {
    let dir = package_dir();
    dir.child("mylib/cabin.toml")
        .write_str(
            r#"[package]
name = "mylib"
version = "0.2.0"
"#,
        )
        .unwrap();
    // The drive's administrative share names the same directory through
    // this computer's own network name.  Only an administrator reads it,
    // as CI does.
    let local = cabin_fs::canonicalize(dir.path().join("mylib")).unwrap();
    let share = local.to_str().unwrap().replacen(':', "$", 1);
    let network = format!(r"\\localhost\{share}");
    if !Path::new(&network).join("cabin.toml").is_file() {
        assert!(
            std::env::var_os("CI").is_none(),
            "{network} is not readable"
        );
        eprintln!("skipping: {network} is not readable");
        return;
    }
    let refused = cabin()
        .current_dir(dir.path())
        .args(["add", "--manifest-path", "cabin.toml", "--path", &network])
        .assert()
        .failure();
    let shown = String::from_utf8_lossy(&refused.get_output().stderr).replace('│', " ");
    let words: Vec<&str> = shown.split_whitespace().collect();
    assert!(words.join(" ").contains("network location"), "{shown}");
    let joined = stderr_with_wrapping_joined(&refused).replace('\\', "/");
    for part in ["//localhost/", "/mylib"] {
        assert!(joined.contains(part), "{part}: {shown}");
    }
    let manifest = fs::read_to_string(dir.path().join("cabin.toml")).unwrap();
    assert_eq!(manifest, PACKAGE_MANIFEST);
}

#[test]
fn add_refuses_the_package_itself() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    // Another way to spell the directory, where links need no privilege.
    #[cfg(unix)]
    std::os::unix::fs::symlink(".", dir.path().join("link")).unwrap();
    let link = if cfg!(unix) { "link" } else { "." };
    for args in [&["--path", "."][..], &["--path", link, "--dev"]] {
        cabin()
            .current_dir(dir.path())
            .arg("add")
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "cannot add `demo` as a dependency to itself",
            ));
    }
    assert_eq!(fs::read_to_string(&manifest).unwrap(), PACKAGE_MANIFEST);
}

#[test]
fn add_path_rejects_an_explicit_name() {
    // Cabin keys path deps by the target's own package name, so passing
    // a name with --path is rejected rather than silently aliased.
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    dir.child("mylib/cabin.toml")
        .write_str(
            r#"[package]
name = "mylib"
version = "0.2.0"
"#,
        )
        .unwrap();

    cabin()
        .args(["add", "renamed", "--path", "mylib", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "do not pass a dependency name with `--path`",
        ));
}

#[test]
fn add_path_to_missing_target_fails() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "--path", "nope", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        // The missing target manifest is surfaced by the manifest loader,
        // naming the path it tried to read.
        .stderr(predicate::str::contains("nope"));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        !body.contains("[dependencies]"),
        "manifest changed:\n{body}"
    );
}

#[test]
fn add_scoped_registry_dependency_writes_a_quoted_key() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@^10", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Adding fmtlib/fmt@^10 to dependencies",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        body.contains("\"fmtlib/fmt\" = \"^10\""),
        "expected a quoted scoped dependency key:\n{body}"
    );
}

/// Registry packages are always `<scope>/<name>`; a bare name is
/// explained, never guessed or searched for.
#[test]
fn add_bare_registry_name_is_rejected_with_the_scoped_explanation() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmt", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "registry packages are named `<scope>/<name>`",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(
        !body.contains("[dependencies]"),
        "manifest changed:\n{body}"
    );
}

/// The requirement is validated the same lenient way the manifest
/// parser reads it, so a spec `cabin add` accepts also resolves.
#[test]
fn add_scoped_registry_dependency_rejects_invalid_requirements() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    cabin()
        .args(["add", "fmtlib/fmt@banana", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "invalid version requirement `banana`",
        ));

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(!body.contains("fmtlib"), "manifest changed:\n{body}");
}

#[test]
fn add_into_workspace_without_package_selection_fails() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/*\"]\n")
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
"#,
        )
        .unwrap();

    cabin()
        .args(["add", "fmtlib/fmt@^10", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .failure()
        .stderr(predicate::str::contains("--package"));
}

/// Without a selection, `cabin add` and `cabin remove` edit the package
/// the current directory is in, which may be the root's own.
#[test]
fn add_and_remove_edit_the_current_workspace_package() {
    let dir = TempDir::new().expect("tempdir");
    let package = |name: &str| {
        format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
"#
        )
    };
    let workspace = "\n[workspace]\nmembers = [\"packages/*\"]\n";
    let root = package("root") + workspace;
    dir.child("cabin.toml").write_str(&root).unwrap();
    dir.child("docs").create_dir_all().unwrap();
    for name in ["app", "util"] {
        dir.child(format!("packages/{name}/cabin.toml"))
            .write_str(&package(name))
            .unwrap();
        dir.child(format!("packages/{name}/src"))
            .create_dir_all()
            .unwrap();
    }
    let read = |path: &str| fs::read_to_string(dir.path().join(path)).unwrap();
    let run = |cwd: &str, args: &[&str]| {
        cabin()
            .current_dir(dir.path().join(cwd))
            .args(args)
            .assert()
    };
    let added = "\n[dependencies]\n\"example/mathlib\" = \"^1\"\n";
    for (cwd, manifest, before) in [
        ("packages/app", "packages/app/cabin.toml", package("app")),
        (
            "packages/app/src",
            "packages/app/cabin.toml",
            package("app"),
        ),
        (".", "cabin.toml", root.clone()),
        ("docs", "cabin.toml", root.clone()),
    ] {
        run(cwd, &["add", "example/mathlib@^1"]).success();
        assert_eq!(read(manifest), format!("{before}{added}"), "add in {cwd}");
        assert_eq!(read("packages/util/cabin.toml"), package("util"));
        run(cwd, &["remove", "example/mathlib"]).success();
        assert_eq!(read(manifest), before, "remove in {cwd}");
    }

    let named = ["add", "example/mathlib@^1", "--manifest-path"];
    run(
        "packages/app",
        &[&named[..], &["../../cabin.toml"]].concat(),
    )
    .success();
    assert_eq!(read("cabin.toml"), format!("{root}{added}"));

    // A manifest that does not load is left alone.
    let invalid = package("app").replace("0.1.0", "nope");
    dir.child("invalid.toml").write_str(&invalid).unwrap();
    run("docs", &[&named[..], &["../invalid.toml"]].concat())
        .failure()
        .stderr(predicate::str::contains("invalid version"));
    assert_eq!(read("invalid.toml"), invalid);

    // `--package` still picks another member, and a root without a
    // package has no current one.
    run("packages/app", &["add", "example/mathlib@^1", "-p", "util"]).success();
    assert_eq!(
        read("packages/util/cabin.toml"),
        format!("{}{added}", package("util"))
    );
    dir.child("cabin.toml").write_str(workspace).unwrap();
    run("docs", &["add", "example/mathlib@^1"])
        .failure()
        .stderr(predicate::str::contains("--package"));
}

#[test]
fn add_targets_selected_workspace_member() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/*\"]\n")
        .unwrap();
    dir.child("packages/app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
"#,
        )
        .unwrap();

    cabin()
        .args([
            "add",
            "fmtlib/fmt@^10",
            "--package",
            "app",
            "--manifest-path",
        ])
        .arg(&root)
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "Adding fmtlib/fmt@^10 to dependencies",
        ));

    let member = fs::read_to_string(dir.path().join("packages/app/cabin.toml")).unwrap();
    assert!(
        member.contains("\"fmtlib/fmt\" = \"^10\""),
        "member not edited:\n{member}"
    );
    let root_body = fs::read_to_string(&root).unwrap();
    assert!(
        !root_body.contains("fmtlib/fmt"),
        "root must be untouched:\n{root_body}"
    );
}

#[test]
fn add_and_remove_preserve_manifest_line_endings() {
    let dir = package_dir();
    let manifest = dir.child("cabin.toml");
    for (input, newline) in [
        (PACKAGE_MANIFEST.to_owned(), "\n"),
        (PACKAGE_MANIFEST.replace('\n', "\r\n"), "\r\n"),
        (PACKAGE_MANIFEST.replacen('\n', "\r\n", 1), "\n"),
    ] {
        manifest.write_str(&input).unwrap();
        cabin()
            .current_dir(dir.path())
            .args(["add", "madler/zlib@^1"])
            .assert()
            .success();
        let added = format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
"madler/zlib" = "^1"
"#
        )
        .replace('\n', newline);
        assert_eq!(fs::read_to_string(manifest.path()).unwrap(), added);

        cabin()
            .current_dir(dir.path())
            .args(["remove", "madler/zlib"])
            .assert()
            .success();
        assert_eq!(
            fs::read_to_string(manifest.path()).unwrap(),
            PACKAGE_MANIFEST.replace('\n', newline)
        );
    }
}

#[test]
fn add_checks_the_size_after_restoring_crlf() {
    let dir = TempDir::new().unwrap();
    let manifest = dir.child("cabin.toml");
    let package = r#"[package]
name = "demo"
version = "0.1.0"
c-standard = "c17"

[target.demo]
type = "executable"
sources = ["main.c"]
"#
    .replace('\n', "\r\n");
    let added = "\r\n[dependencies]\r\n\"madler/zlib\" = \"^1\"\r\n";
    let padding = cabin_manifest::MAX_MANIFEST_BYTES - package.len() - added.len() - "#\r\n".len();
    let input = format!("#{}\r\n{package}", "x".repeat(padding));
    let add = || {
        let mut cmd = cabin();
        cmd.current_dir(dir.path()).args(["add", "madler/zlib@^1"]);
        cmd
    };
    manifest.write_str(&input).unwrap();
    add().assert().success();
    assert_eq!(
        fs::metadata(manifest.path()).unwrap().len(),
        cabin_manifest::MAX_MANIFEST_BYTES as u64
    );

    let over = format!("#{input}");
    for dry_run in [false, true] {
        manifest.write_str(&over).unwrap();
        let mut cmd = add();
        if dry_run {
            cmd.arg("--dry-run");
        }
        cmd.assert()
            .failure()
            .stderr(predicate::str::contains("cabin::manifest::too_large"));
        assert!(fs::read(manifest.path()).unwrap() == over.as_bytes());
    }
}

#[test]
fn add_checks_the_repeated_condition_limit_before_writing() {
    use std::fmt::Write as _;

    let dir = package_dir();
    let manifest = dir.child("cabin.toml");
    // Sixteen copies of the first condition leave less than 1 KiB of
    // the 1 MiB allowance, though the file itself is only about 65 KiB.
    let large = format!(r#"cfg(os = "{}")"#, "a".repeat(65_500));
    let small = format!(r#"cfg(os = "{}")"#, "b".repeat(1024));
    let mut input = format!("{PACKAGE_MANIFEST}\n[target.'{large}'.dependencies]\n");
    for index in 0..16 {
        writeln!(input, r#""example/dep{index}" = "^1""#).unwrap();
    }
    cabin_manifest::parse_manifest_str(&input).unwrap();
    manifest.write_str(&input).unwrap();

    for dry_run in [true, false] {
        let mut cmd = cabin();
        cmd.current_dir(dir.path())
            .args(["add", "example/final@^1", "--platform", &small]);
        if dry_run {
            cmd.arg("--dry-run");
        }
        cmd.assert().failure().stderr(predicate::str::contains(
            "cabin::manifest::conditions_too_large",
        ));
        assert!(fs::read(manifest.path()).unwrap() == input.as_bytes());
    }
}

#[test]
fn add_preserves_existing_comments() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
# keep this note
"cabin-ports/xxhash" = "=0.8.3"
"#
        ))
        .unwrap();

    cabin()
        .args(["add", "cabin-ports/zlib@=1.3.1", "--manifest-path"])
        .arg(&manifest)
        .assert()
        .success();

    let body = fs::read_to_string(&manifest).unwrap();
    assert!(body.contains("# keep this note"), "comment lost:\n{body}");
    assert!(body.contains("xxhash"), "existing dep lost:\n{body}");
    assert!(body.contains("zlib"), "new dep missing:\n{body}");
}

#[test]
fn add_default_features_removes_default_features_false() {
    let dir = TempDir::new().expect("tempdir");
    let manifest = dir.path().join("cabin.toml");
    dir.child("cabin.toml")
        .write_str(&format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
# keep this note
"cabin-ports/zlib" = {{ version = "=1.3.0", features = ["a"], default-features = false }} # trailing
"#
        ))
        .unwrap();

    cabin()
        .args([
            "add",
            "cabin-ports/zlib@=1.3.1",
            "--default-features",
            "--manifest-path",
        ])
        .arg(&manifest)
        .assert()
        .success();

    assert_eq!(
        fs::read_to_string(&manifest).unwrap(),
        format!(
            r#"{PACKAGE_MANIFEST}
[dependencies]
# keep this note
"cabin-ports/zlib" = {{ version = "=1.3.1", features = ["a"] }} # trailing
"#
        )
    );
}

#[test]
fn add_default_features_conflicts_with_no_default_features() {
    let dir = package_dir();
    cabin()
        .args([
            "add",
            "cabin-ports/zlib@=1.3.1",
            "--default-features",
            "--no-default-features",
            "--manifest-path",
        ])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("cannot be used with"));
}

/// Without a requirement, a dependency nothing local declares gets the
/// newest release the index offers, written as a caret requirement.
#[test]
fn add_writes_the_newest_release_of_the_index() {
    let dir = package_dir();
    let manifest = dir.path().join("cabin.toml");
    for (versions, written) in [
        (
            &[
                ("1.2.3", false),
                ("1.10.0", false),
                ("1.11.0", true),
                ("2.0.0-rc.1", false),
            ][..],
            Some("1.10.0"),
        ),
        (&[("0.3.0", false), ("0.3.1", false)], Some("0.3.1")),
        (
            &[("1.0.0-alpha.2", false), ("1.0.0-alpha.10", false)],
            Some("1.0.0-alpha.10"),
        ),
        (&[("1.0.0", true)], None),
    ] {
        let versions: Vec<_> = versions
            .iter()
            .map(|&(version, yanked)| (version, yanked, ""))
            .collect();
        let registry = super::info_cmd::registry(&versions);
        let server = super::sparse_http::TestServer::serve(registry.path().to_path_buf());
        fs::write(&manifest, PACKAGE_MANIFEST).unwrap();
        let add = |spec: &str| {
            cabin()
                .current_dir(dir.path())
                .args(["add", spec, "--index-url", server.url()])
                .assert()
        };
        let lookup = ["/config.json", "/packages/example/mathlib.json"];
        let after = |added: &str| format!("{PACKAGE_MANIFEST}{added}");
        if let Some(version) = written {
            let added = format!("\n[dependencies]\n\"example/mathlib\" = \"{version}\"\n");
            // The second run finds the entry and asks nobody.
            for _ in 0..2 {
                add("example/mathlib")
                    .success()
                    .stderr(predicate::str::contains(format!(
                        "Adding example/mathlib@{version} to dependencies"
                    )));
                assert_eq!(fs::read_to_string(&manifest).unwrap(), after(&added));
            }
            assert_eq!(server.requests(), lookup);
            add("example/mathlib@ ^1 ").success();
            assert!(
                fs::read_to_string(&manifest)
                    .unwrap()
                    .contains("\"example/mathlib\" = \"^1\"")
            );
            assert_eq!(server.requests(), lookup, "a requirement needs no lookup");
        } else {
            add("example/mathlib")
                .failure()
                .stderr(predicate::str::contains("that is not yanked"));
            assert_eq!(server.requests(), lookup);
            add("example/nope")
                .failure()
                .stderr(predicate::str::contains("`example/nope` is not in"));
            assert_eq!(fs::read_to_string(&manifest).unwrap(), PACKAGE_MANIFEST);
        }
    }

    // A patch replaces a release in a build and does not decide which
    // one the manifest asks for, nor which features that one has.
    dir.child("fork/cabin.toml")
        .write_str("[package]\nname = \"example/mathlib\"\nversion = \"0.9.0\"\n")
        .unwrap();
    let before =
        format!("{PACKAGE_MANIFEST}\n[patch]\n\"example/mathlib\" = {{ path = \"fork\" }}\n");
    let registry = super::info_cmd::registry(&[(
        "1.0.0",
        false,
        r#", "features": { "default": [], "features": { "simd": [] } }"#,
    )]);
    let add = |features: &str| {
        fs::write(&manifest, &before).unwrap();
        cabin()
            .current_dir(dir.path())
            .args(["add", "example/mathlib", "--offline", "--index-path"])
            .arg(registry.path())
            .args(["--features", features])
            .assert()
    };
    add("simd,default").success();
    let after = fs::read_to_string(&manifest).unwrap();
    let entry = r#""example/mathlib" = { version = "1.0.0", features = ["simd", "default"] }"#;
    assert!(after.contains(entry), "{after}");
    add("simd,slow").failure().stderr(predicate::str::contains(
        "`example/mathlib` has no feature `slow`; it has `simd`",
    ));
    assert_eq!(fs::read_to_string(&manifest).unwrap(), before);
}

/// What the workspace says about a name comes before any index: this
/// manifest's tables, the shared table, then the members.
#[test]
fn add_reuses_the_source_the_workspace_gives_a_name() {
    let dir = TempDir::new().expect("tempdir");
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["packages/*"]

[workspace.dependencies]
"example/gen" = "^3"
"example/shared" = "^3"
util = "^3"
"#,
        )
        .unwrap();
    dir.child("packages/util/cabin.toml")
        .write_str(
            r#"[package]
name = "util"
version = "0.1.0"

[features]
fast = []
"#,
        )
        .unwrap();
    dir.child("packages/tool/cabin.toml")
        .write_str(
            r#"[package]
name = "tool"
version = "0.1.0"

[features]
fast = []

[dependencies]
"example/near" = { path = "../../near" }

[dev-dependencies]
"example/bench" = { path = "../../bench" }
"#,
        )
        .unwrap();
    for name in ["near", "bench"] {
        dir.child(name)
            .child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "example/{name}"
version = "0.1.0"
"#
            ))
            .unwrap();
    }
    let manifest = dir.child("packages/app/cabin.toml");
    let before = r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"example/fast" = { version = "^1", features = ["avx"] }
"example/gen" = { workspace = true, optional = true, features = ["w"] }

[target.'cfg(family = "unix")'.dependencies]
"example/poll" = "^2"
"#;
    let offline = |args: &[&str]| {
        manifest.write_str(before).unwrap();
        cabin()
            .current_dir(dir.path().join("packages/app"))
            .args(["add", "--offline"])
            .args(args)
            .assert()
    };
    for (args, table, entry) in [
        (
            &["example/fast", "--features", "avx,sse"][..],
            "dependencies",
            r#""example/fast" = { version = "^1", features = ["avx", "sse"] }"#,
        ),
        (
            &["example/gen", "--features", "x"],
            "dependencies",
            r#""example/gen" = { workspace = true, optional = true, features = ["w", "x"] }"#,
        ),
        // Another table lends its source and nothing else.
        (
            &["example/fast", "--dev"],
            "dev-dependencies",
            r#""example/fast" = "^1""#,
        ),
        (
            &["example/poll", "--build"],
            "build-dependencies",
            r#""example/poll" = "^2""#,
        ),
        (
            &["example/shared", "--features", "x"],
            "dependencies",
            r#""example/shared" = { workspace = true, features = ["x"] }"#,
        ),
        (&["util"], "dependencies", "util = { workspace = true }"),
        // The shared entry may disable them.
        (
            &["util", "--default-features"],
            "dependencies",
            "util = { workspace = true, default-features = true }",
        ),
        // One workspace table serves every kind.
        (
            &["example/shared", "--dev"],
            "dev-dependencies",
            r#""example/shared" = { workspace = true }"#,
        ),
        (
            &["example/gen", "--build"],
            "build-dependencies",
            r#""example/gen" = { workspace = true }"#,
        ),
        (
            &["tool", "--features", "fast"],
            "dependencies",
            r#"tool = { path = "../tool", features = ["fast"] }"#,
        ),
        // No member, but local to one.
        (
            &["example/near"],
            "dependencies",
            r#""example/near" = { path = "../../near" }"#,
        ),
        (
            &["example/bench", "--dev"],
            "dev-dependencies",
            r#""example/bench" = { path = "../../bench" }"#,
        ),
    ] {
        offline(args).success();
        let after = fs::read_to_string(manifest.path()).unwrap();
        // What was written loads.
        cabin()
            .current_dir(dir.path())
            .arg("metadata")
            .assert()
            .success();
        let (_, table) = after.split_once(&format!("\n[{table}]\n")).unwrap();
        let table = table.split("\n\n").next().unwrap();
        assert!(
            table.lines().any(|line| line == entry),
            "{args:?}:\n{after}"
        );
    }
    for (args, error) in [
        (
            &["tool", "--features", "fast,slow"][..],
            "`tool` has no feature `slow`; it has `fast`",
        ),
        (&["app"], "cannot add `app` as a dependency to itself"),
        (&["nope"], "`<scope>/<name>`"),
        // Only an index can answer, and none may be asked.
        (&["example/other"], "may not use the network"),
    ] {
        offline(args)
            .failure()
            .stderr(predicate::str::contains(error));
        assert_eq!(fs::read_to_string(manifest.path()).unwrap(), before);
    }

    // The workspace is the one the edited manifest belongs to.
    let own = manifest.path().to_str().unwrap();
    for (name, entry) in [
        ("tool", r#"tool = { path = "#),
        ("example/near", r#""example/near" = { path = "#),
        ("example/bench", r#""example/bench" = { path = "#),
    ] {
        offline(&[name, "--manifest-path", own]).success();
        let after = fs::read_to_string(manifest.path()).unwrap();
        assert!(after.contains(entry), "{name}:\n{after}");
    }

    // Cabin cannot know what a dev-dependency that does not load depends on
    // by path, so it asks no index for a name that may be local to it.
    fs::remove_file(dir.path().join("bench/cabin.toml")).unwrap();
    offline(&["example/other"])
        .failure()
        .stderr(predicate::str::contains("bench").and(predicate::str::contains("@<REQ>")));
    offline(&["example/other@^1"]).success();
}

/// A member may be a link; the entry leads from where its package
/// really is.
#[cfg(unix)]
#[test]
fn add_finds_the_workspace_of_a_linked_member() {
    let dir = TempDir::new().expect("tempdir");
    let workspace = dir.child("ws");
    workspace
        .child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"packages/*\"]\n")
        .unwrap();
    workspace
        .child("packages/util/cabin.toml")
        .write_str("[package]\nname = \"example/util\"\nversion = \"0.1.0\"\n")
        .unwrap();
    let app = workspace.child("elsewhere/nested/app");
    app.child("cabin.toml")
        .write_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\n")
        .unwrap();
    std::os::unix::fs::symlink(app.path(), workspace.child("packages/app").path()).unwrap();

    cabin()
        .current_dir(workspace.path())
        .args(["add", "example/util", "--offline", "--package", "app"])
        .assert()
        .success();
    let after = fs::read_to_string(app.path().join("cabin.toml")).unwrap();
    let entry = r#""example/util" = { path = "../../../packages/util" }"#;
    assert!(after.contains(entry), "{after}");
}
