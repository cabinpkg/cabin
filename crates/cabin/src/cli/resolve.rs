//! `cabin resolve` / `cabin update` / `cabin fetch`, plus the shared
//! artifact and lockfile orchestration every versioned-dependency
//! command runs: the lock policy, the resolve -> lockfile -> fetch
//! pipeline, and the index loading it depends on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use cabin_artifact::{ArtifactCache, FetchEntry, FetchOptions, FetchPlan, FetchedPackage};
use cabin_core::{DependencyKind, PackageName, UpstreamProvenance};
use cabin_index::{IndexEntry, PackageIndex, VersionMetadata};
use cabin_lockfile::{LockedPackage, Lockfile};
use cabin_resolver::{
    LockedVersion, ResolveInput, ResolveMode, ResolveOutput, ResolvedPackage, ResolvedSource,
};
use cabin_workspace::{PackageGraph, RegistryPackageSource};
use vstd::prelude::*;

use super::seed::{ResolutionSeed, SeedInputs};
use super::{
    Context, FetchArgs, Reporter, ResolveArgs, ResolveFormat, Result, UpdateArgs,
    WorkspaceSelectionArgsForUpdate, absolutise, bail, build_selection_request,
    build_workspace_selection, emit_fetch_output, enabled_features_by_package,
    resolve_invocation_manifest,
};

/// The candidates of one `cabin publish` batch, for publish
/// verification: `names` are read from the scratch file registry at
/// `registry` and from nowhere else, so a version the target registry
/// already serves under a candidate's name never stands in for the
/// candidate.  Every other name is read from `target`.
pub(crate) struct Candidates<'a> {
    pub(crate) registry: &'a Path,
    pub(crate) names: &'a BTreeSet<PackageName>,
    pub(crate) target: &'a crate::cli::config::ResolvedIndexSource,
    /// The credential for `target` when it is not a stored one: the
    /// token a trusted-publishing run minted.
    pub(crate) token: Option<&'a cabin_credentials::Token>,
}

/// Where resolution reads package metadata: a file registry or a
/// sparse HTTP one, each read one package document at a time by name.
enum MetadataSource {
    File(cabin_index::FileIndex),
    Http(Box<cabin_index_http::HttpIndex>),
    /// A registry under the [`Candidates`] of a publish.
    Candidates {
        candidates: cabin_index::FileIndex,
        names: BTreeSet<PackageName>,
        target: Box<MetadataSource>,
    },
}

impl MetadataSource {
    /// Read `roots`, skipping the names in `known`. Unless probing a
    /// saved build, prefetch their non-optional dependencies as well.
    fn load(
        &self,
        roots: &[PackageName],
        known: &BTreeSet<PackageName>,
        read: IndexRead,
    ) -> Result<PackageIndex> {
        match self {
            Self::File(index) => index
                .load_package_index(roots, known)
                .with_context(|| format!("failed to load index at {}", index.root().display())),
            Self::Http(saved) if read.probing() => {
                // A newer, unselected version can reference a document
                // we never saved. Let the solver request only the names
                // it needs, including the pinned revision's dependencies.
                let mut index = saved.load_package_index(&[], known)?;
                for name in roots.iter().filter(|name| !known.contains(*name)) {
                    index
                        .packages
                        .insert(name.clone(), saved.fetch_package(name)?);
                }
                Ok(index)
            }
            Self::Http(index) => Ok(index.load_package_index(roots, known)?),
            Self::Candidates { target, .. } => {
                // The walk crosses between the two registries, so it
                // runs here; the empty load gives the target's root.
                let mut index = target.load(&[], known, read)?;
                index.packages =
                    cabin_index::walk_dependencies(roots, known, self.is_saved(), |wave| {
                        self.read(wave)
                    })?;
                Ok(index)
            }
        }
    }

    /// Whether this is the saved copy of an HTTP index.
    fn is_saved(&self) -> bool {
        match self {
            Self::File(_) => false,
            Self::Http(index) => index.client().is_none(),
            Self::Candidates { target, .. } => target.is_saved(),
        }
    }

    /// Warn if a later run without the network will miss what this one
    /// read.
    fn warn_unsaved(&self, reporter: Reporter) {
        match self {
            Self::File(_) => {}
            Self::Http(index) => {
                if let Some(failure) = index.save_failure() {
                    warn_unsaved(reporter, &failure);
                }
            }
            Self::Candidates { target, .. } => target.warn_unsaved(reporter),
        }
    }

    /// Read each of `names`, `None` for one the source does not have.
    fn read(&self, names: &[PackageName]) -> Result<Vec<Option<cabin_index::IndexEntry>>> {
        match self {
            Self::File(index) => names
                .iter()
                .map(|name| index.read_package(name))
                .collect::<Result<_, _>>()
                .with_context(|| format!("failed to load index at {}", index.root().display())),
            Self::Http(index) => Ok(index.fetch_wave(names)?),
            Self::Candidates {
                candidates,
                names: own,
                target,
            } => {
                let other: Vec<PackageName> = names
                    .iter()
                    .filter(|name| !own.contains(*name))
                    .cloned()
                    .collect();
                let mut theirs = target.read(&other)?.into_iter();
                names
                    .iter()
                    .map(|name| {
                        if own.contains(name) {
                            Ok(candidates.read_package(name)?)
                        } else {
                            Ok(theirs
                                .next()
                                .expect("the target answers every name it is asked"))
                        }
                    })
                    .collect()
            }
        }
    }
}

/// Resolve `input` against the metadata `source` serves, reading it on
/// demand: the initial walk follows non-optional edges only, so the
/// metadata of an optional dependency a feature enables, or of a fork's
/// dependency, is read here.  The solve itself stays free of I/O and
/// restarts after each read, which loads every unfetched name the round
/// reached; every round loads a new name, so the loop ends.  `lean`
/// skips the hold-back report.  Each round first gives the lockfile's
/// kept pins their revisions' metadata, which the fetch plan and
/// lockfile writer then read too.  Returns the index the solve read.
#[tracing::instrument(level = "info", skip_all, fields(rounds = tracing::field::Empty))]
fn resolve_with_lazy_index(
    input: &ResolveInput,
    source: &MetadataSource,
    read: IndexRead,
    lean: bool,
    reporter: Reporter,
) -> Result<(ResolveOutput, PackageIndex)> {
    let roots: Vec<PackageName> = input.root_dependencies.keys().cloned().collect();
    let mut known: BTreeSet<PackageName> = input.local_packages.keys().cloned().collect();
    let mut index = source.load(&roots, &known, read)?;
    known.extend(index.packages.keys().cloned());
    let mut rounds: u64 = 0;
    loop {
        rounds += 1;
        tracing::Span::current().record("rounds", rounds);
        cabin_resolver::select_locked_revisions(input, &mut index);
        let result = if lean {
            cabin_resolver::resolve_packages(input, &index)
        } else {
            cabin_resolver::resolve(input, &index)
        };
        match result {
            Err(cabin_resolver::ResolveError::MetadataNeeded(names)) => {
                let names: Vec<PackageName> = names.into_iter().collect();
                let loaded = source.load(&names, &known, read)?;
                known.extend(loaded.packages.keys().cloned());
                index.packages.extend(loaded.packages);
            }
            result => {
                source.warn_unsaved(reporter);
                if read.warn_if_stale(source.is_saved(), result.is_err()) {
                    reporter.warning(format_args!(
                        "without the network, the index is the copy that earlier runs saved, \
                         which may be older than `cabin.lock`; run once with the network \
                         before you update the lockfile"
                    ));
                }
                let output = result.context("dependency resolution failed")?;
                refuse_system_dependencies(&output, &index)?;
                // A probe that succeeds changes no lockfile, and what
                // another one selected is dropped.
                if !read.probing() {
                    for (name, version, reason) in
                        cabin_resolver::not_considered(input, &index, &output)
                    {
                        reporter.warning(format_args!(
                            "{}",
                            unreadable_version(name, version, reason)
                        ));
                    }
                }
                return Ok((output, index));
            }
        }
    }
}

/// Why a version of a package is not to be had, for commands that name
/// one.
pub(crate) fn unreadable_version(
    name: &PackageName,
    version: &semver::Version,
    reason: &str,
) -> String {
    format!(
        "this Cabin cannot read the index entry of `{}` {version} ({reason}); a later Cabin may",
        name.as_str()
    )
}

/// The greater the better; `None` rules the version out.
pub(crate) type VersionRank = Option<(bool, semver::Version)>;

/// The version the registry's catalog calls `latest` ranks highest: the
/// greatest one without a pre-release tag, which a `*` requirement
/// selects, or the greatest pre-release when there is nothing else.
/// Yanked versions do not count.
pub(crate) fn latest_rank(version: &semver::Version, yanked: bool) -> VersionRank {
    (!yanked).then(|| (version.pre.is_empty(), version.clone()))
}

/// The published version of `entry` that `rank`, given each and whether
/// it is yanked, puts first.  The best readable one takes the place of
/// one this Cabin cannot read, with a warning, and when there is none
/// that is the error.  `none` is what to say when `rank` rules out every
/// version.
///
/// All it decides is which version ranks higher, by the order of
/// `semver`, which Verus has no model of;
/// `a_version_left_out_as_unreadable_is_reported` covers it.
pub(crate) fn settle_version(
    entry: &IndexEntry,
    rank: impl Fn(&semver::Version, bool) -> VersionRank,
    reporter: Reporter,
    none: impl FnOnce() -> String,
) -> Result<(&semver::Version, &VersionMetadata)> {
    let ranked = |(version, yanked)| Some((rank(version, yanked)?, version));
    let Some((_, first)) = entry.published().filter_map(ranked).max() else {
        bail!(none());
    };
    let Some(unreadable) = entry.unreadable.get(first) else {
        return Ok((first, &entry.versions[first]));
    };
    let unreadable = unreadable_version(&entry.name, first, &unreadable.reason);
    let readable = entry.versions.iter().map(|(v, meta)| (v, meta.yanked));
    let Some((_, version)) = readable.filter_map(ranked).max() else {
        bail!(unreadable);
    };
    reporter.warning(format_args!("{unreadable}"));
    Ok((version, &entry.versions[version]))
}

/// A version published while Cabin read `system = true` lists the
/// libraries it expected of the system.  Nothing supplies them now, so
/// selecting such a version is an error, never a build that goes
/// without them.  The package's other versions stay selectable.
fn refuse_system_dependencies(output: &ResolveOutput, index: &PackageIndex) -> Result<()> {
    for resolved in &output.packages {
        if resolved.source != ResolvedSource::Index {
            continue;
        }
        let listed = index
            .package(&resolved.name)
            .and_then(|entry| entry.versions.get(&resolved.version))
            .map_or(&[][..], |meta| &meta.system_dependencies);
        if !listed.is_empty() {
            let name = resolved.name.as_str();
            bail!(
                "`{name} {}` was published with system dependencies ({}), which Cabin no \
                 longer supports; require a version of `{name}` published without them",
                resolved.version,
                listed
                    .iter()
                    .map(|module| format!("`{}`", cabin_core::escape_control_chars(module)))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
    }
    Ok(())
}

/// The resolver input every resolving command builds from its seed:
/// the closure's root requirements and feature requests, the
/// workspace's local packages, their claims, and the lockfile pins.
fn resolve_input(
    graph: &PackageGraph,
    seed: &ResolutionSeed,
    patches: &cabin_workspace::ActivePatchSet,
    root_deps: BTreeMap<PackageName, semver::VersionReq>,
    lockfile: Option<&Lockfile>,
    mode: ResolveMode,
) -> ResolveInput {
    let (root_name, root_version) = match graph.root_package {
        Some(idx) => (
            graph.packages[idx].package.name.clone(),
            graph.packages[idx].package.version.clone(),
        ),
        None => cabin_workspace::synthetic_root_identity(),
    };
    let mut input = ResolveInput::new(root_name, root_version, root_deps);
    for pkg in lockfile.iter().flat_map(|lock| &lock.packages) {
        input.locked.insert(
            pkg.name.clone(),
            LockedVersion {
                version: pkg.version.clone(),
                checksum: pkg.checksum.clone(),
            },
        );
    }
    input.mode = mode;
    input.root_features = seed.root_features();
    input.local_packages = super::seed::local_packages(graph);
    input.patched_packages = patches.iter().map(|patch| patch.name.clone()).collect();
    input.local_links.clone_from(&seed.local_links);
    input.link_domains.clone_from(&seed.link_domains);
    // Both index sources read metadata on demand.
    input.lazy_index = true;
    input
}

/// Refuse a registry package's edge that resolution satisfied with a
/// local package the build cannot link it to: the workspace loader
/// links a registry edge only to a fetched archive or a `[patch]`.
fn ensure_registry_edges_link(
    output: &ResolveOutput,
    input: &ResolveInput,
    patched_names: &BTreeSet<String>,
) -> Result<()> {
    for pkg in output
        .packages
        .iter()
        .filter(|p| p.source == ResolvedSource::Index)
    {
        if let Some(name) = pkg.dependencies.iter().find(|name| {
            input.local_packages.contains_key(*name)
                && **name != input.root_name
                && !patched_names.contains(name.as_str())
        }) {
            bail!(
                "registry package `{}` {} depends on `{name}`, which this workspace supplies \
                 locally without a `[patch]` entry; add `[patch] \"{name}\" = {{ path = ... }}` \
                 to build it against the local package",
                pkg.name,
                pkg.version
            );
        }
    }
    Ok(())
}

/// The patches whose forks a resolution uses: the ones the local
/// closure references plus every patched name the solution reached
/// through a registry edge (chains included - a fork's own edges
/// resolve like any other).  A dormant patch is in neither, so the
/// strict reload never requires its dependencies.
fn activated_patches(
    seed: &ResolutionSeed,
    output: &ResolveOutput,
    patched_names: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut activated = seed.patched_deps.activated.clone();
    activated.extend(
        output
            .packages
            .iter()
            .filter(|p| {
                p.source == ResolvedSource::Local && patched_names.contains(p.name.as_str())
            })
            .map(|p| p.name.as_str().to_owned()),
    );
    activated
}

pub(super) fn resolve(args: &ResolveArgs, reporter: Reporter) -> Result<()> {
    let policy = LockPolicy::from_flags(args.locked, args.frozen);
    let manifest_path = resolve_invocation_manifest(args.manifest_path.as_deref())?;
    let workspace_selection = build_workspace_selection(&args.workspace_selection);
    let selection_request =
        build_selection_request(&args.features, args.all_features, args.no_default_features);
    run_resolution(
        &ResolutionRequest {
            manifest_path: &manifest_path,
            index_path: args.index_path.as_deref(),
            index_url: args.index_url.as_deref(),
            format: args.format,
            policy,
            selection: workspace_selection,
            selection_request,
            no_patches: args.no_patches,
            offline: args.offline,
        },
        reporter,
    )
}

pub(super) fn update(args: &UpdateArgs, reporter: Reporter) -> Result<()> {
    let policy = match &args.package {
        Some(name) => LockPolicy::UpdatePackage(
            PackageName::new(name.clone())
                .map_err(|err| anyhow::anyhow!("invalid --package value {name:?}: {err}"))?,
        ),
        None => LockPolicy::UpdateAll,
    };
    let manifest_path = resolve_invocation_manifest(args.manifest_path.as_deref())?;
    // `--package` names the dependency to update, so member
    // selection comes from a bundle without `-p`.
    let workspace_selection = build_update_workspace_selection(&args.workspace_selection);
    run_resolution(
        &ResolutionRequest {
            manifest_path: &manifest_path,
            index_path: args.index_path.as_deref(),
            index_url: args.index_url.as_deref(),
            format: args.format,
            policy,
            selection: workspace_selection,
            selection_request: cabin_core::SelectionRequest::default(),
            no_patches: args.no_patches,
            offline: args.offline,
        },
        reporter,
    )
}

/// Convert `WorkspaceSelectionArgsForUpdate` (the
/// `cabin update`-specific bundle without `-p / --package`) into
/// the same `PackageSelection` shape every other workspace-aware
/// command consumes.
pub(super) fn build_update_workspace_selection(
    args: &WorkspaceSelectionArgsForUpdate,
) -> cabin_workspace::PackageSelection {
    use cabin_workspace::SelectionMode;
    let mode = if args.workspace {
        SelectionMode::WholeWorkspace
    } else if args.default_members {
        SelectionMode::DefaultMembers
    } else {
        SelectionMode::CurrentPackage
    };
    cabin_workspace::PackageSelection {
        mode,
        exclude: args.exclude.clone(),
    }
}

pub(super) fn fetch(args: &FetchArgs, reporter: Reporter) -> Result<()> {
    let manifest_path = resolve_invocation_manifest(args.manifest_path.as_deref())?;
    let offline = crate::cli::config::effective_offline(args.offline)?;
    let workspace_selection = build_workspace_selection(&args.workspace_selection);
    let crate::cli::workspace_prep::WorkspacePrep {
        effective_config,
        active_patches,
        graph: initial_graph,
        ..
    } = crate::cli::workspace_prep::load_workspace_and_patches(&manifest_path, args.no_patches)?;
    let patched_names = active_patches.owned_patched_names();
    let fetch_request = build_selection_request(
        &args.selection.features,
        args.selection.all_features,
        args.selection.no_default_features,
    );
    let (initial_graph, dev_for) = super::workspace_prep::probe_workspace(
        &manifest_path,
        initial_graph,
        &workspace_selection,
        &active_patches.workspace_sources(),
        args.include_dev,
    )?;
    // Computed before the fast path so a selection typo like
    // `--package missing` fails even when there is nothing to
    // fetch, and so only the selected closure decides whether an
    // index is read: an unrelated member's versioned deps never send
    // `--package <selected>` to a registry, while a closure whose
    // only versioned deps come from a `[patch]` fork still reads one.
    let seed = ResolutionSeed::compute(&SeedInputs {
        graph: &initial_graph,
        selection: &workspace_selection,
        request: &fetch_request,
        patched_names: &patched_names,
        active_patches: &active_patches,
        dev_for: &dev_for,
    })?;
    let resolved_index_source = crate::cli::config::resolve_index_source(
        args.index_path.as_deref(),
        args.index_url.as_deref(),
        &effective_config,
    )?;
    if !seed.has_versioned_deps() {
        enforce_locked_patch_state(
            &manifest_path,
            &LockPolicy::from_flags(args.locked, args.frozen),
            &active_patches,
            &effective_config.source_replacements,
            args.no_patches,
        )?;
        emit_fetch_output(&[], args.format, &manifest_path)?;
        return Ok(());
    }

    let resolved_cache_dir =
        crate::cli::config::resolve_cache_dir(args.cache_dir.as_deref(), &effective_config);
    let inputs = crate::cli::config::resolve_pipeline_inputs(
        resolved_index_source.as_ref(),
        &effective_config,
        resolved_cache_dir.as_ref(),
        &initial_graph.root_dir,
        args.locked,
        args.frozen,
        args.no_patches,
    )?;

    let pipeline = run_artifact_pipeline(&ArtifactPipelineRequest {
        manifest_path: &manifest_path,
        initial_graph: &initial_graph,
        index_source: &inputs.index_source,
        index_user_chosen: inputs.index_user_chosen,
        policy: inputs.policy,
        offline,
        purpose: ArtifactUse::Fetch,
        upstream_mirrors: effective_config
            .upstream_mirrors
            .as_ref()
            .map_or(&[], |mirrors| mirrors.value.as_slice()),
        cache: &inputs.cache,
        reporter,
        seed: &seed,
        patched_names: &patched_names,
        active_patches: &active_patches,
        source_replacements: &effective_config.source_replacements,
        incompatible_standards: crate::cli::config::resolve_incompatible_standards(
            &effective_config,
        )?,
        no_patches: args.no_patches,
        dev_for: &dev_for,
        candidates: None,
    })?;

    // Every fetched archive was hashed this run, cache hits included.
    for pkg in &pipeline.fetched {
        reporter.verbose(format_args!(
            "cabin: checksum matched for {} {} ({})",
            pkg.name.as_str(),
            pkg.version,
            pkg.checksum
        ));
    }
    emit_fetch_output(&pipeline.fetched, args.format, &manifest_path)?;
    Ok(())
}

struct ResolutionRequest<'a> {
    manifest_path: &'a Path,
    index_path: Option<&'a Path>,
    index_url: Option<&'a str>,
    format: ResolveFormat,
    policy: LockPolicy,
    /// Workspace selection that contributes versioned deps
    /// to the resolution.
    selection: cabin_workspace::PackageSelection,
    /// Feature flags from the CLI.  Drives optional-dependency
    /// inclusion.
    selection_request: cabin_core::SelectionRequest,
    /// Whether `--no-patches` was supplied for this command.
    no_patches: bool,
    /// Whether `--offline` was supplied for this command.
    offline: bool,
}

#[tracing::instrument(level = "info", skip_all)]
fn run_resolution(request: &ResolutionRequest<'_>, reporter: Reporter) -> Result<()> {
    let manifest_path = absolutise(request.manifest_path)
        .with_context(|| format!("failed to resolve {}", request.manifest_path.display()))?;
    // Read before the workspace load: `CABIN_NET_OFFLINE` is validated
    // by reading it, and a malformed value must fail ahead of any
    // manifest diagnosis.
    let resolution_offline = crate::cli::config::effective_offline(request.offline)?;
    // CLI flags win; otherwise consult the merged effective
    // config for a `[registry]` default.  The orchestration layer
    // owns the final reconciliation; cabin-resolver / cabin-index
    // see only a concrete index source.
    let mut workspace =
        super::workspace_prep::load_workspace_and_patches(&manifest_path, request.no_patches)?;
    let super::workspace_prep::WorkspacePrep {
        effective_config,
        active_patches,
        graph,
    } = &workspace;
    let patched_names = active_patches.owned_patched_names();
    let resolved_index_source = crate::cli::config::resolve_index_source(
        request.index_path,
        request.index_url,
        effective_config,
    )?;
    let (effective_index_source, index_user_chosen): (Option<cabin_core::SourceLocator>, bool) =
        match resolved_index_source.as_ref() {
            Some(source) => {
                let (resolved, user_chosen) = crate::cli::config::resolve_index_locator(
                    source,
                    effective_config,
                    request.no_patches,
                )?;
                (Some(resolved.resolved), user_chosen)
            }
            // The default hosted registry the fallback below picks
            // passes the environment-override gate on origin equality,
            // so it needs no provenance of its own - and a
            // `[source-replacement]` that rewrites it must not inherit
            // one.
            None => (None, false),
        };
    // The seed folds the *referenced* patches' deps into the selected
    // packages' versioned deps, so `cabin resolve` (and `--package`
    // validation below) sees the same root set the artifact pipeline
    // does; a patch reached only through a registry edge resolves to
    // its fork's local entry.
    let dev_for: BTreeSet<String> = BTreeSet::new();
    let seed = ResolutionSeed::compute(&SeedInputs {
        graph,
        selection: &request.selection,
        request: &request.selection_request,
        patched_names: &patched_names,
        active_patches,
        dev_for: &dev_for,
    })?;
    let root_deps = seed.root_deps()?;
    let lockfile_path = lockfile_path_for(&manifest_path);

    // Validate `cabin update --package` before the empty-resolution
    // fast path, so an unknown name fails even when the workspace has
    // no versioned deps.
    if let LockPolicy::UpdatePackage(name) = &request.policy
        && !root_deps.contains_key(name)
    {
        // Only a name in `root_deps` can be targeted: a versioned
        // dependency declared by a local package of the selected
        // closure or by a patch fork it references. The message
        // names the selection used to gather those dependencies.
        let scope = match seed.resolved_selection.packages.as_slice() {
            [idx] => format!("`{}`", graph.packages[*idx].package.name.as_str()),
            _ => "any selected package".to_owned(),
        };
        bail!(
            "package {name:?} is not a direct versioned dependency selected for {scope}. \
             `cabin update --package` only refreshes direct dependencies enabled by default \
             under `[dependencies]` or `[build-dependencies]`",
            name = name.as_str(),
        );
    }

    // Read the lockfile up-front so the patch / source-replacement
    // staleness check below can apply even when the active patch
    // set covers every versioned dep (and the resolver itself has
    // nothing to do).
    let existing_lockfile: Option<Lockfile> = if lockfile_path.is_file() {
        Some(
            cabin_lockfile::read_lockfile(&lockfile_path)
                .with_context(|| format!("failed to read {}", lockfile_path.display()))?,
        )
    } else {
        None
    };

    // Patch / source-replacement state recorded into the new
    // lockfile and compared against the existing lockfile under
    // `--locked`; the no-versioned-deps fast path below settles it
    // too.
    let active_patch_records = crate::cli::patch::lockfile_patches(active_patches);
    let active_replacement_records = crate::cli::patch::lockfile_source_replacements(
        &effective_config.source_replacements,
        request.no_patches,
    );

    if root_deps.is_empty() {
        // No versioned deps to resolve: print a clear empty result.
        // Only `cabin update` touches the lockfile here, to settle a
        // stale patch record.
        settle_fast_path_patch_state(
            &lockfile_path,
            &request.policy,
            existing_lockfile.as_ref(),
            active_patch_records,
            active_replacement_records,
        )?;
        let (name, version) = match graph.root_package {
            Some(idx) => (
                graph.packages[idx].package.name.clone(),
                graph.packages[idx].package.version.clone(),
            ),
            None => cabin_workspace::synthetic_root_identity(),
        };
        let output = ResolveOutput {
            packages: vec![ResolvedPackage {
                name,
                version,
                source: ResolvedSource::Root,
                features: BTreeSet::new(),
                dependencies: BTreeSet::new(),
            }],
            held_back: Vec::new(),
        };
        emit_resolve_output(&output, request.format)?;
        return Ok(());
    }

    if let Some(flag) = request.policy.lock_flag() {
        let Some(prev) = &existing_lockfile else {
            bail!(
                "cannot resolve with {flag} because {} does not exist",
                lockfile_path.display()
            );
        };
        ensure_patch_state_current(
            flag,
            prev,
            &lockfile_path,
            &active_patch_records,
            &active_replacement_records,
        )?;
    }

    // With versioned deps present and nothing configured, fall back
    // to the default hosted registry (subject to the same source
    // replacement as a config-supplied URL).  The fallback sits after
    // the empty-resolution early return above, so dep-less runs never
    // observe it.
    let effective_index_source = match effective_index_source {
        Some(locator) => locator,
        None => crate::cli::config::default_index_locator(effective_config, request.no_patches)?,
    };
    let mut input = resolve_input(
        graph,
        &seed,
        active_patches,
        root_deps,
        existing_lockfile.as_ref(),
        request.policy.resolve_mode(),
    );
    let source = open_metadata(
        &effective_index_source,
        index_user_chosen,
        resolution_offline || request.policy.frozen(),
        effective_config,
        Some(&graph.root_dir),
        reporter,
    )?;
    // Standard-aware version preference: the workspace consumer
    // standards order candidates under `fallback` (the default); the
    // knob comes from `[resolver] incompatible-standards` / env.  Never
    // changes solvability, so this is safe on every resolve path.
    // Consumers reached only through active `[patch]` overrides are not
    // folded in: a patch is a dependency override, not a workspace
    // member, and the index / pre-patch graph does not carry its
    // compile levels.  Like the workspace-minimum consumer proxy, this
    // is optimistic - it can only pick a too-new version that the
    // post-resolution validation (on the patched reload) then refuses,
    // never one `allow` would have avoided.
    input.consumer_standards = graph.consumer_standards(
        &seed.resolved_selection.closure(graph),
        &seed.resolved_selection.packages,
        &crate::cli::enabled_features_by_package(&seed.features),
        &dev_for,
    );
    input.incompatible_standards =
        crate::cli::config::resolve_incompatible_standards(effective_config)?;

    let (output, index) =
        resolve_with_lazy_index(&input, &source, IndexRead::Requested, false, reporter)?;
    ensure_registry_edges_link(&output, &input, &patched_names)?;

    // Only the pin search needs the helper manifests. Keep resolution
    // independent of this probe, assuming stable manifests and patches.
    // A combined dev graph can be cyclic even when every helper was
    // already loaded. On failure keep the original graph and check
    // actual manifest identities below, just as for ordinary resolution.
    let complete = seed.resolved_selection.covers_all_primaries(graph);
    let updating = input.mode.is_update();
    let pin_workspace = &mut workspace;
    let pin_graph = || {
        let workspace = pin_workspace;
        let graph = &workspace.graph;
        if graph
            .primary_packages
            .iter()
            .flat_map(|&i| &graph.packages[i].package.dependencies)
            .any(|dep| cabin_workspace::needs_dev_path(updating, dep))
        {
            let _ = workspace.load_dev_paths(&manifest_path);
        }
        &workspace.graph
    };
    let mut new_lockfile = lockfile_from_resolution(
        &output,
        &index,
        existing_lockfile.as_ref(),
        &input,
        pin_graph,
        complete,
    );
    new_lockfile.patches = active_patch_records;
    new_lockfile.source_replacements = active_replacement_records;

    if request.policy.allow_write() {
        let needs_write = match &existing_lockfile {
            Some(prev) => prev != &new_lockfile,
            None => true,
        };
        if needs_write {
            cabin_lockfile::write_lockfile(&lockfile_path, &new_lockfile)
                .with_context(|| format!("failed to write {}", lockfile_path.display()))?;
            reporter.verbose(format_args!("cabin: wrote {}", lockfile_path.display()));
        } else {
            reporter.verbose(format_args!(
                "cabin: {} is up to date",
                lockfile_path.display()
            ));
        }
    } else if request.policy.locked()
        && let Some(prev) = &existing_lockfile
        && prev != &new_lockfile
    {
        // Locked mode takes every version from the lockfile, but the
        // lockfile this resolution derives can still differ: a
        // selection covering every member prunes entries nothing
        // needs (see `lockfile_from_resolution`).
        bail!(
            "{} is stale; repeat the command without `--locked` or `--frozen` to refresh it",
            lockfile_path.display()
        );
    }

    emit_resolve_output(&output, request.format)?;
    Ok(())
}

fn emit_resolve_output(output: &ResolveOutput, format: ResolveFormat) -> Result<()> {
    match format {
        ResolveFormat::Human => print_resolve_human(output),
        ResolveFormat::Json => print_resolve_json(output),
    }
}

fn print_resolve_human(output: &ResolveOutput) -> Result<()> {
    let root = output
        .packages
        .iter()
        .find(|p| p.source == ResolvedSource::Root)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "failed to render human resolve output: resolver output is missing a root package"
            )
        })?;
    outln!(
        "Resolved dependencies for {} {}:",
        root.name.as_str(),
        root.version
    )?;
    // Local selections (a `[patch]` fork reached through a registry
    // edge) are the workspace's own packages, not resolved ones.
    let mut others: Vec<&cabin_resolver::ResolvedPackage> = output
        .packages
        .iter()
        .filter(|p| p.source == ResolvedSource::Index)
        .collect();
    others.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    if others.is_empty() {
        outln!("  (no versioned dependencies)")?;
    } else {
        for pkg in others {
            outln!("  {} {}", pkg.name.as_str(), pkg.version)?;
        }
    }
    if !output.held_back.is_empty() {
        outln!("Held back for standard compatibility:")?;
        for held in &output.held_back {
            outln!("  {}", held.message())?;
        }
    }
    Ok(())
}

fn print_resolve_json(output: &ResolveOutput) -> Result<()> {
    let root = output
        .packages
        .iter()
        .find(|p| p.source == ResolvedSource::Root)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "failed to render JSON resolve output: resolver output is missing a root package"
            )
        })?;
    let json_root = serde_json::json!({
        "name": root.name.as_str(),
        "version": root.version.to_string(),
    });
    let json_packages: Vec<_> = output
        .packages
        .iter()
        .filter(|p| p.source == ResolvedSource::Index)
        .map(|p| {
            serde_json::json!({
                "name": p.name.as_str(),
                "version": p.version.to_string(),
                "source": p.source.as_str(),
                "features": p.features,
            })
        })
        .collect();
    let json_held_back: Vec<_> = output
        .held_back
        .iter()
        .map(|held| {
            serde_json::json!({
                "name": held.name.as_str(),
                "selected": held.selected.to_string(),
                "newest": held.newest.as_ref().map(ToString::to_string),
                "message": held.message(),
            })
        })
        .collect();
    let value = serde_json::json!({
        "root": json_root,
        "packages": json_packages,
        "held_back": json_held_back,
    });
    crate::print_pretty_json(&value, "failed to serialize resolve output as JSON")
}

verus! {

/// What kind of resolution the CLI is asking for, plus the write /
/// network permissions that follow from it.  The resolver mode,
/// `frozen`, and `allow_write` all derive from this one value, so
/// they cannot disagree.
#[derive(Debug, Clone)]
pub(crate) enum LockPolicy {
    /// Default: reuse lockfile pins that still satisfy, refresh the
    /// rest, and write the result back.
    PreferLocked,
    /// `--locked`: selection must come from the lockfile, which is
    /// never rewritten.
    Locked,
    /// `--frozen`: `--locked` plus no network fetches and no cache
    /// population.
    Frozen,
    /// `cabin install`: as `PreferLocked`, but the lockfile is never
    /// written.
    ReadOnly,
    /// `cabin update`: re-resolve the selected dependencies.
    UpdateAll,
    /// `cabin update --package <name>`: refresh one direct dep.
    UpdatePackage(PackageName),
}

impl LockPolicy {
    pub(crate) fn from_flags(locked: bool, frozen: bool) -> (policy: Self)
        ensures
            policy == if frozen { Self::Frozen } else if locked { Self::Locked } else { Self::PreferLocked },
    {
        if frozen {
            LockPolicy::Frozen
        } else if locked {
            LockPolicy::Locked
        } else {
            LockPolicy::PreferLocked
        }
    }

    /// Translate into the resolver's [`ResolveMode`].
    pub(crate) fn resolve_mode(&self) -> (mode: ResolveMode)
        ensures
            mode == match self {
                Self::PreferLocked | Self::ReadOnly => ResolveMode::PreferLocked,
                Self::Locked | Self::Frozen => ResolveMode::Locked,
                Self::UpdateAll => ResolveMode::UpdateAll,
                Self::UpdatePackage(name) => ResolveMode::UpdatePackage(*name),
            },
    {
        match self {
            LockPolicy::PreferLocked | LockPolicy::ReadOnly => ResolveMode::PreferLocked,
            LockPolicy::Locked | LockPolicy::Frozen => ResolveMode::Locked,
            LockPolicy::UpdateAll => ResolveMode::UpdateAll,
            LockPolicy::UpdatePackage(name) => ResolveMode::UpdatePackage(name.clone()),
        }
    }

    /// Whether the lockfile may be written.
    pub(crate) fn allow_write(&self) -> (allowed: bool)
        ensures
            allowed == matches!(self, Self::PreferLocked | Self::UpdateAll | Self::UpdatePackage(_)),
    {
        !self.locked() && !matches!(self, LockPolicy::ReadOnly)
    }

    /// Whether the lockfile is authoritative (`--locked` or
    /// `--frozen`): resolution must not diverge from it.
    pub(crate) fn locked(&self) -> (locked: bool)
        ensures
            locked == matches!(self, Self::Locked | Self::Frozen),
    {
        self.lock_flag().is_some()
    }

    fn lock_flag(&self) -> (flag: Option<&'static str>)
        ensures
            flag == match self {
                Self::Locked => Some("--locked"),
                Self::Frozen => Some("--frozen"),
                _ => None,
            },
    {
        match self {
            Self::Locked => Some("--locked"),
            Self::Frozen => Some("--frozen"),
            _ => None,
        }
    }

    /// Whether `--frozen` additionally forbids network fetches and
    /// cache population.
    pub(crate) fn frozen(&self) -> (frozen: bool)
        ensures
            frozen == matches!(self, Self::Frozen),
    {
        matches!(self, LockPolicy::Frozen)
    }
}

/// A probe opens only saved HTTP documents, without a client. The
/// requested read follows the command's original network policy.
#[derive(Clone, Copy)]
enum IndexRead {
    Requested,
    Probe,
}

impl IndexRead {
    fn probing(self) -> (probe: bool)
        ensures probe == (self == Self::Probe),
    {
        matches!(self, Self::Probe)
    }

    /// The caller identifies a clientless HTTP source and a terminal
    /// resolver error. A speculative failure gets a live retry.
    fn warn_if_stale(self, saved: bool, failed: bool) -> (warn: bool)
        ensures warn == (self == Self::Requested && saved && failed),
    {
        !self.probing() && saved && failed
    }

    /// Only the saved selection can be retried. The workspace loader
    /// reports a missing mandatory edge before the full comparison.
    fn refresh(self, missing: bool, mismatch: bool, script: bool) -> (retry: bool)
        ensures retry == (self == Self::Probe && (missing || mismatch || script)),
    {
        self.probing() && (missing || mismatch || script)
    }
}

/// Compare a positive declaration from the selected packaging revision
/// with a successful directory listing. Never infer a script from a file.
pub(super) fn script_disagrees(declared: &str, found: Option<&str>) -> (wrong: bool)
    ensures wrong == match found {
        Some(actual) => actual@ != declared@,
        None => true,
    },
{
    match found {
        Some(actual) => actual != declared,
        None => true,
    }
}

#[derive(Clone, Copy)]
pub(super) enum ArtifactUse {
    Build,
    RefreshBuild,
    Fetch,
    Vendor,
}

impl ArtifactUse {
    fn vendor(self) -> (keep: bool)
        ensures keep == (self == Self::Vendor),
    {
        matches!(self, Self::Vendor)
    }

    /// Only an ordinary build can use saved inputs before looking
    /// online. Install uses `ReadOnly` or a strict policy. Publication
    /// verifies its candidates against the target registry.
    fn try_saved(self, policy: &LockPolicy, offline: bool, candidates: bool, has_lock: bool)
        -> (probe: bool)
        ensures
            probe == (self == Self::Build && *policy == LockPolicy::PreferLocked
                && !offline && !candidates && has_lock),
    {
        matches!(self, Self::Build) && matches!(policy, LockPolicy::PreferLocked)
            && !offline && !candidates && has_lock
    }
}

/// The caller supplies the typed lockfile comparison for the entire
/// solve and the result of planning its selected packaging revisions.
/// A failed plan, even with an identical lock, needs a live read.
fn saved_plan<T, E>(same_lock: bool, plan: Result<T, E>) -> (selected: Option<T>)
    ensures
        (same_lock && plan is Ok) ==> selected == Some(plan->Ok_0),
        (!same_lock || plan is Err) ==> selected is None,
{
    match plan {
        Ok(value) if same_lock => Some(value),
        _ => None,
    }
}

/// The caller sets `miss` only for `ArtifactError::FrozenCacheMiss`.
/// Propagate any other validation error without trying a live read.
fn cached_artifacts<T, E>(result: Result<T, E>, miss: bool) -> (out: Result<Option<T>, E>)
    ensures
        result is Ok ==> out == Ok(Some(result->Ok_0)),
        (result is Err && miss) ==> out == Ok(None),
        (result is Err && !miss) ==> out == Err(result->Err_0),
{
    match result {
        Ok(packages) => Ok(Some(packages)),
        Err(_) if miss => Ok(None),
        Err(error) => Err(error),
    }
}

} // verus!

pub(crate) struct ArtifactPipelineRequest<'a> {
    pub(crate) manifest_path: &'a Path,
    pub(crate) initial_graph: &'a PackageGraph,
    pub(crate) index_source: &'a cabin_core::SourceLocator,
    /// Whether the user chose the origin `index_source` names -
    /// [`PipelineInputs::index_user_chosen`](crate::cli::config::PipelineInputs).
    /// Gates the `CABIN_REGISTRY_TOKEN` override on the index reads
    /// and artifact downloads this pipeline performs.
    pub(crate) index_user_chosen: bool,
    pub(crate) policy: LockPolicy,
    /// Whether the run may not use the network: an HTTP index is then
    /// read from the copy in `cache`, and nothing is downloaded.
    pub(crate) offline: bool,
    pub(super) purpose: ArtifactUse,
    /// `[upstream] mirrors` from config, asked for an upstream archive
    /// before its URL.
    pub(crate) upstream_mirrors: &'a [String],
    pub(crate) cache: &'a ArtifactCache,
    pub(crate) reporter: Reporter,
    /// The pre-resolution seed computed over `initial_graph` with
    /// the same patches and dev activation as the fields below - the
    /// one the caller already gated its no-versioned-deps fast path
    /// on.
    pub(crate) seed: &'a ResolutionSeed,
    /// Names the active patch set supplies locally, as `seed` was
    /// computed with: a registry edge onto one resolves to its local
    /// fork, which then counts as activated.
    pub(crate) patched_names: &'a BTreeSet<String>,
    /// Active patches recorded into the new lockfile and
    /// compared against the existing lockfile under `--locked`.
    pub(crate) active_patches: &'a cabin_workspace::ActivePatchSet,
    /// Active source-replacement entries (post-merge) recorded
    /// into the new lockfile.
    pub(crate) source_replacements: &'a cabin_core::SourceReplacementSettings,
    /// Whether `--no-patches` was supplied - suppresses
    /// source-replacement records on the lockfile to match the
    /// "no local override policy" semantics.
    pub(crate) no_patches: bool,
    /// Selected primary packages whose dev dependencies are active,
    /// including those selected by `fetch` or `vendor` with `--include-dev`.
    pub(crate) dev_for: &'a BTreeSet<String>,
    /// The `[resolver] incompatible-standards` preference for this
    /// invocation (resolved from env / config).  Applied to the
    /// pipeline's resolution so `build` / `run` / `test` / `fetch`
    /// select the same versions `cabin resolve` / `cabin update` would.
    pub(crate) incompatible_standards: cabin_core::IncompatibleStandards,
    /// `Some` for publish verification only.
    pub(crate) candidates: Option<&'a Candidates<'a>>,
}

/// The inputs of one fetch plan. Reading either again could label
/// the graph with a different packaging revision.
pub(super) struct RegistryResolution {
    pub index: PackageIndex,
    pub lockfile: Lockfile,
    read: IndexRead,
}

impl RegistryResolution {
    /// Compare all resolver-facing edges, even inactive ones, with
    /// the fetched manifests. Patches use local declarations.
    pub(super) fn validate_manifests(&self, graph: &PackageGraph) -> Result<()> {
        for pkg in graph.packages.iter().filter(|pkg| pkg.kind.is_registry()) {
            cabin_resolver::output::validate_registry_manifest(
                &self.index,
                &pkg.package,
                &super::seed::manifest_metadata(graph, pkg),
            )?;
        }
        Ok(())
    }
}

pub(crate) struct ArtifactPipeline {
    pub(crate) fetched: Vec<FetchedPackage>,
    pub(super) resolution: Option<RegistryResolution>,
    /// Registry selections that came straight out of a pre-existing
    /// `cabin.lock`: the (name, version) pairs recorded there that
    /// resolution re-selected.  Empty when no lockfile existed, when
    /// an update mode ignored it, and never containing a selection
    /// the resolver re-resolved past a stale pin.  Drives the
    /// lockfile-staleness note on standard-compat violations.
    pub(crate) lockfile_pinned: BTreeSet<(String, String)>,
    /// Patched names whose forks participated in resolution: the
    /// closure-referenced set plus every transitively-discovered
    /// activation, chains included.  Dormant patches are absent -
    /// their versioned deps were deliberately never resolved, so
    /// the strict workspace reload must not require them.
    pub(crate) activated_patches: BTreeSet<String>,
    /// Edges selected by the solver, before fetching manifests.
    pub(crate) selected_edges: BTreeSet<(PackageName, DependencyKind, PackageName)>,
    /// The build script each fetched package's index entry declares,
    /// for the packaging revision fetched.  A registry package's
    /// script runs only when it is listed here.
    pub(crate) build_scripts: BTreeMap<PackageName, &'static str>,
    /// The index document of every package resolution read, exactly as
    /// it was read. Empty except for `cabin vendor`.
    pub(crate) documents: BTreeMap<PackageName, String>,
}

impl ArtifactPipeline {
    /// A missing mandatory edge may prevent strict reload. Preserve
    /// other load errors, including invalid paths. Only compare saved
    /// declarations with the packages selected by this same solve.
    pub(super) fn needs_refresh(&self, loaded: &Result<PackageGraph>) -> Result<bool> {
        let Some(selection) = &self.resolution else {
            return Ok(false);
        };
        let (missing, mismatch, script) = match loaded {
            Ok(graph) if selection.read.probing() => (
                false,
                selection.validate_manifests(graph).is_err(),
                self.stale_script()?,
            ),
            Ok(_) => (false, false, false),
            Err(error) => (
                matches!(
                    error.downcast_ref::<cabin_workspace::WorkspaceError>(),
                    Some(cabin_workspace::WorkspaceError::UnresolvedRegistryDependency { .. })
                ),
                false,
                false,
            ),
        };
        Ok(selection.read.refresh(missing, mismatch, script))
    }

    /// Discovery errors are hard failures. Only a successful listing
    /// can show that a saved declaration is stale.
    fn stale_script(&self) -> Result<bool> {
        for pkg in &self.fetched {
            if let Some(declared) = self.build_scripts.get(&pkg.name) {
                let root = <&camino::Utf8Path>::try_from(pkg.source_dir.as_path())?;
                if script_disagrees(declared, cabin_build_script::find(root)?) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Project each fetched package into the
    /// [`RegistryPackageSource`] the workspace loader consumes,
    /// pinning every manifest at `<source_dir>/cabin.toml`.  Shared
    /// by `build` / `run` / `test`, which all feed the fetched
    /// closure back into a strict workspace reload.
    pub(crate) fn registry_sources(&self) -> Vec<RegistryPackageSource> {
        self.fetched
            .iter()
            .map(|p| RegistryPackageSource {
                name: p.name.clone(),
                version: p.version.clone(),
                manifest_path: p.source_dir.join("cabin.toml"),
            })
            .collect()
    }
}

/// How [`build_fetch_plan`] reaches source archives: `Local` passes
/// local paths through and refuses HTTP URLs; `Http` downloads
/// through the index's client, and without one only the artifact cache
/// has them.
enum IndexAccess {
    Local,
    Http(Option<cabin_index_http::HttpClient>),
}

/// Run the resolve → lockfile → fetch pipeline used by `cabin fetch`,
/// `cabin vendor`, and the `build` / `run` / `test` preamble.
#[tracing::instrument(level = "info", skip_all)]
pub(crate) fn run_artifact_pipeline(
    request: &ArtifactPipelineRequest<'_>,
) -> Result<ArtifactPipeline> {
    let manifest_path = request.manifest_path;
    let graph = request.initial_graph;
    let seed = request.seed;
    // The seed already folded the *referenced* patches' deps in, so a
    // workspace whose only versioned dep is patched still resolves
    // and fetches the patched manifest's transitive registry edges; a
    // patch reached only through a registry edge resolves to its
    // fork's local entry.
    let root_deps = seed.root_deps()?;
    if root_deps.is_empty() {
        return Ok(ArtifactPipeline {
            fetched: Vec::new(),
            resolution: None,
            lockfile_pinned: BTreeSet::new(),
            activated_patches: seed.patched_deps.activated.clone(),
            selected_edges: BTreeSet::new(),
            build_scripts: BTreeMap::new(),
            documents: BTreeMap::new(),
        });
    }
    let lockfile_path = lockfile_path_for(manifest_path);

    let existing_lockfile: Option<Lockfile> = if lockfile_path.is_file() {
        Some(
            cabin_lockfile::read_lockfile(&lockfile_path)
                .with_context(|| format!("failed to read {}", lockfile_path.display()))?,
        )
    } else {
        if let Some(flag) = request.policy.lock_flag() {
            bail!(
                "cannot resolve with {flag} because {} does not exist",
                lockfile_path.display()
            );
        }
        None
    };

    let mut input = resolve_input(
        graph,
        seed,
        request.active_patches,
        root_deps,
        existing_lockfile.as_ref(),
        request.policy.resolve_mode(),
    );
    // Standard-aware version preference, matching `cabin resolve`, so a
    // fresh `cabin build` writes the same lockfile.  Scoped to the
    // selected closure - an unselected member must not lower it.
    input.consumer_standards = graph.consumer_standards(
        &seed.resolved_selection.closure(graph),
        &seed.resolved_selection.packages,
        &enabled_features_by_package(&seed.features),
        request.dev_for,
    );
    input.incompatible_standards = request.incompatible_standards;

    let solve = |source: MetadataSource, read: IndexRead| -> Result<_> {
        // Patch / source-replacement state recorded into the new
        // lockfile and compared against the existing lockfile under
        // `--locked`.
        let active_patch_records = crate::cli::patch::lockfile_patches(request.active_patches);
        let active_replacement_records = crate::cli::patch::lockfile_source_replacements(
            request.source_replacements,
            request.no_patches,
        );
        if let Some(flag) = request.policy.lock_flag()
            && let Some(prev) = &existing_lockfile
        {
            ensure_patch_state_current(
                flag,
                prev,
                &lockfile_path,
                &active_patch_records,
                &active_replacement_records,
            )?;
        }

        // No pipeline caller renders `held_back`, so use the lean resolve
        // that skips the second `Allow`-mode solve behind the report.
        let (output, index) =
            resolve_with_lazy_index(&input, &source, read, true, request.reporter)?;
        ensure_registry_edges_link(&output, &input, request.patched_names)?;

        let mut new_lockfile = lockfile_from_resolution(
            &output,
            &index,
            existing_lockfile.as_ref(),
            &input,
            || graph,
            seed.resolved_selection.covers_all_primaries(graph),
        );
        new_lockfile.patches = active_patch_records;
        new_lockfile.source_replacements = active_replacement_records;
        Ok((
            output,
            RegistryResolution {
                index,
                lockfile: new_lockfile,
                read,
            },
        ))
    };

    // Opening and solving a saved index can fail because it is older
    // than this project. Discard that entire attempt on a miss. No
    // lockfile write, cache population or download may precede a hit.
    let cached = if request.purpose.try_saved(
        &request.policy,
        request.offline,
        request.candidates.is_some(),
        existing_lockfile.is_some(),
    ) && let cabin_core::SourceLocator::IndexUrl { url } = request.index_source
        && let Ok(saved) = cabin_index_http::HttpIndex::open_saved(url, request.cache.root())
        && let Ok((output, resolution)) =
            solve(MetadataSource::Http(Box::new(saved)), IndexRead::Probe)
        && let Some(plan) = saved_plan(
            existing_lockfile.as_ref() == Some(&resolution.lockfile),
            build_fetch_plan(
                &output,
                &resolution,
                &IndexAccess::Http(None),
                request,
                None,
            ),
        ) {
        let result = cabin_artifact::fetch(
            &plan,
            request.cache,
            FetchOptions {
                frozen: true,
                upstream_archives: false,
            },
        );
        let miss = matches!(
            result,
            Err(cabin_artifact::ArtifactError::FrozenCacheMiss { .. })
        );
        cached_artifacts(result, miss)?.map(|packages| (output, resolution, packages))
    } else {
        None
    };

    let (output, mut resolution, result) = if let Some(ready) = cached {
        request.reporter.verbose(format_args!(
            "cabin: {} matches the saved index",
            lockfile_path.display()
        ));
        ready
    } else {
        let (source, access) = open_index_for_pipeline(
            request.index_source,
            request.index_user_chosen,
            request.offline || request.policy.frozen(),
            request.cache,
            request.purpose.vendor(),
            request.candidates.and_then(|candidates| candidates.token),
            request.reporter,
        )?;
        let source = match request.candidates {
            Some(candidates) => MetadataSource::Candidates {
                candidates: open_local_index(candidates.registry)?,
                names: candidates.names.clone(),
                target: Box::new(source),
            },
            None => source,
        };
        let (output, resolution) = solve(source, IndexRead::Requested)?;
        if request.policy.allow_write() {
            let needs_write = match &existing_lockfile {
                Some(prev) => prev != &resolution.lockfile,
                None => true,
            };
            if needs_write {
                cabin_lockfile::write_lockfile(&lockfile_path, &resolution.lockfile)
                    .with_context(|| format!("failed to write {}", lockfile_path.display()))?;
                request
                    .reporter
                    .verbose(format_args!("cabin: wrote {}", lockfile_path.display()));
            } else {
                request.reporter.verbose(format_args!(
                    "cabin: {} is up to date",
                    lockfile_path.display()
                ));
            }
        }

        let download_upstream = (!request.offline)
            .then(|| upstream_download(request.upstream_mirrors, request.reporter));
        let plan = build_fetch_plan(
            &output,
            &resolution,
            &access,
            request,
            download_upstream.as_ref(),
        )?;
        let result = cabin_artifact::fetch(
            &plan,
            request.cache,
            FetchOptions {
                frozen: request.policy.frozen(),
                upstream_archives: request.purpose.vendor(),
            },
        )?;
        (output, resolution, result)
    };
    let index = &mut resolution.index;
    let activated_patches = activated_patches(seed, &output, request.patched_names);
    // `resolve_with_lazy_index` gave every version the lockfile keeps
    // the metadata of its pinned revision, the one fetched above.
    let build_scripts = result
        .packages
        .iter()
        .filter_map(|fetched| {
            let meta = index
                .package(&fetched.name)?
                .versions
                .get(&fetched.version)?;
            Some((fetched.name.clone(), meta.build_script?.file_name()))
        })
        .collect();
    Ok(ArtifactPipeline {
        fetched: result.packages,
        activated_patches,
        selected_edges: output.selected_edges(&input, index),
        build_scripts,
        // `PreferLocked` falls back to a fresh selection when a pin
        // no longer satisfies its constraint, so membership is
        // checked selection by selection - a re-resolved package
        // must not carry the lockfile-staleness note.  Update modes
        // ignore the locked map entirely.
        lockfile_pinned: match &existing_lockfile {
            Some(lock)
                if matches!(
                    request.policy,
                    LockPolicy::PreferLocked
                        | LockPolicy::ReadOnly
                        | LockPolicy::Locked
                        | LockPolicy::Frozen
                ) =>
            {
                output
                    .packages
                    .iter()
                    .filter(|p| lock.find(&p.name).is_some_and(|l| l.version == p.version))
                    .map(|p| (p.name.as_str().to_owned(), p.version.to_string()))
                    .collect()
            }
            _ => BTreeSet::new(),
        },
        documents: index
            .packages
            .iter_mut()
            .filter_map(|(name, entry)| entry.document.take().map(|doc| (name.clone(), doc)))
            .collect(),
        resolution: Some(resolution),
    })
}

/// Open `index_source` for an artifact-pipeline run: the metadata
/// source the resolver reads and the [`IndexAccess`] the fetch plan
/// uses.  The documents read from an HTTP index are saved in `cache`,
/// and an `offline` run reads them there.  `keep_documents` keeps each
/// package document read beside its parsed entry.
fn open_index_for_pipeline(
    index_source: &cabin_core::SourceLocator,
    index_user_chosen: bool,
    offline: bool,
    cache: &ArtifactCache,
    keep_documents: bool,
    token: Option<&cabin_credentials::Token>,
    reporter: Reporter,
) -> Result<(MetadataSource, IndexAccess)> {
    match index_source {
        cabin_core::SourceLocator::IndexPath { path } => Ok((
            MetadataSource::File(
                open_local_index(path.as_std_path())?.keep_documents(keep_documents),
            ),
            IndexAccess::Local,
        )),
        cabin_core::SourceLocator::IndexUrl { url } => {
            let index = if offline {
                cabin_index_http::HttpIndex::open_saved(url, cache.root())?
            } else {
                let client = http_client(url, index_user_chosen, token, reporter)?;
                cabin_index_http::HttpIndex::open_saving(url, client, cache.root())?
            };
            let access = IndexAccess::Http(index.client().cloned());
            Ok((
                MetadataSource::Http(Box::new(index.keep_documents(keep_documents))),
                access,
            ))
        }
    }
}

/// Open `index_source` for a command that resolves or looks up but
/// fetches nothing.  It saves and, if `offline`, reads the documents of
/// an HTTP index like [`open_index_for_pipeline`], in the cache `config`
/// names.  Having no other use for a cache, it works online without one.
fn open_metadata(
    index_source: &cabin_core::SourceLocator,
    index_user_chosen: bool,
    offline: bool,
    config: &cabin_config::EffectiveConfig,
    workspace_root: Option<&Path>,
    reporter: Reporter,
) -> Result<MetadataSource> {
    use crate::cli::config::{artifact_cache, resolve_cache_dir};
    let url = match index_source {
        cabin_core::SourceLocator::IndexPath { path } => {
            return Ok(MetadataSource::File(open_local_index(path.as_std_path())?));
        }
        cabin_core::SourceLocator::IndexUrl { url } => url,
    };
    let cache = artifact_cache(
        config,
        resolve_cache_dir(None, config).as_ref(),
        workspace_root,
    );
    let index = if offline {
        cabin_index_http::HttpIndex::open_saved(url, cache?.root())?
    } else {
        let client = http_client(url, index_user_chosen, None, reporter)?;
        match cache {
            Ok(cache) => cabin_index_http::HttpIndex::open_saving(url, client, cache.root())?,
            Err(err) => {
                warn_unsaved(reporter, &format_args!("{err:#}"));
                cabin_index_http::HttpIndex::open(url, client)?
            }
        }
    };
    Ok(MetadataSource::Http(Box::new(index)))
}

fn warn_unsaved(reporter: Reporter, reason: &dyn std::fmt::Display) {
    reporter.warning(format_args!(
        "cannot save the index for runs without the network: {reason}"
    ));
}

/// Read `name`'s entry from the index that commands given these flags
/// resolve against, `None` when the index lacks the package, and say
/// which index that was.  No other package is read.  `workspace_root` is
/// `None` only outside a workspace.
pub(crate) fn read_index_entry(
    name: &PackageName,
    index_path: Option<&Path>,
    index_url: Option<&str>,
    offline: bool,
    config: &cabin_config::EffectiveConfig,
    workspace_root: Option<&Path>,
    reporter: Reporter,
) -> Result<(cabin_core::SourceLocator, Option<cabin_index::IndexEntry>)> {
    use crate::cli::config;
    let source = config::resolve_index_source(index_path, index_url, config)?;
    let (index, user_chosen) = match &source {
        Some(source) => {
            let (resolved, user_chosen) = config::resolve_index_locator(source, config, false)?;
            (resolved.resolved, user_chosen)
        }
        None => (config::default_index_locator(config, false)?, false),
    };
    let metadata = open_metadata(
        &index,
        user_chosen,
        offline,
        config,
        workspace_root,
        reporter,
    )?;
    let entry = metadata.read(std::slice::from_ref(name))?.pop().flatten();
    metadata.warn_unsaved(reporter);
    Ok((index, entry))
}

/// Open a local directory index, resolving the user-supplied path
/// first so error messages name the absolute location.  Shared by the
/// resolve pipeline and the fetch / build pipeline so the two paths
/// cannot drift.
fn open_local_index(path: &Path) -> Result<cabin_index::FileIndex> {
    let index_path =
        absolutise(path).with_context(|| format!("failed to resolve {}", path.display()))?;
    cabin_index::FileIndex::open(&index_path)
        .with_context(|| format!("failed to load index at {}", index_path.display()))
}

/// The client for the sparse HTTP index at `url`.
///
/// The client carries the stored credential (env override or
/// `credentials.toml`) for the index origin, if there is one.
/// `HttpIndex::open` keeps it for package metadata and artifact
/// downloads only on a registry that declares `auth-required`;
/// `HttpIndex::search` sends it to the registry's API on any, though a
/// stored session only to the API it was made for.
///
/// `user_chosen` reports how the caller arrived at `url`; it gates
/// the origin-key-less `CABIN_REGISTRY_TOKEN` override, see
/// [`index_origin_user_chosen`](crate::cli::config::index_origin_user_chosen).
/// A `token` the caller holds for `url` takes the stored one's place.
pub(crate) fn http_client(
    url: &str,
    user_chosen: bool,
    token: Option<&cabin_credentials::Token>,
    reporter: Reporter,
) -> Result<cabin_index_http::HttpClient> {
    let client = cabin_index_http::HttpClient::new();
    let auth = match token {
        Some(token) => Some(cabin_index_http::RegistryAuth::for_index_url(
            url,
            token.clone(),
        )?),
        None => crate::cli::login::registry_auth_for_index_url(url, user_chosen, reporter)?,
    };
    Ok(match auth {
        Some(auth) => client.with_auth(auth),
        None => client,
    })
}

/// Build a [`FetchPlan`] from a resolver output, the index it ran
/// against, and the lockfile the run just settled on.  Each resolved
/// registry package contributes exactly one fetch entry.
///
/// The lockfile checksum selects the archive from the matching
/// `revisions` entry even after a respin.  A failed download cannot
/// switch the plan to a newer revision.  Without a pin, planning
/// requires the index's current revision.
///
/// `access` decides whether HTTP-resolved sources get the opener of
/// their download here (so `cabin-artifact` stays HTTP-free) or
/// whether the source path is handed straight through as a local file.
/// A recipe also gets the download of the upstream archive it pins,
/// from the request's mirrors first, unless the run is offline; the
/// download warns of each retry and each mirror that failed.
#[tracing::instrument(level = "info", skip_all)]
fn build_fetch_plan(
    output: &ResolveOutput,
    resolution: &RegistryResolution,
    access: &IndexAccess,
    request: &ArtifactPipelineRequest<'_>,
    download_upstream: Option<&std::sync::Arc<cabin_artifact::DownloadUpstream>>,
) -> Result<FetchPlan> {
    let RegistryResolution {
        index, lockfile, ..
    } = resolution;
    let mut entries = Vec::new();
    for resolved in &output.packages {
        // Local selections (a `[patch]` fork reached through a
        // registry edge, say) build from their working copy.
        if resolved.source != ResolvedSource::Index {
            continue;
        }
        let entry = index.package(&resolved.name).ok_or_else(|| {
            anyhow::anyhow!(
                "resolver chose `{} {}`, but it is not in the index",
                resolved.name.as_str(),
                resolved.version
            )
        })?;
        let meta = entry.versions.get(&resolved.version).ok_or_else(|| {
            anyhow::anyhow!(
                "resolver chose `{} {}`, but the index has no entry for this version",
                resolved.name.as_str(),
                resolved.version
            )
        })?;
        let pinned_checksum = lockfile
            .find(&resolved.name)
            .filter(|locked| locked.version == resolved.version)
            .and_then(|locked| locked.checksum.clone());
        let (source, checksum, kind) = if let Some(pinned) = pinned_checksum {
            let revision = meta
                .revisions
                .values()
                .find(|rev| rev.checksum == pinned)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "the lockfile pins `{} {}` to a packaging revision with checksum \
                         {pinned} which the index no longer lists. Verify the source and revision \
                         change, then use `cabin update` if it selects this package or regenerate \
                         the lockfile",
                        resolved.name.as_str(),
                        resolved.version
                    )
                })?;
            (&revision.source, pinned.clone(), revision.kind)
        } else {
            let revision = meta
                .revision
                .as_ref()
                .and_then(|id| meta.revisions.get(id))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "package `{} {}` has no source artifact in the index",
                        resolved.name.as_str(),
                        resolved.version
                    )
                })?;
            (&revision.source, revision.checksum.clone(), revision.kind)
        };
        // A candidate's archive lies in the registry it was read from.
        let root = match request.candidates {
            Some(candidates) if candidates.names.contains(&resolved.name) => candidates.registry,
            _ => index.root.as_path(),
        };
        // A file registry may carry the upstream archive itself.
        let upstream =
            (kind == cabin_index::SourceKind::Recipe).then(|| cabin_artifact::UpstreamFetch {
                registry: matches!(source, cabin_index::SourceLocation::LocalPath(_))
                    .then(|| root.to_path_buf()),
                download: download_upstream.cloned(),
            });
        let fetch_source = match (source, access) {
            (cabin_index::SourceLocation::LocalPath(p), _) => {
                cabin_artifact::FetchSource::LocalArchive {
                    root: root.to_path_buf(),
                    path: p.clone(),
                }
            }
            (cabin_index::SourceLocation::HttpUrl(_), IndexAccess::Http(None)) => {
                cabin_artifact::FetchSource::Remote(std::sync::Arc::new(|| {
                    Err(
                        "it is not in the cache, and this run may not use the network; run \
                         this command once with the network"
                            .into(),
                    )
                }))
            }
            (cabin_index::SourceLocation::HttpUrl(url), IndexAccess::Http(Some(client))) => {
                let label = format!("{} {}", resolved.name.as_str(), resolved.version);
                let (client, url) = (client.clone(), url.clone());
                cabin_artifact::FetchSource::Remote(std::sync::Arc::new(move || {
                    client
                        .download_stream(&url, &label)
                        .map_err(|err| match err.archive_advice() {
                            Some(hint) => anyhow::Error::new(err).context(hint).into(),
                            None => err.into(),
                        })
                }))
            }
            (cabin_index::SourceLocation::HttpUrl(_), IndexAccess::Local) => {
                bail!(
                    "package `{} {}` has an HTTP source URL but the run is using a local index",
                    resolved.name.as_str(),
                    resolved.version
                );
            }
        };
        entries.push(FetchEntry {
            name: resolved.name.clone(),
            version: resolved.version.clone(),
            checksum,
            source: fetch_source,
            upstream,
        });
    }
    Ok(FetchPlan { entries })
}

/// The download of the upstream archive a recipe pins: from `mirrors`
/// first, warning of each retry and each mirror that failed.
pub(crate) fn upstream_download(
    mirrors: &[String],
    reporter: Reporter,
) -> std::sync::Arc<cabin_artifact::DownloadUpstream> {
    let mirrors = mirrors.to_vec();
    std::sync::Arc::new(move |upstream: &UpstreamProvenance, dest: &Path| {
        let deadline = std::time::Instant::now() + cabin_index_http::upstream::TRANSFER_CAP;
        Ok(cabin_index_http::upstream::fetch_mirrored(
            &mirrors,
            upstream.checksum().hex(),
            upstream.url().as_str(),
            dest,
            deadline,
            &mut |notice| reporter.warning(notice),
        )?)
    })
}

pub(crate) fn lockfile_path_for(manifest_path: &Path) -> PathBuf {
    manifest_path
        .parent()
        .map_or_else(|| PathBuf::from("."), std::path::Path::to_path_buf)
        .join("cabin.lock")
}

/// Read the lockfile at `lockfile_path` if it exists, attaching a
/// read-error context that names the path.  Returns `Ok(None)` when
/// the file is absent.  Shared by the read-only inspection commands
/// (`metadata` / `tree` / `explain`) and the no-versioned-deps fast
/// paths; a resolving run under `--locked` keeps its own bespoke
/// read so the missing-lockfile case stays a hard error there.
pub(crate) fn read_optional_lockfile(lockfile_path: &Path) -> Result<Option<Lockfile>> {
    if lockfile_path.is_file() {
        Ok(Some(
            cabin_lockfile::read_lockfile(lockfile_path)
                .with_context(|| format!("failed to read {}", lockfile_path.display()))?,
        ))
    } else {
        Ok(None)
    }
}

/// Under `--locked` or `--frozen` the recorded `[[patch]]` and
/// `[[source-replacement]]` arrays must match the active policy exactly.
fn ensure_patch_state_current(
    flag: &str,
    prev: &Lockfile,
    lockfile_path: &Path,
    active_patches: &[cabin_lockfile::LockedPatch],
    active_replacements: &[cabin_lockfile::LockedSourceReplacement],
) -> Result<()> {
    if !prev.matches_patch_state(active_patches, active_replacements) {
        bail!(
            "{flag} cannot be used because active patch / source-replacement policy differs from {}. Refresh the lockfile without {flag} under the same policy. Include the required packages and features. If there are versioned dependencies to resolve, run cabin resolve for regular dependencies, cabin test for test dependencies or cabin build --example <name> for examples. Enable default features if needed. To refresh just the policy, run cabin update only if its own selection has nothing to resolve with defaults. Otherwise it may change locked versions",
            lockfile_path.display()
        );
    }
    Ok(())
}

/// The patch / source-replacement check for a run that resolves
/// nothing: the active patches cover every versioned dependency, so
/// the comparison a resolving run makes is never reached.  `--locked`
/// refuses a stale record rather than silently succeeding.  Only
/// `cabin update` rewrites one, keeping the `[[package]]` list
/// verbatim: having resolved nothing, it cannot tell which entries
/// another selection or dependency activation still needs.  Every
/// other run leaves the lockfile alone, and a missing lockfile is
/// fine.
fn settle_fast_path_patch_state(
    lockfile_path: &Path,
    policy: &LockPolicy,
    prev: Option<&Lockfile>,
    patches: Vec<cabin_lockfile::LockedPatch>,
    source_replacements: Vec<cabin_lockfile::LockedSourceReplacement>,
) -> Result<()> {
    let Some(prev) = prev else {
        return Ok(());
    };
    if let Some(flag) = policy.lock_flag() {
        return ensure_patch_state_current(
            flag,
            prev,
            lockfile_path,
            &patches,
            &source_replacements,
        );
    }
    if matches!(policy, LockPolicy::UpdateAll)
        && !prev.matches_patch_state(&patches, &source_replacements)
    {
        let refreshed = Lockfile {
            version: cabin_lockfile::LOCKFILE_VERSION,
            packages: prev.packages.clone(),
            patches,
            source_replacements,
        };
        cabin_lockfile::write_lockfile(lockfile_path, &refreshed)
            .with_context(|| format!("failed to write {}", lockfile_path.display()))?;
    }
    Ok(())
}

/// [`settle_fast_path_patch_state`] for the artifact commands'
/// no-versioned-deps fast paths, which read the lockfile only under
/// `--locked`: an unlocked run has no use for it.
pub(crate) fn enforce_locked_patch_state(
    manifest_path: &Path,
    policy: &LockPolicy,
    active_patches: &cabin_workspace::ActivePatchSet,
    source_replacements: &cabin_core::SourceReplacementSettings,
    no_patches: bool,
) -> Result<()> {
    if !policy.locked() {
        return Ok(());
    }
    let lockfile_path = lockfile_path_for(manifest_path);
    let prev = read_optional_lockfile(&lockfile_path)?;
    settle_fast_path_patch_state(
        &lockfile_path,
        policy,
        prev.as_ref(),
        crate::cli::patch::lockfile_patches(active_patches),
        crate::cli::patch::lockfile_source_replacements(source_replacements, no_patches),
    )
}

/// Build the lockfile from the selected versions and the previous pins
/// retained for other selections.
fn lockfile_from_resolution<'g>(
    output: &ResolveOutput,
    index: &cabin_index::PackageIndex,
    previous: Option<&Lockfile>,
    input: &ResolveInput,
    graph: impl FnOnce() -> &'g PackageGraph,
    complete: bool,
) -> Lockfile {
    let mode = &input.mode;
    // Only the packages supplied to the actual solve can override a pin.
    let mut resolved: BTreeMap<&str, Option<&VersionMetadata>> = input
        .local_packages
        .keys()
        .map(|name| (name.as_str(), None))
        .collect();
    resolved.extend(output.packages.iter().map(|pkg| {
        let meta = pkg.source.is_index().then(|| {
            let entry = index
                .package(&pkg.name)
                .expect("index has every resolved package");
            entry
                .versions
                .get(&pkg.version)
                .expect("index has the resolved version")
        });
        (pkg.name.as_str(), meta)
    }));
    let previous_packages = previous.map_or(&[][..], |previous| &previous.packages);
    let retention = unselected_entries(
        previous_packages,
        &resolved,
        input,
        graph,
        complete,
        output,
        index,
    );
    let kept: BTreeMap<&PackageName, &LockedPackage> = previous_packages
        .iter()
        .enumerate()
        .filter(|(i, locked)| {
            cabin_workspace::entry_stays(&retention, *i, supply(&resolved, &locked.name))
        })
        .map(|(_, locked)| (&locked.name, locked))
        .collect();
    let mut packages: Vec<LockedPackage> = Vec::new();
    for pkg in &output.packages {
        let Some(meta) = resolved[pkg.name.as_str()] else {
            continue;
        };
        // Declared, not feature- or platform-active, edges: the list
        // must not churn across hosts.
        let old = previous.and_then(|prev| prev.find(&pkg.name));
        let deps: Vec<PackageName> = meta
            .resolved_dependencies(|_, _| true)
            .into_keys()
            .filter(|&name| {
                cabin_workspace::lists_dependency(
                    supply(&resolved, name),
                    kept.contains_key(name),
                    old.is_some_and(|old| old.dependencies.contains(name)),
                )
            })
            .cloned()
            .collect();
        // A previously pinned packaging revision is kept, exactly like
        // a locked version: someone else's respin must never churn
        // this lockfile.  The update modes move their targets to the
        // current revision; outside them the resolver has refused a
        // pin the index no longer lists.
        let kept_pin = match mode {
            cabin_resolver::ResolveMode::UpdateAll => None,
            cabin_resolver::ResolveMode::UpdatePackage(updated) if updated == &pkg.name => None,
            _ => old
                .filter(|locked| locked.version == pkg.version)
                .and_then(|locked| locked.checksum.clone()),
        };
        packages.push(LockedPackage {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            checksum: kept_pin.or_else(|| meta.checksum.clone()),
            dependencies: deps,
        });
    }
    for mut pin in kept.values().copied().cloned() {
        pin.dependencies.retain(|name| {
            cabin_workspace::keeps_edge(
                &retention,
                supply(&resolved, name),
                kept.contains_key(name),
            )
        });
        packages.push(pin);
    }
    packages.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
    Lockfile {
        version: cabin_lockfile::LOCKFILE_VERSION,
        packages,
        patches: Vec::new(),
        source_replacements: Vec::new(),
    }
}

fn supply(
    resolved: &BTreeMap<&str, Option<&VersionMetadata>>,
    name: &PackageName,
) -> cabin_workspace::Supply {
    match resolved.get(name.as_str()) {
        Some(Some(_)) => cabin_workspace::Supply::Registry,
        Some(None) => cabin_workspace::Supply::Local,
        None => cabin_workspace::Supply::Unused,
    }
}

/// Index old pins and their edges by name, using the same order and
/// supplies used to emit them. Verus cannot model `PackageGraph`, the
/// maps or semver. The loader expands workspace sources and reads
/// non-dev path manifests. For each
/// dev path, compare its canonical manifest with the one actually read
/// under that name. This filesystem check uses the loader's path rules
/// and assumes stable paths. See the mixed selections and same-name
/// helper in `lockfile_pins`.
fn unselected_entries<'g>(
    locked: &[LockedPackage],
    resolved: &BTreeMap<&str, Option<&VersionMetadata>>,
    input: &ResolveInput,
    graph: impl FnOnce() -> &'g PackageGraph,
    complete: bool,
    output: &ResolveOutput,
    index: &PackageIndex,
) -> cabin_workspace::Retention {
    use cabin_workspace::selection::{
        PinGroup, PinSource, consider_disconnected_patches, local_pin_sources, locked_entry,
        needs_feature_check, pin_group_matches, registry_pin_source,
    };

    let updating = input.mode.is_update();
    let omitted = locked.iter().any(|pin| {
        !matches!(
            supply(resolved, &pin.name),
            cabin_workspace::Supply::Registry
        )
    });
    if !cabin_workspace::selection::inspects_omitted(complete, omitted) {
        return cabin_workspace::keeps_unselected_entries(!complete, updating, &[], &[]);
    }
    let graph = graph();
    let indices: BTreeMap<_, _> = locked
        .iter()
        .enumerate()
        .map(|(i, p)| (&p.name, i))
        .collect();
    let mut entries: Vec<_> = locked
        .iter()
        .map(|pin| {
            let dependencies = pin
                .dependencies
                .iter()
                .filter_map(|name| indices.get(name).copied())
                .collect();
            locked_entry(supply(resolved, &pin.name), dependencies)
        })
        .collect();
    // Updates check all local routes, even without patches. Other runs
    // only need to know whether a version was declared anywhere.
    let mut referenced = updating.then(BTreeSet::new);
    for meta in resolved.values().flatten() {
        for (name, edge) in meta.resolved_dependencies(|_, _| true) {
            if let Some(names) = &mut referenced
                && let Some(local) = input.local_packages.get(name)
                && registry_pin_source(
                    input.patched_packages.contains(name),
                    meta.dependencies.get(name).map(|d| d.optional),
                    meta.build_dependencies.get(name).map(|d| d.optional),
                    local
                        .versions
                        .keys()
                        .any(|version| edge.req.matches(version)),
                )
            {
                names.insert(name);
            }
            if let Some(&i) = indices.get(name) {
                entries[i]
                    .requirements
                    .push(edge.req.matches(&locked[i].version));
            }
        }
    }
    let manifests: BTreeMap<_, _> = graph
        .packages
        .iter()
        .map(|pkg| (&pkg.package.name, &pkg.manifest_path))
        .collect();
    let mut loaded = Vec::new();
    // Project the provider's exact path requirements only for mixed
    // path and version declarations or a joint pre-release activation.
    let locals = std::cell::LazyCell::new(|| super::seed::local_packages(graph));
    let obligations = std::cell::LazyCell::new(|| output.feature_obligations(index));
    let sources = referenced.map(|names| {
        local_pin_sources(
            graph,
            &names,
            &input.patched_packages,
            output.registry_versions().collect(),
            |name| input.local_packages.contains_key(name),
            |name| indices.contains_key(name),
            |parent, name, version| {
                locals.get(parent).is_some_and(|entry| {
                    entry.versions.values().any(|meta| {
                        meta.resolved_dependencies(|dep, _| dep == name)
                            .into_values()
                            .any(|edge| edge.req.matches(version))
                    })
                })
            },
        )
    });
    let mut disconnected = Vec::new();
    for (idx, pkg) in graph.packages.iter().enumerate() {
        let primary = graph.primary_packages.contains(&idx);
        let groups = cabin_workspace::selection::pin_groups(&pkg.package.dependencies, primary);
        for (&(name, group), req) in &groups {
            if group == PinGroup::Dev {
                for path in &req.paths {
                    loaded.push(manifests.get(name).is_some_and(|&manifest| {
                        let target = pkg.manifest_dir.join(path).join("cabin.toml");
                        cabin_fs::canonicalize(&target).is_ok_and(|p| &p == manifest)
                    }));
                }
            }
            let Some(&i) = indices.get(name) else {
                continue;
            };
            let Some(fits) = req.joined_matches(&locked[i].version) else {
                continue;
            };
            let source = sources
                .as_ref()
                .map_or(PinSource::Workspace, |s| s.claim(idx, group, name));
            let required = groups.get(&(name, PinGroup::Required));
            let independent = needs_feature_check(
                source,
                group,
                entries[i].eligible,
                required.and_then(|req| req.joined_matches(&locked[i].version)),
                fits,
                !locked[i].version.pre.is_empty(),
            ) && sources.as_ref().is_some_and(|sources| {
                cabin_feature::allows_workspace_opt_in(graph, sources, idx, name, |added, check| {
                    if added.is_empty() {
                        return obligations.probe(input, input, check);
                    }
                    let mut probe = input.clone();
                    for &name in added {
                        probe
                            .local_packages
                            .insert(name.clone(), locals[name].clone());
                    }
                    obligations.probe(input, &probe, check)
                })
            });
            let accepts = pin_group_matches(
                group,
                matches!(source, PinSource::Workspace) || independent,
                required.is_some(),
                fits,
            );
            match source {
                PinSource::Workspace | PinSource::Shared | PinSource::Provider => {
                    entries[i].requirements.push(accepts);
                }
                PinSource::DormantPatch => disconnected.push((i, accepts)),
                PinSource::Unreachable => {}
            }
        }
    }
    if !disconnected.is_empty() && consider_disconnected_patches(&entries) {
        for (i, accepts) in disconnected {
            entries[i].requirements.push(accepts);
        }
    }
    cabin_workspace::keeps_unselected_entries(!complete, updating, &loaded, &entries)
}
