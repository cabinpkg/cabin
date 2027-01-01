use super::*;
use std::collections::BTreeSet;

fn write_simple_package(root: &Path) {
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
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
    assert_fs::fixture::ChildPath::new(root.join("include/example.h"))
        .write_str("#pragma once\nvoid say_hello();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(root.join("src/fmt.cc"))
        .write_str("#include \"example.h\"\nvoid say_hello() {}\n")
        .unwrap();
}

/// Same sources as [`write_simple_package`], but with a scoped package
/// name so `cabin publish` accepts it: the registry rejects bare names.
/// The staged artifacts flatten the scope into `acme-fmt-10.2.1.*`.
fn write_scoped_package(root: &Path) {
    write_simple_package(root);
    assert_fs::fixture::ChildPath::new(root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/fmt"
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
}

pub(crate) fn read_archive_entries(archive: &Path) -> BTreeSet<String> {
    let f = fs::File::open(archive).unwrap();
    let mut zip = zip::ZipArchive::new(f).unwrap();
    let mut out = BTreeSet::new();
    for i in 0..zip.len() {
        out.insert(zip.by_index(i).unwrap().name().unwrap().into_owned());
    }
    out
}

#[test]
fn default_archive_refuses_ignored_untracked_files_before_writing() {
    let dir = TempDir::new().unwrap();
    let package = dir.path().join("fmt");
    write_scoped_package(&package);
    git_fixture(dir.path(), &["init", "--template="]);
    dir.child(".gitignore").write_str(".env\n").unwrap();
    dir.child("fmt/.env").write_str("example\n").unwrap();
    dir.child("fmt/keys/.gitignore")
        .write_str("*.key\n!public.key\n")
        .unwrap();
    for key in ["a", "b", "c", "d", "e", "f", "public"] {
        dir.child(format!("fmt/keys/{key}.key"))
            .write_str("example\n")
            .unwrap();
    }

    let refuse = |cwd: &Path, args: &[&str]| {
        let failed = cabin()
            .current_dir(cwd)
            .args(args)
            .args(["--format", "json"])
            .assert()
            .failure()
            .stdout("");
        let stderr = stderr_with_wrapping_joined(&failed);
        assert!(
            stderr.contains(".env,keys/a.key,keys/b.key,keys/c.key,keys/d.key,and2more"),
            "{stderr}"
        );
        assert!(
            stderr.contains("[package]") && stderr.contains("include"),
            "{stderr}"
        );
    };
    let publish = ["publish", "--dry-run", "--no-verify"];
    refuse(&package, &["package"]);
    refuse(&package, &publish);
    refuse(&package, &["publish", "--dry-run"]);
    let dist = package.join("dist");
    assert!(!dist.exists());

    // A link to the manifest packages the directory that it leads to.
    #[cfg(unix)]
    {
        let link = TempDir::new().unwrap();
        std::os::unix::fs::symlink(package.join("cabin.toml"), link.path().join("cabin.toml"))
            .unwrap();
        refuse(link.path(), &["package"]);
        assert!(!link.path().join("dist").exists());
    }

    let metadata = dir.child("fmt/dist/acme-fmt-10.2.1.json");
    metadata.write_str("previous").unwrap();
    refuse(&package, &["package"]);
    metadata.assert("previous");
    let zip = dir.child("fmt/dist/acme-fmt-10.2.1.zip");
    assert!(!zip.path().exists());
    zip.write_str("previous zip").unwrap();
    refuse(&package, &publish);
    metadata.assert("previous");
    zip.assert("previous zip");

    let path = package.join("cabin.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    let (before, after) = manifest.split_once("[target.fmt]").unwrap();
    let select = |entries: &str| {
        fs::write(
            &path,
            format!("{before}include = {entries}\n[target.fmt]{after}"),
        )
        .unwrap();
    };
    select("[]");
    refuse(&package, &["package"]);

    // A listed directory deliberately includes ignored descendants.
    select(r#"["include", "src", "keys"]"#);
    fs::remove_file(metadata.path()).unwrap();
    fs::remove_file(zip.path()).unwrap();
    for args in [&["package"][..], &publish] {
        cabin().current_dir(&package).args(args).assert().success();
    }
    let archived = read_archive_entries(&dist.join("acme-fmt-10.2.1.zip"));
    assert!(archived.contains("keys/a.key") && archived.contains("keys/public.key"));
    assert!(!archived.contains(".env"));

    // Few enough to be named each: not the one that a rule takes back.
    fs::write(&path, &manifest).unwrap();
    for key in ["a", "b", "c", "d", "e"] {
        fs::remove_file(package.join(format!("keys/{key}.key"))).unwrap();
    }
    let failed = cabin().current_dir(&package).arg("package").assert();
    let stderr = stderr_with_wrapping_joined(&failed.failure());
    for (name, shown) in [
        (".env", true),
        ("keys/f.key", true),
        ("keys/public.key", false),
    ] {
        let named = predicate::str::contains(name).eval(&stderr);
        assert_eq!(named, shown, "{name}: {stderr}");
    }
}

#[test]
fn default_archive_distinguishes_git_tracking_from_pattern_matches() {
    let dir = TempDir::new().unwrap();
    let package = dir.path().join("nested/fmt");
    write_scoped_package(&package);
    dir.child("nested/fmt/.gitignore")
        .write_str("*.gen\nbuild/\n")
        .unwrap();
    dir.child("nested/fmt/include/tracked.gen").touch().unwrap();
    dir.child("nested/fmt/build/ignored.gen").touch().unwrap();
    // Excluded by its name. As a pattern, the one beside it matches it too.
    dir.child("nested/fmt/build/notes.h").touch().unwrap();
    dir.child("nested/fmt/[b]uild/notes.h").touch().unwrap();
    // A user-wide exclusion of an untracked source must not block the
    // archive, and neither must the rules of another tool.
    dir.child("user/git/ignore").write_str("*.cc\n").unwrap();
    dir.child("nested/fmt/.ignore").write_str("*.cc\n").unwrap();
    // Git takes a relative path from the root of the checkout.
    dir.child("configured.gitconfig")
        .write_str("[core]\n\texcludesFile = user/git/ignore\n")
        .unwrap();
    let run = |dest: &str| {
        cabin()
            .current_dir(&package)
            .args(["package", "--output-dir"])
            .arg(dir.path().join(dest))
            .env("XDG_CONFIG_HOME", dir.path().join("user"))
            .env(
                "GIT_CONFIG_GLOBAL",
                dir.path().join(format!("{dest}.gitconfig")),
            )
            .env("GIT_ICASE_PATHSPECS", "1")
            .assert()
    };
    let archive = |dest: &str| dir.path().join(dest).join("acme-fmt-10.2.1.zip");
    // TMPDIR itself can be inside a checkout.
    let outside = dir
        .path()
        .canonicalize()
        .unwrap()
        .ancestors()
        .all(|path| !path.join(".git").exists())
        .then(|| {
            run("outside").success();
            fs::read(archive("outside")).unwrap()
        });

    git_fixture(dir.path(), &["init", "--template="]);
    git_fixture(&package, &["add", "-f", "include/tracked.gen"]);
    run("tracked").success();
    let files = read_archive_entries(&archive("tracked"));
    run("configured").success();
    assert_eq!(files, read_archive_entries(&archive("configured")));
    assert!(files.contains("src/fmt.cc"));
    assert!(files.contains(".ignore"));
    assert!(files.contains("[b]uild/notes.h"));
    assert!(files.contains("include/tracked.gen"));
    assert!(!files.contains("build/ignored.gen"));
    if let Some(outside) = outside {
        assert_eq!(outside, fs::read(archive("tracked")).unwrap());
    }

    dir.child(".git/info/exclude")
        .write_str("local/\n")
        .unwrap();
    let local = dir.child("nested/fmt/include/local/data[1].txt");
    local.touch().unwrap();
    let stderr = stderr_with_wrapping_joined(&run("refused").failure());
    assert!(
        stderr.contains("include/local/data[1].txt") && !stderr.contains("tracked.gen"),
        "{stderr}"
    );
    assert!(!dir.path().join("refused").exists());

    // Ignoring the package itself must not hide an independent exclusion
    // or make every untracked source an error.
    dir.child(".gitignore")
        .write_str("/nested/\n/nested/fmt/\n")
        .unwrap();
    let parent = stderr_with_wrapping_joined(&run("parent").failure());
    assert_eq!(parent, stderr);
    fs::remove_file(local.path()).unwrap();
    run("parent-only").success();
    assert_eq!(
        fs::read(archive("tracked")).unwrap(),
        fs::read(archive("parent-only")).unwrap()
    );
}

#[cfg(unix)]
#[test]
fn default_archive_gives_git_no_credential_and_no_lazy_fetch() {
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    git_fixture(dir.path(), &["init", "--template="]);
    let tools = TempDir::new().unwrap();
    let checked = tools.child("checked");
    write_executable(
        &tools.path().join("git"),
        r#"#!/bin/sh
test -z "${CABIN_REGISTRY_TOKEN+x}${ACTIONS_ID_TOKEN_REQUEST_TOKEN+x}" || exit 4
# Git may fetch an ignore file whose blob is missing from a partial clone.
# The option before the subcommand does what the variable does.
for word do
    case "$word" in
    --no-lazy-fetch) GIT_NO_LAZY_FETCH=1 ;;
    ls-files) echo "value=$GIT_NO_LAZY_FETCH" >> "$CHECKED" && break ;;
    esac
done
"#,
    );
    cabin()
        .current_dir(&dir)
        .arg("package")
        .env("PATH", tools.path())
        .env("CHECKED", checked.path())
        .env("GIT_NO_LAZY_FETCH", "0")
        .env(cabin_env::CABIN_REGISTRY_TOKEN, "synthetic")
        .env(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN, "synthetic")
        .assert()
        .success();
    // Git reads the variable as it reads a boolean setting.
    for value in fs::read_to_string(checked.path()).unwrap().lines() {
        Command::new("git")
            .args(["-c", &format!("fixture.{value}")])
            .args(["config", "--bool", "fixture.value"])
            .env_remove("GIT_CONFIG")
            .env_remove(cabin_env::CABIN_REGISTRY_TOKEN)
            .env_remove(cabin_env::ACTIONS_ID_TOKEN_REQUEST_TOKEN)
            .assert()
            .success()
            .stdout("true\n");
    }
}

/// A Git hook can leave these variables pointing at its own repository,
/// whose index tracks a file of the same name here. The ignored file comes
/// after more files than one query takes.
#[test]
fn default_archive_checks_every_file_in_its_own_checkout() {
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    for n in 0..70 {
        dir.child(format!("include/h{n}.h")).touch().unwrap();
    }
    dir.child("src/z.generated").touch().unwrap();
    git_fixture(dir.path(), &["init", "--template="]);
    dir.child(".git/info/exclude")
        .write_str("*.generated\n")
        .unwrap();
    let other = TempDir::new().unwrap();
    other.child("src/z.generated").touch().unwrap();
    git_fixture(other.path(), &["init", "--template="]);
    git_fixture(other.path(), &["add", "-f", "src/z.generated"]);
    let monitored = other.child("monitored");
    let refuse = |variable: &str, path: &str| {
        let refused = cabin()
            .current_dir(&dir)
            .arg("package")
            .env(variable, other.path().join(path))
            .env("MONITORED", monitored.path())
            .assert()
            .failure();
        let stderr = stderr_with_wrapping_joined(&refused);
        assert!(stderr.contains("(src/z.generated)"), "{variable}: {stderr}");
    };

    // No file is staged yet, so this checkout has no index.
    refuse("GIT_DIR", ".git");
    refuse("GIT_INDEX_FILE", ".git/index");

    // Git can run this for a command that reads the index.
    git_fixture(dir.path(), &["add", "-f", "cabin.toml"]);
    let monitor = r#": > "$MONITORED"; false"#;
    git_fixture(dir.path(), &["config", "core.fsmonitor", monitor]);
    for (variable, path) in [
        ("GIT_DIR", ".git"),
        ("GIT_INDEX_FILE", ".git/index"),
        ("GIT_COMMON_DIR", ".git"),
        // There is no `src/z.generated` below it.
        ("GIT_WORK_TREE", "src"),
    ] {
        refuse(variable, path);
        monitored.assert(predicate::path::missing());
    }
}

/// `git` is not even needed.
#[test]
fn an_empty_git_directory_is_not_a_checkout() {
    let dir = TempDir::new().unwrap();
    let package = dir.path().join("fmt");
    write_scoped_package(&package);
    fs::create_dir(dir.path().join(".git")).unwrap();
    // TMPDIR itself can be inside a checkout.
    let above = dir.path().canonicalize().unwrap();
    if above
        .ancestors()
        .skip(1)
        .any(|path| path.join(".git").exists())
    {
        return;
    }
    let mut run = cabin();
    run.current_dir(&package).arg("package");
    run.env("PATH", dir.path()).assert().success();
}

#[cfg(unix)]
#[test]
fn default_archive_checks_a_checkout_with_an_unborn_symlink_head() {
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    git_fixture(dir.path(), &["init", "--template="]);
    git_fixture(
        dir.path(),
        &[
            "-c",
            "core.preferSymlinkRefs=true",
            "symbolic-ref",
            "HEAD",
            "refs/heads/pending",
        ],
    );
    let head = dir.path().join(".git/HEAD");
    assert!(head.is_symlink());
    assert!(!head.try_exists().unwrap());
    dir.child(".gitignore").write_str("private/\n").unwrap();
    dir.child("private/local.input").touch().unwrap();

    let refused = cabin().current_dir(&dir).arg("package").assert().failure();
    let stderr = stderr_with_wrapping_joined(&refused);
    assert!(stderr.contains("private/local.input"), "{stderr}");
    assert!(!dir.path().join("dist").exists());
}

#[cfg(unix)]
#[test]
fn default_archive_stops_when_git_warns_about_unreadable_rules() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let package = dir.path().join("fmt");
    write_scoped_package(&package);
    git_fixture(dir.path(), &["init", "--template="]);
    let rules = dir.child(".gitignore");
    rules.write_str("local.input\n").unwrap();
    dir.child("fmt/local.input").touch().unwrap();
    let run = || cabin().current_dir(&package).arg("package").assert();

    // Git can warn and exit successfully with an incomplete list.
    fs::set_permissions(rules.path(), fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = fs::File::open(rules.path()).is_err();
    let result = run();
    fs::set_permissions(rules.path(), fs::Permissions::from_mode(0o600)).unwrap();
    let stderr = stderr_with_wrapping_joined(&result.failure().stdout(""));
    if unreadable {
        assert!(stderr.contains("gitls-files"), "{stderr}");
    }
    assert!(stderr.contains("[package]"), "{stderr}");
    assert!(!package.join("dist").exists());

    let restored = stderr_with_wrapping_joined(&run().failure());
    assert!(restored.contains("local.input"), "{restored}");
}

#[cfg(unix)]
#[test]
fn default_archive_stops_at_the_first_checkout_or_probe_error() {
    let dir = TempDir::new().unwrap();
    let package = dir.path().join("fmt");
    write_scoped_package(&package);
    git_fixture(&package, &["init", "--template="]);
    // Looking through the outer marker fails with a symlink loop.
    std::os::unix::fs::symlink(".git", dir.path().join(".git")).unwrap();
    let run = || cabin().current_dir(&package).arg("package").assert();
    run().success();
    fs::rename(package.join(".git"), dir.path().join("saved")).unwrap();
    let error = stderr_with_wrapping_joined(&run().failure());
    assert!(error.contains("gitls-files"), "{error}");
}

#[test]
fn default_archive_consults_the_nested_checkout_and_stops_on_git_errors() {
    let dir = TempDir::new().unwrap();
    let package = dir.path().join("fmt");
    write_scoped_package(&package);
    git_fixture(
        dir.path(),
        &[
            "init",
            "--template=",
            "--separate-git-dir=state",
            "fmt/nested",
        ],
    );
    git_fixture(
        &package.join("nested"),
        &["config", "core.ignoreCase", "true"],
    );
    dir.child("state/info/exclude")
        .write_str("*.INC\n")
        .unwrap();
    dir.child("fmt/nested/generated.inc").touch().unwrap();
    let run = || cabin().current_dir(&package).arg("package").assert();
    let refused = stderr_with_wrapping_joined(&run().failure());
    assert!(refused.contains("nested/generated.inc"), "{refused}");
    assert!(!package.join("dist").exists());

    git_fixture(dir.path(), &["init", "--template="]);
    dir.child(".git/info/exclude")
        .write_str("outer.input\n")
        .unwrap();
    let outer = dir.child("fmt/outer.input");
    outer.touch().unwrap();
    let both = stderr_with_wrapping_joined(&run().failure());
    assert!(both.contains("nested/generated.inc,outer.input"), "{both}");
    fs::remove_file(outer.path()).unwrap();
    git_fixture(&package.join("nested"), &["add", "-f", "generated.inc"]);
    run().success();
    let zip = package.join("dist/acme-fmt-10.2.1.zip");
    assert!(read_archive_entries(&zip).contains("nested/generated.inc"));
    fs::remove_file(&zip).unwrap();

    fs::write(dir.path().join("state/index"), "invalid index").unwrap();
    let error = stderr_with_wrapping_joined(&run().failure());
    assert!(
        error.contains("gitls-files") && error.contains("[package]"),
        "{error}"
    );
    assert!(!zip.exists());
}

#[test]
fn package_display_matches_metadata_and_references_only_shipped_files() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "demo/text"
version = "2.0.0"
license = "MIT AND LicenseRef-Extra"
description = "Decode UTF-8 text — café examples included."
repository = "https://EXAMPLE.org/code/text"
homepage = "https://example.org"
documentation = "https://example.org/docs/text/"
readme = "README.md"
license-file = "LICENSES/extra.txt"
keywords = ["utf-8", "C++", "text"]
include = ["include", "LICENSES", "NOTICE", "README.md"]
interface-cxx-standard = "c++17"

[target.text]
type = "header-only"
include-dirs = ["include"]
"#,
        )
        .unwrap();
    dir.child("include/text.hpp")
        .write_str("#pragma once\n")
        .unwrap();
    dir.child("README.md").write_str("# Text\n").unwrap();
    dir.child("LICENSES/extra.txt")
        .write_str("Extra terms\n")
        .unwrap();
    dir.child("NOTICE")
        .write_str("Additional credits\n")
        .unwrap();
    dir.child("other.txt").write_str("Unselected\n").unwrap();

    let local = run_json(cabin().current_dir(dir.path()).arg("metadata"));
    cabin()
        .current_dir(dir.path())
        .arg("package")
        .assert()
        .success();
    let staged: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("dist/demo-text-2.0.0.json")).unwrap())
            .unwrap();
    let expected = serde_json::json!({
        "description": "Decode UTF-8 text — café examples included.",
        "repository": "https://example.org/code/text",
        "homepage": "https://example.org/",
        "documentation": "https://example.org/docs/text/",
        "readme": "README.md",
        "license-file": "LICENSES/extra.txt",
        "keywords": ["utf-8", "C++", "text"]
    });
    for (field, value) in expected.as_object().unwrap() {
        assert_eq!(&local["packages"][0][field], value, "{field}");
        assert_eq!(&staged[field], value, "{field}");
    }
    let file = fs::File::open(dir.path().join("dist/demo-text-2.0.0.zip")).unwrap();
    let mut zip = zip::ZipArchive::new(file).unwrap();
    for path in ["README.md", "LICENSES/extra.txt", "NOTICE"] {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name(path).unwrap(), &mut bytes).unwrap();
        assert_eq!(bytes, fs::read(dir.path().join(path)).unwrap());
    }
    assert!(zip.by_name("other.txt").is_err());
}

#[test]
fn package_creates_archive_and_metadata() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let archive = dist.join("fmt-10.2.1.zip");
    let metadata = dist.join("fmt-10.2.1.json");
    assert!(archive.is_file(), "archive missing: {archive:?}");
    assert!(metadata.is_file(), "metadata missing: {metadata:?}");

    let body = fs::read_to_string(&metadata).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["name"], "fmt");
    assert_eq!(value["version"], "10.2.1");
    assert_eq!(value["yanked"], false);
    for field in [
        "description",
        "repository",
        "homepage",
        "documentation",
        "readme",
        "license-file",
        "keywords",
    ] {
        assert!(value.get(field).is_none(), "{field}");
    }
    let checksum = value["checksum"].as_str().unwrap();
    let digest = cabin_core::hash::hash_reader(fs::File::open(&archive).unwrap()).unwrap();
    assert_eq!(checksum, format!("sha256:{digest}"));
    assert_eq!(value["source"]["type"], "archive");
    assert_eq!(value["source"]["format"], "zip");
    // The canonical source path embeds the packaging revision (the
    // checksum's 16-hex prefix), derived from the archive bytes.
    let revision = &checksum["sha256:".len()..][..16];
    assert!(
        value["source"]["path"]
            .as_str()
            .unwrap()
            .ends_with(&format!("fmt-10.2.1-{revision}.zip"))
    );
}

#[test]
fn package_metadata_preserves_manifest_compiler_wrapper_setting() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let mut manifest = fs::read_to_string(&manifest_path).unwrap();
    manifest.push_str(
        r#"
[build]
compiler-wrapper = "ccache"
"#,
    );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let body = fs::read_to_string(dist.join("fmt-10.2.1.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value["compiler_wrapper"],
        serde_json::json!({"kind": "use", "wrapper": "ccache"})
    );
}

#[test]
fn package_json_format_emits_machine_readable_summary() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    let value = run_json(
        cabin()
            .args(["package", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--output-dir")
            .arg(&dist)
            .args(["--format", "json"]),
    );
    assert_eq!(value["name"], "fmt");
    assert_eq!(value["version"], "10.2.1");
    assert!(
        value["archive_path"]
            .as_str()
            .unwrap()
            .ends_with("fmt-10.2.1.zip")
    );
    assert!(
        value["metadata_path"]
            .as_str()
            .unwrap()
            .ends_with("fmt-10.2.1.json")
    );
    assert!(value["checksum"].as_str().unwrap().starts_with("sha256:"));
}

#[test]
fn package_excludes_generated_and_vcs_files() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    dir.child(".git/config").write_str("leak-this").unwrap();
    dir.child("build/build.ninja")
        .write_str("leak-this")
        .unwrap();
    dir.child("dist/old.zip").write_str("leak-this").unwrap();
    dir.child(".cabin/cache/x").write_str("leak-this").unwrap();
    dir.child("node_modules/foo/x")
        .write_str("leak-this")
        .unwrap();
    dir.child("compile_commands.json")
        .write_str("leak-this")
        .unwrap();
    dir.child("cabin.lock").write_str("leak-this").unwrap();
    dir.child("build.ninja").write_str("leak-this").unwrap();

    let dist = dir.path().join("artifact-out");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let entries = read_archive_entries(&dist.join("fmt-10.2.1.zip"));
    assert_eq!(
        entries.iter().map(String::as_str).collect::<Vec<_>>(),
        ["cabin.toml", "include/example.h", "src/fmt.cc"]
    );
}

#[test]
fn package_excludes_in_tree_custom_output_dir() {
    // An --output-dir inside the package tree and not in
    // `EXCLUDED_DIR_NAMES` must be skipped during staging.
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let out = dir.path().join("myoutput");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&out)
        .assert()
        .success();
    // Staging `myoutput/` would embed the first run's archive, so
    // the idempotent rewrite would refuse the differing bytes.
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&out)
        .assert()
        .success();
    let entries = read_archive_entries(&out.join("fmt-10.2.1.zip"));
    assert!(entries.contains("cabin.toml"));
    assert!(entries.contains("src/fmt.cc"));
    assert!(
        !entries.iter().any(|e| e.starts_with("myoutput/")),
        "custom output dir leaked into archive: {entries:?}"
    );
}

#[test]
fn package_rejects_output_dir_equal_to_package_root() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let assertion = cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(dir.path())
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("equals the package source root"),
        "expected output_dir == package_root rejection, got: {stderr}"
    );
}

/// The archive goes where the OS takes `--output-dir`: `..` after a
/// symlink is the parent of the symlink's target.
#[cfg(unix)]
#[test]
fn output_dir_parents_resolve_through_symlinks() {
    for command in [&["package"][..], &["publish", "--dry-run", "--no-verify"]] {
        let dir = TempDir::new().unwrap();
        let package = dir.child("pkg");
        package
            .child("cabin.toml")
            .write_str(
                r#"[package]
name = "acme/tiny"
version = "1.0.0"
license = "MIT"
c-standard = "c11"
cxx-standard = "c++17"

[target.tiny]
type = "library"
sources = ["src/one.c", "src/two.cc"]
"#,
            )
            .unwrap();
        package.child("src/one.c").touch().unwrap();
        package.child("src/two.cc").touch().unwrap();
        package.child("custom/kept").touch().unwrap();
        dir.child("other/sub").create_dir_all().unwrap();
        let link = |target: &str, name: &str| {
            std::os::unix::fs::symlink(target, dir.path().join(name)).unwrap();
        };
        link("pkg/src", "inside");
        link("other/sub", "outside");
        link("new/../pkg", "dangling");
        let run = |output: &str| {
            cabin()
                .current_dir(package.path())
                .args(command)
                .args(["--output-dir", output])
                .assert()
        };

        for (output, refusal) in [
            ("../inside/..", "equalsthepackagesourceroot"),
            ("../inside/../new/..", "equalsthepackagesourceroot"),
            ("cabin.toml/..", "failedtoaccess"),
            ("cabin.toml/out", "failedtoaccess"),
            // Creating `new` would complete the link.
            ("../new/../dangling", "failedtoaccess"),
            ("../new/../dangling/custom", "failedtoaccess"),
        ] {
            let stderr = stderr_with_wrapping_joined(&run(output).failure());
            assert!(stderr.contains(refusal), "{output}: {stderr}");
        }
        dir.child("new").assert(predicate::path::missing());
        package.child("new").assert(predicate::path::missing());
        package
            .child("acme-tiny-1.0.0.zip")
            .assert(predicate::path::missing());

        // With `..` dropping the link's name, the first would be `custom`
        // beside the package and the second `pkg/custom`.
        for (output, written, in_package) in [
            ("../inside/../custom", "pkg/custom", true),
            ("../outside/../pkg/custom", "other/pkg/custom", false),
        ] {
            run(output).success();
            let archive = dir.path().join(written).join("acme-tiny-1.0.0.zip");
            let entries = read_archive_entries(&archive);
            assert!(entries.contains("src/one.c") && entries.contains("src/two.cc"));
            assert_eq!(entries.contains("custom/kept"), !in_package, "{entries:?}");
            fs::remove_dir_all(archive.parent().unwrap()).unwrap();
            package.child("custom/kept").touch().unwrap();
        }
    }
}

#[test]
fn package_is_byte_deterministic_across_runs() {
    // Identical packages in separate roots.  Each output dir lies
    // outside both roots, so neither archive can pick up a `dist-*/`.
    let dir = TempDir::new().unwrap();
    let pkg_a = dir.path().join("pkg-a");
    let pkg_b = dir.path().join("pkg-b");
    write_simple_package(&pkg_a);
    write_simple_package(&pkg_b);

    let dist_a = dir.path().join("dist-a");
    let dist_b = dir.path().join("dist-b");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(pkg_a.join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist_a)
        .assert()
        .success();
    cabin()
        .args(["package", "--manifest-path"])
        .arg(pkg_b.join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist_b)
        .assert()
        .success();

    let bytes_a = fs::read(dist_a.join("fmt-10.2.1.zip")).unwrap();
    let bytes_b = fs::read(dist_b.join("fmt-10.2.1.zip")).unwrap();
    assert_eq!(bytes_a, bytes_b, "archives must be byte-identical");
}

#[test]
fn publish_dry_run_creates_archive_and_reports_no_registry_modified() {
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    let dist = dir.path().join("dist");
    let output = cabin()
        .args(["publish", "--no-verify", "--dry-run", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success()
        .get_output()
        .clone();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Publish dry-run"));
    assert!(stdout.contains("No registry was modified"));
    assert!(dist.join("acme-fmt-10.2.1.zip").is_file());
    assert!(dist.join("acme-fmt-10.2.1.json").is_file());
}

#[test]
fn publish_dry_run_json_format_is_valid_json() {
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    let dist = std::path::absolute(dir.path()).unwrap().join("dist");
    let value = run_json(
        cabin()
            .args(["publish", "--no-verify", "--dry-run", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--output-dir")
            .arg(&dist)
            .args(["--format", "json"]),
    );
    let archive_path = dist.join("acme-fmt-10.2.1.zip");
    let archive = fs::read(&archive_path).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "dry_run": true,
            "name": "acme/fmt",
            "version": "10.2.1",
            "archive_path": archive_path,
            "metadata_path": dist.join("acme-fmt-10.2.1.json"),
            "checksum": cabin_core::Checksum::of_bytes(&archive),
            "registry_modified": false,
            "warnings": [],
            "standards_check_skipped": true,
        })
    );
}

#[test]
fn publish_without_dry_run_fails_clearly() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "requires either `--registry-dir <DIR>` to publish to a local file registry, or `--dry-run`",
        ));
}

#[test]
fn package_with_path_dependency_fails_clearly() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
local = { path = "../local" }
"#,
        )
        .unwrap();
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("path dependencies"));
}

#[test]
fn package_workspace_root_without_project_fails_clearly() {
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
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure()
        .stderr(predicate::str::contains("--package <name>"));
}

#[test]
fn package_overwrite_with_identical_bytes_succeeds() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    let package = || {
        cabin()
            .args(["package", "--manifest-path"])
            .arg(dir.path().join("cabin.toml"))
            .arg("--output-dir")
            .arg(&dist)
            .assert()
            .success()
            .stderr("")
            .get_output()
            .stdout
            .clone()
    };
    let first = package();
    // Second run with the same input must succeed silently: no
    // diagnostic, and the same report as the first run.
    assert_eq!(
        String::from_utf8(package()).unwrap(),
        String::from_utf8(first).unwrap()
    );
}

#[test]
fn package_overwrite_with_different_bytes_fails() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let dist = dir.path().join("dist");
    let package = || {
        let mut package = cabin();
        package.args(["package", "--manifest-path"]);
        package.arg(dir.path().join("cabin.toml"));
        package.arg("--output-dir").arg(&dist).assert()
    };
    let files = ["fmt-10.2.1.zip", "fmt-10.2.1.json"].map(|name| dist.join(name));
    let read = || files.each_ref().map(|file| fs::read(file).unwrap());
    package().success();
    let packaged = read();
    let same_size = |file: usize| {
        let mut bytes = packaged[file].clone();
        // The JSON still says the same.
        *bytes.last_mut().unwrap() = b' ';
        bytes
    };
    // Of the two, the one that is the same does not save the other.
    for (changed, bytes) in [
        (0, b"not the same bytes".to_vec()),
        (0, same_size(0)),
        (1, same_size(1)),
    ] {
        fs::write(&files[changed], bytes).unwrap();
        let before = read();
        let refused = package().failure();
        let stderr = stderr_with_wrapping_joined(&refused);
        let name = files[changed].file_name().unwrap().to_str().unwrap();
        assert!(predicate::str::contains(name).eval(&stderr), "{stderr}");
        let words = String::from_utf8_lossy(&refused.get_output().stderr).replace('│', " ");
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        let reason = predicate::str::contains("already exists with different bytes");
        assert!(reason.eval(&words), "{words}");
        assert_eq!(read(), before);
        fs::write(&files[changed], &packaged[changed]).unwrap();
    }
}

/// `cabin package` writes the `[package.upstream]` provenance into the
/// canonical metadata document.  The archive lacks the file that `copy`
/// makes, and packaging never fetches the upstream URL, whose host here
/// does not exist.
#[test]
fn package_metadata_preserves_upstream_provenance() {
    let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap()
        + &format!(
            r#"
[package.upstream]
url = "https://upstream.invalid/fmt-10.2.1.tar.gz"
checksum = "sha256:{sha}"
format = "tar.gz"
strip-prefix = "fmt-10.2.1"

[[package.upstream.copy]]
from = "support/config.h.in"
to = "config.h"
"#
        );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success();

    let body = fs::read_to_string(dist.join("fmt-10.2.1.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value["upstream"],
        serde_json::json!({
            "url": "https://upstream.invalid/fmt-10.2.1.tar.gz",
            "checksum": format!("sha256:{sha}"),
            "format": "tar.gz",
            "strip-prefix": "fmt-10.2.1",
            "copy": [{"from": "support/config.h.in", "to": "config.h"}],
        })
    );

    let entries = read_archive_entries(&dist.join("fmt-10.2.1.zip"));
    assert!(entries.contains("cabin.toml"));
    assert!(!entries.iter().any(|e| e.contains("config.h")));
}

/// Packaging keeps declared patch files: the metadata carries the
/// `patches` list and the archive ships the patch file itself.
#[test]
fn package_carries_declared_upstream_patches() {
    let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap()
        + &format!(
            r#"
[package.upstream]
url = "https://upstream.invalid/fmt-10.2.1.tar.gz"
checksum = "sha256:{sha}"
format = "tar.gz"
patches = ["patches/0001-fix-msvc-build.patch"]
"#
        );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    assert_fs::fixture::ChildPath::new(dir.path().join("patches/0001-fix-msvc-build.patch"))
        .write_str(
            r"--- a/src/fmt.cc
+++ b/src/fmt.cc
@@ -1,1 +1,1 @@
-x
+y
",
        )
        .unwrap();
    git_fixture(dir.path(), &["init", "--template="]);
    fs::write(dir.path().join(".gitignore"), "patches\n").unwrap();
    let dist = dir.path().join("dist");
    // A recipe intentionally names its patches even when Git ignores them.
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .success()
        .stderr("");

    let body = fs::read_to_string(dist.join("fmt-10.2.1.json")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        value["upstream"]["patches"],
        serde_json::json!(["patches/0001-fix-msvc-build.patch"])
    );
    let entries = read_archive_entries(&dist.join("fmt-10.2.1.zip"));
    assert!(entries.contains("patches/0001-fix-msvc-build.patch"));
}

/// A declared patch file absent from the package tree fails staging
/// before anything is written.
#[test]
fn package_rejects_a_missing_declared_patch_file() {
    let sha = "9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23";
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap()
        + &format!(
            r#"
[package.upstream]
url = "https://upstream.invalid/fmt-10.2.1.tar.gz"
checksum = "sha256:{sha}"
format = "tar.gz"
patches = ["patches/0001-fix-msvc-build.patch"]
"#
        );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "patches/0001-fix-msvc-build.patch",
        ));
    assert!(!dist.exists(), "nothing staged on a rejected manifest");
}

/// An invalid `[package.upstream]` declaration fails `cabin package`
/// with the manifest diagnostic, before anything is staged.
#[test]
fn package_rejects_invalid_upstream_declaration() {
    let dir = TempDir::new().unwrap();
    write_simple_package(dir.path());
    let manifest_path = dir.path().join("cabin.toml");
    let mut manifest = fs::read_to_string(&manifest_path).unwrap();
    manifest.push_str(
        r#"
[package.upstream]
url = "http://upstream.invalid/fmt.tar.gz"
checksum = "sha256:9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23"
format = "tar.gz"
"#,
    );
    assert_fs::fixture::ChildPath::new(&manifest_path)
        .write_str(&manifest)
        .unwrap();
    let dist = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--output-dir")
        .arg(&dist)
        .assert()
        .failure()
        .stderr(predicates::str::contains("must use the `https` scheme"));
    assert!(!dist.exists(), "nothing staged on a rejected manifest");
}

/// `PackageError::Io` and `PublishError::RecordIo` show the OS error
/// once, not once in the wrapper and again as its source.
#[test]
fn package_io_errors_show_each_cause_once() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_scoped_package(dir.path());
    let manifest = dir.path().join("cabin.toml");
    let not_a_directory = dir.path().join("file");
    fs::write(&not_a_directory, "").unwrap();

    let assertion = cabin()
        .args(["package", "--manifest-path"])
        .arg(&manifest)
        .arg("--output-dir")
        .arg(&not_a_directory)
        .assert()
        .failure()
        .stdout("");
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");

    let assertion = cabin()
        .args(["publish", "--dry-run", "--manifest-path"])
        .arg(&manifest)
        .arg("--output-dir")
        .arg(dir.path().join("dist"))
        .arg("--record")
        .arg(dir.path().join("missing/record.json"))
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert!(stderr.contains("verificationrecord"), "{stderr}");
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");
}

/// `ScaffoldError::Io` shows the OS error once, not once in the
/// wrapper and again as its source.
#[test]
fn init_io_errors_show_each_cause_once() {
    let dir = TempDir::new().unwrap();
    // `init` creates `src/`; a file of that name makes it fail.
    fs::write(dir.path().join("src"), "").unwrap();
    let assertion = cabin()
        .current_dir(dir.path())
        .args(["init", "--name", "hello"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicate::str::starts_with("error: "));
    let stderr = stderr_with_wrapping_joined(&assertion);
    assert_eq!(stderr.matches("(oserror").count(), 1, "{stderr}");
}

#[cfg(unix)]
#[test]
fn a_symlinked_default_dist_is_used_only_when_named() {
    let dir = TempDir::new().unwrap();
    let elsewhere = dir.path().join("elsewhere");
    let package = dir.path().join("package");
    fs::create_dir_all(&elsewhere).unwrap();
    write_scoped_package(&package);
    // With an `include` list the archive walk never reaches `dist`.
    let manifest = fs::read_to_string(package.join("cabin.toml")).unwrap();
    fs::write(
        package.join("cabin.toml"),
        manifest.replace(
            "license = \"MIT\"\n",
            "license = \"MIT\"\ninclude = [\"include\", \"src\"]\n",
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink(&elsewhere, package.join("dist")).unwrap();

    for args in [&["package"][..], &["publish", "--dry-run", "--no-verify"]] {
        cabin()
            .args(args)
            .current_dir(&package)
            .assert()
            .failure()
            .stderr(predicate::str::contains("the default output directory"));
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "{args:?}");
    }

    // Named, the link is the user's choice.
    cabin()
        .args(["package", "--output-dir", "dist"])
        .current_dir(&package)
        .assert()
        .success();
    assert!(elsewhere.join("acme-fmt-10.2.1.zip").is_file());
}
