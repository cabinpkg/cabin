//! End-to-end coverage for `[target.'cfg(...)'.<kind>]`
//! handling.  The tests exercise the full pipeline: parser,
//! workspace loader, resolver, lockfile, package metadata,
//! and the CLI metadata JSON view.

use super::*;

fn host_os_value() -> &'static str {
    std::env::consts::OS
}

fn other_os_value() -> &'static str {
    // Pick a value the host is guaranteed not to be so the
    // negative branch exercises predicate failure
    // deterministically on every supported runner.
    if std::env::consts::OS == "linux" {
        "macos"
    } else {
        "linux"
    }
}

#[test]
fn metadata_reports_target_platform_and_active_flag() {
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "app"
version = "0.1.0"

[target.'cfg(os = "{host}")'.dependencies]
fmt = ">=10"

[target.'cfg(os = "{other}")'.dependencies]
spdlog = "^1"
"#,
        host = host_os_value(),
        other = other_os_value(),
    );
    dir.child("cabin.toml").write_str(&manifest).unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    // The view always reports the resolved host platform.
    let target_platform = &value["target_platform"];
    assert_eq!(target_platform["os"].as_str().unwrap(), host_os_value());
    let endian = if cfg!(target_endian = "big") {
        "big"
    } else {
        "little"
    };
    assert_eq!(target_platform["endian"], endian);
    let deps = value["packages"][0]["dependencies"].as_array().unwrap();
    let fmt = deps.iter().find(|d| d["name"] == "fmt").unwrap();
    assert_eq!(fmt["active"].as_bool(), Some(true));
    assert_eq!(fmt["target"], format!(r#"os = "{}""#, host_os_value()));
    let spdlog = deps.iter().find(|d| d["name"] == "spdlog").unwrap();
    assert_eq!(spdlog["active"].as_bool(), Some(false));
}

#[test]
fn metadata_evaluates_conditions_for_the_target_triple() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[target.'cfg(all(os = "linux", arch = "riscv64"))'.dependencies]
fmt = ">=10"

[target.'cfg(not(arch = "riscv64"))'.dependencies]
spdlog = "^1"
"#,
        )
        .unwrap();
    let value = run_json(
        cabin()
            .args(["metadata", "--target", "riscv64gc-unknown-linux-gnu"])
            .arg("--manifest-path")
            .arg(dir.path().join("cabin.toml")),
    );
    let target_platform = &value["target_platform"];
    assert_eq!(target_platform["target"], "riscv64gc-unknown-linux-gnu");
    assert_eq!(target_platform["arch"], "riscv64");
    let deps = value["packages"][0]["dependencies"].as_array().unwrap();
    let active = |name: &str| deps.iter().find(|d| d["name"] == name).unwrap()["active"].clone();
    assert_eq!(active("fmt"), true);
    assert_eq!(active("spdlog"), false);
}

/// The build machine's ABI is not detected, whatever it is; only a triple
/// names one.  Metadata and conditions see the same value.
#[test]
fn only_a_target_triple_names_an_abi() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[target.'cfg(abi = "unknown")'.dependencies]
fmt = "10"

[target.'cfg(all(env = "gnu", abi = "eabihf"))'.dependencies]
spdlog = "1"
"#,
        )
        .unwrap();
    let hard_float = ["--target", "armv7-unknown-linux-gnueabihf"];
    for (args, abi, [fmt, spdlog]) in [
        (&[][..], "unknown", [true, false]),
        (&hard_float, "eabihf", [false, true]),
    ] {
        let value = run_json(
            cabin()
                .args(["metadata", "--manifest-path"])
                .arg(dir.path().join("cabin.toml"))
                .args(args),
        );
        assert_eq!(value["target_platform"]["abi"], abi);
        let deps = value["packages"][0]["dependencies"].as_array().unwrap();
        let active = |name: &str| &deps.iter().find(|d| d["name"] == name).unwrap()["active"];
        assert_eq!(
            (active("fmt"), active("spdlog")),
            (&fmt.into(), &spdlog.into()),
            "{abi}"
        );
    }
}

#[test]
fn a_flag_table_follows_the_target_triples_byte_order() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[target.'cfg(endian = "big")'.profile]
defines = ["WORDS_BIGENDIAN=1"]

[target.'cfg(endian = "little")'.profile]
defines = ["WORDS_LITTLEENDIAN=1"]
"#,
        )
        .unwrap();
    // `arch` is `powerpc64` for both triples.
    for (triple, endian, define) in [
        ("powerpc64-unknown-linux-gnu", "big", "WORDS_BIGENDIAN=1"),
        (
            "powerpc64le-unknown-linux-gnu",
            "little",
            "WORDS_LITTLEENDIAN=1",
        ),
    ] {
        let value = run_json(
            cabin()
                .args(["metadata", "--target", triple, "--manifest-path"])
                .arg(dir.path().join("cabin.toml")),
        );
        assert_eq!(value["target_platform"]["arch"], "powerpc64");
        assert_eq!(value["target_platform"]["endian"], endian);
        let flags = &value["toolchain"]["build_flags_per_package"]["app"];
        assert_eq!(flags["defines"], serde_json::json!([define]), "{flags}");
    }
}

/// `app`, built for the platform a command builds for, and its build
/// tool `tool`, built for the build machine, each declare dependencies
/// under complementary `arch = "riscv64"` predicates; `shared` is built
/// in both contexts.  No supported runner is riscv64, so a predicate
/// evaluated for the wrong platform flips its answer.  Every package
/// defines `ON_RISCV64` or `OFF_RISCV64` by the same predicates, and
/// only `app`'s build edge requests `tool`'s feature `fast`.  The
/// sources mix C and C++.
pub(crate) fn write_two_context_project(root: &Path) {
    const ON: &str = r#"cfg(arch = "riscv64")"#;
    const OFF: &str = r#"cfg(not(arch = "riscv64"))"#;
    let package = |name: &str, kind: &str, source: &str, deps: &str, rest: &str| {
        let root = assert_fs::fixture::ChildPath::new(root.join(name));
        root.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"
{rest}
[target.'{ON}'.profile]
defines = ["ON_RISCV64"]

[target.'{OFF}'.profile]
defines = ["OFF_RISCV64"]

[target.{name}]
type = "{kind}"
sources = ["src/{source}"]
deps = [{deps}]
"#
            ))
            .unwrap();
        let body = if kind == "executable" {
            "int main(void) { return 0; }\n"
        } else {
            "int unused(void) { return 0; }\n"
        };
        root.child("src").child(source).write_str(body).unwrap();
    };
    package(
        "app",
        "executable",
        "app.cc",
        r#""shared", "on-target""#,
        &format!(
            r#"
[dependencies]
shared = {{ path = "../shared" }}

[build-dependencies]
tool = {{ path = "../tool", features = ["fast"] }}

[target.'{ON}'.dependencies]
on-target = {{ path = "../on-target" }}

[target.'{OFF}'.dependencies]
off-target = {{ path = "../off-target" }}

[target.'{ON}'.build-dependencies]
gen-on-target = {{ path = "../gen-on-target" }}

[target.'{OFF}'.build-dependencies]
gen-off-target = {{ path = "../gen-off-target" }}
"#
        ),
    );
    package(
        "tool",
        "executable",
        "tool.cc",
        r#""shared", "tool-host""#,
        &format!(
            r#"
[dependencies]
shared = {{ path = "../shared" }}

[target.'{OFF}'.dependencies]
tool-host = {{ path = "../tool-host" }}

[target.'{ON}'.dependencies]
tool-cross = {{ path = "../tool-cross" }}

[features]
fast = []

[target.'cfg(feature = "fast")'.profile]
defines = ["TOOL_FAST"]

[target.'cfg(cxx_version = ">=13")'.profile]
defines = ["TOOL_CXX_NEW"]

[target.'cfg(cxx_version = "<13")'.profile]
defines = ["TOOL_CXX_OLD"]
"#
        ),
    );
    package(
        "shared",
        "library",
        "shared.c",
        "",
        &format!(
            r#"
[target.'{ON}'.build-dependencies]
shared-gen-on = {{ path = "../shared-gen-on" }}

[target.'{OFF}'.build-dependencies]
shared-gen-off = {{ path = "../shared-gen-off" }}

[target.'{ON}'.interface-defines]
shared = ["SHARED_ON"]

[target.'{OFF}'.interface-defines]
shared = ["SHARED_OFF"]
"#
        ),
    );
    for (name, kind, source) in [
        ("on-target", "library", "on-target.c"),
        ("off-target", "library", "off-target.cc"),
        ("gen-on-target", "executable", "gen-on-target.c"),
        ("gen-off-target", "executable", "gen-off-target.cc"),
        ("tool-host", "library", "tool-host.c"),
        ("tool-cross", "library", "tool-cross.cc"),
        ("shared-gen-on", "executable", "shared-gen-on.cc"),
        ("shared-gen-off", "executable", "shared-gen-off.c"),
    ] {
        package(name, kind, source, "", "");
    }
}

/// Each package's predicates evaluate for the platform it builds for:
/// `app`'s for `--target`, those of its build tool `tool` for the build
/// machine.  `shared` builds in both contexts and keeps the `--target`
/// answer.
#[test]
fn metadata_evaluates_each_packages_conditions_for_its_own_platform() {
    let dir = TempDir::new().unwrap();
    write_two_context_project(dir.path());
    let metadata = |target: &[&str]| {
        run_json(
            cabin()
                .arg("metadata")
                .args(target)
                .arg("--manifest-path")
                .arg(dir.path().join("app/cabin.toml")),
        )
    };
    let active = |value: &serde_json::Value, package: &str| -> serde_json::Value {
        package_in(value, package)["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| (d["name"].as_str().unwrap().to_owned(), d["active"].clone()))
            .collect::<serde_json::Map<_, _>>()
            .into()
    };

    let cross = metadata(&["--target", "riscv64gc-unknown-linux-gnu"]);
    assert_eq!(cross["target_platform"]["arch"], "riscv64");
    assert_eq!(
        active(&cross, "app"),
        serde_json::json!({
            "shared": true, "tool": true,
            "on-target": true, "off-target": false,
            "gen-on-target": true, "gen-off-target": false,
        })
    );
    assert_eq!(
        active(&cross, "tool"),
        serde_json::json!({"shared": true, "tool-host": true, "tool-cross": false})
    );
    assert_eq!(
        active(&cross, "shared"),
        serde_json::json!({"shared-gen-on": true, "shared-gen-off": false})
    );
    let tool_cross = package_in(&cross, "tool")["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "tool-cross")
        .unwrap();
    assert_eq!(tool_cross["target"], r#"arch = "riscv64""#);

    let native = metadata(&[]);
    assert_ne!(native["target_platform"]["arch"], "riscv64");
    assert_eq!(
        active(&native, "app"),
        serde_json::json!({
            "shared": true, "tool": true,
            "on-target": false, "off-target": true,
            "gen-on-target": false, "gen-off-target": true,
        })
    );
    assert_eq!(
        active(&native, "tool"),
        serde_json::json!({"shared": true, "tool-host": true, "tool-cross": false})
    );
    assert_eq!(
        active(&native, "shared"),
        serde_json::json!({"shared-gen-on": false, "shared-gen-off": true})
    );
    // A package's configuration is the one it builds with: `tool` and
    // its dependency `tool-host` build only for the build machine, with
    // the feature `app`'s build edge requests.
    let defines = |value: &serde_json::Value, package: &str| -> Vec<String> {
        package_in(value, package)["configuration"]["build_flags"]["defines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|define| define.as_str().unwrap().to_owned())
            // Which of these holds is the machine's compiler's to say.
            .filter(|define| !define.starts_with("TOOL_CXX_"))
            .collect()
    };
    for (value, target_define) in [(&cross, "ON_RISCV64"), (&native, "OFF_RISCV64")] {
        for package in ["app", "shared"] {
            assert_eq!(defines(value, package), [target_define], "{package}");
        }
        assert_eq!(defines(value, "tool-host"), ["OFF_RISCV64"]);
        assert_eq!(defines(value, "tool"), ["OFF_RISCV64", "TOOL_FAST"]);
        assert_eq!(
            package_in(value, "tool")["configuration"]["features"],
            serde_json::json!(["fast"])
        );
    }
    // Conditional interface defines are reported as declared, whatever
    // the platform.
    for value in [&cross, &native] {
        assert_eq!(
            package_in(value, "shared")["targets"][0]["conditional_interface_defines"],
            serde_json::json!([
                {"condition": r#"arch = "riscv64""#, "defines": ["SHARED_ON"]},
                {"condition": r#"not(arch = "riscv64")"#, "defines": ["SHARED_OFF"]},
            ])
        );
    }
}

/// `cabin explain` answers for the build a package has.  A path follows
/// a build tool and what it links for the build machine, so `shared`
/// builds a different generator in each of its two builds, and a feature
/// only the build tool's edge requests is enabled.
#[test]
fn explain_follows_a_build_tool_for_the_build_machine() {
    let dir = TempDir::new().unwrap();
    write_two_context_project(dir.path());
    let explain = |query: &[&str]| {
        run_json(
            cabin()
                .args(["explain", "--format", "json"])
                .args(["--target", "riscv64gc-unknown-linux-gnu"])
                .arg("--manifest-path")
                .arg(dir.path().join("app/cabin.toml"))
                .args(query),
        )
    };
    let paths = |package: &str| path_names(&explain(&["package", package]));
    assert_eq!(
        paths("tool-host"),
        serde_json::json!([["app", "tool", "tool-host"]])
    );
    assert_eq!(paths("tool-cross"), serde_json::json!([]));
    assert_eq!(
        paths("shared-gen-on"),
        serde_json::json!([["app", "shared", "shared-gen-on"]])
    );
    assert_eq!(
        paths("shared-gen-off"),
        serde_json::json!([["app", "tool", "shared", "shared-gen-off"]])
    );
    assert_eq!(explain(&["feature", "tool/fast"])["enabled"], true);
}

#[test]
fn metadata_sorts_dependencies_across_conditional_declarations() {
    // Conditional deps are appended after the unconditional ones
    // in the parsed package; the metadata view must still honor
    // its documented `(dependency_kind, name)` ordering.
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
zlib = "^1"

[dev-dependencies]
catch2 = "^3"

[target.'cfg(os = "{host}")'.dependencies]
abseil = ">=1"
"#,
        host = host_os_value(),
    );
    dir.child("cabin.toml").write_str(&manifest).unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&assertion.get_output().stdout);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let deps: Vec<(String, String)> = value["packages"][0]["dependencies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["dependency_kind"].as_str().unwrap().to_owned(),
                d["name"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        deps,
        vec![
            ("normal".to_owned(), "abseil".to_owned()),
            ("normal".to_owned(), "zlib".to_owned()),
            ("dev".to_owned(), "catch2".to_owned()),
        ]
    );
}

/// The lockfile serves every platform: a registry dependency gated to
/// another OS - declared directly or by a path dependency gated the
/// same way - locks exactly as on that OS.
#[test]
fn resolve_locks_target_dependencies_for_every_platform() {
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "app"
version = "0.1.0"

[target.'cfg(os = "{host}")'.dependencies]
fmt = ">=10"

[target.'cfg(os = "{other}")'.dependencies]
spdlog = "^1"
helper = {{ path = "helper" }}
"#,
        host = host_os_value(),
        other = other_os_value(),
    );
    dir.child("cabin.toml").write_str(&manifest).unwrap();
    dir.child("helper/cabin.toml")
        .write_str(
            r#"[package]
name = "helper"
version = "0.1.0"

[dependencies]
zlib = "^1"
"#,
        )
        .unwrap();
    let index = dir.path().join("index");
    write_index_entry_no_source(&index, "fmt", "10.2.1", &"0".repeat(64));
    write_index_entry_no_source(&index, "spdlog", "1.14.1", &"1".repeat(64));
    write_index_entry_no_source(&index, "zlib", "1.3.1", &"2".repeat(64));
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--index-path"])
        .arg(&index)
        .assert()
        .success();
    let lock = std::fs::read_to_string(dir.path().join("cabin.lock")).unwrap();
    for name in ["fmt", "spdlog", "zlib"] {
        assert!(
            lock.contains(&format!("name = \"{name}\"")),
            "{name} must be locked: {lock}"
        );
    }
}

#[test]
fn package_metadata_round_trips_target_field() {
    // `cabin package` writes canonical metadata with the
    // condition preserved as `target` on the rich entry.
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "demo"
version = "0.1.0"

[target.'cfg(os = "{host}")'.dependencies]
fmt = ">=10"
"#,
        host = host_os_value(),
    );
    dir.child("cabin.toml").write_str(&manifest).unwrap();
    let out = dir.path().join("dist");
    cabin()
        .args(["package", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .args(["--output-dir"])
        .arg(&out)
        .assert()
        .success();
    let metadata: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(out.join("demo-0.1.0.json")).unwrap()).unwrap();
    let fmt = &metadata["dependencies"]["fmt"];
    // A target-conditional dep is always serialized in the
    // rich (table) form because the bare form has nowhere
    // to put the predicate.
    assert!(fmt.is_object(), "expected rich table: {fmt}");
    assert_eq!(fmt["version"].as_str().unwrap(), ">=10");
    assert_eq!(fmt["target"], format!(r#"os = "{}""#, host_os_value()));
}

#[test]
fn a_package_alone_cannot_inherit_a_conditional_dependency() {
    let dir = TempDir::new().unwrap();
    let manifest = format!(
        r#"[package]
name = "app"
version = "0.1.0"

[target.'cfg(os = "{host}")'.dependencies]
fmt = {{ workspace = true }}
"#,
        host = host_os_value(),
    );
    dir.child("cabin.toml").write_str(&manifest).unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = stderr_with_wrapping_joined(&assertion);
    let expected = format!(
        r#"takes`fmt`under[target.'cfg(os="{}")'.dependencies]fromitsworkspace"#,
        host_os_value()
    );
    assert!(
        stderr.contains(&expected),
        "expected {expected:?}, got: {stderr}"
    );
}

#[test]
fn invalid_cfg_predicate_is_rejected_with_clear_error() {
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[target.'cfg(host_endian = "little")'.dependencies]
fmt = ">=10"
"#,
        )
        .unwrap();
    let assertion = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("cabin.toml"))
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(
        stderr.contains("invalid target cfg expression in")
            && stderr.contains(r#"unsupported target cfg key "host_endian""#),
        "expected cfg parse error, got: {stderr}",
    );
}

/// A value that looks misspelled is reported on stderr, once for each
/// manifest that has it, in whichever table it stands and however often
/// the command loads it.  It is still compared as written.
#[test]
fn a_misspelled_platform_only_adds_a_warning() {
    let dir = TempDir::new().unwrap();
    let package = |name: &str, tables: &str| {
        dir.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nc-standard = \"c11\"\n{tables}"
            ))
            .unwrap();
    };
    dir.child("cabin.toml")
        .write_str(
            r#"[workspace]
members = ["app", "lib", "tool"]

[target.'cfg(os = "opnebsd")'.toolchain]
cxx = "clang++"

[patch]
fork = { path = "fork" }
"#,
        )
        .unwrap();
    package(
        "app",
        r#"
[target.app]
type = "library"
sources = ["app.c"]

[dependencies]
fork = "0.1"

[target.'cfg(os = "netsbd")'.dev-dependencies]
harness = { path = "../harness" }

[target.'cfg(os = "linxu")'.build-dependencies]
tool = { path = "../tool" }

[target.'cfg(any(os = "solaris", os = "windosw"))'.dependencies]
lib = { path = "../lib" }
tool = { path = "../tool" }

[target.'cfg(os = "linx")'.sources]
app = ["other.c"]

[target.'cfg(os = "macs")'.interface-defines]
app = ["OTHER"]

[target.'cfg(not(os = "frebsd"))'.profile]
defines = ["OTHER"]

[target.'cfg(os = "androdi")'.profile.release]
defines = ["RELEASE"]
"#,
    );
    let flags = r#"
[target.'cfg(os = "windosw")'.profile]
defines = ["OTHER"]
"#;
    package("lib", flags);
    package("harness", flags);
    package("fork", flags);
    package("tool", "");
    let run = |args: &[&str]| {
        let assertion = cabin()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .success();
        let output = assertion.get_output();
        let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
        let warnings: Vec<String> = text(&output.stderr)
            .lines()
            .filter(|line| line.contains("did you mean"))
            .map(str::to_owned)
            .collect();
        (text(&output.stdout), warnings)
    };

    let metadata = ["metadata", "--target", "x86_64-pc-windows-msvc"];
    for (args, dev) in [
        (&["resolve", "--format", "json"][..], false),
        (&["tree"], false),
        (&["explain", "package", "app"], false),
        (&["fetch"], false),
        (&["update"], false),
        (&["-q", "metadata"], false),
        (&metadata, false),
        (&["fetch", "--include-dev"], true),
    ] {
        let (_, warnings) = run(args);
        let expected: Vec<String> = [
            ("the workspace root", "opnebsd", "openbsd"),
            ("package `fork`", "windosw", "windows"),
            ("package `lib`", "windosw", "windows"),
            ("package `app`", "netsbd", "netbsd"),
            ("package `app`", "linxu", "linux"),
            ("package `app`", "windosw", "windows"),
            ("package `app`", "linx", "linux"),
            ("package `app`", "macs", "macos"),
            ("package `app`", "frebsd", "freebsd"),
            ("package `app`", "androdi", "android"),
        ]
        .into_iter()
        .chain(dev.then_some(("package `harness`", "windosw", "windows")))
        .map(|(place, value, meant)| {
            format!(
                r#"cabin: warning: {place}: `os = "{value}"` looks misspelled; did you mean `os = "{meant}"`?"#
            )
        })
        .collect();
        assert_eq!(warnings, expected, "{args:?}");
    }

    // For a Windows target, `windosw` still does not match: `lib` is not an
    // active dependency, and its own define is not set.
    let view: serde_json::Value = serde_json::from_str(&run(&metadata).0).unwrap();
    let dependencies = package_in(&view, "app")["dependencies"].as_array().unwrap();
    let lib = dependencies.iter().find(|d| d["name"] == "lib").unwrap();
    assert_eq!(lib["active"], false, "{lib}");
    assert!(lib["target"].as_str().unwrap().contains("windosw"), "{lib}");
    let flags = &view["toolchain"]["build_flags_per_package"];
    assert_eq!(flags["app"]["defines"], serde_json::json!(["OTHER"]));
    assert_eq!(flags["lib"]["defines"], serde_json::Value::Null, "{flags}");
}

/// Publishing loads the package again from its archive, and one warning is
/// enough for all tables.
#[test]
fn packaging_a_manifest_warns_about_a_misspelled_platform_once() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    dir.child("cabin.toml")
        .write_str(
            r#"[package]
name = "acme/lib"
version = "0.1.0"
license = "MIT"
c-standard = "c11"

[target.lib]
type = "library"
sources = ["lib.c"]

[target.'cfg(any(os = "linx", os = "netsbd"))'.toolchain]
cc = "clang"

[target.'cfg(os = "linx")'.profile]
defines = ["OTHER"]
"#,
        )
        .unwrap();
    dir.child("lib.c").write_str("int lib;\n").unwrap();
    for args in [
        &["package"][..],
        &["publish", "--dry-run"],
        &["publish", "--dry-run", "--no-verify"],
    ] {
        let assertion = cabin()
            .current_dir(dir.path())
            .args(args)
            .assert()
            .success();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        let warnings: Vec<&str> = stderr
            .lines()
            .filter(|line| line.contains("did you mean"))
            .collect();
        let expected = [("linx", "linux"), ("netsbd", "netbsd")].map(|(value, meant)| {
            format!(
                r#"cabin: warning: package `acme/lib`: `os = "{value}"` looks misspelled; did you mean `os = "{meant}"`?"#
            )
        });
        assert_eq!(warnings, expected, "{args:?}");
    }
}
