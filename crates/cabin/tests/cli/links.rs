//! End-to-end coverage for the per-target `links` native-library
//! identity: the post-resolution uniqueness check across local and
//! registry claimants, its exact feature-resolution scoping, the
//! published index round trip, and the claims of the optional
//! dependencies a transitively-activated fork's features enable.
//! Resolve-level tests need no toolchain; the build-level tests
//! guard on build tools.

use super::*;

use crate::standard_compat::flat_contains;

const COLLISION_PHRASE: &str = "is claimed by multiple packages in the dependency graph";

/// A local C library package claiming `links`.
fn write_claiming_lib(dir: &TempDir, rel: &str, name: &str, links: &str) {
    write(
        dir.path(),
        &format!("{rel}/cabin.toml"),
        &format!(
            r#"[package]
name = "{name}"
version = "0.1.0"

[target.{name}]
type = "library"
sources = ["src/{name}.c"]
c-standard = "c11"
links = "{links}"
"#
        ),
    );
    write(
        dir.path(),
        &format!("{rel}/src/{name}.c"),
        "void f(void) {}\n",
    );
}

/// The program `app`, with `tables` in its manifest.
fn write_c_app(dir: &TempDir, tables: &str) {
    write(
        dir.path(),
        "app/cabin.toml",
        &format!(
            r#"[package]
name = "app"
version = "0.1.0"

{tables}
[target.app]
type = "executable"
sources = ["src/main.c"]
c-standard = "c11"
"#
        ),
    );
    write(
        dir.path(),
        "app/src/main.c",
        "int main(void) { return 0; }\n",
    );
}

/// `name` 1.0.0 in the index beside the app, whose target `claim`, if
/// any, claims `z`.  The loader requires a `standards` row per claiming
/// target.
fn index_package(dir: &TempDir, name: &str, dependencies: &str, claim: Option<&str>) {
    let claim = claim.map_or_else(String::new, |target| {
        format!(
            r#",
      "standards": {{ "targets": {{ "{target}": {{}} }} }},
      "links": {{ "{target}": "z" }}"#
        )
    });
    write(
        dir.path(),
        &format!("index/{name}.json"),
        &format!(
            r#"{{
  "schema": 1,
  "name": "{name}",
  "versions": {{
    "1.0.0": {{
      "license": "MIT",
      "dependencies": {dependencies},
      "yanked": false{claim}
    }}
  }}
}}"#
        ),
    );
}

/// `cabin <args>` on the package or workspace `name`, without an index.
fn cabin_at(dir: &TempDir, name: &str, args: &[&str]) -> Command {
    let mut command = cabin();
    command
        .args(args)
        .arg("--manifest-path")
        .arg(dir.path().join(name).join("cabin.toml"));
    command
}

/// `command` refuses a claim collision, and says each of `phrases`,
/// however wrapped.  Returns its stderr.
fn collides(command: &mut Command, phrases: &[&str]) -> String {
    let output = command.assert().failure().get_output().clone();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    for phrase in [COLLISION_PHRASE].iter().chain(phrases) {
        assert!(
            flat_contains(&stderr, phrase),
            "expected {phrase:?} in: {stderr}"
        );
    }
    stderr
}

/// [`collides`], and says each of `needles` to the letter.
fn collides_saying(command: &mut Command, needles: &[&str]) {
    let stderr = collides(command, &[]);
    for needle in needles {
        assert!(stderr.contains(needle), "expected {needle:?} in: {stderr}");
    }
}

/// Two direct path dependencies claiming the same identity collide,
/// and the diagnostic names the identity and both claimants with
/// package, version, and target.
#[test]
fn direct_local_collision_names_both_claimants() {
    let dir = TempDir::new().unwrap();
    write_claiming_lib(&dir, "zlib", "zlib", "z");
    write_claiming_lib(&dir, "miniz", "miniz", "z");
    write_c_app(
        &dir,
        r#"[dependencies]
zlib = { path = "../zlib" }
miniz = { path = "../miniz" }
"#,
    );

    collides(
        &mut cabin_at(&dir, "app", &["resolve"]),
        &[
            r#"native library "z""#,
            "miniz v0.1.0 (target `miniz`)",
            "zlib v0.1.0 (target `zlib`)",
        ],
    );
}

/// A collision fires through a transitive, private dependency edge:
/// `app -> mid -> leaf` where `leaf` and app's direct dep both claim
/// the same identity.  Native symbol collisions ignore dependency
/// visibility, so the check must too.
#[test]
fn transitive_collision_through_private_dependency_errors() {
    let dir = TempDir::new().unwrap();
    write_claiming_lib(&dir, "leaf", "leaf", "sqlite3");
    write_claiming_lib(&dir, "direct", "direct", "sqlite3");
    write(
        dir.path(),
        "mid/cabin.toml",
        r#"[package]
name = "mid"
version = "0.1.0"

[dependencies]
leaf = { path = "../leaf" }

[target.mid]
type = "library"
sources = ["src/mid.c"]
c-standard = "c11"
deps = ["leaf"]
"#,
    );
    write(dir.path(), "mid/src/mid.c", "void mid(void) {}\n");
    write_c_app(
        &dir,
        r#"[dependencies]
mid = { path = "../mid" }
direct = { path = "../direct" }
"#,
    );

    collides(
        &mut cabin_at(&dir, "app", &["resolve"]),
        &["leaf v0.1.0", "direct v0.1.0"],
    );
}

/// Two registry packages whose index entries claim the same identity
/// collide at resolution time - no archive download involved (the
/// entries carry no `source` block at all).
#[test]
fn registry_collision_fires_from_index_metadata_alone() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "zlib", "{}", Some("z"));
    index_package(&dir, "zlib-ng", "{}", Some("zng"));
    write_c_app(
        &dir,
        r#"[dependencies]
zlib = ">=1"
zlib-ng = ">=1"
"#,
    );

    collides(
        &mut cabin_on_app(&dir, &["resolve"]),
        &["zlib v1.0.0 (target `z`)", "zlib-ng v1.0.0 (target `zng`)"],
    );
}

/// A local claimant collides with a registry claimant: the identity
/// space is one graph-wide namespace, not per-origin.
#[test]
fn local_claim_collides_with_registry_claim() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "zlib", "{}", Some("z"));
    write_claiming_lib(&dir, "vendored", "vendored", "z");
    write_c_app(
        &dir,
        r#"[dependencies]
zlib = ">=1"
vendored = { path = "../vendored" }
"#,
    );

    collides(
        &mut cabin_on_app(&dir, &["resolve"]),
        &["vendored v0.1.0", "zlib v1.0.0"],
    );
}

/// A workspace with no versioned dependencies still rejects two
/// members claiming the same identity: the check runs before the
/// no-versioned-deps fast path can skip resolution.
#[test]
fn local_only_workspace_collision_fires_without_an_index() {
    let dir = TempDir::new().unwrap();
    write_claiming_lib(&dir, "ws/one", "one", "z");
    write_claiming_lib(&dir, "ws/two", "two", "z");
    write(
        dir.path(),
        "ws/cabin.toml",
        r#"[workspace]
members = ["one", "two"]
"#,
    );

    collides(&mut cabin_at(&dir, "ws", &["resolve"]), &[]);
}

/// Distinct identities, claim-free packages, and a lone claimant
/// resolve cleanly - no false positives from links metadata being
/// present.
#[test]
fn distinct_identities_resolve_cleanly() {
    let dir = TempDir::new().unwrap();
    write_claiming_lib(&dir, "zlib", "zlib", "z");
    write_claiming_lib(&dir, "libpng", "libpng", "png");
    write_c_app(
        &dir,
        r#"[dependencies]
zlib = { path = "../zlib" }
libpng = { path = "../libpng" }
"#,
    );

    cabin_at(&dir, "app", &["resolve"]).assert().success();
}

/// A disabled optional path dependency contributes no claim: the
/// check scopes to the feature resolver's exact reachable set, so
/// the collision appears only when the feature enables the edge.
#[test]
fn disabled_optional_dependency_does_not_claim() {
    let dir = TempDir::new().unwrap();
    write_claiming_lib(&dir, "vendored", "vendored", "z");
    write_claiming_lib(&dir, "zlib", "zlib", "z");
    write_c_app(
        &dir,
        r#"[dependencies]
zlib = { path = "../zlib" }
vendored = { path = "../vendored", optional = true }

[features]
bundled = ["dep:vendored"]
"#,
    );

    cabin_at(&dir, "app", &["resolve"]).assert().success();

    collides(
        &mut cabin_at(&dir, "app", &["resolve", "--features", "bundled"]),
        &[],
    );
}

/// The local-only enforcement seam is shared by every command with
/// a no-versioned-deps bypass: `cabin build`, `cabin vendor`, and
/// `cabin fetch` refuse the same local-only collision
/// `cabin resolve` does.  The build path errors during workspace
/// preparation, before any toolchain is consulted, so no build
/// tools are required.
#[test]
fn local_only_collision_fires_on_build_vendor_and_fetch() {
    let dir = TempDir::new().unwrap();
    write_claiming_lib(&dir, "ws/one", "one", "z");
    write_claiming_lib(&dir, "ws/two", "two", "z");
    write(
        dir.path(),
        "ws/cabin.toml",
        r#"[workspace]
members = ["one", "two"]
"#,
    );
    let vendor = dir.path().join("vendor");
    collides(cabin_at(&dir, "ws", &["vendor"]).arg(vendor), &[]);
    collides(&mut cabin_at(&dir, "ws", &["fetch"]), &[]);
    collides(&mut cabin_at(&dir, "ws", &["build"]), &[]);
}

/// A `[patch]` entry for a package this invocation never depends on
/// is dormant: its fork's own registry dependencies must not join
/// resolution, so a claim they would carry cannot collide.  The same
/// patch referenced by a real dependency folds its deps in and the
/// collision surfaces.
#[test]
fn dormant_patch_registry_deps_do_not_claim() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "zlib", "{}", Some("z"));
    index_package(&dir, "zlib-ng", "{}", Some("zng"));
    // The patched fork of `spare` (a package nothing depends on)
    // declares a registry dep whose index claim collides with zlib's.
    write(
        dir.path(),
        "spare-fork/cabin.toml",
        r#"[package]
name = "spare"
version = "1.0.0"

[dependencies]
zlib-ng = ">=1"
"#,
    );
    let write_app = |deps: &str| {
        let tables = format!(
            r#"[dependencies]
zlib = ">=1"
{deps}

[patch]
spare = {{ path = "../spare-fork" }}
"#
        );
        write_c_app(&dir, &tables);
    };
    write_app("");

    // Dormant: nothing depends on `spare`, so its fork's zlib-ng dep
    // stays out of resolution and nothing collides.
    cabin_on_app(&dir, &["resolve"]).assert().success();

    // Referenced: the same patch now backs a real dependency, its
    // fork's deps fold in, and the collision surfaces.
    write_app("spare = \">=1\"");
    collides(&mut cabin_on_app(&dir, &["resolve"]), &[]);
}

/// A claim reachable only through a patched-away upstream's index
/// edges never links - the fork's real dependencies replace those
/// edges - so it must not collide with a live claimant.  Disabling
/// the patch makes the upstream edge real again and the same fixture
/// collides.
#[test]
fn upstream_only_deps_of_patched_packages_do_not_claim() {
    let dir = TempDir::new().unwrap();
    // app -> mid -> inner (patched); upstream inner -> zlib, which
    // shares an identity with the live zlib-ng.
    index_package(&dir, "mid", r#"{ "inner": ">=1" }"#, None);
    index_package(&dir, "inner", r#"{ "zlib": ">=1" }"#, None);
    index_package(&dir, "zlib", "{}", Some("z"));
    index_package(&dir, "zlib-ng", "{}", Some("zng"));
    // Claim-free fork of `inner` without the zlib dependency.
    write(
        dir.path(),
        "inner-fork/cabin.toml",
        r#"[package]
name = "inner"
version = "1.0.0"
"#,
    );
    write_c_app(
        &dir,
        r#"[dependencies]
mid = ">=1"
zlib-ng = ">=1"

[patch]
inner = { path = "../inner-fork" }
"#,
    );

    // Patched: the fork drops the zlib edge, so zlib's claim never
    // links and nothing collides.
    cabin_on_app(&dir, &["resolve"]).assert().success();

    // Unpatched, the upstream edge is real and the collision fires.
    collides(&mut cabin_on_app(&dir, &["resolve", "--no-patches"]), &[]);
}

/// A disabled optional path dependency contributes nothing to
/// resolution at all: its own registry dependencies (and their index
/// claims) stay out of the graph, so a claim conflict materializes
/// only when the feature enables the edge.
#[test]
fn disabled_optional_path_deps_registry_deps_do_not_claim() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "zlib", "{}", Some("z"));
    index_package(&dir, "zlib-ng", "{}", Some("zng"));
    write(
        dir.path(),
        "extras/cabin.toml",
        r#"[package]
name = "extras"
version = "0.1.0"

[dependencies]
zlib-ng = ">=1"

[target.extras]
type = "library"
sources = ["src/extras.c"]
c-standard = "c11"
"#,
    );
    write(dir.path(), "extras/src/extras.c", "void e(void) {}\n");
    write_c_app(
        &dir,
        r#"[dependencies]
zlib = ">=1"
extras = { path = "../extras", optional = true }

[features]
bundled = ["dep:extras"]
"#,
    );

    cabin_on_app(&dir, &["resolve"]).assert().success();

    collides(
        cabin_on_app(&dir, &["resolve"]).args(["--features", "bundled"]),
        &[],
    );
}

/// A patched-away upstream reached through a transitive registry
/// edge contributes no index claims: the build links the local
/// replacement, so the upstream's identity must not collide on its
/// behalf.  Without the patch the same graph collides - the
/// sensitivity control.
#[test]
fn patched_away_upstream_index_claims_do_not_collide() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "foo", "{}", Some("foo"));
    index_package(&dir, "bar", r#"{ "foo": ">=1" }"#, Some("bar"));
    // The patched fork of `foo` claims nothing.
    write(
        dir.path(),
        "foo-fork/cabin.toml",
        r#"[package]
name = "foo"
version = "1.0.0"
"#,
    );
    write_c_app(&dir, "[dependencies]\nbar = \">=1\"\n");

    // Sensitivity control: without the patch, upstream foo and bar
    // both claim `z` and resolution refuses.
    collides(&mut cabin_on_app(&dir, &["resolve"]), &[]);

    // With foo patched to a claim-free fork, only bar claims `z`.
    write_c_app(
        &dir,
        r#"[dependencies]
bar = ">=1"

[patch]
foo = { path = "../foo-fork" }
"#,
    );
    cabin_on_app(&dir, &["resolve"]).assert().success();
}

/// A patch reached only through a transitive registry edge still
/// activates: its fork's own registry dependencies join resolution
/// (here the fork adds `extra`, which upstream `foo` never had), and
/// the fork's claims participate - a claiming fork collides exactly
/// like any local package.
#[test]
fn transitively_reached_patch_activates_deps_and_claims() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "foo", "{}", Some("foo"));
    index_package(&dir, "bar", r#"{ "foo": ">=1" }"#, None);
    index_package(&dir, "extra", "{}", None);
    // The fork adds a dependency upstream foo never had, and claims
    // an identity of its own.
    write(
        dir.path(),
        "foo-fork/cabin.toml",
        r#"[package]
name = "foo"
version = "1.0.0"

[dependencies]
extra = ">=1"

[target.foo]
type = "library"
sources = ["src/foo.c"]
c-standard = "c11"
links = "foo-fork"
"#,
    );
    write(dir.path(), "foo-fork/src/foo.c", "void f(void) {}\n");
    write_c_app(
        &dir,
        r#"[dependencies]
bar = ">=1"

[patch]
foo = { path = "../foo-fork" }
"#,
    );

    // The fork's added dep resolves even though nothing local
    // references `foo` - activation discovered it transitively.
    let value = run_json(cabin_on_app(&dir, &["resolve"]).args(["--format", "json"]));
    let names: Vec<&str> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(
        names.contains(&"extra"),
        "the fork's added dependency must resolve: {names:?}"
    );

    // And the fork's own claim participates: a direct dep claiming
    // the fork's identity collides with it.
    write_claiming_lib(&dir, "clash", "clash", "foo-fork");
    write_c_app(
        &dir,
        r#"[dependencies]
bar = ">=1"
clash = { path = "../clash" }

[patch]
foo = { path = "../foo-fork" }
"#,
    );
    collides(
        &mut cabin_on_app(&dir, &["resolve"]),
        &["foo v1.0.0", "clash v0.1.0"],
    );
}

/// A patch chained through another patch's fork still claims: with
/// `app -> indexed A -> patched B` and fork `B` depending on patched
/// `C`, fork `C`'s identity participates in the graph-wide check
/// even though only fork `B`'s own edge reaches `C`.
#[test]
fn chained_patch_fork_claims_participate() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "aaa", r#"{ "bbb": ">=1" }"#, None);
    index_package(&dir, "bbb", "{}", None);
    write(
        dir.path(),
        "bbb-fork/cabin.toml",
        r#"[package]
name = "bbb"
version = "1.0.0"

[dependencies]
ccc = ">=0.1"
"#,
    );
    // The chained fork claims the contested identity.
    write_claiming_lib(&dir, "ccc-fork", "ccc", "z");
    write_claiming_lib(&dir, "clash", "clash", "z");
    write_c_app(
        &dir,
        r#"[dependencies]
aaa = ">=1"
clash = { path = "../clash" }

[patch]
bbb = { path = "../bbb-fork" }
ccc = { path = "../ccc-fork" }
"#,
    );

    collides(
        &mut cabin_on_app(&dir, &["resolve"]),
        &["ccc v0.1.0", "clash v0.1.0"],
    );
}

/// `cabin metadata` prints a target's declared `links` claim, and
/// targets without one carry no `links` key.
#[test]
fn metadata_json_carries_target_links() {
    let dir = TempDir::new().unwrap();
    write_claiming_lib(&dir, "zlib", "zlib", "z");

    let value = run_metadata(&dir.path().join("zlib/cabin.toml"));
    let target = &value["packages"][0]["targets"][0];
    assert_eq!(target["name"], "zlib");
    assert_eq!(target["links"], "z");

    write_claiming_lib(&dir, "plain", "plain", "p");
    let manifest = dir.path().join("plain/cabin.toml");
    let body = fs::read_to_string(&manifest).unwrap();
    fs::write(&manifest, body.replace("links = \"p\"\n", "")).unwrap();
    let value = run_metadata(&manifest);
    assert!(
        value["packages"][0]["targets"][0].get("links").is_none(),
        "a claim-free target must not serialize a links key"
    );
}

/// A patched name an index package reaches resolves to its fork, with
/// the fork's own edges: when those rule the reaching version out,
/// the solution avoids the patched name altogether, and the fork
/// neither claims nor leaves its dependencies behind.
#[test]
fn ruled_out_transitive_patch_contributes_nothing() {
    let dir = TempDir::new().unwrap();
    // aaa 2.0.0 reaches patched bbb but pins ccc to 1.x; the bbb
    // fork's own `ccc >= 2` requirement therefore rules aaa 2.0.0
    // out, and aaa 1.0.0 never reaches bbb.
    write(
        dir.path(),
        "index/aaa.json",
        r#"{
  "schema": 1,
  "name": "aaa",
  "versions": {
    "1.0.0": { "license": "MIT", "dependencies": {}, "yanked": false },
    "2.0.0": {
      "license": "MIT",
      "dependencies": { "bbb": ">=1", "ccc": "=1.0.0" },
      "yanked": false
    }
  }
}"#,
    );
    index_package(&dir, "bbb", "{}", None);
    write(
        dir.path(),
        "index/ccc.json",
        r#"{
  "schema": 1,
  "name": "ccc",
  "versions": {
    "1.0.0": { "license": "MIT", "dependencies": {}, "yanked": false },
    "2.0.0": { "license": "MIT", "dependencies": {}, "yanked": false }
  }
}"#,
    );
    index_package(&dir, "zzz", "{}", Some("zzz"));
    // The fork claims the same identity as zzz - a collision only if
    // the fork actually links.
    write(
        dir.path(),
        "bbb-fork/cabin.toml",
        r#"[package]
name = "bbb"
version = "1.0.0"

[dependencies]
ccc = ">=2"

[target.bbb]
type = "library"
sources = ["src/bbb.c"]
c-standard = "c11"
links = "z"
"#,
    );
    write(dir.path(), "bbb-fork/src/bbb.c", "void b(void) {}\n");
    write_c_app(
        &dir,
        r#"[dependencies]
aaa = ">=1"
zzz = ">=1"

[patch]
bbb = { path = "../bbb-fork" }
"#,
    );

    let value = run_json(cabin_on_app(&dir, &["resolve"]).args(["--format", "json"]));
    let packages: Vec<(String, String)> = value["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["name"].as_str().unwrap().to_owned(),
                p["version"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert!(
        packages.contains(&("aaa".to_owned(), "1.0.0".to_owned())),
        "the fork's dep must flip aaa to 1.0.0: {packages:?}"
    );
    assert!(
        packages.iter().all(|(name, _)| name != "bbb"),
        "nothing reaches the patched name after the flip: {packages:?}"
    );
    assert!(
        packages.iter().all(|(name, _)| name != "ccc"),
        "nothing the fork alone required stays resolved: {packages:?}"
    );
}

/// A transitively-activated fork's *path dependencies* link too:
/// the reload follows the fork's path edges, so a claim declared by
/// a package the fork pulls in must collide with a registry
/// package's claim exactly like the fork's own.
#[test]
fn activated_fork_path_dep_claims_participate() {
    let dir = TempDir::new().unwrap();
    index_package(&dir, "aaa", r#"{ "bbb": ">=1" }"#, None);
    index_package(&dir, "bbb", "{}", None);
    index_package(&dir, "zzz", "{}", Some("zzz"));
    // The fork itself claims nothing; its path dependency does.
    write_claiming_lib(&dir, "zlocal", "zlocal", "z");
    write(
        dir.path(),
        "bbb-fork/cabin.toml",
        r#"[package]
name = "bbb"
version = "1.0.0"

[dependencies]
zlocal = { path = "../zlocal" }

[target.bbb]
type = "library"
sources = ["src/bbb.c"]
c-standard = "c11"
"#,
    );
    write(dir.path(), "bbb-fork/src/bbb.c", "void b(void) {}\n");
    write_c_app(
        &dir,
        r#"[dependencies]
aaa = ">=1"
zzz = ">=1"

[patch]
bbb = { path = "../bbb-fork" }
"#,
    );

    collides_saying(
        &mut cabin_on_app(&dir, &["resolve"]),
        &["\"z\"", "zlocal", "zzz v1.0.0"],
    );
}

/// Shared fixture for the optional-path-dep fork claim tests: `app`
/// reaches patched `bbb` through indexed `aaa`, and the fork
/// declares its claiming path dependency `zlocal` behind a feature.
/// `default_enables` decides whether the fork's `default` feature
/// turns that dependency on.
fn write_fork_optional_claim_fixture(dir: &TempDir, default_enables: bool) {
    index_package(dir, "aaa", r#"{ "bbb": ">=1" }"#, None);
    index_package(dir, "bbb", "{}", None);
    index_package(dir, "zzz", "{}", Some("zzz"));
    write_claiming_lib(dir, "zlocal", "zlocal", "z");
    let default = if default_enables {
        r#"["withz"]"#
    } else {
        "[]"
    };
    write(
        dir.path(),
        "bbb-fork/cabin.toml",
        &format!(
            r#"[package]
name = "bbb"
version = "1.0.0"

[features]
default = {default}
withz = ["dep:zlocal"]

[dependencies]
zlocal = {{ path = "../zlocal", optional = true }}

[target.bbb]
type = "library"
sources = ["src/bbb.c"]
c-standard = "c11"
"#
        ),
    );
    write(dir.path(), "bbb-fork/src/bbb.c", "void b(void) {}\n");
    write_c_app(
        dir,
        r#"[dependencies]
aaa = ">=1"
zzz = ">=1"

[patch]
bbb = { path = "../bbb-fork" }
"#,
    );
}

/// A transitively-activated fork's *feature-disabled* optional path
/// dependency is loaded into the graph but never linked, so its
/// claims must not participate - the same feature scoping
/// `local_links_claims` applies to the selected closure.
#[test]
fn fork_disabled_optional_path_dep_claims_do_not_participate() {
    let dir = TempDir::new().unwrap();
    write_fork_optional_claim_fixture(&dir, false);

    cabin_on_app(&dir, &["resolve"]).assert().success();
}

/// A transitively-activated fork's *feature-enabled* optional path
/// dependency claims during resolution: the registry edge onto the
/// fork keeps its default features, which enable the claiming
/// dependency, so resolve and update refuse the collision.
#[test]
fn fork_default_enabled_optional_path_dep_collides_at_resolve() {
    let dir = TempDir::new().unwrap();
    write_fork_optional_claim_fixture(&dir, true);

    for command in ["resolve", "update"] {
        collides_saying(
            &mut cabin_on_app(&dir, &[command]),
            &[COLLISION_PHRASE, "zlocal", "zzz"],
        );
    }
}

/// Write a single-C-library package at `src-<short>` and publish it
/// into the index beside the app.
/// The stub symbol is derived from `short` so several published
/// libraries can link into one binary.
fn publish_pkg(dir: &TempDir, short: &str, manifest: &str) {
    let pkg_root = dir.path().join(format!("src-{short}"));
    write(&pkg_root, "cabin.toml", manifest);
    write(
        &pkg_root,
        "src/lib.c",
        &format!("int {short}_stub(void) {{ return 0; }}\n"),
    );
    cabin()
        .args(["publish", "--no-verify", "--manifest-path"])
        .arg(pkg_root.join("cabin.toml"))
        .arg("--registry-dir")
        .arg(dir.path().join("index"))
        .assert()
        .success();
}

/// Publish-staged fixture for the build-level fork claim tests:
/// `app -> acme/aaa (registry) -> acme/bbb (patched locally)`, plus
/// registry claimant `acme/zzz` (`links = "z"`).  The fork declares
/// the claiming path dependency `zlocal` optional behind feature
/// `withz`; `bbb_edge` is aaa's dependency declaration for the
/// patched name - the real per-edge feature request the final
/// reload applies - and `default_enables` decides whether the
/// fork's `default` feature turns `withz` on.
fn write_fork_build_fixture(dir: &TempDir, bbb_edge: &str, default_enables: bool) {
    publish_pkg(
        dir,
        "bbb",
        r#"[package]
name = "acme/bbb"
version = "1.0.0"
license = "MIT"

[target.bbb]
type = "library"
sources = ["src/lib.c"]
c-standard = "c11"
"#,
    );
    publish_pkg(
        dir,
        "aaa",
        &format!(
            r#"[package]
name = "acme/aaa"
version = "1.0.0"
license = "MIT"

[dependencies]
{bbb_edge}

[target.aaa]
type = "library"
sources = ["src/lib.c"]
c-standard = "c11"
"#
        ),
    );
    publish_pkg(
        dir,
        "zzz",
        r#"[package]
name = "acme/zzz"
version = "1.0.0"
license = "MIT"

[target.zzz]
type = "library"
sources = ["src/lib.c"]
c-standard = "c11"
links = "z"
"#,
    );
    write_claiming_lib(dir, "zlocal", "zlocal", "z");
    let default = if default_enables {
        r#"["withz"]"#
    } else {
        "[]"
    };
    write(
        dir.path(),
        "bbb-fork/cabin.toml",
        &format!(
            r#"[package]
name = "acme/bbb"
version = "1.0.0"
license = "MIT"

[features]
default = {default}
withz = ["dep:zlocal"]

[dependencies]
zlocal = {{ path = "../zlocal", optional = true }}

[target.bbb]
type = "library"
sources = ["src/bbb.c"]
c-standard = "c11"
"#
        ),
    );
    write(dir.path(), "bbb-fork/src/bbb.c", "void b(void) {}\n");
    write_c_app(
        dir,
        r#"[dependencies]
"acme/aaa" = ">=1"
"acme/zzz" = ">=1"

[patch]
"acme/bbb" = { path = "../bbb-fork" }
"#,
    );
}

/// `cabin build` of the app, with a cache and a build directory in `dir`.
fn cabin_build(dir: &TempDir) -> Command {
    let mut command = cabin_on_app(dir, &["build"]);
    command
        .arg("--cache-dir")
        .arg(dir.path().join("cache"))
        .arg("--build-dir")
        .arg(dir.path().join("build"));
    command
}

/// aaa's real edge request (a plain `>=1` keeps the fork's default
/// features on) enables `withz`, so `zlocal` links and both
/// resolution and the build refuse the collision with the registry
/// claimant.
#[test]
fn fork_default_enabled_optional_dep_collides() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_fork_build_fixture(&dir, r#""acme/bbb" = ">=1""#, true);

    for mut command in [cabin_on_app(&dir, &["resolve"]), cabin_build(&dir)] {
        collides_saying(
            &mut command,
            &[COLLISION_PHRASE, "\"z\"", "zlocal", "acme/zzz"],
        );
    }
}

/// The false-reject control: aaa's real edge disables the fork's
/// default features, so `withz` stays off and `zlocal` never links;
/// resolution and the build both accept.
#[test]
fn fork_edge_default_features_off_builds_clean() {
    require_c_and_cxx_build_tools();
    let dir = TempDir::new().unwrap();
    write_fork_build_fixture(
        &dir,
        r#""acme/bbb" = { version = ">=1", default-features = false }"#,
        true,
    );

    cabin_on_app(&dir, &["resolve"]).assert().success();
    cabin_build(&dir).assert().success();
}

/// An explicitly-requested edge feature enables the claiming
/// optional dependency even though the fork's own `default` never
/// would.
#[test]
fn fork_edge_explicit_feature_collides_at_resolve() {
    let dir = TempDir::new().unwrap();
    write_fork_build_fixture(
        &dir,
        r#""acme/bbb" = { version = ">=1", default-features = false, features = ["withz"] }"#,
        false,
    );

    collides_saying(
        &mut cabin_on_app(&dir, &["resolve"]),
        &[COLLISION_PHRASE, "\"z\"", "zlocal", "acme/zzz"],
    );
}
