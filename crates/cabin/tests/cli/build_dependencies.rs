//! End-to-end coverage for `[build-dependencies]`: build-context
//! units for the build machine, beside the target context's.

use super::*;

/// The configuration of a file registry, which keeps its index entries
/// apart from its archives.
const REGISTRY_CONFIG: &str =
    r#"{"schema":2,"kind":"file-registry","packages":"packages","archives":"archives"}"#;

/// Write the C program `app`, which uses no package but the build
/// dependency that `entry` declares.
fn write_app(app: &Path, entry: &str) {
    write(
        app,
        "cabin.toml",
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"
c-standard = "c11"

[build-dependencies]
{entry}

[target.app]
type = "executable"
sources = ["src/main.c"]
"#
        ),
    );
    write(app, "src/main.c", "int main(void) { return 0; }\n");
}

/// The manifest of `package`, which holds the C program `gen`.
fn gen_manifest(package: &str, version: &str) -> String {
    format!(
        r#"[package]
name = "{package}"
version = "{version}"
license = "MIT"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#
    )
}

/// Archive the package `gen` in the file registry at `index` and return
/// the archive's checksum.
fn archive_gen(index: &Path, version: &str, source: &str) -> String {
    make_archive(
        &index.join(format!("archives/gen/gen-{version}.zip")),
        &[
            ("cabin.toml", &gen_manifest("gen", version)),
            ("src/main.c", source),
        ],
    )
}

/// The source of a C program that uses the library of `acme/lib`.
const CALLS_LIB: &str =
    "int lib_value(void);\nint main(void) { return lib_value() == 7 ? 0 : 1; }\n";

/// Write the manifest of the C program `app`, which uses the library of
/// `acme/lib`, its dependency with the requirement `lib`.
fn write_app_manifest(app: &Path, lib: &str) {
    write(
        app,
        "cabin.toml",
        &format!(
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
        ),
    );
}

/// Publish the package of one C source to the registry `<dir>/registry`.
fn publish(dir: &Path, name: &str, manifest: &str, source: &str) {
    let package = dir.join(name);
    write(&package, "cabin.toml", manifest);
    write(&package, "src/main.c", source);
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(package.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(dir.join("registry"))
        .assert()
        .success();
}

/// `cabin <args>` in `project`, with its packages from `index` and their
/// archives in `cache`.
fn cabin_with_index(project: &Path, args: &[&str], index: &Path, cache: &Path) -> Command {
    let mut command = cabin();
    command
        .current_dir(project)
        .args(args)
        .arg("--index-path")
        .arg(index)
        .arg("--cache-dir")
        .arg(cache);
    command
}

/// `util` built with feature `loud` returns "HELLO", without it
/// "hello".  `gen` links `util` with `loud` and writes a C source
/// returning `util`'s greeting; `app` links `util` without `loud` and
/// uses `gen` as a build dependency.  `app-generated` compiles that
/// source once `generated` is enabled.
pub(crate) fn write_generator_project(root: &Path) {
    write(
        root,
        "util/cabin.toml",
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
    );
    write(
        root,
        "util/include/util.h",
        "const char *util_greeting(void);\n",
    );
    write(
        root,
        "util/src/util.c",
        r#"#include <util.h>
#ifdef UTIL_LOUD
const char *util_greeting(void) { return "HELLO"; }
#else
const char *util_greeting(void) { return "hello"; }
#endif
"#,
    );
    write(
        root,
        "gen/cabin.toml",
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
    );
    write(
        root,
        "gen/src/main.c",
        r#"#include <stdio.h>
#include <util.h>
int main(int argc, char **argv) {
    FILE *out;
    if (argc != 2 || !(out = fopen(argv[1], "w"))) return 1;
    fprintf(out, "const char *generated(void) { return \"%s\"; }\n", util_greeting());
    return fclose(out) != 0;
}
"#,
    );
    write(
        root,
        "app/cabin.toml",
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
    );
    write(
        root,
        "app/src/main.cc",
        r#"#include <cstdio>
extern "C" {
#include <util.h>
}
int main() { std::puts(util_greeting()); }
"#,
    );
    write(
        root,
        "app/src/generated_main.cc",
        r#"#include <cstdio>
extern "C" const char *generated(void);
extern "C" {
#include <util.h>
}
int main() { std::printf("%s %s\n", generated(), util_greeting()); }
"#,
    );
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
    write(
        root,
        "tools/cabin.toml",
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
    );
    write(
        root,
        "tools/src/helper.c",
        "int helper(void) { return 0; }\n",
    );
    write(
        root,
        "tools/src/gen.c",
        "int helper(void);\nint main(void) { return helper(); }\n",
    );
    write(root, "tools/src/broken.c", "this is not C\n");
    write_app(
        &root.join("app"),
        &format!(r#"tools = {{ path = "../tools", targets = {targets} }}"#),
    );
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
        let root = dir.path();
        let tools = fs::read_to_string(root.join("tools/cabin.toml")).unwrap();
        write(
            root,
            "tools/cabin.toml",
            &format!(
                r#"{tools}
[target.gen2]
type = "executable"
sources = ["src/gen2.cc"]
cxx-standard = "c++17"
"#
            ),
        );
        write(
            root,
            "tools/src/gen2.cc",
            "#include <string>\nint main() { return std::string(\"x\").size() == 1 ? 0 : 1; }\n",
        );
        // The default targets include `broken`: make it build.
        write(root, "tools/src/broken.c", "int main(void) { return 0; }\n");
        write(
            root,
            "mid/cabin.toml",
            &format!(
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
            ),
        );
        write(root, "mid/src/mid.c", "int mid(void) { return 0; }\n");
        let app_manifest = fs::read_to_string(root.join("app/cabin.toml")).unwrap();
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
        write(root, "app/cabin.toml", &app_manifest);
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
    let metadata = run_metadata(&dir.path().join("app/cabin.toml"));
    assert_eq!(
        package_in(&metadata, "app")["dependencies"][0]["targets"],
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
    write(&index, "config.json", REGISTRY_CONFIG);
    let versions = ["1", "2"].map(|major| {
        let version = format!("{major}.0.0");
        let source =
            format!("#include <stdio.h>\nint main(void) {{ puts(\"{major}\"); return 0; }}\n");
        let checksum = archive_gen(&index, &version, &source);
        let revision = &checksum[..16];
        format!(
            r#"
    "{version}": {{
      "license": "MIT",
      "dependencies": {{}},
      "yanked": false,
      "revision": "{revision}",
      "revisions": {{
        "{revision}": {{
          "checksum": "sha256:{checksum}",
          "published-at": "2026-01-01T00:00:00Z",
          "source": {{ "type": "archive", "path": "../archives/gen/gen-{version}.zip", "format": "zip" }}
        }}
      }}
    }}"#
        )
    });
    let versions = versions.join(",");
    write(
        &index,
        "packages/gen.json",
        &format!(r#"{{ "schema": 1, "name": "gen", "versions": {{{versions} }} }}"#),
    );
    for major in ["1", "2"] {
        let project = dir.path().join(format!("proj{major}"));
        write_app(&project, &format!(r#"gen = "{major}.0.0""#));
        cabin_with_index(&project, &["build"], &index, &dir.path().join("cache"))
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
    let root = dir.path();
    for name in ["za", "zb"] {
        write(
            root,
            &format!("{name}/cabin.toml"),
            &format!(
                r#"[package]
name = "{name}"
version = "0.1.0"
c-standard = "c11"

[target.{name}]
type = "library"
sources = ["src/z.c"]
links = "z"
"#
            ),
        );
    }
    write(
        root,
        "gen/cabin.toml",
        r#"[package]
name = "gen"
version = "0.1.0"

[dependencies]
zb = { path = "../zb" }
"#,
    );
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
    write(root, "app/cabin.toml", &app_manifest(""));
    cabin()
        .current_dir(dir.path().join("app"))
        .arg("fetch")
        .assert()
        .success();

    write(
        root,
        "app/cabin.toml",
        &app_manifest("zb = { path = \"../zb\" }\n"),
    );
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
        write(
            &index,
            &format!("{name}.json"),
            &format!(
                r#"{{
  "schema": 1,
  "name": "{name}",
  "versions": {{
    "1.0.0": {{ "license": "MIT", "dependencies": {{ {deps} }}, "yanked": false{links} }}
  }}
}}"#
            ),
        );
    }
    write(
        dir.path(),
        "app/cabin.toml",
        r#"[package]
name = "app"
version = "0.1.0"

[dependencies]
zlib = ">=1"

[build-dependencies]
gen = ">=1"
"#,
    );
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
    write(&index, "config.json", REGISTRY_CONFIG);
    let checksum = archive_gen(&index, "1.0.0", "int main(void) { return 0; }\n");
    write_index_entry(
        &index.join("packages"),
        "gen",
        "1.0.0",
        "{}",
        &checksum,
        "../archives/gen/gen-1.0.0.zip",
    );
    let project = dir.path().join("proj");
    write_app(&project, r#"gen = "1.0.0""#);

    let cache = dir.path().join("cache");
    cabin_with_index(&project, &["vendor", "vendor"], &index, &cache)
        .assert()
        .success();
    let lockfile = fs::read_to_string(project.join("cabin.lock")).unwrap();
    assert!(lockfile.contains("name = \"gen\""), "{lockfile}");
    assert!(project.join("vendor/packages/gen.json").is_file());

    fs::remove_dir_all(&index).unwrap();
    cabin_with_index(
        &project,
        &["build", "--offline", "--locked"],
        Path::new("vendor"),
        &dir.path().join("vendor-cache"),
    )
    .assert()
    .success();
    assert!(
        project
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
    publish(
        dir.path(),
        "gen",
        &gen_manifest("acme/gen", "1.0.0"),
        "int main(void) { return 0; }\n",
    );
    publish(
        dir.path(),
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

    let app = &dir.path().join("app");
    write_app_manifest(app, r#""^1""#);
    write(app, "src/main.c", CALLS_LIB);
    let cache = dir.path().join("cache");
    cabin_with_index(app, &["build"], &registry, &cache)
        .assert()
        .success();
    let lockfile = fs::read_to_string(app.join("cabin.lock")).unwrap();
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
    cabin_with_index(app, &["vendor", "vendor"], &registry, &cache)
        .assert()
        .success();
    assert!(app.join("vendor/packages/acme/gen.json").is_file());
    fs::remove_dir_all(&registry).unwrap();
    cabin_with_index(
        app,
        &["build", "--offline", "--locked"],
        Path::new("vendor"),
        &dir.path().join("vendor-cache"),
    )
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
    publish(
        dir.path(),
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

    let app = &dir.path().join("app");
    write(app, "src/main.c", CALLS_LIB);
    let cache = dir.path().join("cache");
    let build = || cabin_with_index(app, &["build"], &registry, &cache).assert();
    let lockfile = || fs::read_to_string(app.join("cabin.lock")).unwrap();

    let without = r#""^1""#;
    write_app_manifest(app, without);
    build().success();
    assert!(!lockfile().contains("acme/gen"), "{}", lockfile());
    assert!(!app.join("build/dev/build-machine").exists());

    write_app_manifest(app, r#"{ version = "^1", features = ["codegen"] }"#);
    build()
        .failure()
        .stderr(predicate::str::contains("acme/gen"));

    publish(
        dir.path(),
        "gen",
        &gen_manifest("acme/gen", "1.0.0"),
        "int main(void) { return 0; }\n",
    );
    build().success();
    assert!(
        lockfile().contains("dependencies = [\"acme/gen\"]"),
        "{}",
        lockfile()
    );
    assert!(app.join("build/dev/build-machine").is_dir());

    // The pin outlives a build without the feature.
    let lock = lockfile();
    write_app_manifest(app, without);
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
    let root = &dir.path().join("a project");
    write(
        root,
        "tools/cabin.toml",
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
    );
    write(root, "tools/src/chelp.c", "int chelp(void) { return 0; }\n");
    write(
        root,
        "tools/src/cgen.c",
        "int chelp(void);\nint main(void) { return chelp(); }\n",
    );
    write(
        root,
        "tools/src/cxxhelp.cc",
        "#include <string>\nextern \"C\" int cxxhelp(void) { return static_cast<int>(std::string(\"x\").size()) - 1; }\n",
    );
    write(
        root,
        "tools/src/cxxgen.c",
        "int cxxhelp(void);\nint main(void) { return cxxhelp(); }\n",
    );
    write_app(&root.join("app"), r#"tools = { path = "../tools" }"#);
    let manifest = root.join("app/cabin.toml");
    let build_dir = root.join("build dir");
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
    let root = dir.path();
    write(
        root,
        "gen/cabin.toml",
        r#"[package]
name = "gen"
version = "0.1.0"
c-standard = "c11"

[target.gen]
type = "executable"
sources = ["src/main.c"]
"#,
    );
    write(root, "gen/src/main.c", "this is not C\n");
    write_app(&root.join("app"), r#"gen = { path = "../gen" }"#);
    let output = cabin()
        .current_dir(dir.path().join("app"))
        .arg("build")
        .assert()
        .failure()
        .get_output()
        .clone();
    let shown = String::from_utf8_lossy(&output.stderr);
    // Ninja may print the `FAILED:` output with either separator.
    assert!(
        shown
            .replace('\\', "/")
            .contains("build-machine/packages/gen"),
        "{shown}"
    );
}
