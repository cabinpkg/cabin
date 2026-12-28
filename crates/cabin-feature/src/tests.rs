//! Unit tests for the feature resolver.  Test fixtures build a
//! synthetic [`PackageGraph`] in-memory; the workspace loader's
//! filesystem path is exercised end-to-end by the CLI integration
//! tests in `cabin/tests/cli.rs`.

use std::assert_matches;
use std::collections::BTreeSet;
use std::path::PathBuf;

use camino::Utf8PathBuf;

use cabin_core::{
    Dependency, DependencyKind, DependencySource, Features, Package, PackageName, TargetPlatform,
};
use cabin_workspace::{DependencyEdge, PackageGraph, PackageKind, WorkspacePackage};

use super::*;

fn pkg(name: &str) -> PackageName {
    PackageName::new(name).unwrap()
}

fn host() -> TargetPlatform {
    TargetPlatform::current()
}

fn ver() -> semver::Version {
    semver::Version::parse("0.1.0").unwrap()
}

fn empty_features() -> Features {
    Features::default()
}

fn features(default: &[&str], features: &[(&str, &[&str])]) -> Features {
    Features {
        default: default.iter().map(|s| (*s).to_owned()).collect(),
        features: features
            .iter()
            .map(|(name, list)| {
                (
                    (*name).to_owned(),
                    list.iter().map(|s| (*s).to_owned()).collect(),
                )
            })
            .collect(),
    }
}

fn dep_normal(name: &str, optional: bool) -> Dependency {
    Dependency {
        name: pkg(name),
        source: DependencySource::Path(Utf8PathBuf::from(format!("../{name}"))),
        kind: DependencyKind::Normal,
        optional,
        features: Vec::new(),
        default_features: true,
        condition: None,
        ignore_interface_standard: false,
        targets: BTreeSet::new(),
    }
}

fn dep_normal_with(
    name: &str,
    optional: bool,
    features: &[&str],
    default_features: bool,
) -> Dependency {
    Dependency {
        name: pkg(name),
        source: DependencySource::Path(Utf8PathBuf::from(format!("../{name}"))),
        kind: DependencyKind::Normal,
        optional,
        features: features.iter().map(|s| (*s).to_owned()).collect(),
        default_features,
        condition: None,
        ignore_interface_standard: false,
        targets: BTreeSet::new(),
    }
}

fn make_project(name: &str, deps: Vec<Dependency>, fts: Features) -> Package {
    Package::with_config(cabin_core::PackageConfigInput {
        name: pkg(name),
        version: ver(),
        targets: Vec::new(),
        dependencies: deps,
        features: fts,
    })
    .unwrap()
}

fn make_graph(packages: Vec<(Package, Vec<(usize, DependencyKind)>)>) -> PackageGraph {
    let mut pkgs: Vec<WorkspacePackage> = Vec::with_capacity(packages.len());
    for (package, edges) in packages {
        pkgs.push(WorkspacePackage {
            package,
            manifest_path: PathBuf::from("/synth/cabin.toml"),
            manifest_dir: PathBuf::from("/synth"),
            inherits_from: None,
            deps: edges
                .into_iter()
                .map(|(index, kind)| DependencyEdge {
                    index,
                    kind,
                    condition: None,
                    ignore_interface_standard: false,
                    targets: BTreeSet::new(),
                })
                .collect(),
            kind: PackageKind::Local,
        });
    }
    PackageGraph {
        root_manifest_path: PathBuf::from("/synth/cabin.toml"),
        root_dir: PathBuf::from("/synth"),
        is_workspace_root: false,
        root_package: Some(0),
        root_settings: Default::default(),
        primary_packages: vec![0],
        default_members: Vec::new(),
        excluded_members: Vec::new(),
        packages: pkgs,
    }
}

fn names(set: &BTreeSet<String>) -> Vec<&str> {
    set.iter().map(String::as_str).collect()
}

/// The empty activation set ordinary commands pass.
fn no_dev() -> BTreeSet<String> {
    BTreeSet::new()
}

/// A `[dev-dependencies]` declaration mirroring [`dep_normal`].
fn dep_dev(name: &str) -> Dependency {
    Dependency {
        name: pkg(name),
        source: DependencySource::Path(Utf8PathBuf::from(format!("../{name}"))),
        kind: DependencyKind::Dev,
        optional: false,
        features: Vec::new(),
        default_features: true,
        condition: None,
        ignore_interface_standard: false,
        targets: BTreeSet::new(),
    }
}

/// The activation set `cabin test` passes for a selected `root`.
fn dev_on_root() -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    set.insert("root".to_owned());
    set
}

#[test]
fn dev_edge_participates_when_activated() {
    // root dev-depends on harness; the invocation activated
    // root's dev-deps and the loader materialized the edge (as
    // `cabin test` does for selected packages).  The resolver
    // must traverse it: harness's default feature enables its
    // optional dep.
    let root = make_project("root", vec![dep_dev("harness")], empty_features());
    let harness = make_project(
        "harness",
        vec![dep_normal("optdep", true)],
        features(&["withopt"], &[("withopt", &["dep:optdep"])]),
    );
    let graph = make_graph(vec![
        (root, vec![(1, DependencyKind::Dev)]),
        (harness, Vec::new()),
    ]);
    let res = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest::default(),
        Some(&host()),
        &dev_on_root(),
    )
    .unwrap();
    let harness_res = res.for_package(1);
    assert_eq!(
        names(&harness_res.enabled_features),
        vec!["default", "withopt"]
    );
    assert_eq!(names(&harness_res.enabled_optional_deps), vec!["optdep"]);
}

#[test]
fn dev_declaration_without_activation_stays_inert() {
    // Same manifests, but the invocation did not activate
    // root's dev-deps (ordinary `cabin build` policy; the loader
    // materialized no edge either).  The declaration must not be
    // traversed.
    let root = make_project("root", vec![dep_dev("harness")], empty_features());
    let harness = make_project(
        "harness",
        vec![dep_normal("optdep", true)],
        features(&["withopt"], &[("withopt", &["dep:optdep"])]),
    );
    let graph = make_graph(vec![(root, Vec::new()), (harness, Vec::new())]);
    let res = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest::default(),
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let harness_res = res.for_package(1);
    assert!(harness_res.enabled_features.is_empty());
    assert!(harness_res.enabled_optional_deps.is_empty());
}

/// A versioned `[dev-dependencies]` declaration (registry
/// requirement, no path).
fn dep_dev_versioned(name: &str) -> Dependency {
    Dependency {
        name: pkg(name),
        source: DependencySource::Version(semver::VersionReq::parse(">=1").unwrap()),
        kind: DependencyKind::Dev,
        optional: false,
        features: Vec::new(),
        default_features: true,
        condition: None,
        ignore_interface_standard: false,
        targets: BTreeSet::new(),
    }
}

#[test]
fn pin_probe_expands_all_features_once_for_a_member_missing_many_names() {
    use std::cell::Cell;

    let mut groups = features(&[], &[("more", &["dep:old"])]);
    for i in 0..64 {
        let empty = format!("empty{i}");
        groups.features.insert(empty.clone(), Vec::new());
        groups.features.insert(format!("alias{i}"), vec![empty]);
    }
    let old = Dependency {
        optional: true,
        kind: DependencyKind::Normal,
        ..dep_dev_versioned("old")
    };
    let root = make_project("root", vec![old, dep_normal("member", true)], groups);
    let member = make_project(
        "member",
        vec![dep_dev_versioned("helper")],
        empty_features(),
    );
    let mut graph = make_graph(vec![
        (root, vec![(1, DependencyKind::Normal)]),
        (member, vec![]),
    ]);
    graph.primary_packages.push(1);
    let patches = BTreeSet::new();
    let sources = cabin_workspace::selection::local_pin_sources(
        &graph,
        &BTreeSet::new(),
        &patches,
        BTreeMap::new(),
        |_| true,
        |_| false,
        |_, _, _| unreachable!(),
    );
    let calls = Cell::new(0);
    assert!(!allows_workspace_opt_in(
        &graph,
        &sources,
        0,
        &pkg("old"),
        |_, _| {
            calls.set(calls.get() + 1);
            Some(true)
        }
    ));
    // The root enables old alone, in its tests and with the other member.
    assert_eq!(calls.get(), 3);
}

#[test]
fn activated_versioned_dev_dep_participates_before_fetch() {
    // A feature entry referencing an activated *versioned* dev
    // dep must resolve even though no registry edge exists yet
    // (pre-fetch probe graph): the request lands in
    // `versioned_requests`, not in an `UnknownDependency` error.
    let root = make_project(
        "root",
        vec![dep_dev_versioned("devcheck")],
        features(&["simd-tests"], &[("simd-tests", &["devcheck/simd"])]),
    );
    let graph = make_graph(vec![(root, Vec::new())]);
    let res = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest::default(),
        Some(&host()),
        &dev_on_root(),
    )
    .unwrap();
    let root_res = res.for_package(0);
    assert_eq!(
        names(&root_res.enabled_features),
        vec!["default", "simd-tests"]
    );
    assert_eq!(
        names(&res.versioned_requests[&pkg("devcheck")]),
        vec!["default", "simd"]
    );
    // Without activation the same entry is an error.
    let err = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest::default(),
        Some(&host()),
        &no_dev(),
    )
    .unwrap_err();
    assert_matches!(err, FeatureResolverError::UnknownDependency { .. });
}

/// Requests on registry dependencies are recorded for resolution:
/// an enabled optional edge's own requests plus `<dep>/<feature>`
/// ones; a disabled optional edge records nothing.
#[test]
fn versioned_requests_record_active_registry_edges() {
    let registry =
        |name: &str, optional: bool, default_features: bool, features: &[&str]| Dependency {
            source: DependencySource::Version(semver::VersionReq::parse(">=1").unwrap()),
            ..dep_normal_with(name, optional, features, default_features)
        };
    let root = make_project(
        "root",
        vec![
            registry("always", false, true, &[]),
            registry("ssl", true, false, &["fips"]),
            registry("idle", true, true, &[]),
        ],
        features(&[], &[("tls", &["ssl/legacy"])]),
    );
    let graph = make_graph(vec![(root, Vec::new())]);
    let request = RootFeatureRequest {
        explicit_features: BTreeSet::from(["tls".to_owned()]),
        ..RootFeatureRequest::default()
    };
    let res = resolve_features(&graph, &[0], &request, Some(&host()), &no_dev()).unwrap();
    let recorded: Vec<(&str, Vec<&str>)> = res
        .versioned_requests
        .iter()
        .map(|(name, requested)| (name.as_str(), names(requested)))
        .collect();
    assert_eq!(
        recorded,
        [("always", vec!["default"]), ("ssl", vec!["fips", "legacy"])]
    );
}

/// A platform filters declarations gated to another platform out of
/// feature resolution; `None`, which dependency resolution passes,
/// admits them, so their requests reach the lockfile.
#[test]
fn no_platform_admits_declarations_gated_to_any_platform() {
    let root = make_project(
        "root",
        vec![Dependency {
            source: DependencySource::Version(semver::VersionReq::parse(">=1").unwrap()),
            condition: Some(cabin_core::Condition::parse_cfg(r#"cfg(os = "plan9")"#).unwrap()),
            ..dep_normal_with("ssl", true, &[], true)
        }],
        features(&["tls"], &[("tls", &["ssl/fips"])]),
    );
    let graph = make_graph(vec![(root, Vec::new())]);
    let request = RootFeatureRequest::default();
    let on_host = resolve_features(&graph, &[0], &request, Some(&host()), &no_dev()).unwrap();
    assert!(on_host.versioned_requests.is_empty());
    let everywhere = resolve_features(&graph, &[0], &request, None, &no_dev()).unwrap();
    assert_eq!(
        names(&everywhere.versioned_requests[&pkg("ssl")]),
        vec!["default", "fips"]
    );
}

#[test]
fn enables_default_feature_for_root() {
    let package = make_project(
        "root",
        Vec::new(),
        features(&["a"], &[("a", &["b"]), ("b", &[])]),
    );
    let graph = make_graph(vec![(package, Vec::new())]);
    let res = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest::default(),
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let r = res.for_package(0);
    assert_eq!(names(&r.enabled_features), vec!["a", "b", "default"]);
}

#[test]
fn no_default_features_skips_default_chain() {
    let package = make_project(
        "root",
        Vec::new(),
        features(&["a"], &[("a", &["b"]), ("b", &[])]),
    );
    let graph = make_graph(vec![(package, Vec::new())]);
    let request = RootFeatureRequest {
        include_defaults: false,
        all_features: false,
        explicit_features: BTreeSet::new(),
    };
    let res = resolve_features(&graph, &[0], &request, Some(&host()), &no_dev()).unwrap();
    let r = res.for_package(0);
    assert!(r.enabled_features.is_empty());
}

#[test]
fn explicit_features_request_only_those_features() {
    let package = make_project(
        "root",
        Vec::new(),
        features(&[], &[("a", &[]), ("b", &[]), ("c", &[])]),
    );
    let graph = make_graph(vec![(package, Vec::new())]);
    let mut explicit = BTreeSet::new();
    explicit.insert("b".to_owned());
    let request = RootFeatureRequest {
        include_defaults: false,
        all_features: false,
        explicit_features: explicit,
    };
    let res = resolve_features(&graph, &[0], &request, Some(&host()), &no_dev()).unwrap();
    let r = res.for_package(0);
    assert_eq!(names(&r.enabled_features), vec!["b"]);
}

#[test]
fn all_features_includes_every_declared_feature() {
    let package = make_project("root", Vec::new(), features(&[], &[("a", &[]), ("b", &[])]));
    let graph = make_graph(vec![(package, Vec::new())]);
    let request = RootFeatureRequest {
        include_defaults: false,
        all_features: true,
        explicit_features: BTreeSet::new(),
    };
    let res = resolve_features(&graph, &[0], &request, Some(&host()), &no_dev()).unwrap();
    let r = res.for_package(0);
    assert_eq!(names(&r.enabled_features), vec!["a", "b"]);
}

#[test]
fn unknown_root_feature_errors_clearly() {
    let package = make_project("root", Vec::new(), empty_features());
    let graph = make_graph(vec![(package, Vec::new())]);
    let mut explicit = BTreeSet::new();
    explicit.insert("nope".to_owned());
    let err = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap_err();
    match err {
        FeatureResolverError::UnknownRootFeature { package, feature } => {
            assert_eq!(package, "root");
            assert_eq!(feature, "nope");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn dep_colon_enables_optional_dependency() {
    let openssl = make_project("openssl", Vec::new(), empty_features());
    let root = make_project(
        "root",
        vec![dep_normal("openssl", true)],
        features(&[], &[("ssl", &["dep:openssl"])]),
    );
    let graph = make_graph(vec![
        (openssl, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let mut explicit = BTreeSet::new();
    explicit.insert("ssl".to_owned());
    let res = resolve_features(
        &graph,
        &[1],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let r = res.for_package(1);
    assert!(r.enabled_features.contains("ssl"));
    assert_eq!(names(&r.enabled_optional_deps), vec!["openssl"]);
}

#[test]
fn dep_colon_on_non_optional_dep_errors_clearly() {
    let fmt = make_project("fmt", Vec::new(), empty_features());
    let root = make_project(
        "root",
        vec![dep_normal("fmt", false)],
        features(&[], &[("ssl", &["dep:fmt"])]),
    );
    let graph = make_graph(vec![
        (fmt, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let mut explicit = BTreeSet::new();
    explicit.insert("ssl".to_owned());
    let err = resolve_features(
        &graph,
        &[1],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap_err();
    match err {
        FeatureResolverError::DepIsNotOptional {
            package,
            feature,
            dependency,
        } => {
            assert_eq!(package, "root");
            assert_eq!(feature, "ssl");
            assert_eq!(dependency, "fmt");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn dep_slash_feature_requests_dep_feature_and_enables_optional() {
    let openssl = make_project("openssl", Vec::new(), features(&[], &[("vendored", &[])]));
    let root = make_project(
        "root",
        vec![dep_normal("openssl", true)],
        features(&[], &[("ssl", &["openssl/vendored"])]),
    );
    let graph = make_graph(vec![
        (openssl, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let mut explicit = BTreeSet::new();
    explicit.insert("ssl".to_owned());
    let res = resolve_features(
        &graph,
        &[1],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let openssl_features = res.for_package(0);
    assert!(openssl_features.enabled_features.contains("vendored"));
    let root_features = res.for_package(1);
    assert!(root_features.enabled_optional_deps.contains("openssl"));
}

#[test]
fn dep_colon_referencing_undeclared_dependency_errors_clearly() {
    let root = make_project(
        "root",
        Vec::new(),
        features(&[], &[("ssl", &["dep:ghost"])]),
    );
    let graph = make_graph(vec![(root, Vec::new())]);
    let mut explicit = BTreeSet::new();
    explicit.insert("ssl".to_owned());
    let err = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap_err();
    match err {
        FeatureResolverError::UnknownDependency {
            package,
            feature,
            dependency,
        } => {
            assert_eq!(package, "root");
            assert_eq!(feature, "ssl");
            assert_eq!(dependency, "ghost");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn dep_slash_requesting_unknown_dep_feature_errors_clearly() {
    let openssl = make_project("openssl", Vec::new(), empty_features());
    let root = make_project(
        "root",
        vec![dep_normal("openssl", true)],
        features(&[], &[("ssl", &["openssl/vendored"])]),
    );
    let graph = make_graph(vec![
        (openssl, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let mut explicit = BTreeSet::new();
    explicit.insert("ssl".to_owned());
    let err = resolve_features(
        &graph,
        &[1],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap_err();
    match err {
        FeatureResolverError::DepFeatureRequestUnknown {
            package,
            dependency,
            feature,
        } => {
            assert_eq!(package, "root");
            assert_eq!(dependency, "openssl");
            assert_eq!(feature, "vendored");
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn additive_unification_across_paths() {
    // The edge's `features = ["a"]` and the `via = ["dep/b"]`
    // entry request different features on `dep`; the unified set
    // is the union.
    let dep = make_project(
        "dep",
        Vec::new(),
        features(&[], &[("a", &[]), ("b", &[]), ("c", &[])]),
    );
    let root = make_project(
        "root",
        vec![
            // The edge requests `a`.
            dep_normal_with("dep", false, &["a"], false),
        ],
        features(&[], &[("via", &["dep/b"])]),
    );
    let graph = make_graph(vec![
        (dep, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let mut explicit = BTreeSet::new();
    explicit.insert("via".to_owned());
    let res = resolve_features(
        &graph,
        &[1],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let r = res.for_package(0);
    let names: Vec<&str> = r.enabled_features.iter().map(String::as_str).collect();
    assert!(names.contains(&"a"));
    assert!(names.contains(&"b"));
}

#[test]
fn default_features_request_is_default_on() {
    // A non-optional edge auto-requests the dep's `default`.
    let dep = make_project("dep", Vec::new(), features(&["d"], &[("d", &[])]));
    let root = make_project("root", vec![dep_normal("dep", false)], empty_features());
    let graph = make_graph(vec![
        (dep, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let res = resolve_features(
        &graph,
        &[1],
        &RootFeatureRequest::default(),
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let r = res.for_package(0);
    assert!(r.enabled_features.contains("d"));
}

#[test]
fn default_features_false_does_not_globally_disable() {
    // `a`'s edge drops `dep`'s defaults and `b`'s keeps them:
    // unification is additive, so selecting both enables them.
    let dep = make_project(
        "dep",
        Vec::new(),
        features(&["d"], &[("d", &[]), ("e", &[])]),
    );
    let a = make_project(
        "a",
        vec![dep_normal_with("dep", false, &["e"], false)],
        empty_features(),
    );
    let b = make_project("b", vec![dep_normal("dep", false)], empty_features());
    let graph = make_graph(vec![
        (dep, Vec::new()),
        (a, vec![(0, DependencyKind::Normal)]),
        (b, vec![(0, DependencyKind::Normal)]),
    ]);
    let dep_features = |roots: &[usize]| {
        resolve_features(
            &graph,
            roots,
            &RootFeatureRequest::default(),
            Some(&host()),
            &no_dev(),
        )
        .unwrap()
        .for_package(0)
        .enabled_features
        .clone()
    };
    assert_eq!(names(&dep_features(&[1])), vec!["e"]);
    assert_eq!(names(&dep_features(&[1, 2])), vec!["d", "default", "e"]);
}

#[test]
fn local_feature_cycle_is_terminating_and_recorded() {
    // `Features::validate` rejects feature cycles at load time;
    // inject one directly to check the worklist still terminates.
    let mut package = make_project("root", Vec::new(), empty_features());
    package.features = features(&[], &[("a", &["b"]), ("b", &["c"]), ("c", &["a"])]);
    let graph = make_graph(vec![(package, Vec::new())]);
    let mut explicit = BTreeSet::new();
    explicit.insert("a".to_owned());
    let res = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let r = res.for_package(0);
    assert_eq!(names(&r.enabled_features), vec!["a", "b", "c"]);
}

#[test]
fn unknown_local_feature_in_chain_errors_clearly() {
    // `Features::validate` rejects unknown local references at
    // parse time; the resolver still reports one it receives.
    let mut feats = features(&[], &[("a", &["nope"])]);
    feats.features.insert("a".into(), vec!["nope".into()]);
    let package = Package::with_config(cabin_core::PackageConfigInput {
        name: pkg("root"),
        version: ver(),
        targets: Vec::new(),
        dependencies: Vec::new(),
        features: Features::default(),
    })
    .unwrap();
    // Inject an unknown reference via direct field access.
    let mut package = package;
    package.features = feats;
    let graph = make_graph(vec![(package, Vec::new())]);
    let mut explicit = BTreeSet::new();
    explicit.insert("a".to_owned());
    let err = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap_err();
    assert_matches!(err, FeatureResolverError::UnknownFeature { .. });
}

/// `a` asks for a feature nothing declares, which fails when its turn
/// comes: after `b`, whose own broken entry is reported before `c`'s.
#[test]
fn a_queued_error_waits_for_its_turn() {
    let mut root = make_project("root", vec![], empty_features());
    root.features = features(
        &["a", "b", "c"],
        &[
            ("a", &["missing"]),
            ("b", &["dep:nowhere"]),
            ("c", &["dep:nowhere"]),
        ],
    );
    let graph = make_graph(vec![(root, vec![])]);
    let err = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest::default(),
        None,
        &no_dev(),
    )
    .unwrap_err();
    assert_matches!(err, FeatureResolverError::UnknownDependency { feature, .. } if feature == "b");
}

#[test]
fn deterministic_output_for_identical_inputs() {
    let dep = make_project(
        "dep",
        Vec::new(),
        features(&[], &[("a", &[]), ("b", &[]), ("c", &[])]),
    );
    let root = make_project(
        "root",
        vec![dep_normal_with("dep", false, &["a", "b", "c"], false)],
        empty_features(),
    );
    let graph = make_graph(vec![
        (dep, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let req = RootFeatureRequest::default();
    let r1 = resolve_features(&graph, &[1], &req, Some(&host()), &no_dev()).unwrap();
    let r2 = resolve_features(&graph, &[1], &req, Some(&host()), &no_dev()).unwrap();
    assert_eq!(r1, r2);
}

#[test]
fn dep_colon_skips_optional_dep_when_target_does_not_match() {
    // An optional dep guarded by a non-matching `cfg(...)` is
    // invisible to the feature resolver - `dep:openssl` cannot
    // enable a dep that does not apply on this host.  The
    // predicate names an `os` no platform has, so the test does
    // not depend on the host.
    use cabin_core::{Condition, ConditionKey};
    let openssl = make_project("openssl", Vec::new(), empty_features());
    let mut openssl_dep = dep_normal("openssl", true);
    openssl_dep.condition = Some(Condition::KeyValue {
        key: ConditionKey::Os,
        value: "this-os-never-matches".into(),
    });
    let root = make_project(
        "root",
        vec![openssl_dep],
        features(&[], &[("ssl", &["dep:openssl"])]),
    );
    let graph = make_graph(vec![
        (openssl, Vec::new()),
        (root, vec![(0, DependencyKind::Normal)]),
    ]);
    let mut explicit = BTreeSet::new();
    explicit.insert("ssl".to_owned());
    let res = resolve_features(
        &graph,
        &[1],
        &RootFeatureRequest {
            include_defaults: false,
            all_features: false,
            explicit_features: explicit,
        },
        Some(&host()),
        &no_dev(),
    )
    .unwrap();
    let r = res.for_package(1);
    assert!(r.enabled_features.contains("ssl"));
    assert!(
        !r.enabled_optional_deps.contains("openssl"),
        "openssl should not be enabled: {:?}",
        r.enabled_optional_deps,
    );
}

/// A build edge reaches its package in the build context only, with
/// the edge's own requests, so the target context's features never
/// leak in.  The edge's `cfg(...)` is evaluated for the declaring
/// unit's platform; the build-context package's own edges see the
/// build machine.
#[test]
fn build_edges_resolve_a_separate_context() {
    let linux = TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let windows = TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
    let only_on =
        |os: &str| Some(cabin_core::Condition::parse_cfg(&format!(r#"cfg(os = "{os}")"#)).unwrap());
    let root = make_project(
        "root",
        vec![
            dep_normal_with("util", false, &["loud"], true),
            Dependency {
                kind: DependencyKind::Build,
                condition: only_on("linux"),
                ..dep_normal_with("gen", false, &["fast"], true)
            },
        ],
        empty_features(),
    );
    let generator = make_project(
        "gen",
        vec![
            dep_normal_with("util", false, &[], false),
            Dependency {
                condition: only_on("windows"),
                ..dep_normal("winonly", false)
            },
        ],
        features(&[], &[("fast", &[])]),
    );
    let util = make_project(
        "util",
        Vec::new(),
        features(&["base"], &[("base", &[]), ("loud", &[])]),
    );
    let winonly = make_project("winonly", Vec::new(), empty_features());
    let graph = make_graph(vec![
        (
            root,
            vec![(2, DependencyKind::Normal), (1, DependencyKind::Build)],
        ),
        (
            generator,
            vec![(2, DependencyKind::Normal), (3, DependencyKind::Normal)],
        ),
        (util, Vec::new()),
        (winonly, Vec::new()),
    ]);
    let request = RootFeatureRequest::default();

    let target = resolve_features(&graph, &[0], &request, Some(&linux), &no_dev()).unwrap();
    assert_eq!(target.included, BTreeSet::from([0, 2]));
    assert_eq!(
        names(&target.for_package(2).enabled_features),
        vec!["base", "default", "loud"]
    );

    let build =
        resolve_build_context_features(&graph, &target, Some(&linux), Some(&windows)).unwrap();
    assert_eq!(build.included, BTreeSet::from([1, 2, 3]));
    assert_eq!(
        names(&build.for_package(1).enabled_features),
        vec!["default", "fast"]
    );
    assert!(build.for_package(2).enabled_features.is_empty());

    let target = resolve_features(&graph, &[0], &request, Some(&windows), &no_dev()).unwrap();
    let build =
        resolve_build_context_features(&graph, &target, Some(&windows), Some(&linux)).unwrap();
    assert!(build.included.is_empty());
}

/// A build tool declaring `util` both as a disabled optional
/// dependency and as a build dependency with `features = ["fast"]`
/// and no defaults: only the build declaration applies.
#[test]
fn a_disabled_optional_declaration_does_not_shadow_another_kind() {
    let root = make_project(
        "root",
        vec![Dependency {
            kind: DependencyKind::Build,
            ..dep_normal("gen", false)
        }],
        empty_features(),
    );
    let generator = make_project(
        "gen",
        vec![
            dep_normal("util", true),
            Dependency {
                kind: DependencyKind::Build,
                ..dep_normal_with("util", false, &["fast"], false)
            },
        ],
        empty_features(),
    );
    let util = make_project(
        "util",
        Vec::new(),
        features(&["base"], &[("base", &[]), ("fast", &[])]),
    );
    let graph = make_graph(vec![
        (root, vec![(1, DependencyKind::Build)]),
        (
            generator,
            vec![(2, DependencyKind::Normal), (2, DependencyKind::Build)],
        ),
        (util, Vec::new()),
    ]);
    let target = resolve_features(
        &graph,
        &[0],
        &RootFeatureRequest::default(),
        None,
        &no_dev(),
    )
    .unwrap();
    let build = resolve_build_context_features(&graph, &target, None, None).unwrap();
    assert_eq!(build.included, BTreeSet::from([1, 2]));
    assert_eq!(names(&build.for_package(2).enabled_features), vec!["fast"]);
}

/// A feature entry naming a build dependency enables an optional one
/// and requests its features on the build-machine unit only: the
/// target-context unit of the same package keeps what its own edges
/// ask.
#[test]
fn feature_entries_reach_build_dependencies_in_the_build_context() {
    let build = |dep: Dependency| Dependency {
        kind: DependencyKind::Build,
        ..dep
    };
    let root = make_project(
        "root",
        vec![
            build(dep_normal("gen", true)),
            build(dep_normal("util", false)),
            dep_normal("lib", false),
            dep_normal("both", false),
            build(dep_normal("both", false)),
        ],
        features(
            &[],
            &[
                ("codegen", &["dep:gen"]),
                ("fast", &["util/fast"]),
                ("fast-gen", &["gen/fast"]),
                ("fast-both", &["both/fast"]),
                ("bad", &["dep:util"]),
            ],
        ),
    );
    let generator = make_project("gen", Vec::new(), features(&[], &[("fast", &[])]));
    let util = make_project("util", Vec::new(), features(&[], &[("fast", &[])]));
    let lib = make_project("lib", vec![dep_normal("util", false)], empty_features());
    let both = make_project("both", Vec::new(), features(&[], &[("fast", &[])]));
    let graph = make_graph(vec![
        (
            root,
            vec![
                (1, DependencyKind::Build),
                (2, DependencyKind::Build),
                (3, DependencyKind::Normal),
                (4, DependencyKind::Normal),
                (4, DependencyKind::Build),
            ],
        ),
        (generator, Vec::new()),
        (util, Vec::new()),
        (lib, vec![(2, DependencyKind::Normal)]),
        (both, Vec::new()),
    ]);
    let resolve = |feature: Option<&str>| {
        let request = RootFeatureRequest {
            explicit_features: feature.into_iter().map(str::to_owned).collect(),
            ..RootFeatureRequest::default()
        };
        let target = resolve_features(&graph, &[0], &request, Some(&host()), &no_dev())?;
        let build = resolve_build_context_features(&graph, &target, Some(&host()), Some(&host()))?;
        Ok::<_, FeatureResolverError>((target, build))
    };

    let (target, build) = resolve(None).unwrap();
    assert!(target.for_package(0).enabled_optional_deps.is_empty());
    assert_eq!(build.included, BTreeSet::from([2, 4]));

    let (target, build) = resolve(Some("codegen")).unwrap();
    assert!(target.is_optional_dep_enabled(0, "gen"));
    assert_eq!(target.included, BTreeSet::from([0, 2, 3, 4]));
    assert_eq!(build.included, BTreeSet::from([1, 2, 4]));
    assert_eq!(names(&build.for_package(1).enabled_features), ["default"]);

    let (target, build) = resolve(Some("fast")).unwrap();
    assert_eq!(names(&target.for_package(2).enabled_features), ["default"]);
    assert_eq!(build.included, BTreeSet::from([2, 4]));
    assert_eq!(
        names(&build.for_package(2).enabled_features),
        ["default", "fast"]
    );

    let (_, build) = resolve(Some("fast-gen")).unwrap();
    assert_eq!(build.included, BTreeSet::from([1, 2, 4]));
    assert_eq!(
        names(&build.for_package(1).enabled_features),
        ["default", "fast"]
    );

    // A name under both kinds takes the request in each context.
    let (target, build) = resolve(Some("fast-both")).unwrap();
    for context in [&target, &build] {
        assert_eq!(
            names(&context.for_package(4).enabled_features),
            ["default", "fast"]
        );
    }

    assert_matches!(
        resolve(Some("bad")).unwrap_err(),
        FeatureResolverError::DepIsNotOptional { dependency, .. } if dependency == "util"
    );
}

/// `dep:foo` is no error on a platform that gates the optional
/// declaration of `foo` off and keeps a required one of another kind:
/// it enables nothing there.
#[test]
fn dep_colon_accepts_an_optional_declaration_only_another_platform_keeps() {
    let linux = TargetPlatform::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let windows = TargetPlatform::from_triple("x86_64-pc-windows-msvc").unwrap();
    let root = make_project(
        "root",
        vec![
            Dependency {
                condition: Some(
                    cabin_core::Condition::parse_cfg(r#"cfg(os = "windows")"#).unwrap(),
                ),
                ..dep_normal("foo", true)
            },
            Dependency {
                kind: DependencyKind::Build,
                ..dep_normal("foo", false)
            },
        ],
        features(&[], &[("with-foo", &["dep:foo"])]),
    );
    let foo = make_project("foo", Vec::new(), empty_features());
    let graph = make_graph(vec![
        (
            root,
            vec![(1, DependencyKind::Normal), (1, DependencyKind::Build)],
        ),
        (foo, Vec::new()),
    ]);
    let request = RootFeatureRequest {
        explicit_features: BTreeSet::from(["with-foo".to_owned()]),
        ..RootFeatureRequest::default()
    };
    let on =
        |platform| resolve_features(&graph, &[0], &request, Some(platform), &no_dev()).unwrap();
    assert!(!on(&linux).is_optional_dep_enabled(0, "foo"));
    assert_eq!(on(&linux).included, BTreeSet::from([0]));
    assert_eq!(on(&windows).included, BTreeSet::from([0, 1]));
}

/// A package of a generated graph: its dependencies, its default
/// features, and its feature table.
type Generated = (Vec<Dependency>, Vec<String>, Vec<(String, Vec<String>)>);

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        // Knuth's MMIX multiplier and increment.
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005);
        self.0 = self.0.wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % sides
    }

    fn coin(&mut self) -> bool {
        self.roll(2) == 1
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for last in (1..items.len()).rev() {
            items.swap(last, self.roll(last + 1));
        }
    }
}

/// Packages `p0`, `p1`, ..., each depending on some of the later
/// ones, with features `f0`, `f1`, ... whose entries imply a later
/// feature, enable an optional dependency, or request a feature of a
/// dependency.
fn generate(dice: &mut Dice) -> Vec<Generated> {
    let count = 2 + dice.roll(3);
    let declared: Vec<Vec<String>> = (0..count)
        .map(|_| (0..dice.roll(4)).map(|f| format!("f{f}")).collect())
        .collect();
    let mut packages = Vec::new();
    for package in 0..count {
        let mut deps = Vec::new();
        for (target, theirs) in declared.iter().enumerate().skip(package + 1) {
            if dice.coin() {
                let requested = theirs.iter().filter(|_| dice.coin());
                let requested: Vec<&str> = requested.map(String::as_str).collect();
                let (optional, defaults) = (dice.coin(), dice.coin());
                let name = format!("p{target}");
                deps.push(dep_normal_with(&name, optional, &requested, defaults));
            }
        }
        let default = declared[package].iter().filter(|_| dice.coin());
        let default = default.cloned().collect();
        let mut table = Vec::new();
        for (feature, name) in declared[package].iter().enumerate() {
            let mut entries = Vec::new();
            for _ in 0..dice.roll(4) {
                let later = &declared[package][feature + 1..];
                let optional: Vec<_> = deps.iter().filter(|dep| dep.optional).collect();
                let dep = (!deps.is_empty()).then(|| &deps[dice.roll(deps.len())]);
                let theirs = dep.map(|dep| (dep, &declared[target_of(dep)]));
                match (dice.roll(3), theirs) {
                    (0, _) if !later.is_empty() => {
                        entries.push(later[dice.roll(later.len())].clone());
                    }
                    (1, _) if !optional.is_empty() => {
                        let dep = optional[dice.roll(optional.len())];
                        entries.push(format!("dep:{}", dep.name));
                    }
                    (2, Some((dep, theirs))) if !theirs.is_empty() => {
                        let feature = &theirs[dice.roll(theirs.len())];
                        entries.push(format!("{}/{feature}", dep.name));
                    }
                    _ => {}
                }
            }
            table.push((name.clone(), entries));
        }
        packages.push((deps, default, table));
    }
    packages
}

/// The index of the package `dep` names.
fn target_of(dep: &Dependency) -> usize {
    dep.name.as_str()[1..].parse().unwrap()
}

fn graph_of(packages: &[Generated]) -> PackageGraph {
    let package = |(index, (deps, default, table)): (usize, &Generated)| {
        let features = Features {
            default: default.clone(),
            features: table.iter().cloned().collect(),
        };
        let edges = deps.iter().map(|dep| (target_of(dep), dep.kind)).collect();
        let package = make_project(&format!("p{index}"), deps.clone(), features);
        (package, edges)
    };
    make_graph(packages.iter().enumerate().map(package).collect())
}

/// What a request on `p0` enables, by applying every rule of feature
/// resolution until none adds anything.
fn closure(packages: &[Generated], request: &RootFeatureRequest) -> FeatureResolution {
    let mut resolution = FeatureResolution {
        per_package: (0..packages.len())
            .map(|index| (index, Default::default()))
            .collect(),
        included: BTreeSet::from([0]),
        versioned_requests: BTreeMap::new(),
    };
    let default = || DEFAULT_FEATURE_KEY.to_owned();
    let root = resolution.per_package.get_mut(&0).unwrap();
    root.enabled_features
        .extend(request.include_defaults.then(default));
    root.enabled_features
        .extend(request.explicit_features.iter().cloned());
    loop {
        let before = resolution.clone();
        let mut enable = |package: usize, feature: String| {
            let package = resolution.per_package.get_mut(&package).unwrap();
            package.enabled_features.insert(feature);
        };
        let mut include = BTreeSet::new();
        let mut enable_dep = BTreeSet::new();
        for (index, (deps, defaults, table)) in packages.iter().enumerate() {
            let package = &before.per_package[&index];
            // An edge is active when its package is included and it
            // is not optional, or when a feature enabled it.
            for dep in deps {
                let enabled = package.enabled_optional_deps.contains(dep.name.as_str());
                if if dep.optional {
                    enabled
                } else {
                    before.included.contains(&index)
                } {
                    include.insert(target_of(dep));
                    if dep.default_features {
                        enable(target_of(dep), default());
                    }
                    for feature in &dep.features {
                        enable(target_of(dep), feature.clone());
                    }
                }
            }
            if package.enabled_features.contains(DEFAULT_FEATURE_KEY) {
                for feature in defaults {
                    enable(index, feature.clone());
                }
            }
            for (name, entries) in table {
                if !package.enabled_features.contains(name) {
                    continue;
                }
                for entry in entries {
                    let (dep, feature) = match FeatureEntry::parse(entry).unwrap() {
                        FeatureEntry::Local(feature) => {
                            enable(index, feature);
                            continue;
                        }
                        FeatureEntry::OptionalDep(dep) => (dep, None),
                        FeatureEntry::DepFeature { dep, feature } => (dep, Some(feature)),
                    };
                    let declared = deps.iter().find(|declared| declared.name.as_str() == dep);
                    let declared = declared.unwrap();
                    if let Some(feature) = feature {
                        enable(target_of(declared), feature);
                    }
                    if declared.optional {
                        enable_dep.insert((index, dep));
                    }
                }
            }
        }
        resolution.included.extend(include);
        for (index, dep) in enable_dep {
            let package = resolution.per_package.get_mut(&index).unwrap();
            package.enabled_optional_deps.insert(dep);
        }
        if resolution == before {
            return resolution;
        }
    }
}

/// The worklist enables exactly what the rules imply, in whatever
/// order a manifest declares its dependencies and feature entries.
#[test]
fn resolution_is_the_closure_of_its_rules_whatever_the_declaration_order() {
    let mut dice = Dice(1);
    let mut deep = 0;
    for _ in 0..20_000 {
        let mut packages = generate(&mut dice);
        let asked = packages[0].2.iter().filter(|_| dice.coin());
        let request = RootFeatureRequest {
            explicit_features: asked.map(|(name, _)| name.clone()).collect(),
            include_defaults: dice.coin(),
            all_features: false,
        };
        let expected = closure(&packages, &request);
        let direct = |index: &usize| packages[0].0.iter().any(|dep| target_of(dep) == *index);
        let mut included = expected.included.iter();
        deep += usize::from(included.any(|index| *index != 0 && !direct(index)));
        let resolve = |packages: &[Generated]| {
            resolve_features(&graph_of(packages), &[0], &request, None, &no_dev()).unwrap()
        };
        assert_eq!(resolve(&packages), expected, "{packages:#?} {request:?}");
        for (deps, default, table) in &mut packages {
            dice.shuffle(deps);
            dice.shuffle(default);
            for (_, entries) in table {
                dice.shuffle(entries);
            }
        }
        assert_eq!(resolve(&packages), expected, "{packages:#?} {request:?}");
    }
    // Many of the graphs include a package the root does not name.
    assert!(deep > 1_000, "{deep}");
}
