//! Publish verification: before `cabin publish` writes or uploads
//! anything, each package of the batch is built from the archive that
//! would be published, and each port is tested through its consumers.
//!
//! The archive is extracted into a temporary directory and built there
//! as `cabin build` builds a package, so a file the archive lacks
//! fails the build however complete the checkout is.  A port's archive
//! is a recipe, not a source tree: its consumer tests, in the port's
//! `tests/` directory, are built against it and run instead.  Registry
//! dependencies resolve through the usual pipeline against the
//! registry the publish targets, with one substitution
//! ([`Candidates`]): the names of the batch's own packages are read
//! from a scratch file registry that holds exactly the staged
//! candidates.  No `[patch]` or `[source-replacement]` applies, so
//! nothing local stands in for what the registry serves.  Apart from a
//! port's consumer tests, no test target is built or run.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use cabin_build::ManifestTargetSelector;
use cabin_core::standard_compatibility::{
    Requirement, dependency_attributes, req_of_c, req_of_cxx,
};
use cabin_core::{CStandard, CxxStandard, InterfaceRequirement, StandardLevel, TargetKind};
use cabin_package::StagedPackage;
use camino::Utf8Path;

use super::build_prep::{
    DevActivation, PreparedWorkspace, WorkspacePipelineArgs, build_prepared, prepare_workspace_with,
};
use super::config::{IndexSourceKind, ResolvedIndexSource};
use super::resolve::Candidates;
use super::{Reporter, ToolchainSelectionArgs, WorkspaceSelectionArgs};

/// The package `cabin publish` generates to test a port: it requires the
/// candidate and links its libraries from one `test` target per
/// language.  A published package's name has a scope, so none is this
/// one.
const CONSUMER: &str = "cabin-publish-consumer";

/// The file registry at `dir` as the source of a build's registry
/// dependencies.
pub(super) fn file_registry(dir: &Path) -> Result<ResolvedIndexSource> {
    let dir = Utf8Path::from_path(dir)
        .with_context(|| format!("registry path {} is not valid UTF-8", dir.display()))?;
    Ok(ResolvedIndexSource {
        kind: IndexSourceKind::Path(dir.to_path_buf()),
        user_chosen: true,
        from_project: false,
    })
}

/// Verify every package of `batch`.  Each comes with the manifest it
/// was staged from and the registry its dependencies are read from,
/// `None` when there is none to read and the batch is its own only
/// source.  `token` is the credential for those registries when it is
/// not a stored one; `test_timeout` limits each consumer test of a
/// port.
pub(super) fn verify(
    batch: &[(&StagedPackage, &Path, Option<ResolvedIndexSource>)],
    token: Option<&cabin_credentials::Token>,
    test_timeout: Option<Duration>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    // Dropped, and so deleted, after everything that holds a file in it.
    let scratch = tempfile::Builder::new()
        .prefix("cabin-publish-")
        .tempdir()
        .context("failed to create a temporary build directory")?;
    let registry = scratch.path().join("registry");
    let mut names = BTreeSet::new();
    for (staged, _, _) in batch {
        cabin_publish::write_candidate(staged, &registry)?;
        names.insert(staged.name.clone());
    }
    let candidates_alone = file_registry(&registry)?;
    for (number, (staged, manifest_path, target)) in batch.iter().enumerate() {
        let target = target.as_ref().unwrap_or(&candidates_alone);
        reporter.status(
            "Verifying",
            format_args!("{} {}", staged.name.as_str(), staged.version),
        );
        let candidates = Candidates {
            registry: &registry,
            names: &names,
            target,
            token,
        };
        let work = scratch.path().join(number.to_string());
        let (verified, how) = if staged.metadata.upstream.is_some() {
            // Beside the manifest staging packaged, which a symlink to it
            // does not move.
            let tests = cabin_fs::canonicalize(manifest_path)
                .with_context(|| format!("failed to resolve {}", manifest_path.display()))?
                .parent()
                .expect("a manifest path names a file")
                .join("tests");
            (
                test_port(
                    staged,
                    &tests,
                    &work,
                    &candidates,
                    test_timeout,
                    reporter,
                    color,
                ),
                "running its consumer tests",
            )
        } else {
            (
                build(staged, &work, &candidates, reporter, color),
                "building its packaged archive",
            )
        };
        verified.with_context(|| {
            format!(
                "failed to verify `{} {}` by {how}",
                staged.name.as_str(),
                staged.version
            )
        })?;
    }
    Ok(())
}

fn build(
    staged: &StagedPackage,
    work: &Path,
    candidates: &Candidates<'_>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    let archive = work.join("archive.zip");
    let package = work.join("package");
    fs::create_dir_all(work).with_context(|| format!("failed to create {}", work.display()))?;
    fs::write(&archive, &staged.archive_bytes)
        .with_context(|| format!("failed to write {}", archive.display()))?;
    cabin_artifact::safe_extract_zip(
        &archive,
        &package,
        cabin_artifact::SafeExtractOptions::default(),
    )?;
    // The archive of a workspace's root package is a workspace with a
    // default selection of its own.
    let prepared = prepare(
        &package.join("cabin.toml"),
        &work.join("build"),
        Some(staged.name.as_str()),
        DevActivation::Disabled,
        candidates,
        reporter,
    )?;
    let jobs = super::config::resolve_build_jobs(None, &prepared.effective_config)?;
    build_prepared(&prepared, None, false, color, jobs, reporter)?;
    Ok(())
}

/// Test the port `staged` through its consumers in `tests`: the
/// generated one, which builds every target the port builds by default
/// and links its libraries from `tests/main.cc` and `tests/main.c`, and
/// each consumer package, a directory of `tests` that holds a
/// `cabin.toml`.  At least one consumer test must run on this platform.
fn test_port(
    staged: &StagedPackage,
    tests: &Path,
    work: &Path,
    candidates: &Candidates<'_>,
    timeout: Option<Duration>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<()> {
    let port = staged.name.as_str();
    let package = &staged.package;
    let defaults = package
        .features
        .expand(&package.features.default.iter().cloned().collect());
    let built: Vec<&cabin_core::Target> = package
        .targets
        .iter()
        .filter(|target| {
            target.kind.is_default_buildable()
                && target.missing_required_features(&defaults).is_empty()
        })
        .collect();
    // The consumers a library has, as the ports have always been
    // tested: C++ unless it declares no C++ interface, and C when it
    // declares that or a C interface.
    let standards = cabin_core::resolve_language_standards(&package.language);
    let (mut c, mut cxx) = (Vec::new(), Vec::new());
    for target in built.iter().filter(|target| target.kind.is_library_like()) {
        let attributes = dependency_attributes(target, &standards, &package.language);
        let no_cxx = attributes.decl_cxx == Some(InterfaceRequirement::None);
        if !no_cxx {
            cxx.push((target.name.as_str(), req_of_cxx(&attributes)));
        }
        if no_cxx
            || matches!(
                attributes.decl_c,
                Some(InterfaceRequirement::Requirement(_))
            )
        {
            c.push((target.name.as_str(), req_of_c(&attributes)));
        }
    }

    let consumer = work.join("consumer");
    fs::create_dir_all(&consumer)
        .with_context(|| format!("failed to create {}", consumer.display()))?;
    let mut manifest = format!(
        "[package]\nname = \"{CONSUMER}\"\nversion = \"0.0.0\"\n{}{}\n[dependencies]\n\"{port}\" = \"={}\"\n",
        consumer_standard("c-standard", tests, "main.c", "C", port, &c, CStandard::C11)?,
        consumer_standard(
            "cxx-standard",
            tests,
            "main.cc",
            "C++",
            port,
            &cxx,
            CxxStandard::Cxx17
        )?,
        staged.version
    );
    let mut selectors: Vec<ManifestTargetSelector> = built
        .iter()
        .map(|target| ManifestTargetSelector {
            package: Some(port.to_owned()),
            name: target.name.as_str().to_owned(),
        })
        .collect();
    let c_links: Vec<&str> = c.iter().map(|(target, _)| *target).collect();
    let cxx_links: Vec<&str> = cxx.iter().map(|(target, _)| *target).collect();
    for (name, source, links) in [("c", "main.c", c_links), ("cxx", "main.cc", cxx_links)] {
        if links.is_empty() {
            continue;
        }
        fs::copy(tests.join(source), consumer.join(source))
            .with_context(|| format!("failed to copy {}", tests.join(source).display()))?;
        let deps: Vec<String> = links
            .iter()
            .map(|target| format!("\"{port}:{target}\""))
            .collect();
        let _ = write!(
            manifest,
            "\n[target.{name}]\ntype = \"test\"\nsources = [\"{source}\"]\ndeps = [{}]\n",
            deps.join(", ")
        );
        selectors.push(ManifestTargetSelector {
            package: Some(CONSUMER.to_owned()),
            name: name.to_owned(),
        });
    }
    let mut ran = 0;
    if !selectors.is_empty() {
        fs::write(consumer.join("cabin.toml"), manifest)
            .with_context(|| format!("failed to write {}", consumer.display()))?;
        let prepared = prepare(
            &consumer.join("cabin.toml"),
            &work.join("build"),
            Some(CONSUMER),
            // Its tests then count toward the standards resolution prefers.
            DevActivation::SelectedPrimaries,
            candidates,
            reporter,
        )?;
        ran += build_and_run(&prepared, selectors, timeout, reporter, color)?;
    }

    let mut packages = Vec::new();
    match fs::read_dir(tests) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        entries => {
            for entry in entries.with_context(|| format!("failed to read {}", tests.display()))? {
                let path = entry
                    .with_context(|| format!("failed to read {}", tests.display()))?
                    .path();
                let hidden = path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with('.'));
                if !hidden && path.join("cabin.toml").is_file() {
                    packages.push(path);
                }
            }
        }
    }
    packages.sort();
    let platform = cabin_core::TargetPlatform::current();
    let here = cabin_core::ConditionContext::platform_only(&platform);
    for (number, path) in packages.iter().enumerate() {
        let declared = cabin_manifest::load_manifest(path.join("cabin.toml"))?.package;
        let uses: Vec<&cabin_core::Dependency> = declared
            .iter()
            .flat_map(|declared| &declared.dependencies)
            .filter(|dependency| dependency.name == staged.name)
            .collect();
        let (Some(declared), false) = (&declared, uses.is_empty()) else {
            bail!(
                "{} is no consumer package of `{port}`: it does not depend on it",
                path.display()
            );
        };
        let applies: Vec<_> = uses
            .into_iter()
            .filter(|dependency| {
                dependency
                    .condition
                    .as_ref()
                    .is_none_or(|condition| condition.evaluate(&here))
            })
            .collect();
        // Before its build is prepared, which another platform's
        // consumer may not survive here.
        if applies.is_empty() {
            reporter.status(
                "Skipping",
                format_args!(
                    "{}: its dependency on `{port}` does not apply on this platform",
                    path.display()
                ),
            );
            continue;
        }
        // Built from a copy, as a build writes a lockfile beside the
        // manifest, and resolved afresh, as one there pins what the
        // registry served before.
        let copy = work.join("packages").join(number.to_string());
        copy_dir(path, &copy)
            .with_context(|| format!("failed to copy {} to {}", path.display(), copy.display()))?;
        match fs::remove_file(copy.join("cabin.lock")) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                return Err(err).context(format!("failed to remove {}", copy.display()));
            }
            _ => {}
        }
        let prepared = prepare(
            &copy.join("cabin.toml"),
            &work.join(format!("build-{number}")),
            // Its workspace members, whose declarations are not read here,
            // are not built.
            Some(declared.name.as_str()),
            DevActivation::SelectedPrimaries,
            candidates,
            reporter,
        )?;
        let graph = &prepared.graph;
        // The graph holds the port whenever any platform's dependency
        // on it is active, so its presence does not say this build uses it.
        let builds = graph.root_package.is_some_and(|consumer| {
            applies.iter().any(|dependency| {
                !dependency.optional
                    || prepared
                        .feature_resolution
                        .is_optional_dep_enabled(consumer, port)
            })
        });
        let Some(index) = graph.index_of(port).filter(|_| builds) else {
            bail!(
                "consumer package {} does not build `{port}`: its dependency on it is optional \
                 and left off",
                path.display()
            );
        };
        let version = &graph.packages[index].package.version;
        if *version != staged.version {
            bail!(
                "consumer package {} builds `{port} {version}`, not the {} it tests",
                path.display(),
                staged.version
            );
        }
        // A path dependency wins over the candidates.
        if let Some(copied) = candidates.names.iter().find(|name| {
            graph.index_of(name.as_str()).is_some_and(|package| {
                graph.packages[package].kind != cabin_workspace::PackageKind::Registry
            })
        }) {
            bail!(
                "consumer package {} builds a local copy of `{}`, not the one this publish stages",
                path.display(),
                copied.as_str()
            );
        }
        let selectors: Vec<ManifestTargetSelector> = cabin_build::select_targets_of_kind(
            &prepared.graph,
            Some(&prepared.resolved_selection.packages),
            TargetKind::Test,
        )
        .into_iter()
        .filter(|selector| {
            cabin_build::selector_required_features_met(
                selector,
                &prepared.graph,
                &prepared.enabled_features,
            )
        })
        .collect();
        if selectors.is_empty() {
            bail!(
                "consumer package {} has no `test` target to run",
                path.display()
            );
        }
        ran += build_and_run(&prepared, selectors, timeout, reporter, color)?;
    }
    if ran == 0 {
        bail!(
            "no consumer test of `{port}` runs on this platform: a port with a library tests it \
             from {}, and one without tests its programs from a consumer package there",
            tests.display()
        );
    }
    Ok(())
}

/// The `<key> = "<level>"` line of the generated consumer for one
/// language, empty when no library of `port` has an interface in it.
/// `links` are those libraries with what each requires of a consumer;
/// the level is `default`, moved into what they all admit.  The
/// consumer test `tests/<source>` must exist exactly when `links` is
/// not empty.
fn consumer_standard<S: StandardLevel>(
    key: &str,
    tests: &Path,
    source: &str,
    language: &str,
    port: &str,
    links: &[(&str, Requirement<S>)],
    default: S,
) -> Result<String> {
    let file = tests.join(source);
    if links.is_empty() {
        if file.exists() {
            bail!(
                "{} is unused: no library `{port}` builds by default has a {language} interface",
                file.display()
            );
        }
        return Ok(String::new());
    }
    if !file.is_file() {
        let names: Vec<&str> = links.iter().map(|(name, _)| *name).collect();
        bail!(
            "`{port}` has no consumer test {}, which the {language} interface of {} needs",
            file.display(),
            names.join(", ")
        );
    }
    let joined = Requirement::join_all(links.iter().map(|(_, requirement)| *requirement));
    let level = joined.lower_bound().map_or(default, |min| default.max(min));
    let level = joined.upper_bound().map_or(level, |max| level.min(max));
    Ok(format!("{key} = \"{}\"\n", level.level_str()))
}

/// Prepare the workspace of `manifest` for a verifying build in
/// `build_dir`, selecting `package` (else the default selection).
fn prepare(
    manifest: &Path,
    build_dir: &Path,
    package: Option<&str>,
    dev: DevActivation,
    candidates: &Candidates<'_>,
    reporter: Reporter,
) -> Result<PreparedWorkspace> {
    // `no_patches`: the registry is read as it is.
    prepare_workspace_with(
        &WorkspacePipelineArgs {
            manifest_path: Some(manifest),
            offline: false,
            cache_dir: None,
            build_dir: Some(build_dir),
            locked: false,
            frozen: false,
            no_patches: true,
            features: &[],
            all_features: false,
            no_default_features: false,
            index_path: None,
            index_url: None,
            profile: None,
            release: false,
            workspace_selection: &WorkspaceSelectionArgs {
                package: package.into_iter().map(str::to_owned).collect(),
                ..WorkspaceSelectionArgs::default()
            },
            toolchain: &ToolchainSelectionArgs::default(),
            dev,
            build_context: true,
            install: false,
        },
        Some(candidates),
        reporter,
    )
}

/// Build `selectors` of `prepared` and run the `test` targets of its
/// selected packages among them, one at a time.  Returns how many ran;
/// any that failed, timed out or did not start refuses the publish.
fn build_and_run(
    prepared: &PreparedWorkspace,
    selectors: Vec<ManifestTargetSelector>,
    timeout: Option<Duration>,
    reporter: Reporter,
    color: cabin_core::ColorChoice,
) -> Result<usize> {
    let jobs = super::config::resolve_build_jobs(None, &prepared.effective_config)?;
    // The lock stays held until the tests have run.
    let (plan_graph, _built) =
        build_prepared(prepared, Some(selectors), false, color, jobs, reporter)?;
    let mut plan = cabin_test::plan_tests(
        &prepared.graph,
        &plan_graph,
        Some(&prepared.resolved_selection.packages),
    );
    super::test::populate_test_env_overlay(
        &mut plan,
        &prepared.graph,
        &plan_graph,
        &prepared.profile,
        &prepared.build_root,
        &prepared.build_dir,
    )?;
    let summary = cabin_test::run_tests(
        &plan,
        &cabin_test::TestRunOptions {
            args: Vec::new(),
            jobs: NonZeroUsize::MIN,
            timeout,
            runner: prepared.runner.clone(),
        },
        &mut cabin_test::StreamingSink {
            stdout: reporter.out(),
            stderr: std::io::stderr(),
        },
    )?;
    if !summary.all_passed() {
        bail!(
            "{} of {} consumer tests failed",
            summary.failed(),
            summary.total()
        );
    }
    Ok(summary.total())
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let to = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else {
            fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}
