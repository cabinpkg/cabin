//! A pre-release is chosen only when every requirement asks for it.

use super::*;

const BETA: &str = "1.2.0-beta.3";

/// The refusal when no version that Cabin may choose satisfies every
/// requirement.
const NO_VERSION: &str = "no version of \"acme/fmt\" satisfies the following constraints";

/// Publish `acme/<short>` to the file registry `index` under `root`.
fn publish(root: &Path, short: &str, version: &str, dependencies: &str) {
    let src = TempDir::new().unwrap();
    src.child("cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "acme/{short}"
version = "{version}"
license = "MIT"
c-standard = "c11"

[target.{short}]
type = "library"
sources = ["lib.c"]

[dependencies]
{dependencies}
"#
        ))
        .unwrap();
    src.child("lib.c")
        .write_str(&format!("int {short}_value(void) {{ return 1; }}\n"))
        .unwrap();
    cabin()
        .current_dir(src.path())
        .args(["publish", "--no-verify", "--registry-dir"])
        .arg(root.join("index"))
        .assert()
        .success();
}

/// A workspace of the members `one` and `two`, each with these tables.
fn write_members(root: &Path, one: &str, two: &str) {
    let root = assert_fs::fixture::ChildPath::new(root);
    root.child("cabin.toml")
        .write_str("[workspace]\nmembers = [\"one\", \"two\"]\n")
        .unwrap();
    for (name, tables) in [("one", one), ("two", two)] {
        root.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n{tables}\n"
            ))
            .unwrap();
    }
}

fn requires_fmt(req: &str) -> String {
    format!("[dependencies]\n\"acme/fmt\" = \"{req}\"")
}

fn run(root: &Path, args: &[&str]) -> assert_cmd::assert::Assert {
    cabin()
        .current_dir(root)
        .args(args)
        .args(["--index-path", "index"])
        .env("CABIN_CACHE_DIR", root.join("cache"))
        .assert()
}

fn stderr(failure: &assert_cmd::assert::Assert) -> String {
    String::from_utf8(failure.get_output().stderr.clone()).unwrap()
}

/// The version of `acme/fmt` in the lockfile.
fn locked_fmt(root: &Path) -> String {
    let lock = fs::read_to_string(root.join("cabin.lock")).unwrap();
    let (_, entry) = lock
        .split_once("name = \"acme/fmt\"\nversion = \"")
        .unwrap();
    entry.split_once('"').unwrap().0.to_owned()
}

/// Two workspace members and two published packages with the same
/// requirements get the same answer, in either order.
#[test]
fn members_and_published_packages_need_the_same_opt_ins() {
    let opted_in = "^1.2.0-beta.1";
    for (one, other, released, expected) in [
        ("^1.0", opted_in, false, None),
        ("^1.0", opted_in, true, Some("1.2.0")),
        (opted_in, "^1.2.0-beta.2", false, Some(BETA)),
        ("*", "=1.2.0-beta.3", false, None),
        // The parts of one requirement count together.
        (">=1.2.0-beta.1, <1.2.0", "^1.2.0-beta.2", true, Some(BETA)),
    ] {
        for (one, other) in [(one, other), (other, one)] {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            publish(root, "fmt", BETA, "");
            if released {
                publish(root, "fmt", "1.2.0", "");
            }
            publish(root, "aaa", "1.0.0", &format!("\"acme/fmt\" = \"{one}\""));
            publish(root, "bbb", "1.0.0", &format!("\"acme/fmt\" = \"{other}\""));

            for (first, second, refusal) in [
                (requires_fmt(one), requires_fmt(other), NO_VERSION),
                (
                    "[dependencies]\n\"acme/aaa\" = \"1\"".to_owned(),
                    "[dependencies]\n\"acme/bbb\" = \"1\"".to_owned(),
                    "dependency resolution failed for",
                ),
            ] {
                write_members(root, &first, &second);
                let result = run(root, &["resolve", "--workspace"]);
                if let Some(expected) = expected {
                    result.success();
                    assert_eq!(locked_fmt(root), expected, "{first} and {second}");
                    fs::remove_file(root.join("cabin.lock")).unwrap();
                } else {
                    let stderr = stderr(&result.failure());
                    assert!(stderr.contains(refusal), "{stderr}");
                    assert!(stderr.contains("acme/fmt"), "{stderr}");
                    assert!(!root.join("cabin.lock").exists(), "{first} and {second}");
                }
            }
        }
    }
}

/// A lockfile can pin a pre-release that one of the requirements
/// rejects, when an older Cabin wrote it or a manifest changed since.
/// `--locked` refuses it and names that requirement.  No failed run
/// touches the file.  The way out is a release, or a requirement that
/// asks for the pre-release in every place.
#[test]
fn a_locked_prerelease_that_one_requirement_rejects_is_replaced_or_refused() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let opted_in = requires_fmt("^1.2.0-beta.1");
    let with_other = format!("{opted_in}\n\"acme/other\" = \"1\"");
    publish(root, "fmt", BETA, "");
    publish(root, "other", "1.0.0", "");
    write_members(root, &with_other, &opted_in);
    run(root, &["resolve", "--workspace"]).success();
    let lockfile = root.join("cabin.lock");
    let seed = fs::read(&lockfile).unwrap();
    assert_eq!(locked_fmt(root), BETA);
    publish(root, "other", "1.1.0", "");

    write_members(root, &with_other, &requires_fmt("^1.0"));
    let refuses = |args: &[&str]| {
        let stderr = stderr(&run(root, args).failure());
        let refusal = if args.contains(&"--locked") {
            "locked version of \"acme/fmt\" (1.2.0-beta.3) does not satisfy"
        } else {
            NO_VERSION
        };
        assert!(stderr.contains(refusal), "{args:?}: {stderr}");
        assert_eq!(fs::read(&lockfile).unwrap(), seed, "{args:?}");
        stderr
    };
    let locked = refuses(&["resolve", "--workspace", "--locked"]);
    assert!(locked.contains("requires ^1.0"), "{locked}");
    assert!(!locked.contains("requires ^1.2.0-beta.1"), "{locked}");
    refuses(&["resolve", "--workspace"]);
    refuses(&["update", "--workspace"]);
    refuses(&["update", "--workspace", "--package", "acme/fmt"]);

    publish(root, "fmt", "1.2.0", "");
    refuses(&["resolve", "--workspace", "--locked"]);
    for args in [
        &["resolve", "--workspace"][..],
        &["update", "--workspace", "--package", "acme/fmt"],
    ] {
        fs::write(&lockfile, &seed).unwrap();
        run(root, args).success();
        assert_eq!(locked_fmt(root), "1.2.0", "{args:?}");
        let updated = fs::read_to_string(&lockfile).unwrap();
        assert!(!updated.contains("1.1.0"), "{args:?} moved acme/other");
    }

    fs::write(&lockfile, &seed).unwrap();
    write_members(root, &with_other, &requires_fmt("=1.2.0-beta.3"));
    run(root, &["resolve", "--workspace", "--locked"]).success();
    run(root, &["resolve", "--workspace"]).success();
    assert_eq!(fs::read(&lockfile).unwrap(), seed);
}

/// A declaration that does not ask for the pre-release rules it out in
/// the runs that use the declaration, whatever its table, and in no
/// other.
#[test]
fn a_declaration_counts_in_the_runs_that_use_it() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    publish(root, "fmt", BETA, "");
    let opted_in = requires_fmt("^1.2.0-beta.1");
    let resolve = &["resolve", "--workspace"][..];
    let all_features = &["resolve", "--workspace", "--all-features"][..];
    let tests = &["fetch", "--workspace", "--include-dev"][..];
    let optional = r#"[dependencies]
"acme/fmt" = { version = "^1", optional = true }

[features]
fmt = ["dep:acme/fmt"]"#;
    for (declaration, accepted, refused) in [
        (requires_fmt("^1"), None, resolve),
        (
            requires_fmt("^1").replace("dependencies", "build-dependencies"),
            None,
            resolve,
        ),
        // The lockfile serves every platform.
        (
            requires_fmt("^1").replace("dependencies", "target.'cfg(os = \"haiku\")'.dependencies"),
            None,
            resolve,
        ),
        (optional.to_owned(), Some(resolve), all_features),
        (
            requires_fmt("^1").replace("dependencies", "dev-dependencies"),
            Some(resolve),
            tests,
        ),
    ] {
        write_members(root, &opted_in, &declaration);
        if let Some(accepted) = accepted {
            run(root, accepted).success();
            assert_eq!(locked_fmt(root), BETA, "{declaration}");
            fs::remove_file(root.join("cabin.lock")).unwrap();
        }
        let refusal = run(root, refused);
        let stderr = stderr(&refusal);
        assert!(!refusal.get_output().status.success(), "{declaration}");
        assert!(stderr.contains(NO_VERSION), "{declaration}: {stderr}");
        assert!(!root.join("cabin.lock").exists(), "{declaration}");

        // The same run accepts a declaration that asks for it.
        write_members(root, &opted_in, &declaration.replace("^1", "^1.2.0-beta.2"));
        run(root, refused).success();
        assert_eq!(locked_fmt(root), BETA, "{declaration}");
        fs::remove_file(root.join("cabin.lock")).unwrap();
    }
}

/// A path dependency or a patch supplies its one version.  That neither
/// asks for the pre-release on behalf of another requirement nor counts
/// as one that rejects it.
#[test]
fn a_local_prerelease_does_not_opt_in_for_a_version_requirement() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    publish(root, "fmt", "1.1.0", "");
    dir.child("fmt/cabin.toml")
        .write_str(&format!(
            "[package]\nname = \"acme/fmt\"\nversion = \"{BETA}\"\n"
        ))
        .unwrap();
    let by_path = "[dependencies]\n\"acme/fmt\" = { path = \"../fmt\" }";
    let patch = "\n[patch]\n\"acme/fmt\" = { path = \"fmt\" }\n";
    for (one, patch, refusal) in [
        (by_path, "", NO_VERSION),
        (
            &requires_fmt("^1.2.0-beta.1"),
            patch,
            "does not satisfy dependency requirement",
        ),
    ] {
        for (two, admitted) in [
            ("^1.2.0-beta.2", true),
            (">=1.2.0-0, <1.2.0", true),
            ("^1", false),
            ("*", false),
        ] {
            write_members(root, one, &requires_fmt(two));
            let manifest = fs::read_to_string(root.join("cabin.toml")).unwrap();
            fs::write(root.join("cabin.toml"), manifest + patch).unwrap();
            let result = run(root, &["resolve", "--workspace"]);
            if admitted {
                result.success();
            } else {
                let stderr = stderr(&result.failure());
                assert!(
                    stderr.contains(refusal) && stderr.contains("acme/fmt"),
                    "{one} and {two}: {stderr}"
                );
            }
        }
    }
}

/// A fork that only a registry package requires can take a pre-release
/// from a path dependency of its own.
#[test]
fn a_fork_reached_through_the_registry_can_use_a_local_prerelease() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    publish(root, "fork", "1.0.0", "");
    publish(root, "top", "1.0.0", "\"acme/fork\" = \"1\"");
    for (name, version, dependency) in [
        ("fmt", BETA, ""),
        ("fork", "1.0.0", "\"acme/fmt\" = { path = \"../fmt\" }"),
    ] {
        dir.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"acme/{name}\"\nversion = \"{version}\"\n\n[dependencies]\n{dependency}\n"
            ))
            .unwrap();
    }
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
"acme/top" = "1"

[patch]
"acme/fork" = { path = "fork" }
"#,
        )
        .unwrap();
    run(root, &["resolve"]).success();
}
