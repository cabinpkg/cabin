//! End-to-end coverage for workspace-dependency archive
//! normalization: `dep = { workspace = true }` markers are rewritten
//! to the workspace root's literal requirement strings at
//! `cabin package` time, so published packages are self-contained.
//! See docs/workspaces.md and docs/package-format.md.

use super::*;

fn write_workspace_root(dir: &Path, workspace_dep_tables: &str) {
    assert_fs::fixture::ChildPath::new(dir.join("cabin.toml"))
        .write_str(&format!(
            r#"[workspace]
members = ["packages/*"]

{workspace_dep_tables}
"#
        ))
        .unwrap();
}

/// One executable member under `packages/<name>` with the given
/// dependency tables between `[package]` and `[target.<name>]`.
fn write_member(dir: &Path, name: &str, dependency_tables: &str) {
    let base = dir.join("packages").join(name);
    assert_fs::fixture::ChildPath::new(base.join("cabin.toml"))
        .write_str(&format!(
            r#"[package]
name = "{name}"
version = "0.1.0"
cxx-standard = "c++17"

{dependency_tables}

[target.{name}]
type = "executable"
sources = ["src/main.cc"]
"#
        ))
        .unwrap();
    assert_fs::fixture::ChildPath::new(base.join("src/main.cc"))
        .write_str("int main() { return 0; }\n")
        .unwrap();
}

/// Package `app` twice, with `inherited` inside a workspace that
/// shares `shared`, and with `literal` standing alone, and require
/// the same archive and metadata bytes.
fn assert_packages_alike(shared: &str, inherited: &str, literal: &str) {
    let ws = TempDir::new().unwrap();
    write_workspace_root(ws.path(), &format!("[workspace.dependencies]\n{shared}"));
    write_member(ws.path(), "app", inherited);
    let twin = TempDir::new().unwrap();
    write_member(twin.path(), "app", literal);
    let package = |manifest: &Path, extra: &[&str], dist: &Path| {
        cabin()
            .args(["package", "--manifest-path"])
            .arg(manifest)
            .args(extra)
            .arg("--output-dir")
            .arg(dist)
            .assert()
            .success();
        ["app-0.1.0.zip", "app-0.1.0.json"].map(|artifact| fs::read(dist.join(artifact)).unwrap())
    };
    let inherited = package(
        &ws.path().join("cabin.toml"),
        &["--package", "app"],
        &ws.path().join("dist"),
    );
    let literal = package(
        &twin.path().join("packages/app/cabin.toml"),
        &[],
        &twin.path().join("dist"),
    );
    assert!(
        inherited == literal,
        "archives or metadata differ:\n{}\n{}",
        String::from_utf8_lossy(&inherited[1]),
        String::from_utf8_lossy(&literal[1]),
    );
}

#[test]
fn packaged_member_with_workspace_dep_matches_literal_twin() {
    // One shared requirement serves two sections, and the section that
    // needs another range keeps its own.  `cabin package` never
    // resolves dependencies, so no requirement needs to exist in any
    // index.
    assert_packages_alike(
        r#"fmt = ">=10 <11"
gen = "0.2""#,
        r#"[dependencies]
fmt = { workspace = true }

[dev-dependencies]
fmt = "^99"

[build-dependencies]
fmt = { workspace = true }

[target.'cfg(os = "linux")'.dependencies]
gen.workspace = true

[target.'cfg(family = "windows")'.dev-dependencies]
gen = { workspace = true, features = ["extra"] }

[target.'cfg(arch = "x86_64")'.build-dependencies.gen]
workspace = true
targets = ["gen"]"#,
        r#"[dependencies]
fmt = ">=10 <11"

[dev-dependencies]
fmt = "^99"

[build-dependencies]
fmt = ">=10 <11"

[target.'cfg(os = "linux")'.dependencies]
gen = "0.2"

[target.'cfg(family = "windows")'.dev-dependencies]
gen = { version = "0.2", features = ["extra"] }

[target.'cfg(arch = "x86_64")'.build-dependencies.gen]
version = "0.2"
targets = ["gen"]"#,
    );
}

#[test]
fn packaged_member_writes_out_the_features_it_inherits() {
    assert_packages_alike(
        r#"codec = { version = "1", features = ["base"], default-features = false }
image = { version = "2", features = ["png"] }
plain = "3""#,
        r#"[dependencies]
codec.workspace = true

[dev-dependencies]
codec = { workspace = true, default-features = true }

[build-dependencies]
codec = { workspace = true, features = ["extra", "base"], targets = ["gen"] }

[target.'cfg(os = "linux")'.dependencies.image]
workspace = true
features = ["simd"]

[target.'cfg(os = "linux")'.dev-dependencies]
plain = { workspace = true, features = ["x", "x"] }"#,
        r#"[dependencies]
codec.version = "1"
codec.features = ["base"]
codec.default-features = false

[dev-dependencies]
codec = { version = "1", default-features = true, features = ["base"] }

[build-dependencies]
codec = { version = "1", features = ["base", "extra"], targets = ["gen"], default-features = false }

[target.'cfg(os = "linux")'.dependencies.image]
version = "2"
features = ["png", "simd"]

[target.'cfg(os = "linux")'.dev-dependencies]
plain = { version = "3", features = ["x", "x"] }"#,
    );
}

/// A shared path is still a path: whichever section uses it, and
/// however the marker is spelled, packaging refuses the member as it
/// refuses the literal, and writes nothing.
#[test]
fn a_shared_path_dependency_is_not_packaged() {
    for (section, entry) in [
        ("dependencies", "util = { workspace = true }"),
        ("dev-dependencies", "util.workspace = true"),
        ("build-dependencies", "util = { workspace = true }"),
        (
            "target.'cfg(os = \"windows\")'.dependencies",
            "util.workspace = true",
        ),
    ] {
        let ws = TempDir::new().unwrap();
        write_workspace_root(
            ws.path(),
            r#"[workspace.dependencies]
util = { path = "packages/util" }"#,
        );
        write_member(ws.path(), "util", "");
        write_member(ws.path(), "app", &format!("[{section}]\n{entry}"));
        let dist = ws.path().join("dist");
        cabin()
            .args(["package", "--manifest-path"])
            .arg(ws.path().join("cabin.toml"))
            .args(["--package", "app", "--output-dir"])
            .arg(&dist)
            .assert()
            .failure()
            .stderr(predicate::str::contains(
                "cannot package path dependency `util`",
            ));
        assert!(!dist.exists(), "{section}");
    }
}

/// The archive of a root package holds its `[workspace]` table, so a
/// shared path that says anything about the machine is refused, used
/// or not.
#[test]
fn a_root_package_with_a_shared_path_outside_it_is_not_packaged() {
    let ws = TempDir::new().unwrap();
    let dist = ws.path().join("dist");
    let package = |path: &str| {
        ws.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "root"
version = "0.1.0"

[workspace]
members = []

[workspace.dependencies]
util = {{ path = '{path}' }}
"#
            ))
            .unwrap();
        cabin()
            .args(["package", "--manifest-path"])
            .arg(ws.path().join("cabin.toml"))
            .args(["--package", "root", "--output-dir"])
            .arg(&dist)
            .assert()
    };
    let absolute = ws.path().join("util");
    for path in [absolute.to_str().unwrap(), "../util"] {
        package(path).failure().stderr(predicate::str::contains(
            "`util` in [workspace.dependencies]",
        ));
        assert!(!dist.exists(), "{path}");
    }
    package("util").success();
}

/// A bad shared entry is reported with its table even from a member
/// that does not mention it.
#[test]
fn a_bad_shared_entry_is_reported_with_its_table() {
    let ws = TempDir::new().unwrap();
    write_workspace_root(ws.path(), "[workspace.dependencies]\nutil = \"one\"");
    write_member(ws.path(), "app", "");
    cabin()
        .current_dir(ws.path().join("packages/app"))
        .arg("metadata")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "invalid [workspace.dependencies] entry: invalid version requirement \"one\"",
        ));
}

#[test]
fn published_member_with_workspace_dep_resolves_at_foreign_consumer() {
    require_cxx_build_tools();
    let dir = TempDir::new().unwrap();

    // A real library package the inherited requirement points at.
    let core_root = dir.path().join("core");
    assert_fs::fixture::ChildPath::new(core_root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/core"
version = "1.0.0"
license = "MIT"
cxx-standard = "c++17"

[target.core]
type = "library"
sources = ["src/core.cc"]
include-dirs = ["include"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(core_root.join("include/core.h"))
        .write_str("#pragma once\nint core_value();\n")
        .unwrap();
    assert_fs::fixture::ChildPath::new(core_root.join("src/core.cc"))
        .write_str("#include \"core.h\"\nint core_value() { return 42; }\n")
        .unwrap();
    let registry = dir.path().join("registry");
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(core_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(&registry)
        .assert()
        .success();

    // Publisher workspace: the member inherits its `core`
    // requirement from the root.
    let publisher = dir.path().join("publisher");
    write_workspace_root(
        &publisher,
        r#"[workspace.dependencies]
"acme/core" = "^1""#,
    );
    let app_root = publisher.join("packages/app");
    assert_fs::fixture::ChildPath::new(app_root.join("cabin.toml"))
        .write_str(
            r#"[package]
name = "acme/app"
version = "0.1.0"
license = "MIT"
cxx-standard = "c++17"

[dependencies]
"acme/core" = { workspace = true }

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["acme/core"]
"#,
        )
        .unwrap();
    assert_fs::fixture::ChildPath::new(app_root.join("src/main.cc"))
        .write_str("#include \"core.h\"\nint main() { return core_value() == 42 ? 0 : 1; }\n")
        .unwrap();
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(publisher.join("cabin.toml"))
        .args(["--package", "acme/app", "--registry-dir"])
        .arg(&registry)
        .assert()
        .success();

    // A foreign consumer whose own workspace table contradicts the
    // publisher's: the archived manifest carries its own literal
    // `^1` requirement and never consults the consumer's table, so
    // `core` still resolves at 1.x.
    let consumer = dir.path().join("consumer");
    write_workspace_root(
        &consumer,
        r#"[workspace.dependencies]
"acme/core" = "=99.0.0""#,
    );
    write_member(
        &consumer,
        "demo",
        r#"[dependencies]
"acme/app" = "=0.1.0""#,
    );
    cabin()
        .args(["build", "--manifest-path"])
        .arg(consumer.join("cabin.toml"))
        .arg("--index-path")
        .arg(&registry)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(consumer.join("build"))
        .assert()
        .success();
    let lock = fs::read_to_string(consumer.join("cabin.lock")).unwrap();
    assert!(lock.contains(r#"name = "acme/app""#), "lockfile: {lock}");
    // The renderer emits `name` / `version` as adjacent LF-separated
    // lines, so this pins core specifically at the publisher's 1.x.
    assert!(
        lock.contains("name = \"acme/core\"\nversion = \"1.0.0\""),
        "lockfile: {lock}"
    );
    assert!(
        !lock.contains("99.0.0"),
        "the consumer's contradicting workspace entry must stay inert: {lock}"
    );
}

#[test]
fn a_member_packages_from_its_directory_like_the_selected_member() {
    let ws = TempDir::new().unwrap();
    write_workspace_root(ws.path(), "[workspace.dependencies]\nfmt = \"1\"");
    write_member(
        ws.path(),
        "app",
        "[dependencies]\nfmt = { workspace = true }",
    );
    write_member(ws.path(), "alpha", "");
    write_member(ws.path(), "other", "");
    let package = |cwd: &str, args: &[&str], dist: &str| {
        cabin()
            .current_dir(ws.path().join(cwd))
            .arg("package")
            .args(args)
            .arg("--output-dir")
            .arg(ws.path().join(dist))
            .assert()
    };
    let archive = |dist: &str| fs::read(ws.path().join(dist).join("app-0.1.0.zip")).unwrap();
    package(".", &["--package", "app"], "selected").success();
    package(".", &["-p", "app"], "short").success();
    package("packages/app/src", &[], "inside").success();
    package(
        ".",
        &["--manifest-path", "packages/app/cabin.toml"],
        "named",
    )
    .success();
    assert_eq!(archive("short"), archive("selected"));
    assert_eq!(archive("inside"), archive("selected"));
    assert_eq!(archive("named"), archive("selected"));
    for args in [&[][..], &["--manifest-path", "cabin.toml"]] {
        package(".", args, "none")
            .failure()
            .stderr(predicate::str::contains("--package <name>"));
    }
}

/// The fields of `[workspace.package]` reach the archive and its
/// metadata as if the member had written them itself, in any TOML
/// spelling and with URLs that the metadata normalizes.
#[test]
fn packaged_member_with_shared_package_fields_matches_literal_twin() {
    for (description, keywords) in [
        (r#""Text tools.""#, r#"["text", "utf8"]"#),
        (r#""\"Text\" \u0074ools""#, r#"['text',"utf8",]"#),
        (
            "'Text tools.'",
            "[\n  \"text\", # what it handles\n  \"utf8\",\n]",
        ),
        ("\"Text tools.\"", "[]"),
    ] {
        matches_literal_twin(&format!(
            r#"version = "1.2.3"
license = 'MIT OR Apache-2.0'
description = {description}
repository = "https://Example.org"
homepage = "https://Example.org/home"
documentation = "https://Example.org/docs"
keywords = {keywords}"#
        ));
    }
}

/// Package a member that declares `fields`, one on each line, and one
/// that takes them from the workspace.
fn matches_literal_twin(fields: &str) {
    let package = |own: &str| {
        let ws = TempDir::new().unwrap();
        write_workspace_root(ws.path(), &format!("[workspace.package]\n{fields}"));
        ws.child("packages/app/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
# shared by every package
{own}
cxx-standard = "c++17"
"#
            ))
            .unwrap();
        let dist = ws.path().join("dist");
        cabin()
            .args(["package", "--manifest-path"])
            .arg(ws.path().join("cabin.toml"))
            .args(["--package", "app", "--output-dir"])
            .arg(&dist)
            .assert()
            .success();
        ["app-1.2.3.zip", "app-1.2.3.json"].map(|artifact| fs::read(dist.join(artifact)).unwrap())
    };
    let literal = package(fields);
    for marker in [".workspace = true", " = { workspace = true }"] {
        let markers = (fields.lines())
            .filter_map(|line| line.split_once(" = "))
            .map(|(key, _)| format!("{key}{marker}\n"));
        assert!(
            package(markers.collect::<String>().trim_end()) == literal,
            "{marker}"
        );
    }
}
