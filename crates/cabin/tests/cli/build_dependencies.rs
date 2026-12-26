//! End-to-end coverage for `[build-dependencies]`: build-context
//! units for the build machine, beside the target context's.

use super::*;

/// `util` built with feature `loud` returns "HELLO", without it
/// "hello".  `gen` links `util` with `loud` and writes a C source
/// returning `util`'s greeting; `app` links `util` without `loud` and
/// uses `gen` as a build dependency.  `app-generated` compiles that
/// source once `generated` is enabled.
pub(crate) fn write_generator_project(root: &Path) {
    let root = assert_fs::fixture::ChildPath::new(root);
    root.child("util/cabin.toml")
        .write_str(
            r#"[package]
name = "util"
version = "0.1.0"
c-standard = "c11"

[features]
loud = []

[target.util]
type = "library"
sources = ["src/util.c"]
include-dirs = ["include"]

[target.'cfg(feature = "loud")'.profile]
defines = ["UTIL_LOUD=1"]
"#,
        )
        .unwrap();
    root.child("util/include/util.h")
        .write_str("const char *util_greeting(void);\n")
        .unwrap();
    root.child("util/src/util.c")
        .write_str(
            r#"#include <util.h>
#ifdef UTIL_LOUD
const char *util_greeting(void) { return "HELLO"; }
#else
const char *util_greeting(void) { return "hello"; }
#endif
"#,
        )
        .unwrap();
    root.child("gen/cabin.toml")
        .write_str(
            r#"[package]
name = "gen"
version = "0.1.0"
c-standard = "c11"

[dependencies]
util = { path = "../util", features = ["loud"] }

[target.gen]
type = "executable"
sources = ["src/main.c"]
deps = ["util:util"]
"#,
        )
        .unwrap();
    root.child("gen/src/main.c")
        .write_str(
            r#"#include <stdio.h>
#include <util.h>
int main(int argc, char **argv) {
    FILE *out;
    if (argc != 2 || !(out = fopen(argv[1], "w"))) return 1;
    fprintf(out, "const char *generated(void) { return \"%s\"; }\n", util_greeting());
    return fclose(out) != 0;
}
"#,
        )
        .unwrap();
    root.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[features]
generated = []

[dependencies]
util = { path = "../util" }

[build-dependencies]
gen = { path = "../gen" }

[target.app]
type = "executable"
sources = ["src/main.cc"]
deps = ["util:util"]

[target.app-generated]
type = "executable"
sources = ["src/generated_main.cc", "generated/generated.c"]
deps = ["util:util"]
required-features = ["generated"]
"#,
        )
        .unwrap();
    root.child("app/src/main.cc")
        .write_str(
            r#"#include <cstdio>
extern "C" {
#include <util.h>
}
int main() { std::puts(util_greeting()); }
"#,
        )
        .unwrap();
    root.child("app/src/generated_main.cc")
        .write_str(
            r#"#include <cstdio>
extern "C" const char *generated(void);
extern "C" {
#include <util.h>
}
int main() { std::printf("%s %s\n", generated(), util_greeting()); }
"#,
        )
        .unwrap();
}

/// Run the build-context generator `gen` from `build_root` (the
/// directory holding `build-machine/`) to write `app`'s generated
/// source.
pub(crate) fn run_generator(build_root: &Path, project: &Path) {
    let generated = project.join("app/generated/generated.c");
    fs::create_dir_all(generated.parent().unwrap()).unwrap();
    let status = std::process::Command::new(
        build_root
            .join("build-machine/packages/gen")
            .join(host_exe("gen")),
    )
    .arg(&generated)
    .status()
    .unwrap();
    assert!(status.success());
    let source = fs::read_to_string(&generated).unwrap();
    assert!(
        source.contains("\"HELLO\""),
        "the build context's util must have `loud`: {source}"
    );
}

/// One source, `util.c`, builds in both contexts with different
/// features, and the build context's generator runs on the build
/// machine to feed the target context.
#[test]
fn build_dependencies_build_for_the_build_machine_with_their_own_features() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_generator_project(dir.path());
    let app = dir.path().join("app");
    cabin().current_dir(&app).arg("build").assert().success();
    let profile_dir = app.join("build/dev");
    assert!(
        profile_dir
            .join("build-machine/packages/util")
            .join(host_static_lib("util"))
            .is_file()
    );
    assert!(
        !profile_dir.join("build-machine/packages/app").exists(),
        "only build dependencies have build-context units"
    );
    let output = std::process::Command::new(profile_dir.join("packages/app").join(host_exe("app")))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "hello");

    run_generator(&profile_dir, dir.path());
    cabin()
        .current_dir(&app)
        .args(["build", "--features", "generated"])
        .assert()
        .success();
    let output = std::process::Command::new(
        profile_dir
            .join("packages/app")
            .join(host_exe("app-generated")),
    )
    .output()
    .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "HELLO hello"
    );
}

/// `tools` has a helper library, the generator `gen` that links it,
/// an executable `broken` that does not compile, a feature-gated
/// executable `gated`, and a test.  `app`'s build-dependency entry on
/// `tools` lists `targets`.
fn write_targeted_tools_project(root: &Path, targets: &str) {
    let root = assert_fs::fixture::ChildPath::new(root);
    root.child("tools/cabin.toml")
        .write_str(
            r#"[package]
name = "tools"
version = "0.1.0"
c-standard = "c11"

[features]
extra = []

[target.helper]
type = "library"
sources = ["src/helper.c"]

[target.gen]
type = "executable"
sources = ["src/gen.c"]
deps = ["helper"]

[target.broken]
type = "executable"
sources = ["src/broken.c"]

[target.gated]
type = "executable"
sources = ["src/gen.c"]
deps = ["helper"]
required-features = ["extra"]

[target.tools_test]
type = "test"
sources = ["src/gen.c"]
deps = ["helper"]
"#,
        )
        .unwrap();
    root.child("tools/src/helper.c")
        .write_str("int helper(void) { return 0; }\n")
        .unwrap();
    root.child("tools/src/gen.c")
        .write_str("int helper(void);\nint main(void) { return helper(); }\n")
        .unwrap();
    root.child("tools/src/broken.c")
        .write_str("this is not C\n")
        .unwrap();
    root.child("app/cabin.toml")
        .write_str(&format!(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
tools = {{ path = "../tools", targets = {targets} }}

[target.app]
type = "executable"
sources = ["src/main.c"]
"#
        ))
        .unwrap();
    root.child("app/src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
}

/// `targets` narrows the build machine to the listed targets and what
/// they link: `broken` would fail the build if it were built.
#[test]
fn build_dependency_targets_select_what_the_build_machine_builds() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_targeted_tools_project(dir.path(), r#"["gen"]"#);
    let app = dir.path().join("app");
    cabin().current_dir(&app).arg("build").assert().success();
    let tools = app.join("build/dev/build-machine/packages/tools");
    assert!(tools.join(host_exe("gen")).is_file());
    assert!(tools.join(host_static_lib("helper")).is_file());
    assert!(!tools.join(host_exe("broken")).exists());
}

/// `app` reaches `mid` through a normal edge (target context) or a
/// build edge (build context), and both reach `tools` as a build
/// dependency: `app` lists `gen`, `mid` lists the C++ tool `gen2` or
/// omits `targets`.  The build machine builds the union, plus the
/// default targets when an edge omits `targets`.
#[test]
fn build_dependency_targets_union_across_edges() {
    require_c_and_cxx_build_tools();
    for (via_build_edge, mid_targets, defaults) in [
        (false, r#", targets = ["gen2"]"#, false),
        (false, "", true),
        (true, r#", targets = ["gen2"]"#, false),
        (true, "", true),
    ] {
        let dir = TempDir::new().unwrap();
        write_targeted_tools_project(dir.path(), r#"["gen"]"#);
        let root = assert_fs::fixture::ChildPath::new(dir.path());
        let tools = std::fs::read_to_string(root.child("tools/cabin.toml").path()).unwrap();
        root.child("tools/cabin.toml")
            .write_str(&format!(
                r#"{tools}
[target.gen2]
type = "executable"
sources = ["src/gen2.cc"]
cxx-standard = "c++17"
"#
            ))
            .unwrap();
        root.child("tools/src/gen2.cc")
            .write_str("#include <string>\nint main() { return std::string(\"x\").size() == 1 ? 0 : 1; }\n")
            .unwrap();
        // The default targets include `broken`: make it build.
        root.child("tools/src/broken.c")
            .write_str("int main(void) { return 0; }\n")
            .unwrap();
        root.child("mid/cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "mid"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
tools = {{ path = "../tools"{mid_targets} }}

[target.mid]
type = "library"
sources = ["src/mid.c"]
"#
            ))
            .unwrap();
        root.child("mid/src/mid.c")
            .write_str("int mid(void) { return 0; }\n")
            .unwrap();
        let app_manifest = std::fs::read_to_string(root.child("app/cabin.toml").path()).unwrap();
        let app_manifest = if via_build_edge {
            app_manifest.replace(
                "[build-dependencies]",
                "[build-dependencies]\nmid = { path = \"../mid\" }",
            )
        } else {
            app_manifest
                .replace(
                    "[build-dependencies]",
                    r#"[dependencies]
mid = { path = "../mid" }

[build-dependencies]"#,
                )
                .replace(
                    "sources = [\"src/main.c\"]",
                    "sources = [\"src/main.c\"]\ndeps = [\"mid\"]",
                )
        };
        root.child("app/cabin.toml")
            .write_str(&app_manifest)
            .unwrap();
        let app = dir.path().join("app");
        cabin().current_dir(&app).arg("build").assert().success();
        let built = app.join("build/dev/build-machine/packages/tools");
        assert!(built.join(host_exe("gen")).is_file());
        assert!(built.join(host_exe("gen2")).is_file());
        assert_eq!(
            built.join(host_exe("broken")).exists(),
            defaults,
            "{via_build_edge} {mid_targets:?}"
        );
    }
}

/// `cabin metadata` reports a build-dependency entry's `targets`.
#[test]
fn metadata_reports_build_dependency_targets() {
    let dir = TempDir::new().unwrap();
    write_targeted_tools_project(dir.path(), r#"["gen", "helper"]"#);
    let output = cabin()
        .args(["metadata", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let app = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "app")
        .unwrap();
    assert_eq!(
        app["dependencies"][0]["targets"],
        serde_json::json!(["gen", "helper"])
    );
}

#[test]
fn build_dependency_targets_reject_targets_the_build_machine_cannot_build() {
    require_c_and_cxx_build_tools();
    for (targets, expected) in [
        (r#"["nope"]"#, "has no target `nope`"),
        (r#"["tools_test"]"#, "names the test target `tools_test`"),
        (r#"["gated"]"#, "requires the features [extra]"),
    ] {
        let dir = TempDir::new().unwrap();
        write_targeted_tools_project(dir.path(), targets);
        let assertion = cabin()
            .current_dir(dir.path().join("app"))
            .arg("build")
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
        assert!(stderr.contains(expected), "{targets}: {stderr}");
    }
}

/// Two projects require different versions of one registry build tool
/// and share an artifact cache: each builds and runs its own version.
#[test]
fn two_projects_build_two_versions_of_one_build_tool() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    assert_fs::fixture::ChildPath::new(index.join("config.json"))
        .write_str("{\"schema\":2,\"kind\":\"file-registry\",\"packages\":\"packages\",\"archives\":\"archives\"}\n")
        .unwrap();
    let mut versions = Vec::new();
    for major in ["1", "2"] {
        let version = format!("{major}.0.0");
        let checksum = make_archive(
            &index.join(format!("archives/gen/gen-{version}.zip")),
            &[
                (
                    "cabin.toml",
                    &format!(
                        r#"[package]
name = "gen"
version = "{version}"
license = "MIT"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#
                    ),
                ),
                (
                    "src/main.c",
                    &format!(
                        "#include <stdio.h>\nint main(void) {{ puts(\"{major}\"); return 0; }}\n"
                    ),
                ),
            ],
        );
        let revision = &checksum[..16];
        versions.push(format!(
            "\"{version}\": {{\"license\": \"MIT\", \"dependencies\": {{}}, \"yanked\": false, \"revision\": \"{revision}\", \"revisions\": {{\"{revision}\": {{\"checksum\": \"sha256:{checksum}\", \"published-at\": \"2026-01-01T00:00:00Z\", \"source\": {{\"type\": \"archive\", \"path\": \"../archives/gen/gen-{version}.zip\", \"format\": \"zip\"}}}}}}}}"
        ));
    }
    assert_fs::fixture::ChildPath::new(index.join("packages/gen.json"))
        .write_str(&format!(
            "{{\"schema\": 1, \"name\": \"gen\", \"versions\": {{{}}}}}\n",
            versions.join(", ")
        ))
        .unwrap();
    for major in ["1", "2"] {
        let proj = assert_fs::fixture::ChildPath::new(dir.path().join(format!("proj{major}")));
        proj.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
gen = "{major}.0.0"

[target.app]
type = "executable"
sources = ["src/main.c"]
"#
            ))
            .unwrap();
        proj.child("src/main.c")
            .write_str("int main(void) { return 0; }\n")
            .unwrap();
        cabin()
            .current_dir(proj.path())
            .args(["build", "--index-path"])
            .arg(&index)
            .arg("--cache-dir")
            .arg(dir.path().join("cache"))
            .assert()
            .success();
    }
    for major in ["1", "2"] {
        let tool = dir
            .path()
            .join(format!("proj{major}/build/dev/build-machine/packages/gen"))
            .join(host_exe("gen"));
        let output = std::process::Command::new(&tool).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), major);
    }
}

/// A build tool and the target program are separate link/runtime
/// domains: each may contain a native identity once.
#[test]
fn links_uniqueness_applies_per_context() {
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    for name in ["za", "zb"] {
        root.child(format!("{name}/cabin.toml"))
            .write_str(&format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
c-standard = "c11"

[target.{name}]
type = "library"
sources = ["src/z.c"]
links = "z"
"#
            ))
            .unwrap();
    }
    root.child("gen/cabin.toml")
        .write_str(
            r#"[package]
name = "gen"
version = "0.1.0"

[dependencies]
zb = { path = "../zb" }
"#,
        )
        .unwrap();
    let app_manifest = |extra: &str| {
        format!(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
za = {{ path = "../za" }}
{extra}
[build-dependencies]
gen = {{ path = "../gen" }}
"#
        )
    };
    root.child("app/cabin.toml")
        .write_str(&app_manifest(""))
        .unwrap();
    cabin()
        .current_dir(dir.path().join("app"))
        .arg("fetch")
        .assert()
        .success();

    root.child("app/cabin.toml")
        .write_str(&app_manifest("zb = { path = \"../zb\" }\n"))
        .unwrap();
    cabin()
        .current_dir(dir.path().join("app"))
        .arg("fetch")
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "native library \"z\" is claimed by multiple packages",
        ));
}

/// A registry build dependency links in the build context even when
/// no local package is built there: its `links` claims never meet the
/// target context's.
#[test]
fn registry_build_dependencies_claim_links_in_their_own_context() {
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    for (name, deps, links) in [
        ("gen", r#""miniz": ">=1""#, ""),
        (
            "miniz",
            "",
            r#", "standards": { "targets": { "miniz": {} } }, "links": { "miniz": "z" }"#,
        ),
        (
            "zlib",
            "",
            r#", "standards": { "targets": { "zlib": {} } }, "links": { "zlib": "z" }"#,
        ),
    ] {
        assert_fs::fixture::ChildPath::new(index.join(format!("{name}.json")))
            .write_str(&format!(
                r#"{{
  "schema": 1,
  "name": "{name}",
  "versions": {{
    "1.0.0": {{ "license": "MIT", "dependencies": {{ {deps} }}, "yanked": false{links} }}
  }}
}}"#
            ))
            .unwrap();
    }
    assert_fs::fixture::ChildPath::new(dir.path().join("app/cabin.toml"))
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
zlib = ">=1"

[build-dependencies]
gen = ">=1"
"#,
        )
        .unwrap();
    cabin()
        .args(["resolve", "--manifest-path"])
        .arg(dir.path().join("app/cabin.toml"))
        .arg("--index-path")
        .arg(&index)
        .assert()
        .success();
}

/// A registry package used only as a build dependency joins the
/// lockfile and the vendor directory, and an offline build from that
/// directory builds it for the build machine.
#[test]
fn registry_build_dependencies_are_locked_vendored_and_built_offline() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let index = dir.path().join("index");
    assert_fs::fixture::ChildPath::new(index.join("config.json"))
        .write_str("{\"schema\":2,\"kind\":\"file-registry\",\"packages\":\"packages\",\"archives\":\"archives\"}\n")
        .unwrap();
    let checksum = make_archive(
        &index.join("archives/gen/gen-1.0.0.zip"),
        &[
            (
                "cabin.toml",
                r#"[package]
name = "gen"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#,
            ),
            ("src/main.c", "int main(void) { return 0; }\n"),
        ],
    );
    let revision = &checksum[..16];
    assert_fs::fixture::ChildPath::new(index.join("packages/gen.json"))
        .write_str(&format!(
            "{{\"schema\": 1, \"name\": \"gen\", \"versions\": {{\"1.0.0\": {{\"license\": \"MIT\", \"dependencies\": {{}}, \"yanked\": false, \"revision\": \"{revision}\", \"revisions\": {{\"{revision}\": {{\"checksum\": \"sha256:{checksum}\", \"published-at\": \"2026-01-01T00:00:00Z\", \"source\": {{\"type\": \"archive\", \"path\": \"../archives/gen/gen-1.0.0.zip\", \"format\": \"zip\"}}}}}}}}}}}}\n"
        ))
        .unwrap();
    let proj = assert_fs::fixture::ChildPath::new(dir.path().join("proj"));
    proj.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
gen = "1.0.0"

[target.app]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    proj.child("src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();

    cabin()
        .current_dir(proj.path())
        .args(["vendor", "vendor", "--index-path"])
        .arg(&index)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .success();
    let lockfile = fs::read_to_string(proj.path().join("cabin.lock")).unwrap();
    assert!(lockfile.contains("name = \"gen\""), "{lockfile}");
    assert!(proj.path().join("vendor/packages/gen.json").is_file());

    fs::remove_dir_all(&index).unwrap();
    cabin()
        .current_dir(proj.path())
        .args(["build", "--offline", "--locked", "--index-path", "vendor"])
        .arg("--cache-dir")
        .arg(dir.path().join("vendor-cache"))
        .assert()
        .success();
    assert!(
        proj.path()
            .join("build/dev/build-machine/packages/gen")
            .join(host_exe("gen"))
            .is_file()
    );
}

/// A published package's build dependencies reach its index entry,
/// and a consumer resolves, locks, and vendors them with its normal
/// ones.
#[test]
fn a_published_package_brings_its_build_dependencies() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    let publish = |name: &str, manifest: &str, source: &str| {
        let root = assert_fs::fixture::ChildPath::new(dir.path().join(name));
        root.child("cabin.toml").write_str(manifest).unwrap();
        root.child("src/main.c").write_str(source).unwrap();
        cabin()
            .args(["publish", "--no-verify", "--manifest-path"])
            .arg(root.path().join("cabin.toml"))
            .arg("--registry-dir")
            .arg(&registry)
            .assert()
            .success();
    };
    publish(
        "gen",
        r#"[package]
name = "acme/gen"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#,
        "int main(void) { return 0; }\n",
    );
    publish(
        "lib",
        r#"[package]
name = "acme/lib"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[build-dependencies]
"acme/gen" = "^1"

[target.lib]
type = "library"
sources = ["src/main.c"]
"#,
        "int lib_value(void) { return 7; }\n",
    );
    let entry = fs::read_to_string(registry.join("packages/acme/lib.json")).unwrap();
    assert!(entry.contains("\"build-dependencies\""), "{entry}");

    let app = assert_fs::fixture::ChildPath::new(dir.path().join("app"));
    app.child("cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
"acme/lib" = "^1"

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["acme/lib"]
"#,
        )
        .unwrap();
    app.child("src/main.c")
        .write_str("int lib_value(void);\nint main(void) { return lib_value() == 7 ? 0 : 1; }\n")
        .unwrap();
    cabin()
        .current_dir(app.path())
        .args(["build", "--index-path"])
        .arg(&registry)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .success();
    let lockfile = fs::read_to_string(app.path().join("cabin.lock")).unwrap();
    assert!(
        lockfile.contains("name = \"acme/gen\"\nversion = \"1.0.0\""),
        "{lockfile}"
    );
    assert!(
        lockfile.contains("dependencies = [\"acme/gen\"]"),
        "{lockfile}"
    );

    // The vendored index keeps the edge: an offline build resolves the
    // same graph from it.
    cabin()
        .current_dir(app.path())
        .args(["vendor", "vendor", "--index-path"])
        .arg(&registry)
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .assert()
        .success();
    assert!(app.path().join("vendor/packages/acme/gen.json").is_file());
    fs::remove_dir_all(&registry).unwrap();
    cabin()
        .current_dir(app.path())
        .args(["build", "--offline", "--locked", "--index-path", "vendor"])
        .arg("--cache-dir")
        .arg(dir.path().join("vendor-cache"))
        .assert()
        .success();
}

/// A published package's optional build dependency is resolved,
/// locked, and built for the build machine only when a feature of the
/// package enables it: until then it need not exist in the registry.
#[test]
fn a_published_packages_optional_build_dependency_follows_its_feature() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let registry = dir.path().join("registry");
    let publish = |name: &str, manifest: &str, source: &str| {
        let root = assert_fs::fixture::ChildPath::new(dir.path().join(name));
        root.child("cabin.toml").write_str(manifest).unwrap();
        root.child("src/main.c").write_str(source).unwrap();
        cabin()
            .args(["publish", "--no-verify", "--manifest-path"])
            .arg(root.path().join("cabin.toml"))
            .arg("--registry-dir")
            .arg(&registry)
            .assert()
            .success();
    };
    publish(
        "lib",
        r#"[package]
name = "acme/lib"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[features]
codegen = ["dep:acme/gen"]

[build-dependencies]
"acme/gen" = { version = "^1", optional = true }

[target.lib]
type = "library"
sources = ["src/main.c"]
"#,
        "int lib_value(void) { return 7; }\n",
    );

    let app = assert_fs::fixture::ChildPath::new(dir.path().join("app"));
    let write_app = |lib: &str| {
        app.child("cabin.toml")
            .write_str(&format!(
                r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[dependencies]
"acme/lib" = {lib}

[target.app]
type = "executable"
sources = ["src/main.c"]
deps = ["acme/lib"]
"#
            ))
            .unwrap();
    };
    app.child("src/main.c")
        .write_str("int lib_value(void);\nint main(void) { return lib_value() == 7 ? 0 : 1; }\n")
        .unwrap();
    let build = || {
        let mut cmd = cabin();
        cmd.current_dir(app.path())
            .args(["build", "--index-path"])
            .arg(&registry)
            .arg("--cache-dir")
            .arg(dir.path().join("cache"));
        cmd.assert()
    };
    let lockfile = || fs::read_to_string(app.path().join("cabin.lock")).unwrap();

    let without = r#""^1""#;
    write_app(without);
    build().success();
    assert!(!lockfile().contains("acme/gen"), "{}", lockfile());
    assert!(!app.path().join("build/dev/build-machine").exists());

    write_app(r#"{ version = "^1", features = ["codegen"] }"#);
    build()
        .failure()
        .stderr(predicate::str::contains("acme/gen"));

    publish(
        "gen",
        r#"[package]
name = "acme/gen"
version = "1.0.0"
license = "MIT"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#,
        "int main(void) { return 0; }\n",
    );
    build().success();
    assert!(
        lockfile().contains("dependencies = [\"acme/gen\"]"),
        "{}",
        lockfile()
    );
    assert!(app.path().join("build/dev/build-machine").is_dir());

    // The pin outlives a build without the feature.
    let lock = lockfile();
    write_app(without);
    build().success();
    assert_eq!(lockfile(), lock);
}

/// The command of the link edge whose output path ends with `tail`.
pub(crate) fn link_program(ninja: &str, tail: &str) -> String {
    let needle = format!("{}: link_executable ", host_path(tail));
    let mut lines = ninja.lines();
    lines
        .find(|line| line.starts_with("build ") && line.contains(&needle))
        .unwrap_or_else(|| panic!("no link edge for {tail}: {ninja}"));
    let command = lines
        .take_while(|line| !line.is_empty())
        .find_map(|line| line.strip_prefix("  command = "))
        .unwrap();
    program_from_command(command)
}

/// Each build-machine executable links with the driver its own closure
/// needs - a C tool with the C driver, a C tool that links a C++
/// library with the C++ driver - and the C program stays on the C
/// driver.  The project and build directories contain spaces.
#[test]
fn build_machine_executables_pick_the_link_driver_their_closure_needs() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path().join("a project"));
    root.child("tools/cabin.toml")
        .write_str(
            r#"[package]
name = "tools"
version = "0.1.0"
c-standard = "c11"
cxx-standard = "c++17"

[target.chelp]
type = "library"
sources = ["src/chelp.c"]

[target.cgen]
type = "executable"
sources = ["src/cgen.c"]
deps = ["chelp"]

[target.cxxhelp]
type = "library"
sources = ["src/cxxhelp.cc"]
interface-c-standard = "c11"

[target.cxxgen]
type = "executable"
sources = ["src/cxxgen.c"]
deps = ["cxxhelp"]
"#,
        )
        .unwrap();
    root.child("tools/src/chelp.c")
        .write_str("int chelp(void) { return 0; }\n")
        .unwrap();
    root.child("tools/src/cgen.c")
        .write_str("int chelp(void);\nint main(void) { return chelp(); }\n")
        .unwrap();
    root.child("tools/src/cxxhelp.cc")
        .write_str("#include <string>\nextern \"C\" int cxxhelp(void) { return static_cast<int>(std::string(\"x\").size()) - 1; }\n")
        .unwrap();
    root.child("tools/src/cxxgen.c")
        .write_str("int cxxhelp(void);\nint main(void) { return cxxhelp(); }\n")
        .unwrap();
    root.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
tools = { path = "../tools" }

[target.app]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    root.child("app/src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    let manifest = root.path().join("app/cabin.toml");
    let build_dir = root.path().join("build dir");
    cabin()
        .args(["build", "--manifest-path"])
        .arg(&manifest)
        .arg("--build-dir")
        .arg(&build_dir)
        .assert()
        .success();

    let detected = &run_metadata(&manifest)["toolchain"]["detected"];
    let cc = detected["cc"]["path"].as_str().unwrap();
    let cxx = detected["cxx"]["path"].as_str().unwrap();
    let ninja = fs::read_to_string(build_dir.join("dev/build.ninja")).unwrap();
    let tools = "build-machine/packages/tools";
    assert_eq!(
        link_program(&ninja, &format!("{tools}/{}", host_exe("cgen"))),
        cc
    );
    assert_eq!(
        link_program(&ninja, &format!("{tools}/{}", host_exe("cxxgen"))),
        cxx
    );
    assert_eq!(
        link_program(&ninja, &format!("packages/app/{}", host_exe("app"))),
        cc
    );
    for exe in ["cgen", "cxxgen"] {
        let status =
            std::process::Command::new(build_dir.join("dev").join(tools).join(host_exe(exe)))
                .status()
                .unwrap();
        assert!(status.success(), "{exe}");
    }
}

/// A build tool that fails to compile fails the build, and the
/// failure names the build-machine unit.
#[test]
fn a_build_machine_compile_failure_fails_the_build() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    let root = assert_fs::fixture::ChildPath::new(dir.path());
    root.child("gen/cabin.toml")
        .write_str(
            r#"[package]
name = "gen"
version = "0.1.0"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    root.child("gen/src/main.c")
        .write_str("this is not C\n")
        .unwrap();
    root.child("app/cabin.toml")
        .write_str(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
gen = { path = "../gen" }

[target.app]
type = "executable"
sources = ["src/main.c"]
"#,
        )
        .unwrap();
    root.child("app/src/main.c")
        .write_str("int main(void) { return 0; }\n")
        .unwrap();
    let output = cabin()
        .current_dir(dir.path().join("app"))
        .arg("build")
        .assert()
        .failure()
        .get_output()
        .clone();
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Ninja may print the `FAILED:` output with either separator.
    assert!(
        shown
            .replace('\\', "/")
            .contains("build-machine/packages/gen"),
        "{shown}"
    );
}
